import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

@_silgen_name("_AXUIElementGetWindow")
private func _AXUIElementGetWindow(_ element: AXUIElement, _ windowId: UnsafeMutablePointer<CGWindowID>) -> AXError

@_silgen_name("CGCursorIsVisible")
private func _velaInputCGCursorIsVisible() -> Int32

/// Non-intrusive Input, 3-Tier Unicode Injection, Window Pull/Return, and 80ms-Fused On-Demand AX Engine.
/// Strictly obeys macOS Single-Seat reality via Kernel HID Idle Gate (`secondsSinceLastEventType`).
public final class InputAndAXEngine: @unchecked Sendable {
    /// Snapshot captured on Focus-Borrow mouse-down and restored on mouse-up.
    public struct FocusBorrowSnapshot: @unchecked Sendable {
        public let cursorPosition: CGPoint
        public let previousApp: NSRunningApplication?

        public init(cursorPosition: CGPoint, previousApp: NSRunningApplication?) {
            self.cursorPosition = cursorPosition
            self.previousApp = previousApp
        }
    }

    /// Result of non-blocking pointer button dispatch on `inputFastQueue`.
    public enum PointerButtonDispatchResult: Equatable, Sendable {
        /// Handled synchronously via CGEvent or prior semantic press mouse-up.
        case handled
        /// Rejected synchronously due to active Mac physical HID (<1.5s); caller should emit FocusRequiredNotice on down.
        case rejectedByActiveHid
        /// Left mouse-down under active Mac physical HID was dispatched asynchronously onto `axQueue`
        /// so `inputFastQueue` never blocks on `axQueue.sync`; `onAsyncSemanticResult` delivers the outcome.
        case deferredSemanticPress
    }

    /// Safely extracts an `AXUIElement` from an arbitrary `CFTypeRef`, preventing `SIGTRAP` on `CFNull` or wrong types.
    public static func safeAXUIElement(from ref: CFTypeRef?) -> AXUIElement? {
        guard let ref, CFGetTypeID(ref) == AXUIElementGetTypeID() else { return nil }
        return unsafeDowncast(ref, to: AXUIElement.self)
    }

    /// Safely extracts a `CGPoint` from an `AXValue` `CFTypeRef`, preventing `SIGTRAP` on `CFNull` or wrong types.
    public static func safeAXPoint(from ref: CFTypeRef?) -> CGPoint? {
        guard let ref, CFGetTypeID(ref) == AXValueGetTypeID() else { return nil }
        let axVal = unsafeDowncast(ref, to: AXValue.self)
        var pt = CGPoint.zero
        guard AXValueGetValue(axVal, .cgPoint, &pt) else { return nil }
        return pt
    }

    /// Safely extracts a `CGSize` from an `AXValue` `CFTypeRef`, preventing `SIGTRAP` on `CFNull` or wrong types.
    public static func safeAXSize(from ref: CFTypeRef?) -> CGSize? {
        guard let ref, CFGetTypeID(ref) == AXValueGetTypeID() else { return nil }
        let axVal = unsafeDowncast(ref, to: AXValue.self)
        var sz = CGSize.zero
        guard AXValueGetValue(axVal, .cgSize, &sz) else { return nil }
        return sz
    }

    /// Pure testable policy returning `true` when `targetPid` is our own VelaHost process (`selfPid`).
    /// Calling `AXUIElement*` APIs against our own PID from `app.vela.ax.serial` short-circuits
    /// in-process inside HIServices and invokes AppKit off the main thread, causing macOS 27
    /// `EXC_BREAKPOINT` (`Must only be used from the main thread`).
    public static func shouldSkipSelfProcessAX(
        targetPid: pid_t,
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> Bool {
        targetPid > 0 && selfPid > 0 && targetPid == selfPid
    }

    /// Pure testable policy determining whether it is safe to query `kAXFocusedUIElementAttribute`
    /// on `AXUIElementCreateSystemWide()` from the background AX serial queue.
    public static func shouldQuerySystemWideAX(
        frontmostPid: pid_t,
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> Bool {
        !shouldSkipSelfProcessAX(targetPid: frontmostPid, selfPid: selfPid)
    }

    /// Returns `true` when `element` belongs to our own process (`selfPid`).
    /// `AXUIElementGetPid` reads the PID locally from the `AXUIElementRef` without dispatching into AppKit.
    public static func isSelfProcessAXElement(
        _ element: AXUIElement,
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> Bool {
        var pid: pid_t = 0
        guard AXUIElementGetPid(element, &pid) == .success else { return false }
        return shouldSkipSelfProcessAX(targetPid: pid, selfPid: selfPid)
    }

    /// Pure testable predicate determining whether a window must be excluded from window listing
    /// and window management (`pull` / `refit` / `return` / `focus`).
    /// Strictly excludes VelaHost's own process (`selfPid`, including Desktop Viewer and Settings windows)
    /// as well as non-user macOS WindowManager/Dock chrome.
    public static func shouldExcludeManagedWindow(
        pid: pid_t,
        bundleId: String,
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> Bool {
        if shouldSkipSelfProcessAX(targetPid: pid, selfPid: selfPid) {
            return true
        }
        let trimmed = bundleId.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed == "com.apple.WindowManager" || trimmed == "com.apple.dock"
    }

    /// Pure testable filter stripping self-process and system-chrome windows from a window list.
    public static func filterManagedWindows(
        _ windows: [VelaWindowInfo],
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [VelaWindowInfo] {
        windows.filter { !shouldExcludeManagedWindow(pid: $0.pid, bundleId: $0.bundleId, selfPid: selfPid) }
    }

    /// Routing decision produced by `planTextInjection(...)`.
    public enum TextInjectionRoute: Equatable, Sendable {
        case axSelectedText(text: String)
        case cgEventUnicode(text: String)
        case transientClipboardPaste(text: String)
    }

    /// Structured outcome returned by `injectUnicodeText(_:bracketedPasteIfMultiline:forceBorrow:)`.
    public enum TextInjectionResult: Equatable, Sendable {
        case injected(TextInjectionRoute)
        case blockedByLocalHid
        case abortedFocusChanged
        case ignoredEmpty

        /// Returns `true` strictly when text was injected into the target window.
        public var didInject: Bool {
            if case .injected = self { return true }
            return false
        }

        /// Returns `true` when injection was refused due to active local Mac HID or focus switch
        /// and the caller should emit a `FocusRequiredNotice` without recording remote input.
        public var shouldNotifyFocusRequired: Bool {
            switch self {
            case .blockedByLocalHid, .abortedFocusChanged:
                return true
            case .injected, .ignoredEmpty:
                return false
            }
        }
    }

    internal struct AXTextFocusSnapshot: Sendable {
        let focusedPid: pid_t
        let focusedBundleId: String
        let canUseAX: Bool
        let tryAXInsert: (@Sendable (String) -> Bool)?

        init(
            focusedPid: pid_t,
            focusedBundleId: String,
            canUseAX: Bool,
            tryAXInsert: (@Sendable (String) -> Bool)? = nil
        ) {
            self.focusedPid = focusedPid
            self.focusedBundleId = focusedBundleId
            self.canUseAX = canUseAX
            self.tryAXInsert = tryAXInsert
        }
    }

    internal struct TextInjectionDependencies: Sendable {
        let frontmostApp: @Sendable () -> (pid: pid_t, bundleId: String)
        let queryFocusedAX: @Sendable () -> AXTextFocusSnapshot
        let dispatchCGEventUnicode: @Sendable (String, pid_t) -> Void
        let dispatchTransientClipboardPaste: @Sendable (String, pid_t, Bool, pid_t) -> Void
    }

    private enum AXPhaseOutcome: Sendable {
        case insertedViaAX(route: TextInjectionRoute, effectiveBundleId: String)
        case needsFallback(focusedPid: pid_t, effectiveBundleId: String, route: TextInjectionRoute)
        case blockedByLocalHid
        case abortedFocusChanged
    }

    /// Pure state transition describing tablet proximity enter/exit events around a stylus packet.
    public struct StylusProximityTransition: Equatable, Sendable {
        public let emitExitFirst: Bool
        public let exitPointerType: Int64
        public let emitEnter: Bool
        public let enterPointerType: Int64
        public let emitExitAfter: Bool
        public let nowInProximity: Bool
        public let nowIsEraser: Bool
    }

    /// All physical HID event types monitored by the macOS single-seat kernel idle gate.
    public static let physicalHidEventTypes: [CGEventType] = [
        .keyDown,
        .mouseMoved,
        .leftMouseDown,
        .scrollWheel,
        .rightMouseDown,
        .otherMouseDown,
        .leftMouseDragged,
        .flagsChanged,
    ]

    /// Record of a constructed synthetic CoreGraphics event (used for deterministic unit testing
    /// without injecting stray keys/clicks into the developer's live macOS desktop).
    internal enum PostedSyntheticEvent: Equatable, Sendable {
        case key(keycode: UInt16, down: Bool, flagsRaw: UInt64)
        case flagsChanged(keycode: UInt16, flagsRaw: UInt64)
        case mouse(typeRaw: UInt32, buttonRaw: UInt32, x: Double, y: Double, flagsRaw: UInt64)
        case dockNotification(name: String)
    }

    /// Thread-safe wrapper carrying a real CoreGraphics `CGEvent` into OS-boundary tests
    /// without ever posting it onto the live macOS desktop.
    internal struct CapturedCGEvent: @unchecked Sendable {
        let event: CGEvent
    }

    /// Standard macOS virtual keycodes for modifier keys (Command, Shift, Caps Lock, Option, Control, Fn).
    public static let modifierKeycodes: Set<UInt16> = [54, 55, 56, 57, 58, 59, 60, 61, 62, 63]
    /// Chord modifier keycodes that macOS delivers as `.flagsChanged` (Shift, Control, Option, Command).
    public static let chordModifierKeycodes: Set<UInt16> = [54, 55, 56, 58, 59, 60, 61, 62]

    /// Computes the exact synthetic `CGEventFlags` from currently held remote modifier keycodes.
    /// Always empty (`[]`) when no remote Shift/Control/Option/Command key is held, guaranteeing
    /// mouse/scroll/stylus events never inherit stale modifier flags from `.privateState`.
    public static func modifierFlags(forPressedKeycodes keycodes: Set<UInt16>) -> CGEventFlags {
        var flags: CGEventFlags = []
        if keycodes.contains(56) || keycodes.contains(60) { flags.insert(.maskShift) }
        if keycodes.contains(59) || keycodes.contains(62) { flags.insert(.maskControl) }
        if keycodes.contains(58) || keycodes.contains(61) { flags.insert(.maskAlternate) }
        if keycodes.contains(54) || keycodes.contains(55) { flags.insert(.maskCommand) }
        return flags
    }

    /// Recognizes one-shot Mission Control (`Ctrl+Up`) and App Exposé (`Ctrl+Down`) gesture
    /// commands sent without an independently held physical Control key (`59`/`62`), so macOS
    /// triggers native Dock notifications without ever posting a synthetic `Control` modifier.
    public static func dockNotificationForOneShotGestureKey(
        macKeycode: UInt16,
        modifiers: UInt32,
        pressedKeycodes: Set<UInt16>
    ) -> String? {
        guard modifiers == 0x02,
              !pressedKeycodes.contains(59),
              !pressedKeycodes.contains(62) else {
            return nil
        }
        switch macKeycode {
        case 126: return MacOSSpaceSwitcher.missionControlNotificationName
        case 125: return MacOSSpaceSwitcher.appExposeNotificationName
        default: return nil
        }
    }

    private let axQueue = DispatchQueue(label: "app.vela.ax.serial", qos: .userInitiated)
    private let stateLock = NSLock()
    /// Isolated private CGEventSource posted to `.cgSessionEventTap` so Vela's own synthetic
    /// mouse/keyboard events never reset kernel `.hidSystemState` physical idle telemetry.
    /// Recreated on `resetPressedButtons()` so no private modifier state can survive disconnect.
    private var syntheticEventSource = CGEventSource(stateID: .privateState)
    private var _syntheticEventSourceGeneration: UInt64 = 0
    internal var syntheticEventSourceGenerationForTest: UInt64 {
        stateLock.withLock { _syntheticEventSourceGeneration }
    }
    private let hidIdleProvider: @Sendable () -> TimeInterval
    internal var syntheticEventInterceptorForTest: (@Sendable (PostedSyntheticEvent) -> Void)?
    internal var syntheticCGEventInterceptorForTest: (@Sendable (CapturedCGEvent) -> Void)?
    internal var windowInfoSnapshotProviderForTest: (@Sendable (UInt32) -> (pid: pid_t, frame: CGRect)?)?
    private let textInjectionDeps: TextInjectionDependencies?

    /// Idempotent per-window placement ledger preserving clean physical-display return anchors across
    /// repeated or overlapping pull/return operations and reconnect/unlock lifecycles.
    private var placementLedger = WindowPlacementLedger()
    private var preVirtualCursorPosition: CGPoint?
    /// Per-window generation tokens cancelling overlapping pull/restore delayed timers cleanly.
    public let windowGenerations = WindowOperationGenerationTracker()
    private var virtualCursorPos: CGPoint = .zero
    private var heldMouseButtons: Set<VelaMouseButton> = []
    private var rejectedMouseButtons: Set<VelaMouseButton> = []
    private var semanticHandledButtons: Set<VelaMouseButton> = []
    private var pressedKeycodes: Set<UInt16> = []
    private var suppressedOneShotDockKeycodes: Set<UInt16> = []
    private var focusBorrowSnapshot: FocusBorrowSnapshot?
    private var lastClickUptime: TimeInterval = 0
    private var lastClickPoint: CGPoint = .zero
    private var lastClickButton: VelaMouseButton?
    private var activeClickCount: Int64 = 1
    private var isStylusDown: Bool = false
    private var isStylusBarrelDown: Bool = false
    private var isStylusInProximity: Bool = false
    private var isStylusEraser: Bool = false
    private var isScrollGestureActive: Bool = false
    private var isScrollInMomentum: Bool = false
    private var lastPinchZoomUptime: TimeInterval = 0
    private var lastCursorUnhideUptime: TimeInterval = 0
    private let spaceSwitcher = MacOSSpaceSwitcher()
    public static let pinchZoomDebounceIntervalSec: TimeInterval = 0.12
    /// Cached 48x48 PNG base64 icons keyed by bundleId (capped at 128 entries).
    private var appIconCache: [String: String] = [:]
    private static let maxAppIconCacheEntries = 128
    /// Main-thread cached system I-Beam cursor signatures used ONLY as an on-demand fallback
    /// for opaque Electron/Chromium containers where DOM accessibility is intentionally off.
    private var cachedIBeamTiff: Data?
    private var cachedIBeamSize: CGSize = .zero
    private var cachedIBeamHotSpot: CGPoint = .zero
    private var cachedIBeamShapeHashes: Set<UInt64> = []

    /// Bundle IDs known to be terminals where auto-CR is strictly forbidden
    /// and Bracketed Paste is used for multi-line text.
    private static let terminalBundleIds: Set<String> = [
        "com.apple.Terminal",
        "com.googlecode.iterm2",
        "com.mitchellh.ghostty",
        "io.alacritty",
        "net.kovidgoyal.kitty",
        "dev.warp.Warp-Stable",
        "com.github.wez.wezterm",
    ]

    /// Bundle ID prefixes for Chromium/Electron/IDE apps where Level-1 AXSelectedText
    /// is unreliable or triggers sluggish AX bridges; these route directly to CGEvent Unicode.
    private static let axExcludedBundlePrefixes: [String] = [
        "com.google.antigravity",
        "com.microsoft.VSCode",
        "com.todesktop",
        "com.jetbrains",
        "com.google.Chrome",
        "org.chromium.",
        "com.brave.Browser",
        "company.thebrowser.Browser",
        "com.electron.",
    ]

    /// Bundle ID prefixes for IDEs / Electron apps that commonly host integrated terminals
    /// where raw multiline `\n` CGEventUnicode strokes would prematurely execute shell commands.
    private static let integratedTerminalIdeBundlePrefixes: [String] = [
        "com.microsoft.VSCode",
        "com.todesktop",
        "com.exafunction.windsurf",
        "com.codeium.windsurf",
        "com.google.antigravity",
        "com.jetbrains",
        "com.google.android.studio",
        "com.apple.dt.Xcode",
        "dev.zed.Zed",
        "com.vscodium",
        "com.electron.",
    ]

    public static func isTerminalBundleId(_ bundleId: String) -> Bool {
        terminalBundleIds.contains(bundleId)
    }

    public static func isIntegratedTerminalIdeBundleId(_ bundleId: String) -> Bool {
        guard !bundleId.isEmpty else { return false }
        if integratedTerminalIdeBundlePrefixes.contains(where: { bundleId.hasPrefix($0) }) {
            return true
        }
        let lower = bundleId.lowercased()
        return lower.contains("vscode")
            || lower.contains("cursor")
            || lower.contains("windsurf")
            || lower.contains("antigravity")
            || lower.contains("jetbrains")
            || lower.contains("xcode")
            || lower.contains("electron")
    }

    public static func shouldSkipAXTextInsert(bundleId: String) -> Bool {
        if terminalBundleIds.contains(bundleId) { return true }
        if axExcludedBundlePrefixes.contains(where: { bundleId.hasPrefix($0) }) { return true }
        let lower = bundleId.lowercased()
        return lower.contains("chrome") || lower.contains("chromium") || lower.contains("electron") || lower.contains("vscode") || lower.contains("jetbrains")
    }

    /// Chunks a string's UTF-16 code units into slices of at most `maxUnits` without ever
    /// splitting a UTF-16 surrogate pair across chunk boundaries.
    public static func chunkUTF16CodeUnits(_ text: String, maxUnits: Int = 20) -> [[UniChar]] {
        let utf16 = Array(text.utf16)
        guard !utf16.isEmpty else { return [] }
        let limit = max(1, maxUnits)
        var chunks: [[UniChar]] = []
        var idx = 0
        while idx < utf16.count {
            var end = min(idx + limit, utf16.count)
            if end < utf16.count && end - idx > 1 && UTF16.isLeadSurrogate(utf16[end - 1]) {
                end -= 1
            }
            chunks.append(Array(utf16[idx..<end]))
            idx = end
        }
        return chunks
    }

    public init(hidIdleProvider: (@Sendable () -> TimeInterval)? = nil) {
        self.hidIdleProvider = hidIdleProvider ?? Self.localPhysicalHidIdleSeconds
        self.textInjectionDeps = nil
    }

    internal init(
        hidIdleProvider: (@Sendable () -> TimeInterval)? = nil,
        textInjectionDeps: TextInjectionDependencies
    ) {
        self.hidIdleProvider = hidIdleProvider ?? Self.localPhysicalHidIdleSeconds
        self.textInjectionDeps = textInjectionDeps
    }

    /// Computes the minimum idle time in seconds across all physical Mac HID event types.
    public static func localPhysicalHidIdleSeconds() -> TimeInterval {
        var minIdle: TimeInterval = .greatestFiniteMagnitude
        for eventType in physicalHidEventTypes {
            let idle = CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: eventType)
            if idle < minIdle {
                minIdle = idle
            }
        }
        return minIdle
    }

    /// Pure threshold evaluation helper for HID idle samples.
    public static func isHidActive(idleSamples: [TimeInterval], thresholdSec: Double = 1.5) -> Bool {
        guard let minIdle = idleSamples.min() else { return false }
        return minIdle < thresholdSec
    }

    /// Kernel-anchored HID idle telemetry: returns true when Mac physical keyboard/mouse/scroll/modifiers
    /// were used within `thresholdSec`.
    public func isMacPhysicalHidActive(thresholdSec: Double = 1.5) -> Bool {
        hidIdleProvider() < thresholdSec
    }

    /// Records a Focus-Borrow snapshot on mouse-down so mouse-up restores the pre-click cursor & app.
    public func beginFocusBorrowSnapshot(cursorPosition: CGPoint, previousApp: NSRunningApplication?) {
        stateLock.withLock {
            focusBorrowSnapshot = FocusBorrowSnapshot(cursorPosition: cursorPosition, previousApp: previousApp)
        }
    }

    /// Atomically consumes and clears the stored Focus-Borrow snapshot on mouse-up.
    public func consumeFocusBorrowSnapshot() -> FocusBorrowSnapshot? {
        stateLock.withLock {
            let snap = focusBorrowSnapshot
            focusBorrowSnapshot = nil
            return snap
        }
    }

    /// Computes macOS `CGEventField.mouseEventClickState` (1=single, 2=double, 3=triple) for both
    /// mouse-down and matching mouse-up events so AppKit/Chromium/Electron treat clicks natively.
    public static func computeNextClickState(
        previousUptime: TimeInterval,
        previousPoint: CGPoint,
        previousButton: VelaMouseButton?,
        previousCount: Int64,
        currentUptime: TimeInterval,
        currentPoint: CGPoint,
        button: VelaMouseButton,
        maxIntervalSec: TimeInterval = 0.5,
        maxDistancePt: CGFloat = 5.0
    ) -> Int64 {
        let withinTime = previousUptime > 0 && currentUptime >= previousUptime && (currentUptime - previousUptime) <= maxIntervalSec
        let withinDist = hypot(currentPoint.x - previousPoint.x, currentPoint.y - previousPoint.y) <= maxDistancePt
        if previousButton == button && withinTime && withinDist {
            return min(3, max(1, previousCount + 1))
        }
        return 1
    }

    public func isAccessibilityTrusted() -> Bool {
        AXIsProcessTrusted()
    }

    // MARK: - Pointer / Scroll / Key inside Virtual Display

    public func mapNormalized(_ xNorm: Double, _ yNorm: Double, in bounds: CGRect) -> CGPoint {
        let cx = max(0.0, min(1.0, xNorm))
        let cy = max(0.0, min(1.0, yNorm))
        let maxX = max(bounds.minX, bounds.maxX - 1.0)
        let maxY = max(bounds.minY, bounds.maxY - 1.0)
        let rawX = bounds.origin.x + cx * bounds.width
        let rawY = bounds.origin.y + cy * bounds.height
        return CGPoint(
            x: max(bounds.minX, min(maxX, rawX)),
            y: max(bounds.minY, min(maxY, rawY))
        )
    }

    private func currentSyntheticEventSource() -> CGEventSource? {
        stateLock.withLock { syntheticEventSource }
    }

    private func activeSyntheticModifierFlags() -> CGEventFlags {
        stateLock.withLock { Self.modifierFlags(forPressedKeycodes: pressedKeycodes) }
    }

    private func postSyntheticKeyEvent(_ ev: CGEvent, targetPid: pid_t = 0) {
        let (cgInterceptor, summaryInterceptor) = stateLock.withLock {
            (syntheticCGEventInterceptorForTest, syntheticEventInterceptorForTest)
        }
        if let cgInterceptor {
            cgInterceptor(CapturedCGEvent(event: ev))
        }
        if let summaryInterceptor {
            let code = UInt16(clamping: ev.getIntegerValueField(.keyboardEventKeycode))
            if ev.type == .flagsChanged {
                summaryInterceptor(.flagsChanged(keycode: code, flagsRaw: ev.flags.rawValue))
            } else {
                summaryInterceptor(.key(keycode: code, down: ev.type == .keyDown, flagsRaw: ev.flags.rawValue))
            }
        }
        if cgInterceptor != nil || summaryInterceptor != nil {
            return
        }
        if targetPid > 0 {
            ev.postToPid(targetPid)
        } else {
            ev.post(tap: .cgSessionEventTap)
        }
    }

    /// Emits a `.flagsChanged` event carrying the exact active synthetic modifier flags so
    /// WindowServer, `syntheticEventSource`, and Electron/Chromium apps never retain stale
    /// `Control`/`Command`/`Option`/`Shift` flags after modified shortcuts or disconnect.
    private func postModifierFlagsSync(keycode: UInt16 = 0, flags: CGEventFlags, targetPid: pid_t = 0) {
        guard let ev = CGEvent(
            keyboardEventSource: currentSyntheticEventSource(),
            virtualKey: CGKeyCode(keycode),
            keyDown: false
        ) else {
            return
        }
        ev.type = .flagsChanged
        ev.flags = flags
        postSyntheticKeyEvent(ev, targetPid: targetPid)
    }

    private func postSyntheticMouseEvent(_ ev: CGEvent, button: CGMouseButton) {
        let (cgInterceptor, summaryInterceptor) = stateLock.withLock {
            (syntheticCGEventInterceptorForTest, syntheticEventInterceptorForTest)
        }
        if let cgInterceptor {
            cgInterceptor(CapturedCGEvent(event: ev))
        }
        if let summaryInterceptor {
            let loc = ev.location
            summaryInterceptor(.mouse(typeRaw: ev.type.rawValue, buttonRaw: button.rawValue, x: Double(loc.x), y: Double(loc.y), flagsRaw: ev.flags.rawValue))
        }
        if cgInterceptor != nil || summaryInterceptor != nil {
            return
        }
        ev.post(tap: .cgSessionEventTap)
    }

    private func postSyntheticScrollEvent(_ ev: CGEvent) {
        let (cgInterceptor, hasSummaryInterceptor) = stateLock.withLock {
            (syntheticCGEventInterceptorForTest, syntheticEventInterceptorForTest != nil)
        }
        if let cgInterceptor {
            cgInterceptor(CapturedCGEvent(event: ev))
            return
        }
        if hasSummaryInterceptor {
            return
        }
        ev.post(tap: .cgSessionEventTap)
    }

    private func primaryHeldMouseButtonLocked() -> VelaMouseButton? {
        if heldMouseButtons.contains(.left) { return .left }
        if heldMouseButtons.contains(.right) { return .right }
        if heldMouseButtons.contains(.middle) { return .middle }
        return nil
    }

    /// Maps currently held mouse button state to the proper macOS CGEventType so window
    /// titlebar dragging and text selection work natively across all apps.
    public static func motionEventSpec(for pressed: VelaMouseButton?) -> (CGEventType, CGMouseButton) {
        switch pressed {
        case .left: return (.leftMouseDragged, .left)
        case .right: return (.rightMouseDragged, .right)
        case .middle: return (.otherMouseDragged, .center)
        case nil: return (.mouseMoved, .left)
        }
    }

    public func resetPressedButtons() {
        stateLock.lock()
        let prevButtons = heldMouseButtons
        let prevKeycodes = pressedKeycodes
        let wasStylusDown = isStylusDown
        let wasStylusBarrel = isStylusBarrelDown
        let wasInProximity = isStylusInProximity
        let wasEraser = isStylusEraser
        let pt = virtualCursorPos
        heldMouseButtons.removeAll()
        rejectedMouseButtons.removeAll()
        semanticHandledButtons.removeAll()
        pressedKeycodes.removeAll()
        suppressedOneShotDockKeycodes.removeAll()
        focusBorrowSnapshot = nil
        lastClickUptime = 0
        lastClickButton = nil
        activeClickCount = 1
        isStylusDown = false
        isStylusBarrelDown = false
        isStylusInProximity = false
        isStylusEraser = false
        isScrollGestureActive = false
        isScrollInMomentum = false
        let prevSource = syntheticEventSource
        syntheticEventSource = CGEventSource(stateID: .privateState)
        _syntheticEventSourceGeneration &+= 1
        stateLock.unlock()

        // Release held keyboard keys with empty flags: non-modifiers strictly before modifiers.
        if !prevKeycodes.isEmpty {
            let nonModifiers = prevKeycodes.filter { !Self.modifierKeycodes.contains($0) }.sorted()
            let modifiers = prevKeycodes.filter { Self.modifierKeycodes.contains($0) }.sorted()
            for code in nonModifiers + modifiers {
                if let ev = CGEvent(keyboardEventSource: prevSource, virtualKey: CGKeyCode(code), keyDown: false) {
                    ev.flags = []
                    postSyntheticKeyEvent(ev)
                }
            }
        }
        // Unconditionally flush empty `.flagsChanged` even when `prevKeycodes` was empty so any
        // one-shot modified shortcut (e.g. Ctrl+Up / Cmd+V) never leaves stale modifiers across
        // disconnect/reconnect.
        postModifierFlagsSync(keycode: 0, flags: [])

        // Release every concurrently held mouse button cleanly with empty modifier flags.
        for prev in [VelaMouseButton.left, .right, .middle] where prevButtons.contains(prev) {
            let (upType, btn): (CGEventType, CGMouseButton) = {
                switch prev {
                case .left: return (.leftMouseUp, .left)
                case .right: return (.rightMouseUp, .right)
                case .middle: return (.otherMouseUp, .center)
                }
            }()
            if let ev = CGEvent(mouseEventSource: currentSyntheticEventSource(), mouseType: upType, mouseCursorPosition: pt, mouseButton: btn) {
                ev.flags = []
                postSyntheticMouseEvent(ev, button: btn)
            }
        }
        if wasStylusDown || wasStylusBarrel {
            let upType: CGEventType = wasStylusBarrel ? .rightMouseUp : .leftMouseUp
            let upBtn: CGMouseButton = wasStylusBarrel ? .right : .left
            if let ev = CGEvent(mouseEventSource: currentSyntheticEventSource(), mouseType: upType, mouseCursorPosition: pt, mouseButton: upBtn) {
                ev.flags = []
                ev.setIntegerValueField(.mouseEventSubtype, value: Int64(CGEventMouseSubtype.tabletPoint.rawValue))
                ev.setDoubleValueField(.tabletEventPointPressure, value: 0.0)
                postSyntheticMouseEvent(ev, button: upBtn)
            }
        }
        if wasInProximity {
            postStylusProximityEvent(at: pt, entering: false, pointerType: wasEraser ? 3 : 1)
        }
    }

    /// Quantizes a fractional pointer delta into a non-zero integer `CGEventField.mouseEventDeltaX/Y`
    /// whenever movement is non-zero, so macOS WindowServer recognizes synthetic pointer motion and
    /// cancels `NSCursor.setHiddenUntilMouseMoves(true)` after keyboard input.
    public static func quantizedMouseEventDelta(_ delta: Double) -> Int64 {
        guard delta.isFinite, abs(delta) >= 0.01 else { return 0 }
        let rounded = Int64(delta.rounded())
        if rounded != 0 { return rounded }
        return delta > 0 ? 1 : -1
    }

    /// Un-hides macOS's typing-hidden cursor (`NSCursor.setHiddenUntilMouseMoves(true)`) when remote
    /// pointer motion arrives while `CGCursorIsVisible() == 0`. Zero overhead on the steady visible path.
    private func ensureSystemCursorVisibleOnRemoteMotion() {
        guard _velaInputCGCursorIsVisible() == 0 else { return }
        let now = ProcessInfo.processInfo.systemUptime
        let shouldDispatch: Bool = stateLock.withLock {
            guard syntheticCGEventInterceptorForTest == nil,
                  syntheticEventInterceptorForTest == nil,
                  (now - lastCursorUnhideUptime) >= 0.08 else { return false }
            lastCursorUnhideUptime = now
            return true
        }
        guard shouldDispatch else { return }
        DispatchQueue.main.async {
            NSCursor.setHiddenUntilMouseMoves(false)
        }
    }

    public func movePointerAbsolute(xNorm: Double, yNorm: Double, displayBounds: CGRect) {
        let pt = mapNormalized(xNorm, yNorm, in: displayBounds)
        stateLock.lock()
        let prev = virtualCursorPos
        virtualCursorPos = pt
        let pressed = primaryHeldMouseButtonLocked()
        let activeFlags = Self.modifierFlags(forPressedKeycodes: pressedKeycodes)
        let source = syntheticEventSource
        stateLock.unlock()

        // Do not move hardware cursor while Mac user is actively using physical mouse/keyboard.
        guard !isMacPhysicalHidActive() else { return }
        let (evType, evBtn) = Self.motionEventSpec(for: pressed)
        if let ev = CGEvent(mouseEventSource: source, mouseType: evType, mouseCursorPosition: pt, mouseButton: evBtn) {
            ev.flags = activeFlags
            let dx = Self.quantizedMouseEventDelta(pt.x - prev.x)
            let dy = Self.quantizedMouseEventDelta(pt.y - prev.y)
            if dx != 0 || dy != 0 {
                ev.setIntegerValueField(.mouseEventDeltaX, value: dx)
                ev.setIntegerValueField(.mouseEventDeltaY, value: dy)
            }
            postSyntheticMouseEvent(ev, button: evBtn)
        }
        ensureSystemCursorVisibleOnRemoteMotion()
    }

    public func movePointerDelta(dx: Double, dy: Double, displayBounds: CGRect) {
        stateLock.lock()
        var pt = virtualCursorPos
        if !displayBounds.contains(pt) {
            pt = CGPoint(x: displayBounds.midX, y: displayBounds.midY)
        }
        let prev = pt
        pt.x = max(displayBounds.minX, min(displayBounds.maxX - 1, pt.x + dx))
        pt.y = max(displayBounds.minY, min(displayBounds.maxY - 1, pt.y + dy))
        virtualCursorPos = pt
        let pressed = primaryHeldMouseButtonLocked()
        let activeFlags = Self.modifierFlags(forPressedKeycodes: pressedKeycodes)
        let source = syntheticEventSource
        stateLock.unlock()

        guard !isMacPhysicalHidActive() else { return }
        let (evType, evBtn) = Self.motionEventSpec(for: pressed)
        if let ev = CGEvent(mouseEventSource: source, mouseType: evType, mouseCursorPosition: pt, mouseButton: evBtn) {
            ev.flags = activeFlags
            let qdx = Self.quantizedMouseEventDelta(dx != 0 ? dx : (pt.x - prev.x))
            let qdy = Self.quantizedMouseEventDelta(dy != 0 ? dy : (pt.y - prev.y))
            if qdx != 0 || qdy != 0 {
                ev.setIntegerValueField(.mouseEventDeltaX, value: qdx)
                ev.setIntegerValueField(.mouseEventDeltaY, value: qdy)
            }
            postSyntheticMouseEvent(ev, button: evBtn)
        }
        ensureSystemCursorVisibleOnRemoteMotion()
    }

    /// Handles a mouse click without ever blocking the caller on `axQueue.sync`.
    /// Returns `false` if Mac physical HID is currently active (<1.5s) and either rejected immediately
    /// or offloaded asynchronously to Mode A semantic press on `axQueue`.
    public func handlePointerButton(
        xNorm: Double,
        yNorm: Double,
        button: VelaMouseButton,
        down: Bool,
        useCurrentPos: Bool,
        displayBounds: CGRect,
        forceBorrow: Bool = false
    ) -> Bool {
        dispatchPointerButton(
            xNorm: xNorm,
            yNorm: yNorm,
            button: button,
            down: down,
            useCurrentPos: useCurrentPos,
            displayBounds: displayBounds,
            forceBorrow: forceBorrow,
            onAsyncSemanticResult: nil
        ) == .handled
    }

    /// Non-blocking pointer button dispatcher designed for `inputFastQueue`:
    /// when Mac physical HID is active (<1.5s) and `!forceBorrow`, left mouse-down offloads Mode A
    /// `AXPress` asynchronously onto `axQueue` and returns `.deferredSemanticPress` immediately (<1ms)
    /// so high-rate pointer/scroll/stylus input never stalls behind 80ms*N AX IPC.
    public func dispatchPointerButton(
        xNorm: Double,
        yNorm: Double,
        button: VelaMouseButton,
        down: Bool,
        useCurrentPos: Bool,
        displayBounds: CGRect,
        forceBorrow: Bool = false,
        onAsyncSemanticResult: (@Sendable (_ succeeded: Bool) -> Void)? = nil
    ) -> PointerButtonDispatchResult {
        let pt: CGPoint
        if useCurrentPos {
            stateLock.lock()
            pt = displayBounds.contains(virtualCursorPos) ? virtualCursorPos : CGPoint(x: displayBounds.midX, y: displayBounds.midY)
            stateLock.unlock()
        } else {
            pt = mapNormalized(xNorm, yNorm, in: displayBounds)
            stateLock.lock()
            virtualCursorPos = pt
            stateLock.unlock()
        }

        // If mouse-up belongs to a non-forceBorrow mouse-down that was rejected (or already handled semantically),
        // handle it cleanly without posting a stray CGEvent or triggering focus probes.
        // Never let stale `rejectedMouseButtons` suppress an explicit `forceBorrow && !down` release/restore.
        if !down {
            if forceBorrow {
                stateLock.withLock {
                    _ = rejectedMouseButtons.remove(button)
                    _ = semanticHandledButtons.remove(button)
                }
            } else {
                let disposition: Int = stateLock.withLock {
                    if rejectedMouseButtons.remove(button) != nil { return -1 }
                    if semanticHandledButtons.remove(button) != nil { return 1 }
                    return 0
                }
                if disposition == -1 { return .rejectedByActiveHid }
                if disposition == 1 { return .handled }
            }
        }

        // If Mac physical HID is active and caller didn't explicitly confirm Focus-Borrow:
        // offload Mode A pure AXPress asynchronously onto `axQueue` (NEVER `axQueue.sync` on `inputFastQueue`!).
        if !forceBorrow && isMacPhysicalHidActive() {
            if down {
                if button == .left {
                    stateLock.withLock {
                        _ = semanticHandledButtons.remove(button)
                        _ = rejectedMouseButtons.insert(button)
                    }
                    trySemanticPressAsync(at: pt) { [weak self] succeeded in
                        if let self, succeeded {
                            self.stateLock.withLock {
                                _ = self.rejectedMouseButtons.remove(button)
                                _ = self.semanticHandledButtons.insert(button)
                            }
                        }
                        onAsyncSemanticResult?(succeeded)
                    }
                    return .deferredSemanticPress
                }
                stateLock.withLock {
                    _ = semanticHandledButtons.remove(button)
                    _ = rejectedMouseButtons.insert(button)
                }
                return .rejectedByActiveHid
            }
            let wasHeld: Bool = stateLock.withLock { heldMouseButtons.contains(button) }
            if !wasHeld {
                return .rejectedByActiveHid
            }
        }

        // Clear any stale prior rejection/semantic flags whenever a real mouse-down is accepted
        // (including `confirmFocusBorrow` with `forceBorrow: true`).
        if down {
            stateLock.withLock {
                _ = rejectedMouseButtons.remove(button)
                _ = semanticHandledButtons.remove(button)
            }
        }

        // Snapshot pre-click cursor & frontmost app strictly on forceBorrow mouse-down BEFORE posting the click,
        // so mouse-up restores the pre-click desktop state rather than sampling the post-click virtual display state.
        if forceBorrow && down {
            if let prevCursor = CGEvent(source: nil)?.location {
                beginFocusBorrowSnapshot(
                    cursorPosition: prevCursor,
                    previousApp: NSWorkspace.shared.frontmostApplication
                )
            }
        }

        let (mType, mBtn): (CGEventType, CGMouseButton) = {
            switch (button, down) {
            case (.left, true): return (.leftMouseDown, .left)
            case (.left, false): return (.leftMouseUp, .left)
            case (.right, true): return (.rightMouseDown, .right)
            case (.right, false): return (.rightMouseUp, .right)
            case (.middle, true): return (.otherMouseDown, .center)
            case (.middle, false): return (.otherMouseUp, .center)
            }
        }()

        let (source, activeFlags): (CGEventSource?, CGEventFlags) = stateLock.withLock {
            (syntheticEventSource, Self.modifierFlags(forPressedKeycodes: pressedKeycodes))
        }

        // Ensure macOS WindowServer & Chromium/AppKit hover/hit-test state is positioned at `pt`
        // before mouse-down (both for Direct Touch taps and Trackpad clicks after cursor drifted).
        if down {
            let needsWarp: Bool
            if !useCurrentPos {
                needsWarp = true
            } else if let liveLoc = CGEvent(source: nil)?.location {
                needsWarp = hypot(liveLoc.x - pt.x, liveLoc.y - pt.y) > 2.0
            } else {
                needsWarp = true
            }
            if needsWarp, let moveEv = CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left) {
                moveEv.flags = activeFlags
                postSyntheticMouseEvent(moveEv, button: .left)
            }
        }

        let nowUptime = ProcessInfo.processInfo.systemUptime
        let clickState: Int64 = stateLock.withLock {
            if down {
                let nextCount = Self.computeNextClickState(
                    previousUptime: lastClickUptime,
                    previousPoint: lastClickPoint,
                    previousButton: lastClickButton,
                    previousCount: activeClickCount,
                    currentUptime: nowUptime,
                    currentPoint: pt,
                    button: button
                )
                lastClickUptime = nowUptime
                lastClickPoint = pt
                lastClickButton = button
                activeClickCount = nextCount
                return nextCount
            }
            return max(1, activeClickCount)
        }

        if let ev = CGEvent(mouseEventSource: source, mouseType: mType, mouseCursorPosition: pt, mouseButton: mBtn) {
            // Explicitly stamp only currently held remote modifiers (`[]` by default) so stale
            // Control/Command flags from prior shortcuts can NEVER turn Left clicks into Right clicks.
            ev.flags = activeFlags
            ev.setIntegerValueField(.mouseEventClickState, value: clickState)
            postSyntheticMouseEvent(ev, button: mBtn)
        }

        stateLock.lock()
        if down {
            heldMouseButtons.insert(button)
        } else {
            heldMouseButtons.remove(button)
        }
        stateLock.unlock()

        if forceBorrow && !down, let snap = consumeFocusBorrowSnapshot() {
            // Brief focus borrow finished: restore previous app & cursor only if physical mouse didn't move.
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.03) { [weak self] in
                guard let self, !self.isMacPhysicalHidActive(thresholdSec: 0.25) else { return }
                snap.previousApp?.activate(options: [])
                CGWarpMouseCursorPosition(snap.cursorPosition)
            }
        }
        return .handled
    }

    /// Resolved macOS CoreGraphics scroll wheel parameters distinguishing discrete mouse wheels
    /// (`isContinuous = false, scrollPhase = 0, momentumPhase = 0`) from continuous trackpad or
    /// touch gestures (`began -> changed -> ended -> momentum`), preventing Chrome/Chromium/Electron's
    /// `MouseWheelPhaseHandler` from silently dropping orphan `.changed` wheel packets.
    public struct ScrollEventSpec: Equatable, Sendable {
        public let isContinuous: Bool
        public let scrollPhase: Int64
        public let momentumPhase: Int64
        public let wheelCount: UInt32
        public let wheel1: Int32
        public let wheel2: Int32
        public let fixedPtDelta1: Double
        public let fixedPtDelta2: Double
        public let nowGestureActive: Bool
        public let nowMomentum: Bool
    }

    private static func quantizedScrollDelta(_ delta: Double) -> Int32 {
        guard delta.isFinite, abs(delta) > 0.01 else { return 0 }
        let clamped = max(-10_000.0, min(10_000.0, delta))
        let rounded = Int32(clamped.rounded())
        if rounded != 0 {
            return rounded
        }
        return clamped > 0 ? 1 : -1
    }

    /// Converts Vela's wire pixel-scaled scroll delta (`10.0` wire units = `1.0` macOS line)
    /// into the exact CoreGraphics 16.16 fixed-point line delta (`scrollWheelEventFixedPtDeltaAxis*`)
    /// so sub-line physical mouse wheel clicks (e.g. `0.1`..`0.3` lines on macOS) are preserved 1:1
    /// instead of being amplified up to whole integer lines.
    private static func sanitizedFixedPtLineDelta(_ delta: Double) -> Double {
        guard delta.isFinite, abs(delta) > 0.01 else { return 0.0 }
        let clamped = max(-10_000.0, min(10_000.0, delta))
        return clamped / 10.0
    }

    /// Maps `VelaScrollPhase` onto macOS CoreGraphics `CGScrollPhase` and `CGMomentumScrollPhase`
    /// fields so native inertial & rubber-band scrolling works smoothly in AppKit/WebKit/Electron.
    public static func scrollPhaseFields(
        for phase: VelaScrollPhase,
        wasMomentum: Bool
    ) -> (scrollPhase: Int64, momentumPhase: Int64, nowMomentum: Bool) {
        switch phase {
        case .began:
            return (Int64(CGScrollPhase.began.rawValue), Int64(CGMomentumScrollPhase.none.rawValue), false)
        case .changed:
            return (Int64(CGScrollPhase.changed.rawValue), Int64(CGMomentumScrollPhase.none.rawValue), false)
        case .ended:
            if wasMomentum {
                return (0, Int64(CGMomentumScrollPhase.end.rawValue), false)
            }
            return (Int64(CGScrollPhase.ended.rawValue), Int64(CGMomentumScrollPhase.none.rawValue), false)
        case .momentum:
            let mPhase: CGMomentumScrollPhase = wasMomentum ? .continuous : .begin
            return (0, Int64(mPhase.rawValue), true)
        }
    }

    /// Computes complete CoreGraphics scroll-wheel properties for both discrete mouse wheels and
    /// continuous multi-touch/trackpad scroll gestures without app-specific keystroke hacks.
    public static func scrollEventSpec(
        for phase: VelaScrollPhase,
        dx: Double,
        dy: Double,
        wasGestureActive: Bool,
        wasMomentum: Bool
    ) -> ScrollEventSpec {
        let wheel1 = quantizedScrollDelta(dy)
        let wheel2 = quantizedScrollDelta(dx)
        let fixedPtDelta1 = sanitizedFixedPtLineDelta(dy)
        let fixedPtDelta2 = sanitizedFixedPtLineDelta(dx)
        let wheelCount: UInt32 = (wheel2 == 0) ? 1 : 2

        switch phase {
        case .began:
            return ScrollEventSpec(
                isContinuous: true,
                scrollPhase: Int64(CGScrollPhase.began.rawValue),
                momentumPhase: Int64(CGMomentumScrollPhase.none.rawValue),
                wheelCount: wheelCount,
                wheel1: wheel1,
                wheel2: wheel2,
                fixedPtDelta1: fixedPtDelta1,
                fixedPtDelta2: fixedPtDelta2,
                nowGestureActive: true,
                nowMomentum: false
            )
        case .changed:
            if wasGestureActive {
                return ScrollEventSpec(
                    isContinuous: true,
                    scrollPhase: Int64(CGScrollPhase.changed.rawValue),
                    momentumPhase: Int64(CGMomentumScrollPhase.none.rawValue),
                    wheelCount: wheelCount,
                    wheel1: wheel1,
                    wheel2: wheel2,
                    fixedPtDelta1: fixedPtDelta1,
                    fixedPtDelta2: fixedPtDelta2,
                    nowGestureActive: true,
                    nowMomentum: false
                )
            }
            // Orphan `.changed` without `.began` comes from a discrete mouse wheel (macOS viewer
            // `!hasPreciseScrollingDeltas`, Windows `WM_MOUSEWHEEL`, or Android mouse `ACTION_SCROLL`).
            // Stamp `isContinuous = 0` and `phase = 0` so Chromium/Electron/AppKit process it natively.
            return ScrollEventSpec(
                isContinuous: false,
                scrollPhase: 0,
                momentumPhase: 0,
                wheelCount: wheelCount,
                wheel1: wheel1,
                wheel2: wheel2,
                fixedPtDelta1: fixedPtDelta1,
                fixedPtDelta2: fixedPtDelta2,
                nowGestureActive: false,
                nowMomentum: false
            )
        case .ended:
            if wasMomentum {
                return ScrollEventSpec(
                    isContinuous: true,
                    scrollPhase: 0,
                    momentumPhase: Int64(CGMomentumScrollPhase.end.rawValue),
                    wheelCount: wheelCount,
                    wheel1: wheel1,
                    wheel2: wheel2,
                    fixedPtDelta1: fixedPtDelta1,
                    fixedPtDelta2: fixedPtDelta2,
                    nowGestureActive: false,
                    nowMomentum: false
                )
            }
            if wasGestureActive {
                return ScrollEventSpec(
                    isContinuous: true,
                    scrollPhase: Int64(CGScrollPhase.ended.rawValue),
                    momentumPhase: Int64(CGMomentumScrollPhase.none.rawValue),
                    wheelCount: wheelCount,
                    wheel1: wheel1,
                    wheel2: wheel2,
                    fixedPtDelta1: fixedPtDelta1,
                    fixedPtDelta2: fixedPtDelta2,
                    nowGestureActive: false,
                    nowMomentum: false
                )
            }
            return ScrollEventSpec(
                isContinuous: false,
                scrollPhase: 0,
                momentumPhase: 0,
                wheelCount: wheelCount,
                wheel1: wheel1,
                wheel2: wheel2,
                fixedPtDelta1: fixedPtDelta1,
                fixedPtDelta2: fixedPtDelta2,
                nowGestureActive: false,
                nowMomentum: false
            )
        case .momentum:
            let mPhase: CGMomentumScrollPhase = wasMomentum ? .continuous : .begin
            return ScrollEventSpec(
                isContinuous: true,
                scrollPhase: 0,
                momentumPhase: Int64(mPhase.rawValue),
                wheelCount: wheelCount,
                wheel1: wheel1,
                wheel2: wheel2,
                fixedPtDelta1: fixedPtDelta1,
                fixedPtDelta2: fixedPtDelta2,
                nowGestureActive: false,
                nowMomentum: true
            )
        }
    }

    /// Converts pixel-scaled discrete mouse wheel deltas (`±10` per notch sent by macOS/Windows/
    /// Android clients) into CoreGraphics `.line` notch counts so `CGEvent(..., units: .line)`
    /// populates BOTH `scrollWheelEventDeltaAxis1/2` (read by Chrome/Chromium/Electron when
    /// `isContinuous == 0`) and `scrollWheelEventPointDeltaAxis1/2` (read by Safari/AppKit).
    public static func discreteLineNotches(fromPixelDelta pixels: Int32) -> Int32 {
        guard pixels != 0 else { return 0 }
        let lines = pixels / 10
        if lines != 0 {
            return lines
        }
        return pixels > 0 ? 1 : -1
    }

    /// Builds a CoreGraphics scroll wheel `CGEvent` using `.pixel` units for continuous trackpad
    /// gestures and `.line` units for discrete mouse wheels (fixing Chrome/Chromium ignoring
    /// `.pixel` events stamped with `isContinuous = 0` where `DeltaAxis*` stayed `0`).
    public static func buildScrollCGEvent(
        source: CGEventSource?,
        spec: ScrollEventSpec,
        activeFlags: CGEventFlags
    ) -> CGEvent? {
        if spec.isContinuous {
            guard let scroll = CGEvent(
                scrollWheelEvent2Source: source,
                units: .pixel,
                wheelCount: spec.wheelCount,
                wheel1: spec.wheel1,
                wheel2: spec.wheel2,
                wheel3: 0
            ) else {
                return nil
            }
            scroll.flags = activeFlags
            scroll.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
            scroll.setIntegerValueField(.scrollWheelEventScrollPhase, value: spec.scrollPhase)
            scroll.setIntegerValueField(.scrollWheelEventMomentumPhase, value: spec.momentumPhase)
            return scroll
        }

        let line1 = discreteLineNotches(fromPixelDelta: spec.wheel1)
        let line2 = discreteLineNotches(fromPixelDelta: spec.wheel2)
        guard line1 != 0 || line2 != 0 else { return nil }
        let wheelCount: UInt32 = (line2 == 0) ? 1 : 2
        guard let scroll = CGEvent(
            scrollWheelEvent2Source: source,
            units: .line,
            wheelCount: wheelCount,
            wheel1: line1,
            wheel2: line2,
            wheel3: 0
        ) else {
            return nil
        }
        scroll.flags = activeFlags
        scroll.setIntegerValueField(.scrollWheelEventIsContinuous, value: 0)
        scroll.setIntegerValueField(.scrollWheelEventScrollPhase, value: 0)
        scroll.setIntegerValueField(.scrollWheelEventMomentumPhase, value: 0)
        // Leave `scrollWheelEventScrollCount` at 0 (matching native macOS `CGEvent(units: .line)`);
        // writing line magnitude here inflates AppKit's consecutive-scroll acceleration multiplier.
        scroll.setIntegerValueField(.scrollWheelEventScrollCount, value: 0)
        // Preserve the exact sub-line / fractional scroll magnitude (Issue #37) while keeping the
        // non-zero integer `DeltaAxis1/2` created by `units: .line` (Issue #23 for Chrome/Electron).
        // AppKit (`NSEvent.scrollingDeltaY`/`deltaY`) reads `FixedPtDeltaAxis*`, and Safari/WebKit
        // reads `PointDeltaAxis*`; restoring both avoids 3.3x-10x amplification on macOS mice.
        scroll.setIntegerValueField(.scrollWheelEventPointDeltaAxis1, value: Int64(spec.wheel1))
        scroll.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1, value: spec.fixedPtDelta1)
        if wheelCount >= 2 {
            scroll.setIntegerValueField(.scrollWheelEventPointDeltaAxis2, value: Int64(spec.wheel2))
            scroll.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2, value: spec.fixedPtDelta2)
        }
        return scroll
    }

    public func handleScroll(
        xNorm: Double,
        yNorm: Double,
        dx: Double,
        dy: Double,
        phase: VelaScrollPhase = .changed,
        displayBounds: CGRect
    ) {
        guard !isMacPhysicalHidActive() else { return }

        let pt = mapNormalized(xNorm, yNorm, in: displayBounds)
        let spec: ScrollEventSpec = stateLock.withLock {
            let resolved = Self.scrollEventSpec(
                for: phase,
                dx: dx,
                dy: dy,
                wasGestureActive: isScrollGestureActive,
                wasMomentum: isScrollInMomentum
            )
            isScrollGestureActive = resolved.nowGestureActive
            isScrollInMomentum = resolved.nowMomentum
            return resolved
        }
        if !spec.isContinuous && spec.wheel1 == 0 && spec.wheel2 == 0 {
            return
        }

        let (source, activeFlags): (CGEventSource?, CGEventFlags) = stateLock.withLock {
            (syntheticEventSource, Self.modifierFlags(forPressedKeycodes: pressedKeycodes))
        }
        let currentPos = CGEvent(source: nil)?.location
        let shouldMoveCursor = currentPos.map { hypot($0.x - pt.x, $0.y - pt.y) > 2.0 } ?? true
        if shouldMoveCursor,
           let move = CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left) {
            move.flags = activeFlags
            postSyntheticMouseEvent(move, button: .left)
        }

        if let scroll = Self.buildScrollCGEvent(source: source, spec: spec, activeFlags: activeFlags) {
            postSyntheticScrollEvent(scroll)
        }
    }

    /// Computes tablet proximity enter/exit transitions for stylus approach, pen/eraser flip, and lift.
    public static func stylusProximityTransition(
        wasInProximity: Bool,
        wasEraser: Bool,
        flags: UInt8
    ) -> StylusProximityTransition {
        let isDown = (flags & VelaStylusFlags.down) != 0
        let isHover = (flags & VelaStylusFlags.hover) != 0
        let isEraser = (flags & VelaStylusFlags.eraser) != 0
        let isActive = isDown || isHover
        let prevPointerType: Int64 = wasEraser ? 3 : 1
        let curPointerType: Int64 = isEraser ? 3 : 1

        if isActive {
            if !wasInProximity {
                return StylusProximityTransition(
                    emitExitFirst: false,
                    exitPointerType: prevPointerType,
                    emitEnter: true,
                    enterPointerType: curPointerType,
                    emitExitAfter: false,
                    nowInProximity: true,
                    nowIsEraser: isEraser
                )
            }
            if wasEraser != isEraser {
                return StylusProximityTransition(
                    emitExitFirst: true,
                    exitPointerType: prevPointerType,
                    emitEnter: true,
                    enterPointerType: curPointerType,
                    emitExitAfter: false,
                    nowInProximity: true,
                    nowIsEraser: isEraser
                )
            }
            return StylusProximityTransition(
                emitExitFirst: false,
                exitPointerType: prevPointerType,
                emitEnter: false,
                enterPointerType: curPointerType,
                emitExitAfter: false,
                nowInProximity: true,
                nowIsEraser: isEraser
            )
        }

        if wasInProximity {
            return StylusProximityTransition(
                emitExitFirst: false,
                exitPointerType: prevPointerType,
                emitEnter: false,
                enterPointerType: curPointerType,
                emitExitAfter: true,
                nowInProximity: false,
                nowIsEraser: false
            )
        }
        return StylusProximityTransition(
            emitExitFirst: false,
            exitPointerType: prevPointerType,
            emitEnter: false,
            enterPointerType: curPointerType,
            emitExitAfter: false,
            nowInProximity: false,
            nowIsEraser: false
        )
    }

    private func postStylusProximityEvent(at pt: CGPoint, entering: Bool, pointerType: Int64) {
        guard let ev = CGEvent(
            mouseEventSource: currentSyntheticEventSource(),
            mouseType: .mouseMoved,
            mouseCursorPosition: pt,
            mouseButton: .left
        ) else { return }
        ev.flags = []
        ev.setIntegerValueField(.mouseEventSubtype, value: Int64(CGEventMouseSubtype.tabletProximity.rawValue))
        ev.setIntegerValueField(.tabletProximityEventEnterProximity, value: entering ? 1 : 0)
        ev.setIntegerValueField(.tabletProximityEventPointerType, value: pointerType)
        ev.setIntegerValueField(.tabletProximityEventDeviceID, value: 1)
        ev.setIntegerValueField(.tabletProximityEventVendorID, value: 0x5645)
        ev.setIntegerValueField(.tabletProximityEventTabletID, value: 1)
        ev.setIntegerValueField(.tabletProximityEventPointerID, value: pointerType == 3 ? 2 : 1)
        ev.setIntegerValueField(.tabletProximityEventCapabilityMask, value: 0x0FFF)
        ev.post(tap: .cgSessionEventTap)
    }

    /// Computes the macOS mouse/tablet CGEvent transition for a native stylus packet.
    /// Flags: `0x01` = down/contact, `0x02` = hover, `0x04` = barrel button, `0x08` = eraser.
    public static func stylusEventTransition(
        wasDown: Bool,
        wasBarrel: Bool,
        flags: UInt8
    ) -> (eventType: CGEventType, button: CGMouseButton, nowDown: Bool, nowBarrel: Bool) {
        let isDown = (flags & VelaStylusFlags.down) != 0
        let isBarrel = (flags & VelaStylusFlags.barrel) != 0

        if !wasDown && isDown {
            let useRight = isBarrel
            return (useRight ? .rightMouseDown : .leftMouseDown, useRight ? .right : .left, true, useRight)
        }
        if wasDown && isDown {
            let useRight = wasBarrel || isBarrel
            return (useRight ? .rightMouseDragged : .leftMouseDragged, useRight ? .right : .left, true, useRight)
        }
        if wasDown && !isDown {
            let useRight = wasBarrel
            return (useRight ? .rightMouseUp : .leftMouseUp, useRight ? .right : .left, false, false)
        }
        // Not touching screen: check hover barrel-button click transitions or pure hover move.
        if !wasBarrel && isBarrel {
            return (.rightMouseDown, .right, false, true)
        }
        if wasBarrel && !isBarrel {
            return (.rightMouseUp, .right, false, false)
        }
        return (.mouseMoved, .left, false, false)
    }

    /// Pure HID gate policy for stylus packets:
    /// - When Mac physical HID is idle, all stylus packets proceed.
    /// - When Mac physical HID is active, NEVER start a new proximity enter, hover, or pen-down
    ///   (nor mutate internal stylus state); ONLY allow releasing an already-active stroke or exiting
    ///   already-active proximity so macOS is never left with a stuck drag or stuck proximity state.
    public static func shouldProcessStylusPacket(
        hidActive: Bool,
        wasDown: Bool,
        wasBarrel: Bool,
        wasInProximity: Bool,
        nowDown: Bool,
        nowBarrel: Bool,
        nowInProximity: Bool
    ) -> Bool {
        if !hidActive {
            return true
        }
        let releasingContact = (wasDown && !nowDown) || (wasBarrel && !nowBarrel)
        let exitingProximity = wasInProximity && !nowInProximity
        return releasingContact || exitingProximity
    }

    /// Snapshot of internal stylus tracking state for deterministic unit testing.
    public var stylusDebugState: (down: Bool, barrel: Bool, inProximity: Bool, isEraser: Bool) {
        stateLock.withLock { (isStylusDown, isStylusBarrelDown, isStylusInProximity, isStylusEraser) }
    }

    /// Posts native macOS `CGEvent` tablet-proximity and tablet-point stylus events with pressure,
    /// tilt, hover, barrel button, and eraser metadata while strictly obeying the macOS physical HID idle gate.
    @discardableResult
    public func handleStylus(
        xNorm: Double,
        yNorm: Double,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: UInt8,
        displayBounds: CGRect
    ) -> Bool {
        let pt = mapNormalized(xNorm, yNorm, in: displayBounds)
        let hidActive = isMacPhysicalHidActive()

        let decision: (
            proceed: Bool,
            transition: (eventType: CGEventType, button: CGMouseButton, nowDown: Bool, nowBarrel: Bool),
            proxTransition: StylusProximityTransition
        ) = stateLock.withLock {
            let wasDown = isStylusDown
            let wasBarrel = isStylusBarrelDown
            let wasInProx = isStylusInProximity
            let wasEraser = isStylusEraser
            let transition = Self.stylusEventTransition(wasDown: wasDown, wasBarrel: wasBarrel, flags: flags)
            let proxTransition = Self.stylusProximityTransition(wasInProximity: wasInProx, wasEraser: wasEraser, flags: flags)

            let proceed = Self.shouldProcessStylusPacket(
                hidActive: hidActive,
                wasDown: wasDown,
                wasBarrel: wasBarrel,
                wasInProximity: wasInProx,
                nowDown: transition.nowDown,
                nowBarrel: transition.nowBarrel,
                nowInProximity: proxTransition.nowInProximity
            )
            guard proceed else {
                return (false, transition, proxTransition)
            }

            virtualCursorPos = pt
            isStylusDown = transition.nowDown
            isStylusBarrelDown = transition.nowBarrel
            isStylusInProximity = proxTransition.nowInProximity
            isStylusEraser = proxTransition.nowIsEraser
            return (true, transition, proxTransition)
        }

        guard decision.proceed else { return false }
        let transition = decision.transition
        let proxTransition = decision.proxTransition

        if proxTransition.emitExitFirst {
            postStylusProximityEvent(at: pt, entering: false, pointerType: proxTransition.exitPointerType)
        }
        if proxTransition.emitEnter {
            postStylusProximityEvent(at: pt, entering: true, pointerType: proxTransition.enterPointerType)
        }

        let (stylusSource, stylusActiveFlags): (CGEventSource?, CGEventFlags) = stateLock.withLock {
            (syntheticEventSource, Self.modifierFlags(forPressedKeycodes: pressedKeycodes))
        }
        if let ev = CGEvent(
            mouseEventSource: stylusSource,
            mouseType: transition.eventType,
            mouseCursorPosition: pt,
            mouseButton: transition.button
        ) {
            ev.flags = stylusActiveFlags
            let clampedPressure = Double(max(0.0, min(1.0, pressure)))
            let clampedTiltX = Double(max(-1.0, min(1.0, tiltX)))
            let clampedTiltY = Double(max(-1.0, min(1.0, tiltY)))
            let isDown = (flags & VelaStylusFlags.down) != 0
            let isBarrel = (flags & VelaStylusFlags.barrel) != 0
            let isEraser = (flags & VelaStylusFlags.eraser) != 0

            ev.setIntegerValueField(.mouseEventSubtype, value: Int64(CGEventMouseSubtype.tabletPoint.rawValue))
            ev.setDoubleValueField(.tabletEventPointPressure, value: isDown ? clampedPressure : 0.0)
            ev.setDoubleValueField(.tabletEventTiltX, value: clampedTiltX)
            ev.setDoubleValueField(.tabletEventTiltY, value: clampedTiltY)
            let buttonMask: Int64 = (isDown ? 1 : 0) | (isBarrel ? 2 : 0) | (isEraser ? 4 : 0)
            ev.setIntegerValueField(.tabletEventPointButtons, value: buttonMask)
            ev.post(tap: .cgSessionEventTap)
        }

        if proxTransition.emitExitAfter {
            postStylusProximityEvent(at: pt, entering: false, pointerType: proxTransition.exitPointerType)
        }
        return true
    }

    @discardableResult
    public func handleKey(macKeycode: UInt16, modifiers: UInt32, down: Bool, forceBorrow: Bool = false) -> Bool {
        if down {
            guard forceBorrow || !isMacPhysicalHidActive() else { return false }
            let oneShotDockNotification: String? = stateLock.withLock {
                Self.dockNotificationForOneShotGestureKey(
                    macKeycode: macKeycode,
                    modifiers: modifiers,
                    pressedKeycodes: pressedKeycodes
                )
            }
            if let notificationName = oneShotDockNotification {
                let handled: Bool
                if let interceptor = stateLock.withLock({ syntheticEventInterceptorForTest }) {
                    interceptor(.dockNotification(name: notificationName))
                    handled = true
                } else if stateLock.withLock({ syntheticCGEventInterceptorForTest != nil }) {
                    handled = true
                } else {
                    handled = spaceSwitcher.triggerDockNotification(notificationName)
                }
                if handled {
                    stateLock.withLock { _ = suppressedOneShotDockKeycodes.insert(macKeycode) }
                    return true
                }
            }
            stateLock.withLock { _ = pressedKeycodes.insert(macKeycode) }
        } else {
            let wasSuppressedDock: Bool = stateLock.withLock {
                suppressedOneShotDockKeycodes.remove(macKeycode) != nil
            }
            if wasSuppressedDock {
                return true
            }
            let wasPressed: Bool = stateLock.withLock { pressedKeycodes.remove(macKeycode) != nil }
            guard wasPressed || forceBorrow || !isMacPhysicalHidActive() else { return false }
        }

        // Chord modifier keys (Shift/Control/Option/Command) must be delivered as `.flagsChanged`
        // carrying the exact held modifier bitmask so AppKit/Electron/WindowServer stay in sync.
        if Self.chordModifierKeycodes.contains(macKeycode) {
            let activeFlags = activeSyntheticModifierFlags()
            postModifierFlagsSync(keycode: macKeycode, flags: activeFlags)
            return true
        }

        guard let ev = CGEvent(
            keyboardEventSource: currentSyntheticEventSource(),
            virtualKey: CGKeyCode(macKeycode),
            keyDown: down
        ) else {
            return false
        }
        var flags: CGEventFlags = []
        if (modifiers & 0x01) != 0 { flags.insert(.maskShift) }
        if (modifiers & 0x02) != 0 { flags.insert(.maskControl) }
        if (modifiers & 0x04) != 0 { flags.insert(.maskAlternate) }
        if (modifiers & 0x08) != 0 { flags.insert(.maskCommand) }
        ev.flags = flags
        postSyntheticKeyEvent(ev)

        // When releasing a one-shot modified shortcut (e.g. Ctrl+C, Cmd+[) whose modifiers are not
        // physically held in `pressedKeycodes`, immediately follow with `.flagsChanged` carrying the
        // true held modifier mask so neither `.privateState` nor Chromium/Electron latches stale flags.
        if !down {
            let activeAfter = activeSyntheticModifierFlags()
            if flags != activeAfter {
                postModifierFlagsSync(keycode: 0, flags: activeAfter)
            }
        }
        return true
    }

    // MARK: - Spaces Switching & Pinch Zoom

    /// Maps a Spaces swipe direction (`-1` = left Space `⌃←`, `+1` = right Space `⌃→`) to the
    /// native macOS virtual keycode (`123` / `124`), or `nil` for neutral (`0`).
    public static func spaceSwitchKeycode(for direction: Int8) -> CGKeyCode? {
        if direction > 0 { return 124 } // Right Arrow (⌃→)
        if direction < 0 { return 123 } // Left Arrow (⌃←)
        return nil
    }

    /// Maps a pinch-zoom delta (`>0` = zoom in `⌘=`, `<0` = zoom out `⌘-`) to the native macOS
    /// virtual keycode (`24` / `27`), or `nil` for zero/non-finite deltas.
    public static func pinchZoomKeycode(for scaleDelta: Double) -> CGKeyCode? {
        guard scaleDelta.isFinite else { return nil }
        if scaleDelta > 0 { return 24 } // '=' / '+' (⌘=)
        if scaleDelta < 0 { return 27 } // '-' (⌘-)
        return nil
    }

    /// Pure debounce check ensuring continuous pinch gestures emit at most one zoom keystroke per `minInterval`.
    public static func shouldThrottlePinchZoom(
        lastUptime: TimeInterval,
        nowUptime: TimeInterval,
        minInterval: TimeInterval = pinchZoomDebounceIntervalSec
    ) -> Bool {
        lastUptime > 0 && (nowUptime - lastUptime) < minInterval
    }

    /// Switches macOS Spaces via native WindowServer Dock-swipe events posted to `.cgSessionEventTap`
    /// (with macOS 27+ IOHID queue augmentation and Space boundary clamping), targeting `displayID` /
    /// `displayBounds` without polluting `.hidSystemState` idle telemetry or relying on keyboard hotkeys.
    /// Gated on macOS physical HID idle unless `forceBorrow == true`.
    @discardableResult
    public func switchSpace(
        direction: Int8,
        displayBounds: CGRect? = nil,
        displayID: CGDirectDisplayID? = nil,
        forceBorrow: Bool = false
    ) -> Bool {
        guard Self.spaceSwitchKeycode(for: direction) != nil else { return false }
        guard forceBorrow || !isMacPhysicalHidActive() else { return false }

        let cursorPt: CGPoint?
        if let bounds = displayBounds, bounds.width > 0, bounds.height > 0 {
            cursorPt = currentVirtualCursorPoint(in: bounds)
        } else {
            cursorPt = nil
        }

        return spaceSwitcher.switchSpace(
            direction: direction,
            displayID: displayID,
            displayBounds: displayBounds,
            cursorPoint: cursorPt
        )
    }

    /// Positions the pointer at `(xNorm, yNorm)` on the virtual display and synthesizes `⌘=` (zoom in)
    /// or `⌘-` (zoom out), internally debounced to >=120ms between keystrokes.
    public func pinchZoom(scaleDelta: Double, xNorm: Double, yNorm: Double, displayBounds: CGRect = .zero) {
        guard let keycode = Self.pinchZoomKeycode(for: scaleDelta) else { return }
        guard !isMacPhysicalHidActive() else { return }

        let now = ProcessInfo.processInfo.systemUptime
        let throttled: Bool = stateLock.withLock {
            if Self.shouldThrottlePinchZoom(lastUptime: lastPinchZoomUptime, nowUptime: now) {
                return true
            }
            lastPinchZoomUptime = now
            return false
        }
        guard !throttled else { return }

        let source = currentSyntheticEventSource()
        if displayBounds.width > 0 && displayBounds.height > 0 {
            let pt = mapNormalized(xNorm, yNorm, in: displayBounds)
            stateLock.withLock {
                virtualCursorPos = pt
            }
            if let move = CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left) {
                move.flags = activeSyntheticModifierFlags()
                postSyntheticMouseEvent(move, button: .left)
            }
        }

        if let down = CGEvent(keyboardEventSource: source, virtualKey: keycode, keyDown: true),
           let up = CGEvent(keyboardEventSource: source, virtualKey: keycode, keyDown: false) {
            down.flags = .maskCommand
            up.flags = .maskCommand
            postSyntheticKeyEvent(down)
            postSyntheticKeyEvent(up)
            postModifierFlagsSync(keycode: 0, flags: activeSyntheticModifierFlags())
        }
    }

    // MARK: - 3-Tier Unicode Text Injection (Fixes ALL Chinese Android IME Issues!)

    /// Pure routing planner for 3-tier Unicode text injection.
    /// Multiline terminal text (when `bracketedPasteIfMultiline` is enabled) is normalized to `\n`
    /// and routed cleanly via Tier 3 `TransientClipboard` + `Cmd+V` (WITHOUT literal `\u{1B}[200~`
    /// escape prefixes, since macOS terminals natively bracket `Cmd+V` pastes).
    public static func planTextInjection(
        text: String,
        bundleId: String,
        bracketedPasteIfMultiline: Bool,
        canUseAX: Bool
    ) -> TextInjectionRoute {
        let isTerminalOrIde = isTerminalBundleId(bundleId) || isIntegratedTerminalIdeBundleId(bundleId)
        // Inspect Unicode scalars so Windows CRLF (`\r\n`, a single Swift Character grapheme cluster)
        // is reliably recognized as multiline alongside standalone `\n` and `\r`.
        let isMultiline = text.unicodeScalars.contains { $0 == "\n" || $0 == "\r" }
        if isTerminalOrIde && bracketedPasteIfMultiline && isMultiline {
            let cleaned = text
                .replacingOccurrences(of: "\r\n", with: "\n")
                .replacingOccurrences(of: "\r", with: "\n")
            return .transientClipboardPaste(text: cleaned)
        }
        if canUseAX && !shouldSkipAXTextInsert(bundleId: bundleId) && text.count <= 200 {
            return .axSelectedText(text: text)
        }
        if text.utf16.count <= 100 {
            return .cgEventUnicode(text: text)
        }
        return .transientClipboardPaste(text: text)
    }

    /// Pure guard ensuring saved clipboard contents are only restored if the user did not copy
    /// something new during the 180ms transient paste window.
    public static func shouldRestoreClipboard(currentChangeCount: Int, expectedChangeCount: Int) -> Bool {
        currentChangeCount == expectedChangeCount
    }

    /// Pure guard verifying that macOS frontmost application ownership did not switch to a
    /// different local app while waiting for an AX query or before clipboard/CGEvent fallback.
    public static func isTargetOwnershipPreserved(
        initialFrontmostPid: pid_t,
        currentFrontmostPid: pid_t
    ) -> Bool {
        if initialFrontmostPid > 0 && currentFrontmostPid != initialFrontmostPid {
            return false
        }
        return true
    }

    private func currentFrontmostApp() -> (pid: pid_t, bundleId: String) {
        if let deps = textInjectionDeps {
            return deps.frontmostApp()
        }
        let frontApp = NSWorkspace.shared.frontmostApplication
        return (frontApp?.processIdentifier ?? 0, frontApp?.bundleIdentifier ?? "")
    }

    /// Injects arbitrary UTF-8 (Chinese, English, Emoji, symbols) from Android IME or Voice Capsule.
    /// Respects macOS single-seat HID idle telemetry: when `!forceBorrow && isMacPhysicalHidActive()`,
    /// refuses injection immediately without touching `NSPasteboard.general` or queuing for replay.
    /// Also re-verifies HID idle and frontmost app ownership after the 80ms-fused AX query wait
    /// before performing Tier 1 AX set or falling back to Tier 2 (`CGEventKeyboardSetUnicodeString`)
    /// or Tier 3 (`TransientType` clipboard + `Cmd+V`).
    @discardableResult
    public func injectUnicodeText(
        _ text: String,
        bracketedPasteIfMultiline: Bool,
        forceBorrow: Bool = false
    ) -> TextInjectionResult {
        guard !text.isEmpty else { return .ignoredEmpty }
        guard forceBorrow || !isMacPhysicalHidActive() else {
            return .blockedByLocalHid
        }

        let initialFrontmost = currentFrontmostApp()
        let frontmostPid = initialFrontmost.pid
        let frontmostBundleId = initialFrontmost.bundleId

        // Query the actual focused AX element on the 80ms-fused serial queue so non-activating
        // LSUIElement floating panels (Spotlight, Raycast, Alfred) are identified by their
        // true focused PID rather than the underlying frontmostApplication.
        let axOutcome: AXPhaseOutcome = axQueue.sync {
            if let deps = textInjectionDeps {
                let snap: AXTextFocusSnapshot
                if !Self.shouldQuerySystemWideAX(frontmostPid: frontmostPid) {
                    snap = AXTextFocusSnapshot(focusedPid: 0, focusedBundleId: "", canUseAX: false)
                } else {
                    let rawSnap = deps.queryFocusedAX()
                    if Self.shouldSkipSelfProcessAX(targetPid: rawSnap.focusedPid) {
                        snap = AXTextFocusSnapshot(focusedPid: 0, focusedBundleId: "", canUseAX: false)
                    } else {
                        snap = rawSnap
                    }
                }
                let effectiveBundleId = !snap.focusedBundleId.isEmpty ? snap.focusedBundleId : frontmostBundleId
                let planned = Self.planTextInjection(
                    text: text,
                    bundleId: effectiveBundleId,
                    bracketedPasteIfMultiline: bracketedPasteIfMultiline,
                    canUseAX: snap.canUseAX
                )

                if !forceBorrow {
                    if isMacPhysicalHidActive() {
                        return .blockedByLocalHid
                    }
                    let postAxFrontmost = currentFrontmostApp()
                    if !Self.isTargetOwnershipPreserved(
                        initialFrontmostPid: frontmostPid,
                        currentFrontmostPid: postAxFrontmost.pid
                    ) {
                        return .abortedFocusChanged
                    }
                }

                if case let .axSelectedText(payload) = planned,
                   let tryInsert = snap.tryAXInsert,
                   tryInsert(payload) {
                    return .insertedViaAX(route: planned, effectiveBundleId: effectiveBundleId)
                }

                return .needsFallback(focusedPid: snap.focusedPid, effectiveBundleId: effectiveBundleId, route: planned)
            }

            var focusedEl: AXUIElement?
            var focusedPid: pid_t = 0
            var focusedBundleId = ""

            if AXIsProcessTrusted() && Self.shouldQuerySystemWideAX(frontmostPid: frontmostPid) {
                let sys = makeFusedSystemElement()
                var focusedRef: CFTypeRef?
                if AXUIElementCopyAttributeValue(sys, kAXFocusedUIElementAttribute as CFString, &focusedRef) == .success,
                   let el = Self.safeAXUIElement(from: focusedRef) {
                    AXUIElementGetPid(el, &focusedPid)
                    if Self.shouldSkipSelfProcessAX(targetPid: focusedPid) {
                        focusedPid = 0
                    } else {
                        AXUIElementSetMessagingTimeout(el, 0.08)
                        focusedEl = el
                        if focusedPid > 0 {
                            focusedBundleId = NSRunningApplication(processIdentifier: focusedPid)?.bundleIdentifier ?? ""
                        }
                    }
                }
            }

            let effectiveBundleId = !focusedBundleId.isEmpty ? focusedBundleId : frontmostBundleId
            var canUseAX = false
            if let el = focusedEl,
               !Self.isSelfProcessAXElement(el),
               !Self.shouldSkipAXTextInsert(bundleId: effectiveBundleId) {
                var settable = DarwinBoolean(false)
                if AXUIElementIsAttributeSettable(el, kAXSelectedTextAttribute as CFString, &settable) == .success,
                   settable.boolValue {
                    canUseAX = true
                }
            }

            let planned = Self.planTextInjection(
                text: text,
                bundleId: effectiveBundleId,
                bracketedPasteIfMultiline: bracketedPasteIfMultiline,
                canUseAX: canUseAX
            )

            // Re-check local Mac physical HID & target ownership after AX IPC wait before mutating focus.
            if !forceBorrow {
                if isMacPhysicalHidActive() {
                    return .blockedByLocalHid
                }
                let postAxFrontmost = currentFrontmostApp()
                if !Self.isTargetOwnershipPreserved(
                    initialFrontmostPid: frontmostPid,
                    currentFrontmostPid: postAxFrontmost.pid
                ) {
                    return .abortedFocusChanged
                }
            }

            if case let .axSelectedText(payload) = planned,
               let el = focusedEl,
               !Self.isSelfProcessAXElement(el) {
                if AXUIElementSetAttributeValue(el, kAXSelectedTextAttribute as CFString, payload as CFTypeRef) == .success {
                    return .insertedViaAX(route: planned, effectiveBundleId: effectiveBundleId)
                }
            }

            return .needsFallback(focusedPid: focusedPid, effectiveBundleId: effectiveBundleId, route: planned)
        }

        switch axOutcome {
        case .blockedByLocalHid:
            return .blockedByLocalHid
        case .abortedFocusChanged:
            return .abortedFocusChanged
        case let .insertedViaAX(route, effectiveBundleId):
            let logBundleId = effectiveBundleId.isEmpty ? "unknown" : effectiveBundleId
            print("[vela-input] injectUnicodeText tier=AXSelectedText utf16=\(text.utf16.count) bundleId=\(logBundleId)")
            return .injected(route)
        case let .needsFallback(focusedPid, effectiveBundleId, route):
            // Re-check HID & target ownership right before Tier 2 CGEvent or Tier 3 clipboard fallback
            // (covers elapsed time during AX query or a failed AXSelectedText write).
            if !forceBorrow {
                if isMacPhysicalHidActive() {
                    return .blockedByLocalHid
                }
                let postAxFrontmost = currentFrontmostApp()
                if !Self.isTargetOwnershipPreserved(
                    initialFrontmostPid: frontmostPid,
                    currentFrontmostPid: postAxFrontmost.pid
                ) {
                    return .abortedFocusChanged
                }
            }

            let logBundleId = effectiveBundleId.isEmpty ? "unknown" : effectiveBundleId
            // Non-activating LSUIElement panels (Spotlight, Raycast, Alfred) have focusedPid != frontmostPid;
            // deliver CGEvents directly to that PID so keystrokes don't leak into the underlying app.
            let directTargetPid: pid_t = (focusedPid > 0 && focusedPid != frontmostPid) ? focusedPid : 0

            switch route {
            case let .transientClipboardPaste(payload):
                print("[vela-input] injectUnicodeText tier=TransientClipboard utf16=\(payload.utf16.count) bundleId=\(logBundleId) targetPid=\(directTargetPid)")
                dispatchTransientClipboardPaste(
                    payload,
                    targetPid: directTargetPid,
                    forceBorrow: forceBorrow,
                    expectedFrontmostPid: frontmostPid
                )
                return .injected(.transientClipboardPaste(text: payload))
            case let .cgEventUnicode(payload):
                print("[vela-input] injectUnicodeText tier=CGEventUnicode utf16=\(payload.utf16.count) bundleId=\(logBundleId) targetPid=\(directTargetPid)")
                dispatchCGEventUnicode(payload, targetPid: directTargetPid)
                return .injected(.cgEventUnicode(text: payload))
            case let .axSelectedText(payload):
                // AX set failed after planning; fall back to Tier 2 or Tier 3 cleanly.
                if payload.utf16.count <= 100 {
                    print("[vela-input] injectUnicodeText tier=CGEventUnicode(fallback) utf16=\(payload.utf16.count) bundleId=\(logBundleId) targetPid=\(directTargetPid)")
                    dispatchCGEventUnicode(payload, targetPid: directTargetPid)
                    return .injected(.cgEventUnicode(text: payload))
                } else {
                    print("[vela-input] injectUnicodeText tier=TransientClipboard(fallback) utf16=\(payload.utf16.count) bundleId=\(logBundleId) targetPid=\(directTargetPid)")
                    dispatchTransientClipboardPaste(
                        payload,
                        targetPid: directTargetPid,
                        forceBorrow: forceBorrow,
                        expectedFrontmostPid: frontmostPid
                    )
                    return .injected(.transientClipboardPaste(text: payload))
                }
            }
        }
    }

    private func dispatchCGEventUnicode(_ text: String, targetPid: pid_t) {
        if let deps = textInjectionDeps {
            deps.dispatchCGEventUnicode(text, targetPid)
            return
        }
        postUnicodeCGEvents(text, targetPid: targetPid)
    }

    private func dispatchTransientClipboardPaste(
        _ text: String,
        targetPid: pid_t,
        forceBorrow: Bool,
        expectedFrontmostPid: pid_t
    ) {
        if let deps = textInjectionDeps {
            deps.dispatchTransientClipboardPaste(text, targetPid, forceBorrow, expectedFrontmostPid)
            return
        }
        pasteWithTransientClipboard(
            text,
            targetPid: targetPid,
            forceBorrow: forceBorrow,
            expectedFrontmostPid: expectedFrontmostPid
        )
    }

    private func postUnicodeCGEvents(_ text: String, targetPid: pid_t = 0) {
        let chunks = Self.chunkUTF16CodeUnits(text, maxUnits: 20)
        let source = currentSyntheticEventSource()
        for chunk in chunks {
            var slice = chunk
            if let down = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: true),
               let up = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: false) {
                // Explicitly clear modifier flags so stale Command/Option from shortcuts (e.g. Cmd+Space) never stick.
                down.flags = []
                up.flags = []
                down.keyboardSetUnicodeString(stringLength: slice.count, unicodeString: &slice)
                if targetPid > 0 {
                    down.postToPid(targetPid)
                    up.postToPid(targetPid)
                } else {
                    down.post(tap: .cgSessionEventTap)
                    up.post(tap: .cgSessionEventTap)
                }
            }
        }
    }

    private func pasteWithTransientClipboard(
        _ text: String,
        targetPid: pid_t = 0,
        forceBorrow: Bool = false,
        expectedFrontmostPid: pid_t = 0
    ) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if !forceBorrow {
                guard !self.isMacPhysicalHidActive() else { return }
                let liveFrontPid = self.currentFrontmostApp().pid
                guard Self.isTargetOwnershipPreserved(
                    initialFrontmostPid: expectedFrontmostPid,
                    currentFrontmostPid: liveFrontPid
                ) else {
                    return
                }
            }
            let pb = NSPasteboard.general
            let savedItems: [[NSPasteboard.PasteboardType: Data]] = (pb.pasteboardItems ?? []).map { item in
                var dict: [NSPasteboard.PasteboardType: Data] = [:]
                for t in item.types {
                    if let d = item.data(forType: t) { dict[t] = d }
                }
                return dict
            }
            pb.clearContents()
            pb.setString(text, forType: .string)
            // Mark transient so clipboard history managers ignore this temporary transfer
            pb.setData(Data(), forType: NSPasteboard.PasteboardType("org.nspasteboard.TransientType"))
            let expectedChangeCount = pb.changeCount

            // Synthesize Cmd+V (keycode 9 = 'v') and immediately sync modifier flags back to held state.
            let source = self.currentSyntheticEventSource()
            if let down = CGEvent(keyboardEventSource: source, virtualKey: 9, keyDown: true),
               let up = CGEvent(keyboardEventSource: source, virtualKey: 9, keyDown: false) {
                down.flags = .maskCommand
                up.flags = .maskCommand
                self.postSyntheticKeyEvent(down, targetPid: targetPid)
                self.postSyntheticKeyEvent(up, targetPid: targetPid)
                self.postModifierFlagsSync(keycode: 0, flags: self.activeSyntheticModifierFlags(), targetPid: targetPid)
            }

            // Restore original clipboard after target app consumes paste ONLY if clipboard was not modified externally.
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.18) {
                guard Self.shouldRestoreClipboard(currentChangeCount: pb.changeCount, expectedChangeCount: expectedChangeCount) else {
                    return
                }
                pb.clearContents()
                let restoredItems: [NSPasteboardItem] = savedItems.compactMap { dict in
                    guard !dict.isEmpty else { return nil }
                    let item = NSPasteboardItem()
                    for (t, d) in dict { item.setData(d, forType: t) }
                    return item
                }
                if !restoredItems.isEmpty {
                    pb.writeObjects(restoredItems)
                }
            }
        }
    }

    // MARK: - On-Demand 80ms-Fused AX Engine (Zero Background Observer Tax)

    private func makeFusedSystemElement() -> AXUIElement {
        let sys = AXUIElementCreateSystemWide()
        AXUIElementSetMessagingTimeout(sys, 0.08) // 80ms circuit breaker
        return sys
    }

    private func performSemanticPressOnAxQueue(at pt: CGPoint) -> Bool {
        if let hitPid = windowOwnerPidAtPoint(pt),
           Self.shouldSkipSelfProcessAX(targetPid: hitPid) {
            return false
        }
        let sys = makeFusedSystemElement()
        var elOut: AXUIElement?
        guard AXUIElementCopyElementAtPosition(sys, Float(pt.x), Float(pt.y), &elOut) == .success,
              let el = elOut else { return false }
        guard !Self.isSelfProcessAXElement(el) else { return false }
        AXUIElementSetMessagingTimeout(el, 0.08)

        var actionsRef: CFArray?
        guard AXUIElementCopyActionNames(el, &actionsRef) == .success,
              let actions = actionsRef as? [String],
              actions.contains(kAXPressAction as String) else { return false }
        return AXUIElementPerformAction(el, kAXPressAction as CFString) == .success
    }

    public func trySemanticPressAsync(at pt: CGPoint, completion: @escaping @Sendable (Bool) -> Void) {
        axQueue.async { [weak self] in
            guard let self, AXIsProcessTrusted() else {
                completion(false)
                return
            }
            completion(self.performSemanticPressOnAxQueue(at: pt))
        }
    }

    public func trySemanticPressSync(at pt: CGPoint) -> Bool {
        guard AXIsProcessTrusted() else { return false }
        return axQueue.sync {
            performSemanticPressOnAxQueue(at: pt)
        }
    }

    internal func testEnqueueOnAxQueue(_ block: @escaping @Sendable () -> Void) {
        axQueue.async(execute: block)
    }

    public static let editableAXRoles: Set<String> = [
        "AXTextField",
        "AXTextArea",
        "AXSearchField",
        "AXComboBox",
    ]

    /// Roles that are read-only / structural containers and must NEVER trigger auto-IME
    /// unless explicitly flagged `AXEditable == true`.
    private static let nonEditableAXRoles: Set<String> = [
        "",
        "AXStaticText",
        "AXWebArea",
        "AXGroup",
        "AXScrollArea",
        "AXWindow",
        "AXApplication",
        "AXButton",
        "AXLink",
        "AXImage",
        "AXUnknown",
    ]

    /// Roles returned by opaque Chromium/Electron/WebView/Qt containers when DOM accessibility
    /// is intentionally left off (never forcing `AXManualAccessibility`).
    public static let opaqueContainerAXRoles: Set<String> = [
        "",
        "AXScrollArea",
        "AXWebArea",
        "AXGroup",
        "AXWindow",
        "AXApplication",
        "AXUnknown",
    ]

    /// Pure testable check determining whether an AX element is genuinely an editable input control.
    public static func isEditableAXElement(
        role: String,
        isAXEditable: Bool,
        isSelectedTextSettable: Bool,
        hasInsertionLine: Bool
    ) -> Bool {
        if editableAXRoles.contains(role) {
            return true
        }
        if isAXEditable {
            return true
        }
        if nonEditableAXRoles.contains(role) {
            return false
        }
        return isSelectedTextSettable || hasInsertionLine
    }

    /// Pure testable spatial + role gate for auto-summoning Android soft keyboard after a tap.
    /// Prevents false pops when clicking anywhere else in a window whose input box kept stale focus,
    /// clicking read-only text (where cursor is I-Beam), or clicking a Terminal titlebar.
    public static func shouldAutoShowKeyboardForFocus(
        clickPoint: CGPoint,
        windowBounds: CGRect,
        hitBundleId: String,
        focusedPid: pid_t,
        hitPid: pid_t,
        focusedRect: CGRect?,
        focusedIsEditable: Bool,
        directHitIsEditable: Bool
    ) -> Bool {
        if directHitIsEditable {
            return true
        }
        if focusedIsEditable && focusedPid == hitPid {
            if let rect = focusedRect, rect.width > 4, rect.height > 4 {
                // Require the tap to actually land inside (or within 18pt touch slop of) the editable box.
                if rect.insetBy(dx: -18, dy: -18).contains(clickPoint) {
                    return true
                }
            }
        }
        if isTerminalBundleId(hitBundleId) && clickPoint.y >= windowBounds.minY + 34 {
            return true
        }
        return false
    }

    /// Pure testable gate determining when an app's AX tree is opaque (e.g. Electron/Chromium apps
    /// like Antigravity, VS Code, Chrome, Codex, Slack, or Qt WebViews where DOM AX is lazily off)
    /// so on-demand WindowServer I-Beam cursor detection can recover auto-IME WITHOUT forcing
    /// `AXManualAccessibility` or breaking stale-focus / read-only AX precision on accessible apps.
    public static func shouldAllowIBeamFallbackForOpaqueAX(
        clickPoint: CGPoint,
        windowBounds: CGRect,
        focusedPid: pid_t,
        hitPid: pid_t,
        focusedRole: String,
        focusedIsEditable: Bool,
        directHitRole: String,
        directHitHasChildren: Bool
    ) -> Bool {
        // Never trigger on window titlebar / traffic lights / top drag strip.
        guard clickPoint.y >= windowBounds.minY + 34 else {
            return false
        }
        // If AX already proved this window has an editable focused field whose rect did NOT contain
        // the click (e.g. tapping top chat messages while bottom input holds stale focus), never override AX.
        if focusedPid == hitPid && focusedIsEditable {
            return false
        }
        // If AX focused element belongs to this app and is a concrete semantic role (e.g. AXStaticText,
        // AXOutline, AXList, AXButton), the app's AX tree is live — trust AX instead of I-Beam.
        if focusedPid == hitPid && !opaqueContainerAXRoles.contains(focusedRole) {
            return false
        }
        // Direct hit-test must have landed on an opaque container stub with zero exposed AX children
        // (e.g. Electron's bare `AXScrollArea` where `AXChildren` returns kAXErrorNoValue / empty).
        guard opaqueContainerAXRoles.contains(directHitRole), !directHitHasChildren else {
            return false
        }
        return true
    }

    /// Lightweight on-demand WindowServer I-Beam cursor check (zero `AXManualAccessibility` overhead,
    /// zero hot-path polling). Matches both fast exact TIFF/hotspot and normalized rasterized shape hash
    /// (covering horizontal & vertical system I-Beam sprites across macOS 15–27+ CoreUI/WindowServer reps).
    private func checkSystemCursorIsIBeamAsync(completion: @escaping @Sendable (Bool) -> Void) {
        DispatchQueue.main.async { [weak self] in
            guard let self, NSApp != nil, let cur = NSCursor.currentSystem else {
                completion(false)
                return
            }
            if self.cachedIBeamTiff == nil {
                let ib = NSCursor.iBeam
                self.cachedIBeamSize = ib.image.size
                self.cachedIBeamHotSpot = ib.hotSpot
                self.cachedIBeamTiff = ib.image.tiffRepresentation
                var hashes: Set<UInt64> = []
                if let snap = CursorOverlayTracker.rasterizeCursorImage(ib.image, hotSpot: ib.hotSpot) {
                    hashes.insert(snap.shapeHash)
                }
                let verticalIB = NSCursor.iBeamCursorForVerticalLayout
                if let snapV = CursorOverlayTracker.rasterizeCursorImage(verticalIB.image, hotSpot: verticalIB.hotSpot) {
                    hashes.insert(snapV.shapeHash)
                }
                self.cachedIBeamShapeHashes = hashes
            }
            if let ibTiff = self.cachedIBeamTiff,
               cur.image.size == self.cachedIBeamSize,
               cur.hotSpot == self.cachedIBeamHotSpot,
               cur.image.tiffRepresentation == ibTiff {
                completion(true)
                return
            }
            if !self.cachedIBeamShapeHashes.isEmpty,
               let curSnap = CursorOverlayTracker.rasterizeCursorImage(cur.image, hotSpot: cur.hotSpot),
               self.cachedIBeamShapeHashes.contains(curSnap.shapeHash) {
                completion(true)
                return
            }
            completion(false)
        }
    }

    private static let nonInteractiveWindowBundleIds: Set<String> = [
        "com.apple.dock",
        "com.apple.WindowManager",
        "com.apple.Wallpaper",
    ]

    /// Hit-tests a CGWindowList snapshot (front-to-back) to find the owning PID and window frame
    /// of any real interactive window (`layer 0...25`, `>= 60x40`, excluding desktop/dock/wallpaper chrome)
    /// containing `pt`. Returns `nil` when `pt` lands on empty desktop wallpaper.
    public static func findWindowOwner(
        at pt: CGPoint,
        in windowList: [[String: Any]],
        bundleIdForPid: (pid_t) -> String
    ) -> (pid: pid_t, bounds: CGRect)? {
        for info in windowList {
            let layer = (info[kCGWindowLayer as String] as? Int) ?? -1
            guard layer >= 0 && layer <= 25 else { continue }
            guard let pid = info[kCGWindowOwnerPID as String] as? pid_t, pid > 0,
                  let boundsDict = info[kCGWindowBounds as String] as? [String: CGFloat] else { continue }
            let rect = CGRect(
                x: boundsDict["X"] ?? 0,
                y: boundsDict["Y"] ?? 0,
                width: boundsDict["Width"] ?? 0,
                height: boundsDict["Height"] ?? 0
            )
            guard rect.width >= 60 && rect.height >= 40, rect.contains(pt) else { continue }
            let bundleId = bundleIdForPid(pid)
            if nonInteractiveWindowBundleIds.contains(bundleId) || bundleId.lowercased().hasPrefix("com.apple.wallpaper") {
                continue
            }
            return (pid, rect)
        }
        return nil
    }

    public static func findWindowOwnerPid(
        at pt: CGPoint,
        in windowList: [[String: Any]],
        bundleIdForPid: (pid_t) -> String
    ) -> pid_t? {
        findWindowOwner(at: pt, in: windowList, bundleIdForPid: bundleIdForPid)?.pid
    }

    private func hitTestWindowOwner(at pt: CGPoint) -> (pid: pid_t, bounds: CGRect)? {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }
        var pidBundleCache: [pid_t: String] = [:]
        return Self.findWindowOwner(at: pt, in: list) { pid in
            if let cached = pidBundleCache[pid] { return cached }
            let bid = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier ?? ""
            pidBundleCache[pid] = bid
            return bid
        }
    }

    /// Pure testable hit-test returning the owning PID of the topmost visible on-screen window
    /// (any layer >= 0, skipping invisible alpha==0 overlays and non-interactive WindowManager/Wallpaper chrome)
    /// containing `pt`. Used before `AXUIElementCopyElementAtPosition(sys, ...)` on `app.vela.ax.serial`
    /// so hits over VelaHost's own windows/popovers/menus never short-circuit into AppKit off the main thread.
    public static func topmostWindowOwnerPid(
        at pt: CGPoint,
        in windowList: [[String: Any]],
        bundleIdForPid: (pid_t) -> String = { _ in "" }
    ) -> pid_t? {
        for info in windowList {
            let layer = (info[kCGWindowLayer as String] as? Int) ?? -1
            guard layer >= 0 else { continue }
            if let alpha = info[kCGWindowAlpha as String] as? Double, alpha <= 0 { continue }
            guard let pid = info[kCGWindowOwnerPID as String] as? pid_t, pid > 0,
                  let boundsDict = info[kCGWindowBounds as String] as? [String: CGFloat] else { continue }
            let rect = CGRect(
                x: boundsDict["X"] ?? 0,
                y: boundsDict["Y"] ?? 0,
                width: boundsDict["Width"] ?? 0,
                height: boundsDict["Height"] ?? 0
            )
            guard rect.width > 0 && rect.height > 0, rect.contains(pt) else { continue }
            let bundleId = bundleIdForPid(pid)
            if bundleId == "com.apple.WindowManager" || bundleId.lowercased().hasPrefix("com.apple.wallpaper") {
                continue
            }
            return pid
        }
        return nil
    }

    private func windowOwnerPidAtPoint(_ pt: CGPoint) -> pid_t? {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }
        var pidBundleCache: [pid_t: String] = [:]
        return Self.topmostWindowOwnerPid(at: pt, in: list) { pid in
            if let cached = pidBundleCache[pid] { return cached }
            let bid = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier ?? ""
            pidBundleCache[pid] = bid
            return bid
        }
    }

    private func queryElementEditability(_ el: AXUIElement) -> (role: String, isEditable: Bool, rect: CGRect?) {
        guard !Self.isSelfProcessAXElement(el) else { return ("", false, nil) }
        AXUIElementSetMessagingTimeout(el, 0.08)

        var roleRef: CFTypeRef?
        let role = (AXUIElementCopyAttributeValue(el, kAXRoleAttribute as CFString, &roleRef) == .success ? (roleRef as? String) : nil) ?? ""

        var editableFlag = false
        var editableRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, "AXEditable" as CFString, &editableRef) == .success,
           let flag = editableRef as? Bool {
            editableFlag = flag
        }

        var selectedSettable = DarwinBoolean(false)
        if !Self.editableAXRoles.contains(role) && !editableFlag && !Self.nonEditableAXRoles.contains(role) {
            _ = AXUIElementIsAttributeSettable(el, kAXSelectedTextAttribute as CFString, &selectedSettable)
        }

        var hasInsertionLine = false
        if !Self.editableAXRoles.contains(role) && !editableFlag && !Self.nonEditableAXRoles.contains(role) && !selectedSettable.boolValue {
            var lineRef: CFTypeRef?
            hasInsertionLine = AXUIElementCopyAttributeValue(el, "AXInsertionPointLineNumber" as CFString, &lineRef) == .success
        }

        var elRect: CGRect?
        var posRef: CFTypeRef?
        var sizeRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, kAXPositionAttribute as CFString, &posRef) == .success,
           AXUIElementCopyAttributeValue(el, kAXSizeAttribute as CFString, &sizeRef) == .success,
           let pt = Self.safeAXPoint(from: posRef),
           let sz = Self.safeAXSize(from: sizeRef) {
            elRect = CGRect(origin: pt, size: sz)
        }

        let isEditable = Self.isEditableAXElement(
            role: role,
            isAXEditable: editableFlag,
            isSelectedTextSettable: selectedSettable.boolValue,
            hasInsertionLine: hasInsertionLine
        )
        return (role, isEditable, elRect)
    }

    /// On-demand 80ms-fused AX check run after a left tap (never after a drag) to determine whether
    /// the user specifically tapped an editable text box or terminal body on `displayBounds`.
    /// Precision-first: trusts live AX trees (preventing stale-focus and read-only `AXStaticText`
    /// false pops), and uses an on-demand WindowServer I-Beam fallback strictly when an app's AX
    /// tree is opaque (e.g. Electron/Chromium with `AXManualAccessibility` intentionally off).
    public func detectEditableFocusAfterClick(
        clickPoint: CGPoint,
        fallbackYNorm: Double,
        displayBounds: CGRect,
        completion: @escaping @Sendable (_ editable: Bool, _ yNorm: Double) -> Void
    ) {
        let clampedFallback = max(0.0, min(1.0, fallbackYNorm))
        axQueue.async {
            // 1. Hit-test real on-screen windows at the actual click coordinate.
            guard let hit = self.hitTestWindowOwner(at: clickPoint) else {
                completion(false, clampedFallback)
                return
            }
            let hitPid = hit.pid
            guard !Self.shouldSkipSelfProcessAX(targetPid: hitPid) else {
                completion(false, clampedFallback)
                return
            }
            let windowBounds = hit.bounds
            let hitBundleId = NSRunningApplication(processIdentifier: hitPid)?.bundleIdentifier ?? ""
            let frontmostPid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0

            guard AXIsProcessTrusted() else {
                let isTerminalTap = Self.isTerminalBundleId(hitBundleId) &&
                    frontmostPid == hitPid &&
                    clickPoint.y >= windowBounds.minY + 34
                completion(isTerminalTap, clampedFallback)
                return
            }

            // 2. Query currently focused AX element (80ms fused), skipping system-wide AX IPC
            //    when VelaHost itself is frontmost so HIServices never dispatches AppKit off-main.
            var focusedPid: pid_t = 0
            var focusedRole = ""
            var focusedIsEditable = false
            var focusedRect: CGRect?

            if Self.shouldQuerySystemWideAX(frontmostPid: frontmostPid) {
                let sys = self.makeFusedSystemElement()
                var focusedRef: CFTypeRef?
                if AXUIElementCopyAttributeValue(sys, kAXFocusedUIElementAttribute as CFString, &focusedRef) == .success,
                   let el = Self.safeAXUIElement(from: focusedRef) {
                    AXUIElementGetPid(el, &focusedPid)
                    if Self.shouldSkipSelfProcessAX(targetPid: focusedPid) {
                        focusedPid = 0
                    } else if focusedPid == hitPid {
                        AXUIElementSetMessagingTimeout(el, 0.08)
                        let info = self.queryElementEditability(el)
                        focusedRole = info.role
                        focusedIsEditable = info.isEditable
                        focusedRect = info.rect
                    }
                }
            }

            // 3. Direct O(1) AX hit-test at clickPoint on the target app if focused element didn't match spatially.
            var directHitRole = ""
            var directHitIsEditable = false
            var directHitRect: CGRect?
            var directHitHasChildren = false
            let focusedCoversClick = focusedIsEditable &&
                focusedPid == hitPid &&
                (focusedRect.map { $0.width > 4 && $0.height > 4 && $0.insetBy(dx: -18, dy: -18).contains(clickPoint) } ?? false)

            if !focusedCoversClick {
                let appEl = AXUIElementCreateApplication(hitPid)
                AXUIElementSetMessagingTimeout(appEl, 0.08)
                var hitElRef: AXUIElement?
                if AXUIElementCopyElementAtPosition(appEl, Float(clickPoint.x), Float(clickPoint.y), &hitElRef) == .success,
                   let hitEl = hitElRef,
                   !Self.isSelfProcessAXElement(hitEl) {
                    let info = self.queryElementEditability(hitEl)
                    directHitRole = info.role
                    directHitIsEditable = info.isEditable
                    directHitRect = info.rect
                    if !directHitIsEditable && Self.opaqueContainerAXRoles.contains(directHitRole) {
                        var childrenRef: CFTypeRef?
                        if AXUIElementCopyAttributeValue(hitEl, kAXChildrenAttribute as CFString, &childrenRef) == .success,
                           let children = childrenRef as? [AXUIElement],
                           !children.isEmpty {
                            directHitHasChildren = true
                        }
                    }
                }
            }

            let shouldPop = Self.shouldAutoShowKeyboardForFocus(
                clickPoint: clickPoint,
                windowBounds: windowBounds,
                hitBundleId: hitBundleId,
                focusedPid: focusedPid,
                hitPid: hitPid,
                focusedRect: focusedRect,
                focusedIsEditable: focusedIsEditable,
                directHitIsEditable: directHitIsEditable
            )
            guard shouldPop else {
                if Self.shouldAllowIBeamFallbackForOpaqueAX(
                    clickPoint: clickPoint,
                    windowBounds: windowBounds,
                    focusedPid: focusedPid,
                    hitPid: hitPid,
                    focusedRole: focusedRole,
                    focusedIsEditable: focusedIsEditable,
                    directHitRole: directHitRole,
                    directHitHasChildren: directHitHasChildren
                ) {
                    self.checkSystemCursorIsIBeamAsync { isIBeam in
                        completion(isIBeam, clampedFallback)
                    }
                } else {
                    completion(false, clampedFallback)
                }
                return
            }

            // Compute normalized Y from the compact text field frame when available; for large
            // multi-line containers (code editors / terminals > 35% screen height), use the click Y.
            let activeRect = directHitIsEditable ? directHitRect : focusedRect
            var resolvedY = clampedFallback
            if displayBounds.height > 1,
               let rect = activeRect,
               displayBounds.intersects(rect),
               rect.height > 4,
               rect.height <= displayBounds.height * 0.35 {
                let bottomY = min(displayBounds.maxY, rect.maxY)
                resolvedY = max(0.0, min(1.0, (bottomY - displayBounds.minY) / displayBounds.height))
            }
            completion(true, resolvedY)
        }
    }

    /// Returns the current virtual cursor's point inside `displayBounds` (or center if unset).
    public func currentVirtualCursorPoint(in displayBounds: CGRect) -> CGPoint {
        stateLock.lock()
        let pt = virtualCursorPos
        stateLock.unlock()
        return displayBounds.contains(pt) ? pt : CGPoint(x: displayBounds.midX, y: displayBounds.midY)
    }

    /// Returns the current virtual cursor's normalized `(xNorm, yNorm)` inside `displayBounds`
    /// (or `(0.5, 0.5)` if unset).
    public func currentVirtualCursorNormalized(in displayBounds: CGRect) -> (xNorm: Double, yNorm: Double) {
        guard displayBounds.width > 1, displayBounds.height > 1 else { return (0.5, 0.5) }
        let pt = currentVirtualCursorPoint(in: displayBounds)
        let xNorm = max(0.0, min(1.0, (pt.x - displayBounds.minX) / displayBounds.width))
        let yNorm = max(0.0, min(1.0, (pt.y - displayBounds.minY) / displayBounds.height))
        return (xNorm, yNorm)
    }

    /// Returns the current virtual cursor's normalized Y inside `displayBounds` (or 0.5 if unset).
    public func currentCursorYNorm(in displayBounds: CGRect) -> Double {
        guard displayBounds.height > 1 else { return 0.5 }
        stateLock.lock()
        let pt = virtualCursorPos
        stateLock.unlock()
        guard displayBounds.contains(pt) else { return 0.5 }
        return max(0.0, min(1.0, (pt.y - displayBounds.minY) / displayBounds.height))
    }

    public func inspectElement(xNorm: Double, yNorm: Double, displayBounds: CGRect, completion: @escaping @Sendable (String, String, String, [String]) -> Void) {
        let pt = mapNormalized(xNorm, yNorm, in: displayBounds)
        axQueue.async {
            guard AXIsProcessTrusted() else {
                completion("NoPermission", "", "Grant Accessibility permission in System Settings", [])
                return
            }
            if let hitPid = self.windowOwnerPidAtPoint(pt),
               Self.shouldSkipSelfProcessAX(targetPid: hitPid) {
                completion("Unknown", "", "", [])
                return
            }
            let sys = self.makeFusedSystemElement()
            var elOut: AXUIElement?
            guard AXUIElementCopyElementAtPosition(sys, Float(pt.x), Float(pt.y), &elOut) == .success,
                  let el = elOut else {
                completion("Unknown", "", "", [])
                return
            }
            guard !Self.isSelfProcessAXElement(el) else {
                completion("Unknown", "", "", [])
                return
            }
            AXUIElementSetMessagingTimeout(el, 0.08)

            func copyStr(_ attr: String) -> String {
                var v: CFTypeRef?
                guard AXUIElementCopyAttributeValue(el, attr as CFString, &v) == .success else { return "" }
                return (v as? String) ?? ""
            }

            let role = copyStr(kAXRoleAttribute)
            let title = copyStr(kAXTitleAttribute)
            let rawVal = copyStr(kAXValueAttribute)
            // Bound text length to 16KB to avoid copying multi-MB terminal scrollback buffers!
            let boundedText = rawVal.count > 16_384 ? String(rawVal.suffix(16_384)) : rawVal

            var actionsRef: CFArray?
            _ = AXUIElementCopyActionNames(el, &actionsRef)
            let actions = (actionsRef as? [String]) ?? []
            completion(role, title, boundedText, actions)
        }
    }

    // MARK: - Multi-Display Window Listing, Pull to Phone Display & Safe Return

    /// Pure testable builder converting a `CGWindowListCopyWindowInfo` snapshot into manageable
    /// `VelaWindowInfo` entries while strictly excluding our own process (`selfPid`) and system chrome.
    public static func buildManagedWindowList(
        from windowList: [[String: Any]],
        displayBoundsMap: [(UInt8, CGDirectDisplayID, CGRect)],
        virtualDisplayID: CGDirectDisplayID?,
        bundleIdForPid: (pid_t) -> String,
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [VelaWindowInfo] {
        var result: [VelaWindowInfo] = []

        for info in windowList {
            let layer = (info[kCGWindowLayer as String] as? Int) ?? -1
            guard layer == 0 else { continue }
            guard let wid = info[kCGWindowNumber as String] as? UInt32,
                  let pid = info[kCGWindowOwnerPID as String] as? pid_t,
                  let boundsDict = info[kCGWindowBounds as String] as? [String: CGFloat] else { continue }

            let rect = CGRect(
                x: boundsDict["X"] ?? 0,
                y: boundsDict["Y"] ?? 0,
                width: boundsDict["Width"] ?? 0,
                height: boundsDict["Height"] ?? 0
            )
            guard rect.width >= 120 && rect.height >= 80 else { continue }

            let ownerName = (info[kCGWindowOwnerName as String] as? String) ?? ""
            let title = (info[kCGWindowName as String] as? String) ?? ownerName
            let bundleId = bundleIdForPid(pid)
            if shouldExcludeManagedWindow(pid: pid, bundleId: bundleId, selfPid: selfPid) { continue }

            let center = CGPoint(x: rect.midX, y: rect.midY)
            let anchor = CGPoint(x: rect.minX + min(24, rect.width * 0.25), y: rect.minY + min(40, rect.height * 0.25))
            var dIndex: UInt8 = 1
            var onVirtual = false
            for (idx, did, db) in displayBoundsMap {
                if db.contains(center) || (virtualDisplayID != nil && did == virtualDisplayID && db.contains(anchor)) {
                    dIndex = idx
                    if let vdid = virtualDisplayID, did == vdid { onVirtual = true }
                    break
                }
            }

            result.append(VelaWindowInfo(
                windowId: wid,
                pid: pid,
                appName: ownerName,
                bundleId: bundleId,
                title: title.isEmpty ? ownerName : title,
                displayIndex: dIndex,
                isOnVirtualDisplay: onVirtual
            ))
        }
        return result
    }

    public func listWindows(virtualDisplayID: CGDirectDisplayID?) -> [VelaWindowInfo] {
        var displayCount: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &displayCount)
        var displays = [CGDirectDisplayID](repeating: 0, count: Int(displayCount))
        CGGetActiveDisplayList(displayCount, &displays, &displayCount)
        let displayBoundsMap: [(UInt8, CGDirectDisplayID, CGRect)] = displays.enumerated().map { (UInt8($0.offset + 1), $0.element, CGDisplayBounds($0.element)) }

        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return []
        }

        let runningApps = Dictionary(
            NSWorkspace.shared.runningApplications
                .filter { $0.processIdentifier > 0 }
                .map { ($0.processIdentifier, $0) },
            uniquingKeysWith: { first, _ in first }
        )
        return Self.buildManagedWindowList(
            from: list,
            displayBoundsMap: displayBoundsMap,
            virtualDisplayID: virtualDisplayID,
            bundleIdForPid: { runningApps[$0]?.bundleIdentifier ?? "" }
        )
    }

    /// Extracts and caches crisp 48x48 PNG base64 app icons for the given bundle IDs.
    /// Runs safely off the capture hot path; cached entries are returned without re-rendering.
    public func extractAppIconsBase64(
        for bundleIds: [String],
        pidMap: [String: pid_t] = [:]
    ) -> [(bundleId: String, pngBase64: String)] {
        var results: [(bundleId: String, pngBase64: String)] = []
        var seen = Set<String>()

        for bundleId in bundleIds {
            guard !bundleId.isEmpty, seen.insert(bundleId).inserted else { continue }

            stateLock.lock()
            let cached = appIconCache[bundleId]
            stateLock.unlock()
            if let cached {
                results.append((bundleId: bundleId, pngBase64: cached))
                continue
            }

            guard let iconImage = resolveAppIconImage(bundleId: bundleId, pid: pidMap[bundleId]),
                  let b64 = renderIconToBase64PNG(iconImage, size: 48) else {
                continue
            }

            stateLock.lock()
            if appIconCache.count >= Self.maxAppIconCacheEntries && appIconCache[bundleId] == nil {
                if let firstKey = appIconCache.keys.first {
                    appIconCache.removeValue(forKey: firstKey)
                }
            }
            appIconCache[bundleId] = b64
            stateLock.unlock()

            results.append((bundleId: bundleId, pngBase64: b64))
        }

        return results
    }

    private func resolveAppIconImage(bundleId: String, pid: pid_t?) -> NSImage? {
        if let pid, let app = NSRunningApplication(processIdentifier: pid), let icon = app.icon {
            return icon
        }
        if let running = NSRunningApplication.runningApplications(withBundleIdentifier: bundleId).first,
           let icon = running.icon {
            return icon
        }
        if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleId) {
            return NSWorkspace.shared.icon(forFile: url.path)
        }
        return nil
    }

    private func renderIconToBase64PNG(_ image: NSImage, size: Int) -> String? {
        var proposedRect = CGRect(x: 0, y: 0, width: size, height: size)
        guard let cgImage = image.cgImage(forProposedRect: &proposedRect, context: nil, hints: nil) else {
            return nil
        }

        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
        guard let ctx = CGContext(
            data: nil,
            width: size,
            height: size,
            bitsPerComponent: 8,
            bytesPerRow: size * 4,
            space: colorSpace,
            bitmapInfo: bitmapInfo.rawValue
        ) else {
            return nil
        }
        ctx.interpolationQuality = .high
        let drawRect = CGRect(x: 0, y: 0, width: size, height: size)
        ctx.clear(drawRect)
        ctx.draw(cgImage, in: drawRect)
        guard let rendered = ctx.makeImage() else { return nil }

        let outData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(
            outData as CFMutableData,
            UTType.png.identifier as CFString,
            1,
            nil
        ) else {
            return nil
        }
        CGImageDestinationAddImage(dest, rendered, nil)
        guard CGImageDestinationFinalize(dest) else { return nil }
        return (outData as Data).base64EncodedString()
    }

    public func pullWindowToVirtualDisplay(windowId: UInt32, virtualBounds: CGRect) {
        guard AXIsProcessTrusted() else { return }
        axQueue.async {
            self.pullWindowOnAxQueue(windowId: windowId, virtualBounds: virtualBounds, forceRefit: false)
        }
    }

    public func focusWindow(windowId: UInt32, virtualBounds: CGRect) {
        guard AXIsProcessTrusted() else { return }
        axQueue.async {
            guard let info = self.windowInfoSnapshot(windowId: windowId) else { return }
            guard !Self.shouldSkipSelfProcessAX(targetPid: info.pid) else { return }
            let isInsideVirtual = Self.isWindowFrameOnDisplay(info.frame, displayBounds: virtualBounds)

            if !isInsideVirtual {
                self.pullWindowOnAxQueue(windowId: windowId, virtualBounds: virtualBounds, forceRefit: false)
                return
            }

            if let axWin = self.findAXWindow(pid: info.pid, windowId: windowId, nearFrame: info.frame) {
                self.bringWindowToFront(pid: info.pid, axWin: axWin)
            } else {
                let appEl = AXUIElementCreateApplication(info.pid)
                AXUIElementSetMessagingTimeout(appEl, 0.08)
                AXUIElementSetAttributeValue(appEl, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
                DispatchQueue.main.async {
                    NSRunningApplication(processIdentifier: info.pid)?.activate()
                }
            }
        }
    }

    /// Thread-safe wrapper for passing an already-resolved `AXUIElement` across serial `axQueue`
    /// closures without re-querying `kAXWindowsAttribute` on every spaced placement step.
    private struct AXWindowHandle: @unchecked Sendable {
        let element: AXUIElement
    }

    /// Reliably elevates a target application's window to the absolute front of the Z-order
    /// across different apps (e.g. raising WeChat above a full-screen Antigravity window).
    /// On macOS 14+, cooperative `NSRunningApplication.activate()` from an accessory agent
    /// (`LSUIElement=true`) is silently ignored unless AX `kAXFrontmostAttribute` + `kAXMainAttribute`
    /// are also asserted via our Accessibility-trusted connection.
    /// Short-circuits remaining AX IPC calls on `.cannotComplete` so a transiently busy app
    /// cannot stall `axQueue` for 6 x 80ms = 480ms+.
    internal func bringWindowToFront(pid: pid_t, axWin: AXUIElement, checkMinimized: Bool = true) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid),
              !Self.isSelfProcessAXElement(axWin) else { return }
        AXUIElementSetMessagingTimeout(axWin, 0.08)
        if checkMinimized {
            var minRef: CFTypeRef?
            let minErr = AXUIElementCopyAttributeValue(axWin, kAXMinimizedAttribute as CFString, &minRef)
            if minErr == .cannotComplete {
                DispatchQueue.main.async {
                    NSRunningApplication(processIdentifier: pid)?.activate()
                }
                return
            }
            if minErr == .success, let isMin = minRef as? Bool, isMin {
                _ = AXUIElementSetAttributeValue(axWin, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
            }
        }
        let mainErr = AXUIElementSetAttributeValue(axWin, kAXMainAttribute as CFString, kCFBooleanTrue)
        if mainErr == .cannotComplete {
            DispatchQueue.main.async {
                NSRunningApplication(processIdentifier: pid)?.activate()
            }
            return
        }
        _ = AXUIElementSetAttributeValue(axWin, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        _ = AXUIElementPerformAction(axWin, kAXRaiseAction as CFString)

        let appEl = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(appEl, 0.08)
        let frontErr = AXUIElementSetAttributeValue(appEl, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
        DispatchQueue.main.async {
            NSRunningApplication(processIdentifier: pid)?.activate()
        }
        if frontErr != .cannotComplete {
            // Raise once more after frontmost promotion so multi-window apps keep THIS window on top.
            _ = AXUIElementPerformAction(axWin, kAXRaiseAction as CFString)
        }
    }

    private func windowInfoSnapshot(windowId: UInt32) -> (pid: pid_t, frame: CGRect)? {
        if let provider = stateLock.withLock({ windowInfoSnapshotProviderForTest }) {
            return provider(windowId)
        }
        guard let list = CGWindowListCopyWindowInfo([.optionIncludingWindow], windowId) as? [[String: Any]],
              let info = list.first,
              let pid = info[kCGWindowOwnerPID as String] as? pid_t,
              let boundsDict = info[kCGWindowBounds as String] as? [String: CGFloat] else {
            return nil
        }
        let rect = CGRect(
            x: boundsDict["X"] ?? 0,
            y: boundsDict["Y"] ?? 0,
            width: boundsDict["Width"] ?? 800,
            height: boundsDict["Height"] ?? 600
        )
        return (pid, rect)
    }

    /// Returns true if a window's frame is meaningfully anchored inside `displayBounds`
    /// (handles wide min-width apps like WeChat whose right edge may extend past a narrow portrait display).
    public static func isWindowFrameOnDisplay(_ frame: CGRect, displayBounds: CGRect) -> Bool {
        guard frame.width > 1, frame.height > 1, displayBounds.width > 1, displayBounds.height > 1 else { return false }
        let center = CGPoint(x: frame.midX, y: frame.midY)
        if displayBounds.contains(center) { return true }
        let topLeftAnchor = CGPoint(
            x: frame.minX + min(24, frame.width * 0.25),
            y: frame.minY + min(40, frame.height * 0.25)
        )
        return displayBounds.contains(topLeftAnchor)
    }

    /// Resolves a guaranteed physical-display target frame for returning a window off the virtual display.
    /// - Preserves `savedFrame` verbatim whenever it is anchored inside any active physical display
    ///   (including negative-X / negative-Y secondary monitors) and NOT on `virtualBounds`.
    /// - Otherwise (untracked window, macOS-snatched window, or original monitor unplugged), computes
    ///   a clean centered frame inside the primary physical display's usable bounds (below menu bar).
    public static func resolveReturnFrame(
        savedFrame: CGRect?,
        currentFrame: CGRect,
        virtualBounds: CGRect?,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect
    ) -> CGRect {
        let vBounds = virtualBounds ?? .zero
        let hasValidVirtual = vBounds.width > 1 && vBounds.height > 1
        if let saved = savedFrame,
           saved.width >= 120,
           saved.height >= 80,
           !(hasValidVirtual && isWindowFrameOnDisplay(saved, displayBounds: vBounds)),
           let matchedDisplay = physicalDisplayBounds
               .filter({ isWindowFrameOnDisplay(saved, displayBounds: $0) })
               .max(by: { lhs, rhs in
                   let lhsInter = saved.intersection(lhs)
                   let rhsInter = saved.intersection(rhs)
                   let lhsArea = lhsInter.isNull ? 0 : (lhsInter.width * lhsInter.height)
                   let rhsArea = rhsInter.isNull ? 0 : (rhsInter.width * rhsInter.height)
                   return lhsArea < rhsArea
               }) {
            let overflowTolerance: CGFloat = 48
            let overflowsDisplay = saved.minX < matchedDisplay.minX - overflowTolerance
                || saved.maxX > matchedDisplay.maxX + overflowTolerance
                || saved.minY < matchedDisplay.minY - overflowTolerance
                || saved.maxY > matchedDisplay.maxY + overflowTolerance
            let intersectsVirtual = hasValidVirtual && saved.intersects(vBounds)
            if !overflowsDisplay && !intersectsVirtual {
                return saved
            }
            // Clamp corrupted cross-display straddling frames (e.g. an unconverged mid-transition frame
            // spilling 800pt past a secondary monitor's bottom edge) cleanly inside the matched display.
            let menuBarInset: CGFloat = 30
            let maxW = max(200, matchedDisplay.width)
            let maxH = max(160, matchedDisplay.height - menuBarInset)
            let clampedW = min(max(saved.width, 160), maxW)
            let clampedH = min(max(saved.height, 120), maxH)
            let minX = matchedDisplay.minX
            let maxX = max(minX, matchedDisplay.maxX - clampedW)
            let minY = matchedDisplay.minY + menuBarInset
            let maxY = max(minY, matchedDisplay.maxY - clampedH)
            let clampedX = min(max(saved.minX, minX), maxX)
            let clampedY = min(max(saved.minY, minY), maxY)
            return CGRect(x: floor(clampedX), y: floor(clampedY), width: floor(clampedW), height: floor(clampedH))
        }

        let targetDisplay: CGRect
        if primaryDisplayBounds.width > 1 && primaryDisplayBounds.height > 1
            && !(hasValidVirtual && primaryDisplayBounds == vBounds) {
            targetDisplay = primaryDisplayBounds
        } else if let firstPhysical = physicalDisplayBounds.first(where: {
            $0.width > 1 && $0.height > 1 && !(hasValidVirtual && $0 == vBounds)
        }) {
            targetDisplay = firstPhysical
        } else {
            targetDisplay = CGRect(x: 0, y: 0, width: 1440, height: 900)
        }

        let topInset: CGFloat = 38
        let sideMargin: CGFloat = 24
        let bottomMargin: CGFloat = 24
        let usableW = max(200, targetDisplay.width - sideMargin * 2)
        let usableH = max(160, targetDisplay.height - topInset - bottomMargin)

        let preferredSize: CGSize
        if let saved = savedFrame, saved.width >= 120, saved.height >= 80 {
            preferredSize = saved.size
        } else {
            preferredSize = currentFrame.size
        }
        let w = min(max(preferredSize.width, 160), usableW)
        let h = min(max(preferredSize.height, 120), usableH)
        let x = targetDisplay.minX + sideMargin + max(0, (usableW - w) * 0.5)
        let y = targetDisplay.minY + topInset + max(0, (usableH - h) * 0.5)
        return CGRect(x: floor(x), y: floor(y), width: floor(w), height: floor(h))
    }

    private static func activePhysicalDisplayBounds(excludingVirtualBounds virtualBounds: CGRect?) -> (all: [CGRect], primary: CGRect) {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        var displays = [CGDirectDisplayID](repeating: 0, count: Int(count))
        if count > 0 {
            CGGetActiveDisplayList(count, &displays, &count)
        }
        let vBounds = virtualBounds ?? .zero
        let hasValidVirtual = vBounds.width > 1 && vBounds.height > 1
        let mainID = CGMainDisplayID()
        let mainBounds = CGDisplayBounds(mainID)
        let physical: [CGRect] = displays.prefix(Int(count)).compactMap { did in
            let b = CGDisplayBounds(did)
            guard b.width > 1 && b.height > 1 else { return nil }
            if hasValidVirtual && b == vBounds { return nil }
            return b
        }
        let primary = (mainBounds.width > 1 && mainBounds.height > 1 && !(hasValidVirtual && mainBounds == vBounds))
            ? mainBounds
            : (physical.first ?? CGRect(x: 0, y: 0, width: 1440, height: 900))
        return (physical, primary)
    }

    public func recordPreConnectPhysicalFrames(_ frames: [UInt32: (pid: pid_t, frame: CGRect)]) {
        let filtered = frames.filter { !Self.shouldSkipSelfProcessAX(targetPid: $0.value.pid) }
        stateLock.lock()
        placementLedger.recordSessionPhysicalAnchors(filtered, overwriteExisting: true)
        stateLock.unlock()
    }

    public func mergeSessionPhysicalAnchors(_ frames: [UInt32: (pid: pid_t, frame: CGRect)]) {
        let filtered = frames.filter { !Self.shouldSkipSelfProcessAX(targetPid: $0.value.pid) }
        guard !filtered.isEmpty else { return }
        stateLock.lock()
        placementLedger.recordSessionPhysicalAnchors(filtered, overwriteExisting: false)
        stateLock.unlock()
    }

    public func clearPreConnectPhysicalFrames() {
        stateLock.lock()
        placementLedger.clearSessionPhysicalAnchors()
        preVirtualCursorPosition = nil
        stateLock.unlock()
    }

    public func recordPreVirtualCursorPositionIfPhysical(_ point: CGPoint, excludingVirtualBounds virtualBounds: CGRect? = nil) {
        if let vBounds = virtualBounds, vBounds.width > 1, vBounds.height > 1, vBounds.contains(point) {
            return
        }
        stateLock.withLock {
            preVirtualCursorPosition = point
        }
    }

    /// Resolves a Hot-Corner-safe physical landing point when tearing down a virtual display whose
    /// disappearance would otherwise clamp an orphaned cursor onto a screen corner (for example,
    /// `.corner` placement at `(maxX-1, maxY-1)` slamming into `wvous-br-corner` Mission Control).
    /// Returns `nil` when `currentCursor` is already off `virtualBounds` (never disturbs physical mouse).
    public static func resolveSafeCursorLandingPoint(
        currentCursor: CGPoint,
        preVirtualCursor: CGPoint?,
        virtualBounds: CGRect,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect,
        cornerMargin: CGFloat = 48
    ) -> CGPoint? {
        guard virtualBounds.width > 1, virtualBounds.height > 1 else { return nil }
        guard virtualBounds.contains(currentCursor) else { return nil }

        func isSafeFromHotCorners(_ pt: CGPoint, in display: CGRect) -> Bool {
            guard display.width > 1, display.height > 1, display.contains(pt) else { return false }
            let mx = min(cornerMargin, display.width * 0.25)
            let my = min(cornerMargin, display.height * 0.25)
            let nearLeft = (pt.x - display.minX) < mx
            let nearRight = (display.maxX - pt.x) < mx
            let nearTop = (pt.y - display.minY) < my
            let nearBottom = (display.maxY - pt.y) < my
            return !((nearLeft || nearRight) && (nearTop || nearBottom))
        }

        if let saved = preVirtualCursor,
           !virtualBounds.contains(saved),
           physicalDisplayBounds.contains(where: { isSafeFromHotCorners(saved, in: $0) }) {
            return saved
        }

        let targetDisplay: CGRect
        if primaryDisplayBounds.width > 1 && primaryDisplayBounds.height > 1 && primaryDisplayBounds != virtualBounds {
            targetDisplay = primaryDisplayBounds
        } else if let firstPhysical = physicalDisplayBounds.first(where: {
            $0.width > 1 && $0.height > 1 && $0 != virtualBounds
        }) {
            targetDisplay = firstPhysical
        } else {
            targetDisplay = CGRect(x: 0, y: 0, width: 1440, height: 900)
        }
        return CGPoint(x: floor(targetDisplay.midX), y: floor(targetDisplay.midY))
    }

    /// Warps the system cursor off a vanishing virtual display onto a Hot-Corner-safe physical
    /// coordinate BEFORE `CGVirtualDisplay` teardown so macOS WindowServer never clamps an
    /// orphaned cursor into `(maxX-1, maxY-1)` and misfires Hot Corners (such as Mission Control).
    public func reclaimCursorFromVirtualDisplayBeforeTeardown(virtualBounds: CGRect?) {
        guard let vBounds = virtualBounds, vBounds.width > 1, vBounds.height > 1 else { return }
        guard let currentCursor = CGEvent(source: nil)?.location else { return }
        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: vBounds)
        let savedPreVirtual: CGPoint? = stateLock.withLock { preVirtualCursorPosition }
        guard let safeLanding = Self.resolveSafeCursorLandingPoint(
            currentCursor: currentCursor,
            preVirtualCursor: savedPreVirtual,
            virtualBounds: vBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary
        ) else {
            return
        }
        let isIntercepted = stateLock.withLock {
            syntheticCGEventInterceptorForTest != nil || syntheticEventInterceptorForTest != nil
        }
        stateLock.withLock {
            virtualCursorPos = safeLanding
        }
        guard !isIntercepted else { return }
        CGWarpMouseCursorPosition(safeLanding)
        VelaDiagnosticLog.log(
            "display",
            "Reclaimed cursor off vanishing virtual display to (\(Int(safeLanding.x)),\(Int(safeLanding.y)))"
        )
    }

    public func pulledWindowIds() -> Set<UInt32> {
        stateLock.lock()
        let ids = placementLedger.pulledWindowIds
        stateLock.unlock()
        return ids
    }

    internal func sessionPhysicalAnchorForTest(windowId: UInt32) -> (pid: pid_t, frame: CGRect)? {
        stateLock.withLock { placementLedger.sessionPhysicalAnchor(for: windowId) }
    }

    internal func seedPulledWindowForTest(
        windowId: UInt32,
        pid: pid_t,
        originalFrame: CGRect,
        virtualBounds: CGRect,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect
    ) {
        stateLock.withLock {
            _ = placementLedger.beginPull(
                windowId: windowId,
                pid: pid,
                currentFrame: originalFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: physicalDisplayBounds,
                primaryDisplayBounds: primaryDisplayBounds
            )
        }
    }

    internal func seedInFlightReturnForTest(windowId: UInt32, pid: pid_t, targetFrame: CGRect) {
        stateLock.withLock {
            placementLedger.markExternalReturnStarted(windowId: windowId, pid: pid, targetFrame: targetFrame)
        }
    }

    @discardableResult
    internal func setAXPosition(_ win: AXUIElement, _ point: CGPoint) -> AXError {
        guard !Self.isSelfProcessAXElement(win) else { return .cannotComplete }
        var pt = point
        guard let val = AXValueCreate(.cgPoint, &pt) else { return .failure }
        return AXUIElementSetAttributeValue(win, kAXPositionAttribute as CFString, val)
    }

    @discardableResult
    internal func setAXSize(_ win: AXUIElement, _ size: CGSize) -> AXError {
        guard !Self.isSelfProcessAXElement(win) else { return .cannotComplete }
        var sz = size
        guard let val = AXValueCreate(.cgSize, &sz) else { return .failure }
        return AXUIElementSetAttributeValue(win, kAXSizeAttribute as CFString, val)
    }

    private func nextWindowGeneration(for windowId: UInt32) -> UInt64 {
        windowGenerations.nextGeneration(for: windowId)
    }

    private func isCurrentWindowGeneration(_ gen: UInt64, for windowId: UInt32) -> Bool {
        windowGenerations.isCurrent(gen, for: windowId)
    }

    private static func isWindowAlreadyFittedOnVirtualDisplay(
        currentFrame: CGRect,
        virtualBounds: CGRect,
        targetPos: CGPoint,
        targetSize: CGSize
    ) -> Bool {
        guard isWindowFrameOnDisplay(currentFrame, displayBounds: virtualBounds) else { return false }
        let originOk = abs(currentFrame.origin.x - targetPos.x) <= 16
            && abs(currentFrame.origin.y - targetPos.y) <= 16
        let heightOk = abs(currentFrame.size.height - targetSize.height) <= 48
        // Narrow portrait virtual displays (e.g. 528pt wide) can be narrower than an app's own
        // minimum width (e.g. Electron/WeChat ~720-920pt), so tolerate wider-than-target width
        // when targetSize.width < 960.
        let widthOk = abs(currentFrame.size.width - targetSize.width) <= 48
            || (targetSize.width < 960 && currentFrame.size.width >= targetSize.width - 24)
        return originOk && heightOk && widthOk
    }

    /// Idempotent, spaced cross-display placement (`POS -> 80ms -> SIZE -> 80ms -> POS`):
    /// Qt6/WeChat/Electron on macOS revert `AXPosition` to their stale pre-move origin whenever
    /// `AXSize` is written immediately or overflows the target display's visible height.
    /// Uses `WindowPlacementLedger` + per-window generation tokens so repeated or mid-return pulls
    /// preserve the exact physical-display anchor and avoid redundant jitter when already fitted.
    internal func pullWindowOnAxQueue(windowId: UInt32, virtualBounds: CGRect, forceRefit: Bool) {
        guard let info = windowInfoSnapshot(windowId: windowId) else { return }
        guard !Self.shouldSkipSelfProcessAX(targetPid: info.pid) else {
            VelaDiagnosticLog.log("window", level: "WARN", "Skipping pull/refit for self-process windowId=\(windowId) pid=\(info.pid)")
            return
        }
        guard let axWin = findAXWindow(pid: info.pid, windowId: windowId, nearFrame: info.frame),
              !Self.isSelfProcessAXElement(axWin) else { return }

        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: virtualBounds)
        stateLock.lock()
        let decision = placementLedger.beginPull(
            windowId: windowId,
            pid: info.pid,
            currentFrame: info.frame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary
        )
        stateLock.unlock()

        let alreadyPulled: Bool
        switch decision {
        case let .proceed(_, wasPulled):
            alreadyPulled = wasPulled
        }

        var minRef: CFTypeRef?
        let isMinimized = (AXUIElementCopyAttributeValue(axWin, kAXMinimizedAttribute as CFString, &minRef) == .success)
            && ((minRef as? Bool) == true)
        var fsRef: CFTypeRef?
        let isFullScreen = (AXUIElementCopyAttributeValue(axWin, "AXFullScreen" as CFString, &fsRef) == .success)
            && ((fsRef as? Bool) == true)

        let topInset: CGFloat = 34
        let targetPos = CGPoint(x: virtualBounds.origin.x, y: virtualBounds.origin.y + topInset)
        let targetSize = CGSize(width: virtualBounds.width, height: max(200, virtualBounds.height - topInset - 2))

        // Strict `P(P(W)) == P(W)` idempotency: if already pulled and fitted on virtualBounds
        // (and neither minimized, full-screen, nor an orientation refit), simply raise to front.
        if !forceRefit && alreadyPulled && !isMinimized && !isFullScreen &&
            Self.isWindowAlreadyFittedOnVirtualDisplay(
                currentFrame: info.frame,
                virtualBounds: virtualBounds,
                targetPos: targetPos,
                targetSize: targetSize
            ) {
            bringWindowToFront(pid: info.pid, axWin: axWin, checkMinimized: false)
            return
        }

        let gen = nextWindowGeneration(for: windowId)
        VelaDiagnosticLog.log(
            "window",
            "Pulling windowId=\(windowId) alreadyPulled=\(alreadyPulled) forceRefit=\(forceRefit) from=(\(Int(info.frame.minX)),\(Int(info.frame.minY)),\(Int(info.frame.width))x\(Int(info.frame.height)))"
        )

        if isMinimized {
            AXUIElementSetAttributeValue(axWin, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
        }

        // Exit native full-screen and wait for AXFullScreen == false before moving across displays.
        if isFullScreen {
            AXUIElementSetAttributeValue(axWin, "AXFullScreen" as CFString, kCFBooleanFalse)
            waitForFullScreenExitThenMove(
                windowId: windowId,
                pid: info.pid,
                virtualBounds: virtualBounds,
                generation: gen,
                remainingAttempts: 10
            )
            return
        }

        executePullPlacementSteps(windowId: windowId, pid: info.pid, axWin: axWin, virtualBounds: virtualBounds, generation: gen)
    }

    private func waitForFullScreenExitThenMove(
        windowId: UInt32,
        pid: pid_t,
        virtualBounds: CGRect,
        generation gen: UInt64,
        remainingAttempts: Int
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { return }
        axQueue.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self,
                  self.isCurrentWindowGeneration(gen, for: windowId),
                  self.isWindowStillPulled(windowId) else { return }
            let curFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
            guard let win = self.findAXWindow(pid: pid, windowId: windowId, nearFrame: curFrame) else { return }
            var fsRef: CFTypeRef?
            let stillFullScreen = (AXUIElementCopyAttributeValue(win, "AXFullScreen" as CFString, &fsRef) == .success)
                && ((fsRef as? Bool) == true)
            if stillFullScreen && remainingAttempts > 1 {
                self.waitForFullScreenExitThenMove(
                    windowId: windowId,
                    pid: pid,
                    virtualBounds: virtualBounds,
                    generation: gen,
                    remainingAttempts: remainingAttempts - 1
                )
                return
            }
            self.executePullPlacementSteps(windowId: windowId, pid: pid, axWin: win, virtualBounds: virtualBounds, generation: gen)
        }
    }

    internal func executePullPlacementSteps(
        windowId: UInt32,
        pid: pid_t,
        axWin: AXUIElement,
        virtualBounds: CGRect,
        generation gen: UInt64
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid),
              !Self.isSelfProcessAXElement(axWin) else { return }
        guard isCurrentWindowGeneration(gen, for: windowId), isWindowStillPulled(windowId) else { return }
        let handle = AXWindowHandle(element: axWin)
        // macOS menu bar is 30pt on virtual displays; reserve 34pt top + 2pt bottom safety margin
        // so `targetPos.y + targetSize.height <= virtualBounds.maxY` never triggers display rejection.
        let topInset: CGFloat = 34
        let targetPos = CGPoint(x: virtualBounds.origin.x, y: virtualBounds.origin.y + topInset)
        let targetSize = CGSize(width: virtualBounds.width, height: max(200, virtualBounds.height - topInset - 2))

        // Step 1 (t=0ms): Move position to virtual display FIRST (breaks tiling & triggers 1x->2x scale update)
        _ = setAXPosition(handle.element, targetPos)
        bringWindowToFront(pid: pid, axWin: handle.element, checkMinimized: false)

        // Step 2 (t=80ms): Fit size to virtual display usable bounds
        axQueue.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self,
                  self.isCurrentWindowGeneration(gen, for: windowId),
                  self.isWindowStillPulled(windowId) else { return }
            _ = self.setAXSize(handle.element, targetSize)

            // Step 3 (t=160ms): Always end on AXPosition + unconditional frontmost elevation
            // so Qt/WeChat/Electron cannot bounce back or stay buried under another full-screen app.
            self.axQueue.asyncAfter(deadline: .now() + 0.08) { [weak self] in
                guard let self,
                      self.isCurrentWindowGeneration(gen, for: windowId),
                      self.isWindowStillPulled(windowId) else { return }
                _ = self.setAXPosition(handle.element, targetPos)
                self.bringWindowToFront(pid: pid, axWin: handle.element, checkMinimized: false)

                // Step 4 (t=320ms): Final position/fit guard + unconditional Z-order raise
                self.axQueue.asyncAfter(deadline: .now() + 0.16) { [weak self] in
                    guard let self,
                          self.isCurrentWindowGeneration(gen, for: windowId),
                          self.isWindowStillPulled(windowId),
                          let post = self.windowInfoSnapshot(windowId: windowId),
                          !Self.shouldSkipSelfProcessAX(targetPid: post.pid) else { return }
                    let offVirtual = !Self.isWindowFrameOnDisplay(post.frame, displayBounds: virtualBounds)
                    let originDrifted = abs(post.frame.origin.x - targetPos.x) > 24
                        || abs(post.frame.origin.y - targetPos.y) > 24
                    if offVirtual || originDrifted {
                        let win = self.findAXWindow(pid: post.pid, windowId: windowId, nearFrame: post.frame) ?? handle.element
                        let retryHandle = AXWindowHandle(element: win)
                        _ = self.setAXPosition(retryHandle.element, targetPos)
                        self.axQueue.asyncAfter(deadline: .now() + 0.10) { [weak self] in
                            guard let self,
                                  self.isCurrentWindowGeneration(gen, for: windowId),
                                  self.isWindowStillPulled(windowId) else { return }
                            _ = self.setAXSize(retryHandle.element, targetSize)
                            self.axQueue.asyncAfter(deadline: .now() + 0.10) { [weak self] in
                                guard let self,
                                      self.isCurrentWindowGeneration(gen, for: windowId),
                                      self.isWindowStillPulled(windowId) else { return }
                                _ = self.setAXPosition(retryHandle.element, targetPos)
                                self.bringWindowToFront(pid: pid, axWin: retryHandle.element, checkMinimized: false)
                            }
                        }
                    } else {
                        self.bringWindowToFront(pid: post.pid, axWin: handle.element, checkMinimized: false)
                    }
                }
            }
        }
    }

    private func isWindowStillPulled(_ windowId: UInt32) -> Bool {
        stateLock.lock()
        let ok = placementLedger.isPulled(windowId)
        stateLock.unlock()
        return ok
    }

    public func returnWindow(_ windowId: UInt32, virtualBounds: CGRect? = nil) {
        axQueue.async { [weak self] in
            self?.returnWindowOnAxQueue(windowId, virtualBounds: virtualBounds)
        }
    }

    internal func returnWindowOnAxQueue(_ windowId: UInt32, virtualBounds: CGRect? = nil) {
        let liveSnapshot = windowInfoSnapshot(windowId: windowId)
        if let live = liveSnapshot, Self.shouldSkipSelfProcessAX(targetPid: live.pid) {
            return
        }
        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: virtualBounds)

        stateLock.lock()
        let decision = placementLedger.beginReturn(
            windowId: windowId,
            liveSnapshot: liveSnapshot,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary
        )
        stateLock.unlock()

        switch decision {
        case .noOpAlreadyOnPhysical:
            VelaDiagnosticLog.log("window", "Skipping idempotent return for windowId=\(windowId) (already on physical display)")
            return
        case .noOpAlreadyReturning:
            VelaDiagnosticLog.log("window", "Skipping duplicate return for windowId=\(windowId) (return already in-flight)")
            return
        case .noOpAlreadyAtTarget:
            _ = nextWindowGeneration(for: windowId)
            VelaDiagnosticLog.log("window", "Skipping return for windowId=\(windowId) (already settled at physical target)")
            return
        case let .restore(pid, targetFrame, tracked):
            guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { return }
            VelaDiagnosticLog.log("window", "Returning windowId=\(windowId) tracked=\(tracked) to (\(Int(targetFrame.minX)),\(Int(targetFrame.minY)),\(Int(targetFrame.width))x\(Int(targetFrame.height)))")
            restoreWindowOnAxQueue(windowId: windowId, pid: pid, originalFrame: targetFrame, virtualBounds: virtualBounds)
        }
    }

    public func restoreWindowToFrame(
        windowId: UInt32,
        pid: pid_t,
        targetFrame: CGRect,
        virtualBounds: CGRect? = nil
    ) {
        axQueue.async { [weak self] in
            self?.restoreWindowToFrameOnAxQueue(
                windowId: windowId,
                pid: pid,
                targetFrame: targetFrame,
                virtualBounds: virtualBounds
            )
        }
    }

    internal func restoreWindowToFrameOnAxQueue(
        windowId: UInt32,
        pid: pid_t,
        targetFrame: CGRect,
        virtualBounds: CGRect? = nil
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { return }
        let liveSnapshot = windowInfoSnapshot(windowId: windowId)
        if let live = liveSnapshot, Self.shouldSkipSelfProcessAX(targetPid: live.pid) {
            return
        }
        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: virtualBounds)
        let curFrame = liveSnapshot?.frame ?? targetFrame
        let safeTarget = Self.resolveReturnFrame(
            savedFrame: targetFrame,
            currentFrame: curFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary
        )
        stateLock.lock()
        placementLedger.markExternalReturnStarted(windowId: windowId, pid: pid, targetFrame: safeTarget)
        stateLock.unlock()
        VelaDiagnosticLog.log("window", "Restoring macOS-migrated windowId=\(windowId) to (\(Int(safeTarget.minX)),\(Int(safeTarget.minY)),\(Int(safeTarget.width))x\(Int(safeTarget.height)))")
        restoreWindowOnAxQueue(windowId: windowId, pid: pid, originalFrame: safeTarget, virtualBounds: virtualBounds)
    }

    public func returnAllPulledWindows(virtualBounds: CGRect? = nil, synchronous: Bool = false) {
        if synchronous {
            axQueue.sync {
                self.returnAllPulledWindowsOnAxQueue(virtualBounds: virtualBounds, synchronous: true)
            }
        } else {
            axQueue.async { [weak self] in
                self?.returnAllPulledWindowsOnAxQueue(virtualBounds: virtualBounds, synchronous: false)
            }
        }
    }

    private func returnAllPulledWindowsOnAxQueue(virtualBounds: CGRect?, synchronous: Bool) {
        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: virtualBounds)
        let hostPid = ProcessInfo.processInfo.processIdentifier
        let onVirtualCandidates: [AutoFollowWindowCandidate] = if let vBounds = virtualBounds,
                                                                  vBounds.width > 1 && vBounds.height > 1 {
            WindowOrchestrator.captureOnScreenWindowCandidates(virtualBounds: vBounds)
        } else {
            []
        }

        // Snapshot tracked window IDs under `stateLock`, then fetch live CoreGraphics frames
        // strictly OUTSIDE `stateLock` so neither `windowInfoSnapshotProviderForTest` (non-reentrant
        // `stateLock`) nor WindowServer Mach IPC ever runs while holding `stateLock`.
        let trackedIdsToProbe: Set<UInt32> = stateLock.withLock {
            placementLedger.trackedWindowIdsForReturnAll(includeInFlightReturns: synchronous)
        }
        var liveSnapshots: [UInt32: (pid: pid_t, frame: CGRect)] = [:]
        liveSnapshots.reserveCapacity(trackedIdsToProbe.count)
        for wid in trackedIdsToProbe {
            if let snap = self.windowInfoSnapshot(windowId: wid) {
                liveSnapshots[wid] = snap
            }
        }

        stateLock.lock()
        let rawPlanned = placementLedger.beginReturnAll(
            virtualBounds: virtualBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary,
            onVirtualCandidates: onVirtualCandidates,
            liveSnapshotProvider: { liveSnapshots[$0] },
            hostPid: hostPid,
            includeInFlightReturns: synchronous
        )
        stateLock.unlock()

        let planned = rawPlanned.filter { !Self.shouldSkipSelfProcessAX(targetPid: $0.pid, selfPid: hostPid) }
        guard !planned.isEmpty else { return }
        let trackedCount = planned.filter(\.tracked).count
        VelaDiagnosticLog.log("window", "Returning all windows count=\(planned.count) tracked=\(trackedCount) sync=\(synchronous)")

        if synchronous {
            guard AXIsProcessTrusted() else {
                for item in planned {
                    _ = nextWindowGeneration(for: item.windowId)
                    let observedFrame = windowInfoSnapshot(windowId: item.windowId)?.frame
                    stateLock.lock()
                    placementLedger.finishReturn(
                        windowId: item.windowId,
                        converged: false,
                        observedFrame: observedFrame,
                        virtualBounds: virtualBounds
                    )
                    stateLock.unlock()
                }
                return
            }
            let genMap = Dictionary(uniqueKeysWithValues: planned.map { ($0.windowId, nextWindowGeneration(for: $0.windowId)) })
            let targets = Dictionary(uniqueKeysWithValues: planned.map { ($0.windowId, (pid: $0.pid, frame: $0.targetFrame)) })
            var cachedHandles: [UInt32: AXUIElement] = [:]
            cachedHandles.reserveCapacity(targets.count)

            func resolveHandle(windowId: UInt32, pid: pid_t, nearFrame: CGRect?) -> AXUIElement? {
                if let cached = cachedHandles[windowId] {
                    return cached
                }
                if let found = self.findAXWindow(pid: pid, windowId: windowId, nearFrame: nearFrame) {
                    cachedHandles[windowId] = found
                    return found
                }
                return nil
            }

            func applyPosition(_ windowId: UInt32, pid: pid_t, nearFrame: CGRect?, to origin: CGPoint) {
                guard let win = resolveHandle(windowId: windowId, pid: pid, nearFrame: nearFrame) else { return }
                if self.setAXPosition(win, origin) == .invalidUIElement {
                    cachedHandles.removeValue(forKey: windowId)
                    if let refreshed = resolveHandle(windowId: windowId, pid: pid, nearFrame: nearFrame) {
                        _ = self.setAXPosition(refreshed, origin)
                    }
                }
            }

            func applySize(_ windowId: UInt32, pid: pid_t, nearFrame: CGRect?, to size: CGSize) {
                guard let win = resolveHandle(windowId: windowId, pid: pid, nearFrame: nearFrame) else { return }
                if self.setAXSize(win, size) == .invalidUIElement {
                    cachedHandles.removeValue(forKey: windowId)
                    if let refreshed = resolveHandle(windowId: windowId, pid: pid, nearFrame: nearFrame) {
                        _ = self.setAXSize(refreshed, size)
                    }
                }
            }

            // Step 1: Pre-shrink windows taller/wider than target display before moving across displays
            // so short secondary monitors never reject a tall portrait virtual-display window.
            var didPreShrink = false
            for (windowId, target) in targets {
                guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                if let cur = currentFrame,
                   cur.width > target.frame.width + 2 || cur.height > target.frame.height + 2 {
                    applySize(windowId, pid: target.pid, nearFrame: currentFrame, to: CGSize(
                        width: min(cur.width, target.frame.width),
                        height: min(cur.height, target.frame.height)
                    ))
                    didPreShrink = true
                }
            }
            if didPreShrink {
                Thread.sleep(forTimeInterval: 0.06)
            }

            // Step 2 (t=0ms): Move position off virtual display first
            for (windowId, target) in targets {
                guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                applyPosition(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.origin)
            }

            // Step 3 (t=+100ms): Restore size after target app settles scale/display transition.
            // Guard against resizing while still on virtual display OR far from target origin
            // (which causes macOS `constrainFrameRect` to clamp height/width on an intermediate display).
            Thread.sleep(forTimeInterval: 0.10)
            for (windowId, target) in targets {
                guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                if let cur = currentFrame {
                    let onVirt = virtualBounds.map {
                        $0.width > 1 && $0.height > 1 && Self.isWindowFrameOnDisplay(cur, displayBounds: $0)
                    } ?? false
                    let originFar = abs(cur.origin.x - target.frame.origin.x) > 80
                        || abs(cur.origin.y - target.frame.origin.y) > 80
                    if onVirt || originFar {
                        applyPosition(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.origin)
                        Thread.sleep(forTimeInterval: 0.06)
                    }
                }
                applySize(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.size)
            }

            // Step 4 (t=+200ms): Final position anchor to counter Qt6/WeChat/Electron stale-origin bounce
            Thread.sleep(forTimeInterval: 0.10)
            for (windowId, target) in targets {
                guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                applyPosition(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.origin)
            }

            // Step 5: Bounded verification before CGVirtualDisplay teardown so WindowServer commits
            // both position and size cleanly and never records a stranded/drifted window.
            var retried = false
            for tick in 0..<10 {
                let pending = targets.filter { (windowId, target) in
                    guard let cur = self.windowInfoSnapshot(windowId: windowId)?.frame else { return false }
                    let onVirt = virtualBounds.map {
                        $0.width > 1 && $0.height > 1 && Self.isWindowFrameOnDisplay(cur, displayBounds: $0)
                    } ?? false
                    let drifted = !WindowPlacementLedger.framesApproximatelyEqual(
                        cur,
                        target.frame,
                        originTolerance: 24,
                        sizeTolerance: 32
                    )
                    return onVirt || drifted
                }
                if pending.isEmpty {
                    break
                }
                if tick == 2 && !retried {
                    retried = true
                    for (windowId, target) in pending {
                        guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                        let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                        applyPosition(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.origin)
                    }
                    Thread.sleep(forTimeInterval: 0.08)
                    for (windowId, target) in pending {
                        guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                        let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                        applySize(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.size)
                    }
                    Thread.sleep(forTimeInterval: 0.08)
                    for (windowId, target) in pending {
                        guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                        let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
                        applyPosition(windowId, pid: target.pid, nearFrame: currentFrame, to: target.frame.origin)
                    }
                }
                Thread.sleep(forTimeInterval: 0.04)
            }

            for (windowId, target) in targets {
                guard let gen = genMap[windowId], self.isCurrentWindowGeneration(gen, for: windowId) else { continue }
                let post = self.windowInfoSnapshot(windowId: windowId)?.frame
                let onVirt = post.flatMap { p in
                    virtualBounds.map { $0.width > 1 && $0.height > 1 && Self.isWindowFrameOnDisplay(p, displayBounds: $0) }
                } ?? false
                let converged = post.map {
                    !onVirt && WindowPlacementLedger.framesApproximatelyEqual($0, target.frame, originTolerance: 24, sizeTolerance: 32)
                } ?? true
                self.stateLock.lock()
                self.placementLedger.finishReturn(
                    windowId: windowId,
                    converged: converged,
                    observedFrame: post,
                    virtualBounds: virtualBounds
                )
                self.stateLock.unlock()
                if !converged {
                    let obsDesc = post.map {
                        "(\(Int($0.minX)),\(Int($0.minY)),\(Int($0.width))x\(Int($0.height)))"
                    } ?? "nil"
                    VelaDiagnosticLog.log(
                        "window",
                        level: "WARN",
                        "Sync return windowId=\(windowId) did not fully converge: observed=\(obsDesc) target=(\(Int(target.frame.minX)),\(Int(target.frame.minY)),\(Int(target.frame.width))x\(Int(target.frame.height)))"
                    )
                }
            }
            return
        }
        for item in planned {
            restoreWindowOnAxQueue(windowId: item.windowId, pid: item.pid, originalFrame: item.targetFrame, virtualBounds: virtualBounds)
        }
    }

    /// Refits all currently pulled windows whenever phone rotates between Portrait & Landscape.
    public func refitPulledWindows(to virtualBounds: CGRect) {
        let selfPid = ProcessInfo.processInfo.processIdentifier
        stateLock.lock()
        let ids = Array(placementLedger.pulledWindowIds(excludingPid: selfPid))
        stateLock.unlock()
        guard AXIsProcessTrusted() else { return }
        for wid in ids {
            axQueue.async {
                self.pullWindowOnAxQueue(windowId: wid, virtualBounds: virtualBounds, forceRefit: true)
            }
        }
    }

    /// Closed-loop cross-display window restore verifying BOTH origin and size convergence across
    /// up to 3 properly spaced attempts (`POS -> verify display -> SIZE -> POS -> verify`), so
    /// Electron/Chromium/Qt windows returning to large negative-coordinate monitors never clamp
    /// width against an intermediate origin or leave a half-restored frame.
    /// Must be invoked on `axQueue`.
    internal func restoreWindowOnAxQueue(
        windowId: UInt32,
        pid: pid_t,
        originalFrame: CGRect,
        virtualBounds: CGRect? = nil
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { return }
        let gen = nextWindowGeneration(for: windowId)
        guard AXIsProcessTrusted() else {
            let observedFrame = windowInfoSnapshot(windowId: windowId)?.frame
            stateLock.lock()
            placementLedger.finishReturn(
                windowId: windowId,
                converged: false,
                observedFrame: observedFrame,
                virtualBounds: virtualBounds
            )
            stateLock.unlock()
            return
        }
        let currentFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
        let initialHandle = self.findAXWindow(pid: pid, windowId: windowId, nearFrame: currentFrame).map(AXWindowHandle.init(element:))

        // Pre-shrink before cross-display move if taller/wider than target display; wait 60ms
        // when shrinking so shorter physical monitors accept the initial AXPosition cleanly.
        var preShrinkDelay: TimeInterval = 0
        if let initialHandle,
           let cur = currentFrame,
           cur.width > originalFrame.width + 2 || cur.height > originalFrame.height + 2 {
            _ = self.setAXSize(initialHandle.element, CGSize(
                width: min(cur.width, originalFrame.width),
                height: min(cur.height, originalFrame.height)
            ))
            preShrinkDelay = 0.06
        }

        if preShrinkDelay > 0 {
            self.axQueue.asyncAfter(deadline: .now() + preShrinkDelay) { [weak self] in
                self?.executeRestoreAttempt(
                    windowId: windowId,
                    pid: pid,
                    cachedHandle: initialHandle,
                    originalFrame: originalFrame,
                    virtualBounds: virtualBounds,
                    generation: gen,
                    attemptIndex: 0,
                    previousObservedSize: nil
                )
            }
        } else {
            self.executeRestoreAttempt(
                windowId: windowId,
                pid: pid,
                cachedHandle: initialHandle,
                originalFrame: originalFrame,
                virtualBounds: virtualBounds,
                generation: gen,
                attemptIndex: 0,
                previousObservedSize: nil
            )
        }
    }

    private func executeRestoreAttempt(
        windowId: UInt32,
        pid: pid_t,
        cachedHandle: AXWindowHandle?,
        originalFrame: CGRect,
        virtualBounds: CGRect?,
        generation gen: UInt64,
        attemptIndex: Int,
        previousObservedSize: CGSize?
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { return }
        guard isCurrentWindowGeneration(gen, for: windowId) else { return }
        let stepDelay: TimeInterval = attemptIndex == 0 ? 0.10 : 0.13
        let verifyDelay: TimeInterval = attemptIndex == 0 ? 0.14 : 0.18

        let cur1 = windowInfoSnapshot(windowId: windowId)?.frame
        guard let handle = cachedHandle ?? findAXWindow(pid: pid, windowId: windowId, nearFrame: cur1).map(AXWindowHandle.init(element:)) else {
            // App main thread may be transiently busy (>80ms AX timeout); retry before giving up.
            if attemptIndex < 2 {
                axQueue.asyncAfter(deadline: .now() + stepDelay) { [weak self] in
                    self?.executeRestoreAttempt(
                        windowId: windowId,
                        pid: pid,
                        cachedHandle: nil,
                        originalFrame: originalFrame,
                        virtualBounds: virtualBounds,
                        generation: gen,
                        attemptIndex: attemptIndex + 1,
                        previousObservedSize: previousObservedSize
                    )
                }
            } else {
                finishRestoreOnAxQueue(windowId: windowId, generation: gen, converged: false, observedFrame: cur1, originalFrame: originalFrame, virtualBounds: virtualBounds)
            }
            return
        }

        // Phase A: Anchor origin on target physical display first (reuse resolved AX handle to avoid
        // repeated `kAXWindowsAttribute` timeouts while Electron/AppKit reflows across displays).
        let posErr1 = setAXPosition(handle.element, originalFrame.origin)
        let activeHandle: AXWindowHandle
        if posErr1 == .invalidUIElement,
           let refreshed = findAXWindow(pid: pid, windowId: windowId, nearFrame: cur1) {
            activeHandle = AXWindowHandle(element: refreshed)
            _ = setAXPosition(activeHandle.element, originalFrame.origin)
        } else {
            activeHandle = handle
        }

        axQueue.asyncAfter(deadline: .now() + stepDelay) { [weak self] in
            guard let self, self.isCurrentWindowGeneration(gen, for: windowId) else { return }
            let postPos = self.windowInfoSnapshot(windowId: windowId)?.frame

            let applySizeThenAnchor: @Sendable () -> Void = { [weak self] in
                guard let self, self.isCurrentWindowGeneration(gen, for: windowId) else { return }
                // Phase B: Apply target size only after origin has transitioned off virtual display.
                _ = self.setAXSize(activeHandle.element, originalFrame.size)

                self.axQueue.asyncAfter(deadline: .now() + stepDelay) { [weak self] in
                    guard let self, self.isCurrentWindowGeneration(gen, for: windowId) else { return }
                    // Phase C: Re-anchor origin after AppKit/Electron layout settle.
                    _ = self.setAXPosition(activeHandle.element, originalFrame.origin)

                    // Phase D: Closed-loop verification of BOTH origin and size.
                    self.axQueue.asyncAfter(deadline: .now() + verifyDelay) { [weak self] in
                        guard let self, self.isCurrentWindowGeneration(gen, for: windowId) else { return }
                        guard let post = self.windowInfoSnapshot(windowId: windowId) else {
                            self.finishRestoreOnAxQueue(windowId: windowId, generation: gen, converged: true, observedFrame: nil, originalFrame: originalFrame, virtualBounds: virtualBounds)
                            return
                        }
                        let stillOnVirtual = virtualBounds.map {
                            $0.width > 1 && $0.height > 1 && Self.isWindowFrameOnDisplay(post.frame, displayBounds: $0)
                        } ?? false
                        let originDrifted = abs(post.frame.origin.x - originalFrame.origin.x) > 16
                            || abs(post.frame.origin.y - originalFrame.origin.y) > 16
                        let sizeDrifted = abs(post.frame.size.width - originalFrame.size.width) > 24
                            || abs(post.frame.size.height - originalFrame.size.height) > 24

                        if !stillOnVirtual && !originDrifted && !sizeDrifted {
                            self.finishRestoreOnAxQueue(windowId: windowId, generation: gen, converged: true, observedFrame: post.frame, originalFrame: originalFrame, virtualBounds: virtualBounds)
                            return
                        }

                        // If origin is exact and off virtual display, and size is unchanged across two
                        // consecutive attempts, respect the app's own min/max size constraint.
                        if attemptIndex >= 1,
                           !stillOnVirtual,
                           !originDrifted,
                           let prevSize = previousObservedSize,
                           abs(prevSize.width - post.frame.size.width) <= 4,
                           abs(prevSize.height - post.frame.size.height) <= 4 {
                            self.finishRestoreOnAxQueue(windowId: windowId, generation: gen, converged: true, observedFrame: post.frame, originalFrame: originalFrame, virtualBounds: virtualBounds)
                            return
                        }

                        if attemptIndex < 2 {
                            self.executeRestoreAttempt(
                                windowId: windowId,
                                pid: pid,
                                cachedHandle: activeHandle,
                                originalFrame: originalFrame,
                                virtualBounds: virtualBounds,
                                generation: gen,
                                attemptIndex: attemptIndex + 1,
                                previousObservedSize: post.frame.size
                            )
                        } else {
                            self.finishRestoreOnAxQueue(windowId: windowId, generation: gen, converged: false, observedFrame: post.frame, originalFrame: originalFrame, virtualBounds: virtualBounds)
                        }
                    }
                }
            }

            // Guard against calling `setAXSize` while the window is still on the virtual display
            // or stuck far from target origin (which causes macOS `constrainFrameRect` to clamp width).
            let stillOnVirtualBeforeSize = postPos.flatMap { p in
                virtualBounds.map { $0.width > 1 && $0.height > 1 && Self.isWindowFrameOnDisplay(p, displayBounds: $0) }
            } ?? false
            let originFarBeforeSize = postPos.map {
                abs($0.origin.x - originalFrame.origin.x) > 80 || abs($0.origin.y - originalFrame.origin.y) > 80
            } ?? false

            if stillOnVirtualBeforeSize || originFarBeforeSize {
                _ = self.setAXPosition(activeHandle.element, originalFrame.origin)
                self.axQueue.asyncAfter(deadline: .now() + stepDelay, execute: applySizeThenAnchor)
            } else {
                applySizeThenAnchor()
            }
        }
    }

    private func finishRestoreOnAxQueue(
        windowId: UInt32,
        generation gen: UInt64,
        converged: Bool,
        observedFrame: CGRect?,
        originalFrame: CGRect,
        virtualBounds: CGRect?
    ) {
        guard isCurrentWindowGeneration(gen, for: windowId) else { return }
        stateLock.lock()
        placementLedger.finishReturn(
            windowId: windowId,
            converged: converged,
            observedFrame: observedFrame,
            virtualBounds: virtualBounds
        )
        stateLock.unlock()
        if !converged {
            let obsDesc = observedFrame.map {
                "(\(Int($0.minX)),\(Int($0.minY)),\(Int($0.width))x\(Int($0.height)))"
            } ?? "nil"
            VelaDiagnosticLog.log(
                "window",
                level: "WARN",
                "Return windowId=\(windowId) did not fully converge: observed=\(obsDesc) target=(\(Int(originalFrame.minX)),\(Int(originalFrame.minY)),\(Int(originalFrame.width))x\(Int(originalFrame.height))) (anchor preserved)"
            )
        }
    }

    internal func findAXWindow(pid: pid_t, windowId: UInt32, nearFrame: CGRect?) -> AXUIElement? {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { return nil }
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, 0.08)
        var winsRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(app, kAXWindowsAttribute as CFString, &winsRef) == .success,
              let wins = winsRef as? [AXUIElement] else { return nil }

        // Pass 1: Exact CGWindowID match via _AXUIElementGetWindow (fixes multi-window apps)
        for win in wins {
            AXUIElementSetMessagingTimeout(win, 0.08)
            var axWid: CGWindowID = 0
            if _AXUIElementGetWindow(win, &axWid) == .success && axWid == windowId {
                return win
            }
        }

        // Pass 2: Fallback proximity match against window frame ONLY for windows whose CGWindowID
        // could not be resolved (never match an AX window known to have a different CGWindowID).
        if let nearFrame {
            for win in wins {
                var axWid: CGWindowID = 0
                if _AXUIElementGetWindow(win, &axWid) == .success && axWid != 0 && axWid != windowId {
                    continue
                }
                var posRef: CFTypeRef?
                if AXUIElementCopyAttributeValue(win, kAXPositionAttribute as CFString, &posRef) == .success,
                   let pt = Self.safeAXPoint(from: posRef) {
                    if abs(pt.x - nearFrame.origin.x) < 40 && abs(pt.y - nearFrame.origin.y) < 40 {
                        return win
                    }
                }
            }
        }

        return nil
    }
}
