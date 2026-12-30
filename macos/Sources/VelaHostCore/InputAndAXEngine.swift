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
        /// Blocked cleanly by Host self-click immunity because target point landed inside a protected Vela HUD rect.
        case blockedByProtectedHud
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
        case failed(reason: String)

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
            case .injected, .ignoredEmpty, .failed:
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
        let dispatchCGEventUnicode: @Sendable (String, pid_t) -> Bool
        let dispatchTransientClipboardPaste: @Sendable (String, pid_t, Bool, pid_t) -> TextInjectionResult
        let isElectronBundle: (@Sendable (pid_t, String) -> Bool)?
        let diagnosticLogger: (@Sendable (_ level: String, _ message: String) -> Void)?

        init(
            frontmostApp: @escaping @Sendable () -> (pid: pid_t, bundleId: String),
            queryFocusedAX: @escaping @Sendable () -> AXTextFocusSnapshot,
            dispatchCGEventUnicode: @escaping @Sendable (String, pid_t) -> Bool,
            dispatchTransientClipboardPaste: @escaping @Sendable (String, pid_t, Bool, pid_t) -> TextInjectionResult,
            isElectronBundle: (@Sendable (pid_t, String) -> Bool)? = nil,
            diagnosticLogger: (@Sendable (_ level: String, _ message: String) -> Void)? = nil
        ) {
            self.frontmostApp = frontmostApp
            self.queryFocusedAX = queryFocusedAX
            self.dispatchCGEventUnicode = dispatchCGEventUnicode
            self.dispatchTransientClipboardPaste = dispatchTransientClipboardPaste
            self.isElectronBundle = isElectronBundle
            self.diagnosticLogger = diagnosticLogger
        }
    }

    /// Snapshot-preserving coordinator for Tier-3 transient clipboard paste so rapid consecutive
    /// IME/voice commits never overwrite the user's original clipboard with our own prior paste text,
    /// external copies always win, and Cmd+V synthesis failures restore immediately.
    internal final class TransientClipboardCoordinator<Item: Sendable>: @unchecked Sendable {
        private let lock = NSLock()
        private var savedItems: [Item]?
        private var lastTransientChangeCount: Int?
        private var restoreGeneration: UInt64 = 0
        private var pendingRestoreWorkItem: DispatchWorkItem?

        func beginPaste(
            currentChangeCount: Int,
            readItems: () -> [Item],
            writeTransient: () -> Int
        ) -> (generation: UInt64, expectedChangeCount: Int) {
            lock.withLock {
                pendingRestoreWorkItem?.cancel()
                pendingRestoreWorkItem = nil
                let isChainedTransient = (lastTransientChangeCount != nil && currentChangeCount == lastTransientChangeCount)
                if !isChainedTransient {
                    savedItems = readItems()
                }
                restoreGeneration &+= 1
                let gen = restoreGeneration
                let nextCount = writeTransient()
                lastTransientChangeCount = nextCount
                return (gen, nextCount)
            }
        }

        func registerRestoreWorkItem(_ item: DispatchWorkItem, for generation: UInt64) {
            lock.withLock {
                guard restoreGeneration == generation else {
                    item.cancel()
                    return
                }
                pendingRestoreWorkItem = item
            }
        }

        /// Returns saved items to restore if and only if no newer transient paste superseded
        /// this token and no external copy changed the pasteboard changeCount.
        func takeItemsForRestore(
            generation: UInt64,
            expectedChangeCount: Int,
            currentChangeCount: Int
        ) -> (shouldRestore: Bool, items: [Item]) {
            lock.withLock {
                guard restoreGeneration == generation else {
                    return (false, [])
                }
                pendingRestoreWorkItem = nil
                guard currentChangeCount == expectedChangeCount else {
                    savedItems = nil
                    lastTransientChangeCount = nil
                    return (false, [])
                }
                let items = savedItems ?? []
                savedItems = nil
                lastTransientChangeCount = nil
                return (true, items)
            }
        }
    }

    private enum AXPhaseOutcome: Sendable {
        case insertedViaAX(route: TextInjectionRoute, effectiveBundleId: String, isElectron: Bool)
        case needsFallback(focusedPid: pid_t, effectiveBundleId: String, isElectron: Bool, route: TextInjectionRoute)
        case blockedByLocalHid(bundleId: String, isElectron: Bool)
        case abortedFocusChanged(bundleId: String, isElectron: Bool)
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
    private let cacheHidIdleReads: Bool
    internal var hidIdleProviderOverrideForTest: (@Sendable () -> TimeInterval)?
    /// 5ms monotonic-clock TTL cache for kernel `CGEventSource.secondsSinceLastEventType(.hidSystemState, ...)`
    /// sampled strictly across explicit `physicalHidEventTypes` (never `kCGAnyInputEventType`).
    public static let hidIdleCacheTtlSec: TimeInterval = 0.005
    private var cachedHidIdleValue: TimeInterval = 0
    private var cachedHidIdleUptime: TimeInterval = -1

    /// 50ms monotonic-clock TTL cache for `CGWindowListCopyWindowInfo` hit-tests.
    public static let windowListCacheTtlSec: TimeInterval = 0.050
    private var cachedWindowList: [[String: Any]]?
    private var cachedWindowListUptime: TimeInterval = -1
    internal var windowListProviderForTest: (@Sendable () -> [[String: Any]]?)?

    /// Process-lifetime `PID -> bundleId` cache invalidated on `NSWorkspace` launch/terminate notifications.
    private var pidBundleIdCache: [pid_t: String] = [:]
    private static let maxPidBundleIdCacheEntries = 256
    private var workspaceObserverTokens: [NSObjectProtocol] = []
    internal var bundleIdLookupForTest: (@Sendable (pid_t) -> String)?
    internal var semanticPressOverrideForTest: (@Sendable (_ point: CGPoint) -> Bool)?
    internal var spaceSwitcherOverrideForTest: (@Sendable (_ direction: Int8, _ displayID: CGDirectDisplayID?, _ displayBounds: CGRect?) -> Bool)?
    internal var syntheticEventInterceptorForTest: (@Sendable (PostedSyntheticEvent) -> Void)?
    internal var syntheticCGEventInterceptorForTest: (@Sendable (CapturedCGEvent) -> Void)?
    internal var liveCursorLocationProviderForTest: (@Sendable () -> CGPoint?)?
    internal var uptimeProviderForTest: (@Sendable () -> TimeInterval)?
    internal var windowInfoSnapshotProviderForTest: (@Sendable (UInt32) -> (pid: pid_t, frame: CGRect)?)?
    internal var textInjectionDepsOverrideForTest: TextInjectionDependencies?
    private let textInjectionDeps: TextInjectionDependencies?

    /// Grace window after a synthetic pointer write during which `virtualCursorPos` stays authoritative
    /// so rapid 120Hz touchpad delta bursts never get pulled back by asynchronous WindowServer IPC latency.
    /// Once settled (`>= 60ms`) or after display switches, `resolveEffectiveCursorPoint` reconciles directly
    /// with the live macOS OS cursor (`CGEvent(source: nil)?.location`) shown by `CursorOverlayTracker`.
    public static let syntheticCursorGraceSec: TimeInterval = 0.06

    /// Idempotent per-window placement ledger preserving clean physical-display return anchors across
    /// repeated or overlapping pull/return operations and reconnect/unlock lifecycles.
    private var placementLedger = WindowPlacementLedger()
    private var preVirtualCursorPosition: CGPoint?
    /// Per-window generation tokens cancelling overlapping pull/restore delayed timers cleanly.
    public let windowGenerations = WindowOperationGenerationTracker()
    private var virtualCursorPos: CGPoint = .zero
    private var lastSyntheticCursorWriteUptime: TimeInterval = 0
    private var heldMouseButtons: Set<VelaMouseButton> = []
    private var rejectedMouseButtons: Set<VelaMouseButton> = []
    private var semanticHandledButtons: Set<VelaMouseButton> = []
    private var pressedKeycodes: Set<UInt16> = []
    // Also covers one-shot shortcuts after their key-up removed the last pressed key.
    private var syntheticKeyboardUsed = false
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
    /// PIDs for which Vela enabled session-scoped, on-demand `AXManualAccessibility = true`
    /// during an active remote session so opaque Electron/Chromium apps expose real DOM editability.
    /// Always reset to `false` on client disconnect / host stop.
    private var sessionManualAXPids: Set<pid_t> = []
    private var manualAXAttemptedPids: Set<pid_t> = []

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

    /// Cached Electron/Chromium framework probe results (never queried on keystroke hot path).
    private var bundleElectronCache: [String: Bool] = [:]
    private var pidElectronCache: [pid_t: Bool] = [:]
    private static let maxElectronCacheEntries = 128
    /// Coordinator keeping original clipboard snapshots intact across rapid Tier-3 pastes.
    private let transientClipboard = TransientClipboardCoordinator<[NSPasteboard.PasteboardType: Data]>()
    /// Read window given to Electron/Chromium renderers before restoring the user's original clipboard.
    public static let transientClipboardRestoreDelaySec: TimeInterval = 0.35

    /// Bundle ID prefixes for Chromium/Electron/IDE apps where Level-1 AXSelectedText
    /// is unreliable or triggers sluggish AX bridges.
    private static let axExcludedBundlePrefixes: [String] = [
        "com.stablyai.orca",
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

    /// Bundle ID prefixes for Electron apps whose editors/chat boxes drop or ignore both
    /// Tier-1 `AXSelectedText` (often returning `.success`) and Tier-2 `CGEventKeyboardSetUnicodeString`.
    private static let electronBundlePrefixes: [String] = [
        "com.stablyai.orca",
        "com.google.antigravity",
        "com.microsoft.VSCode",
        "com.todesktop",
        "com.exafunction.windsurf",
        "com.codeium.windsurf",
        "com.vscodium",
        "com.electron.",
    ]

    /// Bundle ID prefixes for IDEs / Electron apps that commonly host integrated terminals
    /// where raw multiline `\n` CGEventUnicode strokes would prematurely execute shell commands.
    private static let integratedTerminalIdeBundlePrefixes: [String] = [
        "com.stablyai.orca",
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

    private static let chromiumBrowserBundlePrefixes: [String] = [
        "com.google.Chrome",
        "org.chromium.",
        "com.brave.Browser",
        "company.thebrowser.Browser",
    ]

    public static func isTerminalBundleId(_ bundleId: String) -> Bool {
        terminalBundleIds.contains(bundleId)
    }

    public static func isElectronBundleId(_ bundleId: String) -> Bool {
        guard !bundleId.isEmpty else { return false }
        if electronBundlePrefixes.contains(where: { bundleId.hasPrefix($0) }) {
            return true
        }
        let lower = bundleId.lowercased()
        return lower.contains("electron") || lower.contains("vscode")
    }

    public static func isChromiumBrowserBundleId(_ bundleId: String) -> Bool {
        guard !bundleId.isEmpty else { return false }
        if chromiumBrowserBundlePrefixes.contains(where: { bundleId.hasPrefix($0) }) {
            return true
        }
        let lower = bundleId.lowercased()
        return lower.contains("chrome") || lower.contains("chromium")
    }

    /// Lightweight filesystem check for Electron / CEF frameworks inside an app bundle.
    /// Must only be invoked from background `injectUnicodeText` paths and cached by bundle/PID.
    public static func isElectronAppBundle(at bundleURL: URL?) -> Bool {
        guard let bundleURL else { return false }
        let fm = FileManager.default
        let frameworksURL = bundleURL.appendingPathComponent("Contents/Frameworks", isDirectory: true)
        let electronPath = frameworksURL.appendingPathComponent("Electron Framework.framework", isDirectory: true).path
        if fm.fileExists(atPath: electronPath) {
            return true
        }
        let cefPath = frameworksURL.appendingPathComponent("Chromium Embedded Framework.framework", isDirectory: true).path
        return fm.fileExists(atPath: cefPath)
    }

    /// Returns `true` when `TextCommit` should bypass Tier-1 AX and Tier-2 `CGEventKeyboardSetUnicodeString`
    /// and route directly to Tier-3 transient clipboard `Cmd+V`.
    public static func shouldPreferTransientClipboardPaste(
        text: String,
        bundleId: String,
        isElectronApp: Bool
    ) -> Bool {
        if isElectronApp || isElectronBundleId(bundleId) {
            return true
        }
        if isChromiumBrowserBundleId(bundleId) && text.unicodeScalars.contains(where: { !$0.isASCII }) {
            return true
        }
        return false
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

    public static func shouldSkipAXTextInsert(bundleId: String, isElectronApp: Bool = false) -> Bool {
        if isElectronApp { return true }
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
        self.cacheHidIdleReads = (hidIdleProvider == nil)
        self.textInjectionDeps = nil
        installWorkspacePidCacheObservers()
    }

    internal init(
        hidIdleProvider: (@Sendable () -> TimeInterval)? = nil,
        cacheHidIdleReads: Bool? = nil,
        textInjectionDeps: TextInjectionDependencies? = nil
    ) {
        self.hidIdleProvider = hidIdleProvider ?? Self.localPhysicalHidIdleSeconds
        self.cacheHidIdleReads = cacheHidIdleReads ?? (hidIdleProvider == nil)
        self.textInjectionDeps = textInjectionDeps
        installWorkspacePidCacheObservers()
    }

    deinit {
        let tokens = stateLock.withLock { () -> [NSObjectProtocol] in
            let copy = workspaceObserverTokens
            workspaceObserverTokens.removeAll()
            return copy
        }
        let nc = NSWorkspace.shared.notificationCenter
        for token in tokens {
            nc.removeObserver(token)
        }
    }

    private func installWorkspacePidCacheObservers() {
        let nc = NSWorkspace.shared.notificationCenter
        let names: [NSNotification.Name] = [
            NSWorkspace.didLaunchApplicationNotification,
            NSWorkspace.didTerminateApplicationNotification,
        ]
        var tokens: [NSObjectProtocol] = []
        for name in names {
            let tok = nc.addObserver(forName: name, object: nil, queue: nil) { [weak self] note in
                guard let self else { return }
                let pid = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.processIdentifier
                self.invalidateCachedPid(pid)
            }
            tokens.append(tok)
        }
        stateLock.withLock {
            workspaceObserverTokens = tokens
        }
    }

    internal func invalidateCachedPid(_ pid: pid_t?) {
        stateLock.withLock {
            if let pid, pid > 0 {
                pidBundleIdCache.removeValue(forKey: pid)
                pidElectronCache.removeValue(forKey: pid)
            } else {
                pidBundleIdCache.removeAll(keepingCapacity: true)
            }
            cachedWindowList = nil
            cachedWindowListUptime = -1
        }
    }

    internal func cachedBundleId(forPid pid: pid_t) -> String {
        guard pid > 0 else { return "" }
        let (cached, testLookup): (String?, (@Sendable (pid_t) -> String)?) = stateLock.withLock {
            (pidBundleIdCache[pid], bundleIdLookupForTest)
        }
        if let cached {
            return cached
        }
        let resolved = testLookup?(pid) ?? (NSRunningApplication(processIdentifier: pid)?.bundleIdentifier ?? "")
        stateLock.withLock {
            if pidBundleIdCache.count >= Self.maxPidBundleIdCacheEntries {
                pidBundleIdCache.removeAll(keepingCapacity: true)
            }
            pidBundleIdCache[pid] = resolved
        }
        return resolved
    }

    /// Computes the minimum physical HID idle duration strictly across `physicalHidEventTypes`.
    ///
    /// **Hard kernel invariant**: NEVER query `kCGAnyInputEventType` (`UInt32.max`) or `.null` (`0`)
    /// on `.hidSystemState`. Live macOS WindowServer probes proved `kCGAnyInputEventType` resets to
    /// `0s` on Vela's own `.privateState`/`.cgSessionEventTap` synthetic input (while the 8 explicit
    /// `physicalHidEventTypes` remain untouched), causing false local-HID detection and tearing down
    /// paused Loopback RFB Curtain Mode (which makes macOS immediately re-lock the screen).
    public static func minimumPhysicalHidIdleSeconds(
        sampler: (CGEventType) -> TimeInterval
    ) -> TimeInterval {
        var minIdle: TimeInterval = .greatestFiniteMagnitude
        for eventType in physicalHidEventTypes {
            let idle = sampler(eventType)
            if idle >= 0 && idle < minIdle {
                minIdle = idle
            }
        }
        return minIdle
    }

    /// Computes kernel physical Mac HID idle time strictly across the 8 explicit
    /// `physicalHidEventTypes` on `.hidSystemState` (ignoring Vela's `.privateState` synthetic
    /// events per AGENTS.md Red Line #1). Hot-path calls are amortized by the 5ms TTL cache in
    /// `currentPhysicalHidIdleSeconds()`.
    public static func localPhysicalHidIdleSeconds() -> TimeInterval {
        minimumPhysicalHidIdleSeconds { eventType in
            CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: eventType)
        }
    }

    /// Pure threshold evaluation helper for HID idle samples.
    public static func isHidActive(idleSamples: [TimeInterval], thresholdSec: Double = 1.5) -> Bool {
        guard let minIdle = idleSamples.min() else { return false }
        return minIdle < thresholdSec
    }

    /// Returns current physical HID idle time in seconds (using test override when installed, or
    /// 5ms monotonic-clock cache over explicit `.hidSystemState` `physicalHidEventTypes` queries).
    public func currentPhysicalHidIdleSeconds() -> TimeInterval {
        if let override = hidIdleProviderOverrideForTest {
            return override()
        }
        guard cacheHidIdleReads else {
            return hidIdleProvider()
        }
        let now = currentUptime()
        let hit: TimeInterval? = stateLock.withLock {
            if cachedHidIdleUptime >= 0 && now >= cachedHidIdleUptime && (now - cachedHidIdleUptime) < Self.hidIdleCacheTtlSec {
                return cachedHidIdleValue
            }
            return nil
        }
        if let hit {
            return hit
        }
        let sampled = hidIdleProvider()
        stateLock.withLock {
            cachedHidIdleValue = sampled
            cachedHidIdleUptime = now
        }
        return sampled
    }

    /// Pure detector returning `true` when new physical Mac HID input occurred *after* `actionStartUptime`.
    /// Because kernel `.hidSystemState` idle time grows 1:1 with wall time when untouched and resets
    /// near `0` on any physical key/mouse/Esc event, `currentIdleSec < elapsed - toleranceSec`
    /// unambiguously distinguishes post-start user override from pre-start mouse nudges.
    public static func didPhysicalHidOccurSince(
        actionStartUptime: TimeInterval,
        nowUptime: TimeInterval,
        currentIdleSec: TimeInterval,
        toleranceSec: TimeInterval = 0.02
    ) -> Bool {
        let elapsed = nowUptime - actionStartUptime
        guard elapsed > toleranceSec else { return false }
        return currentIdleSec < (elapsed - toleranceSec)
    }

    /// Kernel-anchored HID idle telemetry: returns true when Mac physical keyboard/mouse/scroll/modifiers
    /// were used within `thresholdSec`.
    public func isMacPhysicalHidActive(thresholdSec: Double = 1.5) -> Bool {
        let idle = currentPhysicalHidIdleSeconds()
        return idle < thresholdSec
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

    private func postSyntheticKeyEvent(_ ev: CGEvent, targetPid: pid_t = 0, resetting: Bool = false) {
        let (cgInterceptor, summaryInterceptor) = stateLock.withLock {
            if !resetting { syntheticKeyboardUsed = true }
            return (syntheticCGEventInterceptorForTest, syntheticEventInterceptorForTest)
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
    private func postModifierFlagsSync(
        keycode: UInt16 = 0, flags: CGEventFlags, targetPid: pid_t = 0, resetting: Bool = false
    ) {
        guard let ev = CGEvent(
            keyboardEventSource: currentSyntheticEventSource(),
            virtualKey: CGKeyCode(keycode),
            keyDown: false
        ) else {
            return
        }
        ev.type = .flagsChanged
        ev.flags = flags
        postSyntheticKeyEvent(ev, targetPid: targetPid, resetting: resetting)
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
        lastSyntheticCursorWriteUptime = 0
        isStylusDown = false
        isStylusBarrelDown = false
        isStylusInProximity = false
        isStylusEraser = false
        isScrollGestureActive = false
        isScrollInMomentum = false
        let prevSource = syntheticEventSource
        let resetKeyboard = syntheticKeyboardUsed || !prevKeycodes.isEmpty
        syntheticKeyboardUsed = false
        if resetKeyboard || !prevButtons.isEmpty || wasStylusDown || wasStylusBarrel || wasInProximity {
            syntheticEventSource = CGEventSource(stateID: .privateState)
            _syntheticEventSourceGeneration &+= 1
        }
        stateLock.unlock()

        // Release held keyboard keys with empty flags: non-modifiers strictly before modifiers.
        if !prevKeycodes.isEmpty {
            let nonModifiers = prevKeycodes.filter { !Self.modifierKeycodes.contains($0) }.sorted()
            let modifiers = prevKeycodes.filter { Self.modifierKeycodes.contains($0) }.sorted()
            for code in nonModifiers + modifiers {
                if let ev = CGEvent(keyboardEventSource: prevSource, virtualKey: CGKeyCode(code), keyDown: false) {
                    ev.flags = []
                    postSyntheticKeyEvent(ev, resetting: true)
                }
            }
        }
        // Always flush after keyboard use, including completed shortcuts. An idle stop
        // must not send an unrelated global modifier event through WindowServer.
        if resetKeyboard {
            postModifierFlagsSync(keycode: 0, flags: [], resetting: true)
        }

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

    /// Pure single-source-of-truth resolver reconciling `cachedVirtualPos` against the live macOS
    /// system cursor (`CGEvent(source: nil)?.location`) that `CursorOverlayTracker` renders on clients.
    /// - During active `< syntheticCursorGraceSec` synthetic delta bursts: keeps `cachedVirtualPos` so
    ///   in-flight WindowServer IPC never swallows rapid touchpad deltas.
    /// - Once settled (`>= syntheticCursorGraceSec`), on display switch (`!displayBounds.contains(cachedVirtualPos)`),
    ///   or before any synthetic write: adopts `liveSystemCursor` whenever it lies inside `displayBounds`.
    public static func resolveEffectiveCursorPoint(
        cachedVirtualPos: CGPoint,
        liveSystemCursor: CGPoint?,
        displayBounds: CGRect,
        elapsedSinceSyntheticWriteSec: TimeInterval?
    ) -> CGPoint {
        let cachedInBounds = displayBounds.contains(cachedVirtualPos)
        if let live = liveSystemCursor, displayBounds.contains(live) {
            let syntheticFresh = cachedInBounds
                && elapsedSinceSyntheticWriteSec != nil
                && elapsedSinceSyntheticWriteSec! >= 0
                && elapsedSinceSyntheticWriteSec! < syntheticCursorGraceSec
            if !syntheticFresh {
                return live
            }
        }
        if cachedInBounds {
            return cachedVirtualPos
        }
        return CGPoint(x: displayBounds.midX, y: displayBounds.midY)
    }

    private func currentUptime() -> TimeInterval {
        let override: (@Sendable () -> TimeInterval)? = stateLock.withLock { uptimeProviderForTest }
        return override?() ?? ProcessInfo.processInfo.systemUptime
    }

    private func currentLiveCursorLocation() -> CGPoint? {
        let (provider, hasTestInterceptor): ((@Sendable () -> CGPoint?)?, Bool) = stateLock.withLock {
            (
                liveCursorLocationProviderForTest,
                syntheticCGEventInterceptorForTest != nil || syntheticEventInterceptorForTest != nil
            )
        }
        if let provider {
            return provider()
        }
        if hasTestInterceptor {
            return nil
        }
        return CGEvent(source: nil)?.location
    }

    @discardableResult
    public func movePointerAbsolute(xNorm: Double, yNorm: Double, displayBounds: CGRect) -> CGPoint? {
        // Do not move hardware cursor OR drift `virtualCursorPos` while Mac physical HID is active.
        guard !isMacPhysicalHidActive() else { return nil }
        let pt = mapNormalized(xNorm, yNorm, in: displayBounds)
        let nowUptime = currentUptime()
        stateLock.lock()
        let prev = virtualCursorPos
        virtualCursorPos = pt
        lastSyntheticCursorWriteUptime = nowUptime
        let pressed = primaryHeldMouseButtonLocked()
        let activeFlags = Self.modifierFlags(forPressedKeycodes: pressedKeycodes)
        let source = syntheticEventSource
        stateLock.unlock()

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
        return pt
    }

    @discardableResult
    public func movePointerDelta(dx: Double, dy: Double, displayBounds: CGRect) -> CGPoint? {
        // Never drift `virtualCursorPos` while Mac physical HID is active and suppressing CGEvent moves.
        guard !isMacPhysicalHidActive() else { return nil }
        let nowUptime = currentUptime()
        let needsLiveQuery: Bool = stateLock.withLock {
            let elapsed: TimeInterval? = (lastSyntheticCursorWriteUptime > 0 && nowUptime >= lastSyntheticCursorWriteUptime)
                ? (nowUptime - lastSyntheticCursorWriteUptime)
                : nil
            let syntheticFresh = displayBounds.contains(virtualCursorPos)
                && elapsed != nil
                && elapsed! >= 0
                && elapsed! < Self.syntheticCursorGraceSec
            return !syntheticFresh
        }
        let liveLoc = needsLiveQuery ? currentLiveCursorLocation() : nil
        stateLock.lock()
        let elapsedSinceSynthetic: TimeInterval? = (lastSyntheticCursorWriteUptime > 0 && nowUptime >= lastSyntheticCursorWriteUptime)
            ? (nowUptime - lastSyntheticCursorWriteUptime)
            : nil
        var pt = Self.resolveEffectiveCursorPoint(
            cachedVirtualPos: virtualCursorPos,
            liveSystemCursor: liveLoc,
            displayBounds: displayBounds,
            elapsedSinceSyntheticWriteSec: elapsedSinceSynthetic
        )
        let prev = pt
        pt.x = max(displayBounds.minX, min(displayBounds.maxX - 1, pt.x + dx))
        pt.y = max(displayBounds.minY, min(displayBounds.maxY - 1, pt.y + dy))
        virtualCursorPos = pt
        lastSyntheticCursorWriteUptime = nowUptime
        let pressed = primaryHeldMouseButtonLocked()
        let activeFlags = Self.modifierFlags(forPressedKeycodes: pressedKeycodes)
        let source = syntheticEventSource
        stateLock.unlock()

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
        return pt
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
        restoreFocusAfterBorrow: Bool = true,
        onAsyncSemanticResult: (@Sendable (_ succeeded: Bool) -> Void)? = nil
    ) -> PointerButtonDispatchResult {
        let pt: CGPoint
        var usedCachedFastPt = false
        var preClickLiveCursor: CGPoint?
        if useCurrentPos {
            let nowUptime = currentUptime()
            let cachedFastPt: CGPoint? = stateLock.withLock {
                let elapsed: TimeInterval? = (lastSyntheticCursorWriteUptime > 0 && nowUptime >= lastSyntheticCursorWriteUptime)
                    ? (nowUptime - lastSyntheticCursorWriteUptime)
                    : nil
                if displayBounds.contains(virtualCursorPos),
                   let elapsed,
                   elapsed >= 0,
                   elapsed < Self.syntheticCursorGraceSec {
                    return virtualCursorPos
                }
                return nil
            }
            if let cachedFastPt {
                pt = cachedFastPt
                usedCachedFastPt = true
            } else {
                let liveLoc = currentLiveCursorLocation()
                preClickLiveCursor = liveLoc
                pt = stateLock.withLock {
                    let elapsedSinceSynthetic: TimeInterval? = (lastSyntheticCursorWriteUptime > 0 && nowUptime >= lastSyntheticCursorWriteUptime)
                        ? (nowUptime - lastSyntheticCursorWriteUptime)
                        : nil
                    return Self.resolveEffectiveCursorPoint(
                        cachedVirtualPos: virtualCursorPos,
                        liveSystemCursor: liveLoc,
                        displayBounds: displayBounds,
                        elapsedSinceSyntheticWriteSec: elapsedSinceSynthetic
                    )
                }
            }
        } else {
            pt = mapNormalized(xNorm, yNorm, in: displayBounds)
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
        // Local macOS Vela Live voice actions pass `restoreFocusAfterBorrow: false` so click -> type retains focus.
        if forceBorrow && restoreFocusAfterBorrow && down {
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

        let nowUptime = currentUptime()
        let (source, activeFlags): (CGEventSource?, CGEventFlags) = stateLock.withLock {
            virtualCursorPos = pt
            lastSyntheticCursorWriteUptime = nowUptime
            return (syntheticEventSource, Self.modifierFlags(forPressedKeycodes: pressedKeycodes))
        }

        // Ensure macOS WindowServer & Chromium/AppKit hover/hit-test state is positioned at `pt`
        // before mouse-down (both for Direct Touch taps and Trackpad clicks after cursor drifted).
        if down {
            let needsWarp: Bool
            if !useCurrentPos {
                needsWarp = true
            } else if usedCachedFastPt {
                needsWarp = false
            } else if let liveLoc = preClickLiveCursor ?? currentLiveCursorLocation() {
                needsWarp = hypot(liveLoc.x - pt.x, liveLoc.y - pt.y) > 2.0
            } else {
                needsWarp = true
            }
            if needsWarp, let moveEv = CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left) {
                moveEv.flags = activeFlags
                postSyntheticMouseEvent(moveEv, button: .left)
            }
        }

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

        if forceBorrow && restoreFocusAfterBorrow && !down, let snap = consumeFocusBorrowSnapshot() {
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

    @discardableResult
    public func handleScroll(
        xNorm: Double,
        yNorm: Double,
        dx: Double,
        dy: Double,
        phase: VelaScrollPhase = .changed,
        displayBounds: CGRect,
        forceBorrow: Bool = false
    ) -> Bool {
        guard forceBorrow || !isMacPhysicalHidActive() else { return false }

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
            return false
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

        guard let scroll = Self.buildScrollCGEvent(source: source, spec: spec, activeFlags: activeFlags) else {
            return false
        }
        postSyntheticScrollEvent(scroll)
        return true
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
        if let override = spaceSwitcherOverrideForTest {
            return override(direction, displayID, displayBounds)
        }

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
        canUseAX: Bool,
        isElectronApp: Bool = false,
        secureInputActive: Bool = false
    ) -> TextInjectionRoute {
        // Under macOS Secure Event Input (`IsSecureEventInputEnabled()` / SecurityAgent / password fields):
        // NEVER touch `NSPasteboard.general` (`TransientClipboard` + `Cmd+V`) or `AXSelectedText`;
        // inject strictly via direct HID-tap `CGEvent` Unicode keystrokes so secrets never leak to pasteboard.
        if secureInputActive {
            return .cgEventUnicode(text: text)
        }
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
        // Electron/Chromium apps (including Orca) silently drop or ignore Tier-1 AXSelectedText
        // (even when returning .success) and multi-code-unit Tier-2 CGEventUnicode; route directly
        // to Tier-3 transient clipboard Cmd+V.
        if shouldPreferTransientClipboardPaste(text: text, bundleId: bundleId, isElectronApp: isElectronApp) {
            return .transientClipboardPaste(text: text)
        }
        if canUseAX && !shouldSkipAXTextInsert(bundleId: bundleId, isElectronApp: isElectronApp) && text.count <= 200 {
            return .axSelectedText(text: text)
        }
        if text.utf16.count <= 100 {
            return .cgEventUnicode(text: text)
        }
        return .transientClipboardPaste(text: text)
    }

    private func resolveIsElectronApp(pid: pid_t, bundleId: String) -> Bool {
        if Self.isElectronBundleId(bundleId) {
            return true
        }
        if let deps = textInjectionDepsOverrideForTest ?? textInjectionDeps,
           let hook = deps.isElectronBundle {
            return hook(pid, bundleId)
        }
        if !bundleId.isEmpty {
            if let cached = stateLock.withLock({ bundleElectronCache[bundleId] }) {
                return cached
            }
        } else if pid > 0 {
            if let cached = stateLock.withLock({ pidElectronCache[pid] }) {
                return cached
            }
        }
        guard pid > 0 else { return false }
        let detected = Self.isElectronAppBundle(at: NSRunningApplication(processIdentifier: pid)?.bundleURL)
        stateLock.withLock {
            if !bundleId.isEmpty {
                if bundleElectronCache.count >= Self.maxElectronCacheEntries {
                    bundleElectronCache.removeAll(keepingCapacity: true)
                }
                bundleElectronCache[bundleId] = detected
            } else {
                if pidElectronCache.count >= Self.maxElectronCacheEntries {
                    pidElectronCache.removeAll(keepingCapacity: true)
                }
                pidElectronCache[pid] = detected
            }
        }
        return detected
    }

    private func emitInputDiagnostic(level: String = "INFO", _ message: String) {
        if let deps = textInjectionDepsOverrideForTest ?? textInjectionDeps,
           let logger = deps.diagnosticLogger {
            logger(level, message)
            return
        }
        VelaDiagnosticLog.log("input", level: level, message)
    }

    private func runOnMainSync<T>(_ block: () -> T) -> T {
        if Thread.isMainThread {
            return block()
        }
        return DispatchQueue.main.sync(execute: block)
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
        if let deps = textInjectionDepsOverrideForTest ?? textInjectionDeps {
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
        forceBorrow: Bool = false,
        secureInputActive: Bool = false
    ) -> TextInjectionResult {
        guard !text.isEmpty else { return .ignoredEmpty }
        guard forceBorrow || !isMacPhysicalHidActive() else {
            emitInputDiagnostic(level: "WARN", "injectUnicodeText utf16=\(text.utf16.count) result=blockedByLocalHid phase=preflight")
            return .blockedByLocalHid
        }

        let hasTestDeps = (textInjectionDepsOverrideForTest ?? textInjectionDeps) != nil
        let effectiveSecureInput = secureInputActive || (!hasTestDeps && MacDesktopSystemProbe.isSecureEventInputEnabled())

        let initialFrontmost = currentFrontmostApp()
        let frontmostPid = initialFrontmost.pid
        let frontmostBundleId = initialFrontmost.bundleId

        // Fast-path during Secure Event Input / SecurityAgent prompts:
        // bypass AX queries and TransientClipboard completely, and inject directly via HID-tap
        // `CGEvent` keystrokes (`targetPid: 0`, never `postToPid`).
        if effectiveSecureInput {
            let planned = Self.planTextInjection(
                text: text,
                bundleId: frontmostBundleId,
                bracketedPasteIfMultiline: bracketedPasteIfMultiline,
                canUseAX: false,
                isElectronApp: false,
                secureInputActive: true
            )
            let posted = dispatchCGEventUnicode(text, targetPid: 0)
            let result: TextInjectionResult = posted ? .injected(planned) : .failed(reason: "cg_event_unicode_failed")
            let level = posted ? "INFO" : "WARN"
            emitInputDiagnostic(
                level: level,
                "injectUnicodeText tier=CGEventUnicode(securePrompt) utf16=\(text.utf16.count) result=\(Self.diagnosticResultCode(result))"
            )
            return result
        }

        // Query the actual focused AX element on the 80ms-fused serial queue so non-activating
        // LSUIElement floating panels (Spotlight, Raycast, Alfred) are identified by their
        // true focused PID rather than the underlying frontmostApplication.
        let axOutcome: AXPhaseOutcome = axQueue.sync {
            if let deps = textInjectionDepsOverrideForTest ?? textInjectionDeps {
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
                let effectivePid: pid_t = snap.focusedPid > 0 ? snap.focusedPid : frontmostPid
                let effectiveBundleId = !snap.focusedBundleId.isEmpty ? snap.focusedBundleId : frontmostBundleId
                let isElectron = resolveIsElectronApp(pid: effectivePid, bundleId: effectiveBundleId)
                let planned = Self.planTextInjection(
                    text: text,
                    bundleId: effectiveBundleId,
                    bracketedPasteIfMultiline: bracketedPasteIfMultiline,
                    canUseAX: snap.canUseAX,
                    isElectronApp: isElectron
                )

                if !forceBorrow {
                    if isMacPhysicalHidActive() {
                        return .blockedByLocalHid(bundleId: effectiveBundleId, isElectron: isElectron)
                    }
                    let postAxFrontmost = currentFrontmostApp()
                    if !Self.isTargetOwnershipPreserved(
                        initialFrontmostPid: frontmostPid,
                        currentFrontmostPid: postAxFrontmost.pid
                    ) {
                        return .abortedFocusChanged(bundleId: effectiveBundleId, isElectron: isElectron)
                    }
                }

                if case let .axSelectedText(payload) = planned,
                   let tryInsert = snap.tryAXInsert,
                   tryInsert(payload) {
                    return .insertedViaAX(route: planned, effectiveBundleId: effectiveBundleId, isElectron: isElectron)
                }

                return .needsFallback(focusedPid: snap.focusedPid, effectiveBundleId: effectiveBundleId, isElectron: isElectron, route: planned)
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
                            focusedBundleId = cachedBundleId(forPid: focusedPid)
                        }
                    }
                }
            }

            let effectivePid: pid_t = focusedPid > 0 ? focusedPid : frontmostPid
            let effectiveBundleId = !focusedBundleId.isEmpty ? focusedBundleId : frontmostBundleId
            let isElectron = resolveIsElectronApp(pid: effectivePid, bundleId: effectiveBundleId)
            var canUseAX = false
            if let el = focusedEl,
               !Self.isSelfProcessAXElement(el),
               !Self.shouldSkipAXTextInsert(bundleId: effectiveBundleId, isElectronApp: isElectron) {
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
                canUseAX: canUseAX,
                isElectronApp: isElectron
            )

            // Re-check local Mac physical HID & target ownership after AX IPC wait before mutating focus.
            if !forceBorrow {
                if isMacPhysicalHidActive() {
                    return .blockedByLocalHid(bundleId: effectiveBundleId, isElectron: isElectron)
                }
                let postAxFrontmost = currentFrontmostApp()
                if !Self.isTargetOwnershipPreserved(
                    initialFrontmostPid: frontmostPid,
                    currentFrontmostPid: postAxFrontmost.pid
                ) {
                    return .abortedFocusChanged(bundleId: effectiveBundleId, isElectron: isElectron)
                }
            }

            if case let .axSelectedText(payload) = planned,
               let el = focusedEl,
               !Self.isSelfProcessAXElement(el) {
                if AXUIElementSetAttributeValue(el, kAXSelectedTextAttribute as CFString, payload as CFTypeRef) == .success {
                    return .insertedViaAX(route: planned, effectiveBundleId: effectiveBundleId, isElectron: isElectron)
                }
            }

            return .needsFallback(focusedPid: focusedPid, effectiveBundleId: effectiveBundleId, isElectron: isElectron, route: planned)
        }

        switch axOutcome {
        case let .blockedByLocalHid(bundleId, isElectron):
            let logBundleId = bundleId.isEmpty ? "unknown" : bundleId
            emitInputDiagnostic(level: "WARN", "injectUnicodeText utf16=\(text.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) result=blockedByLocalHid phase=postAX")
            return .blockedByLocalHid
        case let .abortedFocusChanged(bundleId, isElectron):
            let logBundleId = bundleId.isEmpty ? "unknown" : bundleId
            emitInputDiagnostic(level: "WARN", "injectUnicodeText utf16=\(text.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) result=abortedFocusChanged phase=postAX")
            return .abortedFocusChanged
        case let .insertedViaAX(route, effectiveBundleId, isElectron):
            let logBundleId = effectiveBundleId.isEmpty ? "unknown" : effectiveBundleId
            emitInputDiagnostic("injectUnicodeText tier=AXSelectedText utf16=\(text.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) result=injected")
            return .injected(route)
        case let .needsFallback(focusedPid, effectiveBundleId, isElectron, route):
            let logBundleId = effectiveBundleId.isEmpty ? "unknown" : effectiveBundleId
            // Re-check HID & target ownership right before Tier 2 CGEvent or Tier 3 clipboard fallback
            // (covers elapsed time during AX query or a failed AXSelectedText write).
            if !forceBorrow {
                if isMacPhysicalHidActive() {
                    emitInputDiagnostic(level: "WARN", "injectUnicodeText utf16=\(text.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) result=blockedByLocalHid phase=preFallback")
                    return .blockedByLocalHid
                }
                let postAxFrontmost = currentFrontmostApp()
                if !Self.isTargetOwnershipPreserved(
                    initialFrontmostPid: frontmostPid,
                    currentFrontmostPid: postAxFrontmost.pid
                ) {
                    emitInputDiagnostic(level: "WARN", "injectUnicodeText utf16=\(text.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) result=abortedFocusChanged phase=preFallback")
                    return .abortedFocusChanged
                }
            }

            // Non-activating LSUIElement panels (Spotlight, Raycast, Alfred) have focusedPid != frontmostPid;
            // deliver CGEvents directly to that PID so keystrokes don't leak into the underlying app.
            let directTargetPid: pid_t = (focusedPid > 0 && focusedPid != frontmostPid) ? focusedPid : 0

            switch route {
            case let .transientClipboardPaste(payload):
                let pasteResult = dispatchTransientClipboardPaste(
                    payload,
                    targetPid: directTargetPid,
                    forceBorrow: forceBorrow,
                    expectedFrontmostPid: frontmostPid
                )
                let level = pasteResult.didInject ? "INFO" : "WARN"
                emitInputDiagnostic(
                    level: level,
                    "injectUnicodeText tier=TransientClipboard utf16=\(payload.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) targetPid=\(directTargetPid) result=\(Self.diagnosticResultCode(pasteResult))"
                )
                return pasteResult
            case let .cgEventUnicode(payload):
                let posted = dispatchCGEventUnicode(payload, targetPid: directTargetPid)
                let result: TextInjectionResult = posted ? .injected(.cgEventUnicode(text: payload)) : .failed(reason: "cg_event_unicode_failed")
                let level = posted ? "INFO" : "WARN"
                emitInputDiagnostic(
                    level: level,
                    "injectUnicodeText tier=CGEventUnicode utf16=\(payload.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) targetPid=\(directTargetPid) result=\(Self.diagnosticResultCode(result))"
                )
                return result
            case let .axSelectedText(payload):
                // AX set failed after planning; fall back to Tier 2 or Tier 3 cleanly.
                if payload.utf16.count <= 100 {
                    let posted = dispatchCGEventUnicode(payload, targetPid: directTargetPid)
                    let result: TextInjectionResult = posted ? .injected(.cgEventUnicode(text: payload)) : .failed(reason: "cg_event_unicode_failed")
                    let level = posted ? "INFO" : "WARN"
                    emitInputDiagnostic(
                        level: level,
                        "injectUnicodeText tier=CGEventUnicode(fallback) utf16=\(payload.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) targetPid=\(directTargetPid) result=\(Self.diagnosticResultCode(result))"
                    )
                    return result
                } else {
                    let pasteResult = dispatchTransientClipboardPaste(
                        payload,
                        targetPid: directTargetPid,
                        forceBorrow: forceBorrow,
                        expectedFrontmostPid: frontmostPid
                    )
                    let level = pasteResult.didInject ? "INFO" : "WARN"
                    emitInputDiagnostic(
                        level: level,
                        "injectUnicodeText tier=TransientClipboard(fallback) utf16=\(payload.utf16.count) bundleId=\(logBundleId) electron=\(isElectron) targetPid=\(directTargetPid) result=\(Self.diagnosticResultCode(pasteResult))"
                    )
                    return pasteResult
                }
            }
        }
    }

    private static func diagnosticResultCode(_ result: TextInjectionResult) -> String {
        switch result {
        case .injected: return "injected"
        case .blockedByLocalHid: return "blockedByLocalHid"
        case .abortedFocusChanged: return "abortedFocusChanged"
        case .ignoredEmpty: return "ignoredEmpty"
        case let .failed(reason): return "failed:\(reason)"
        }
    }

    private func dispatchCGEventUnicode(_ text: String, targetPid: pid_t) -> Bool {
        if let deps = textInjectionDepsOverrideForTest ?? textInjectionDeps {
            return deps.dispatchCGEventUnicode(text, targetPid)
        }
        return postUnicodeCGEvents(text, targetPid: targetPid)
    }

    private func dispatchTransientClipboardPaste(
        _ text: String,
        targetPid: pid_t,
        forceBorrow: Bool,
        expectedFrontmostPid: pid_t
    ) -> TextInjectionResult {
        if let deps = textInjectionDepsOverrideForTest ?? textInjectionDeps {
            return deps.dispatchTransientClipboardPaste(text, targetPid, forceBorrow, expectedFrontmostPid)
        }
        return pasteWithTransientClipboard(
            text,
            targetPid: targetPid,
            forceBorrow: forceBorrow,
            expectedFrontmostPid: expectedFrontmostPid
        )
    }

    private func postUnicodeCGEvents(_ text: String, targetPid: pid_t = 0) -> Bool {
        let chunks = Self.chunkUTF16CodeUnits(text, maxUnits: 20)
        let source = stateLock.withLock {
            syntheticKeyboardUsed = true
            return syntheticEventSource
        }
        for chunk in chunks {
            var sliceDown = chunk
            var sliceUp = chunk
            guard let down = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: true),
                  let up = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: false) else {
                return false
            }
            // Explicitly clear modifier flags so stale Command/Option from shortcuts (e.g. Cmd+Space) never stick.
            down.flags = []
            up.flags = []
            down.keyboardSetUnicodeString(stringLength: sliceDown.count, unicodeString: &sliceDown)
            // Mirror the UTF-16 payload onto keyUp so receivers that inspect keyUp stay balanced.
            up.keyboardSetUnicodeString(stringLength: sliceUp.count, unicodeString: &sliceUp)
            if targetPid > 0 {
                down.postToPid(targetPid)
                up.postToPid(targetPid)
            } else {
                down.post(tap: .cgSessionEventTap)
                up.post(tap: .cgSessionEventTap)
            }
        }
        return true
    }

    private static func writePasteboardItems(
        _ items: [[NSPasteboard.PasteboardType: Data]],
        to pb: NSPasteboard
    ) {
        pb.clearContents()
        let restoredItems: [NSPasteboardItem] = items.compactMap { dict in
            guard !dict.isEmpty else { return nil }
            let item = NSPasteboardItem()
            for (t, d) in dict { item.setData(d, forType: t) }
            return item
        }
        if !restoredItems.isEmpty {
            pb.writeObjects(restoredItems)
        }
    }

    private func pasteWithTransientClipboard(
        _ text: String,
        targetPid: pid_t = 0,
        forceBorrow: Bool = false,
        expectedFrontmostPid: pid_t = 0
    ) -> TextInjectionResult {
        runOnMainSync {
            if !forceBorrow {
                if self.isMacPhysicalHidActive() {
                    return .blockedByLocalHid
                }
                let liveFrontPid = self.currentFrontmostApp().pid
                if !Self.isTargetOwnershipPreserved(
                    initialFrontmostPid: expectedFrontmostPid,
                    currentFrontmostPid: liveFrontPid
                ) {
                    return .abortedFocusChanged
                }
            }
            let pb = NSPasteboard.general
            let token = self.transientClipboard.beginPaste(
                currentChangeCount: pb.changeCount,
                readItems: {
                    (pb.pasteboardItems ?? []).map { item in
                        var dict: [NSPasteboard.PasteboardType: Data] = [:]
                        for t in item.types {
                            if let d = item.data(forType: t) { dict[t] = d }
                        }
                        return dict
                    }
                },
                writeTransient: {
                    pb.clearContents()
                    pb.setString(text, forType: .string)
                    // Mark transient so clipboard history managers & ClipboardSyncManager ignore this transfer.
                    pb.setData(Data(), forType: NSPasteboard.PasteboardType("org.nspasteboard.TransientType"))
                    return pb.changeCount
                }
            )

            // Synthesize Cmd+V (keycode 9 = 'v') and immediately sync modifier flags back to held state.
            let source = self.currentSyntheticEventSource()
            guard let down = CGEvent(keyboardEventSource: source, virtualKey: 9, keyDown: true),
                  let up = CGEvent(keyboardEventSource: source, virtualKey: 9, keyDown: false) else {
                let immediate = self.transientClipboard.takeItemsForRestore(
                    generation: token.generation,
                    expectedChangeCount: token.expectedChangeCount,
                    currentChangeCount: pb.changeCount
                )
                if immediate.shouldRestore {
                    Self.writePasteboardItems(immediate.items, to: pb)
                }
                return .failed(reason: "cmd_v_event_failed")
            }
            down.flags = .maskCommand
            up.flags = .maskCommand
            self.postSyntheticKeyEvent(down, targetPid: targetPid)
            self.postSyntheticKeyEvent(up, targetPid: targetPid)
            self.postModifierFlagsSync(keycode: 0, flags: self.activeSyntheticModifierFlags(), targetPid: targetPid)

            // Restore original clipboard after Electron/Chromium finishes reading the pasteboard,
            // strictly when no newer transient paste superseded this token and no external copy happened.
            let restoreWork = DispatchWorkItem { [weak self] in
                guard let self else { return }
                let decision = self.transientClipboard.takeItemsForRestore(
                    generation: token.generation,
                    expectedChangeCount: token.expectedChangeCount,
                    currentChangeCount: pb.changeCount
                )
                guard decision.shouldRestore else {
                    self.emitInputDiagnostic("transientClipboard restore=skipped")
                    return
                }
                Self.writePasteboardItems(decision.items, to: pb)
            }
            self.transientClipboard.registerRestoreWorkItem(restoreWork, for: token.generation)
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.transientClipboardRestoreDelaySec, execute: restoreWork)
            return .injected(.transientClipboardPaste(text: text))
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
            guard let self else {
                completion(false)
                return
            }
            if let override = self.semanticPressOverrideForTest {
                completion(override(pt))
                return
            }
            guard AXIsProcessTrusted() else {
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
    /// Accepts `AXGroup` only when explicitly marked `AXEditable == true` or exposing settable
    /// `kAXSelectedTextAttribute` (never `AXInsertionPointLineNumber`, which Chromium sets on
    /// read-only wrapper groups). `AXStaticText` / `AXWebArea` stay non-editable unless `AXEditable == true`.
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
        if role == "AXGroup" {
            return isSelectedTextSettable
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

    /// Pure testable gate determining whether an app's AX tree is opaque (e.g. Electron/Chromium apps
    /// like Antigravity, VS Code, Chrome, Codex, Slack, or Qt WebViews where DOM AX is lazily off)
    /// so Vela can enable session-scoped, on-demand `AXManualAccessibility = true` for that clicked PID
    /// (released on disconnect/stop) and read true DOM editability instead of guessing from I-Beam cursors.
    public static func shouldEnableSessionManualAX(
        clickPoint: CGPoint,
        windowBounds: CGRect,
        focusedPid: pid_t,
        hitPid: pid_t,
        focusedRole: String,
        focusedIsEditable: Bool,
        directHitRole: String,
        directHitHasChildren: Bool,
        alreadyAttempted: Bool
    ) -> Bool {
        if alreadyAttempted {
            return false
        }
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
        // AXOutline, AXList, AXButton), the app's AX tree is already live.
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

    /// Pure testable guard preventing full-page `AXWebArea` / `AXWindow` containers or read-only
    /// leaves from falsely classifying descendants as editable when resolving `AXEditableAncestor`
    /// or walking up from a hit-tested leaf element.
    public static func shouldAcceptEditableAncestor(
        role: String,
        isAXEditable: Bool,
        isSelectedTextSettable: Bool = false
    ) -> Bool {
        if editableAXRoles.contains(role) {
            return true
        }
        if role == "AXWebArea" || role == "AXWindow" || role == "AXApplication"
            || role == "AXStaticText" || role == "AXButton" || role == "AXLink" {
            return false
        }
        return isAXEditable || (role == "AXGroup" && isSelectedTextSettable)
    }

    /// Pure testable decision for falling back from `AXUIElementCreateSystemWide()` to
    /// `AXUIElementCreateApplication(hitPid)` when system-wide focus IPC fails or lags behind a click.
    public static func shouldFallbackToAppFocusedAX(
        sysFocusedPid: pid_t,
        hitPid: pid_t
    ) -> Bool {
        hitPid > 0 && sysFocusedPid != hitPid
    }

    /// Pure testable bounded-retry gate for Electron/Chromium click-to-focus and async
    /// `AXManualAccessibility` tree activation lag. Strictly refuses to retry concrete
    /// non-editable controls (`AXButton`, `AXLink`, `AXStaticText`, etc.).
    public static func shouldRetryEditableFocusProbe(
        focusedPid: pid_t,
        hitPid: pid_t,
        focusedRole: String,
        focusedIsEditable: Bool,
        directHitRole: String,
        directHitIsEditable: Bool,
        directHitHasChildren: Bool,
        attempt: Int,
        maxRetries: Int
    ) -> Bool {
        guard attempt < maxRetries, !directHitIsEditable else { return false }
        if focusedPid == hitPid && focusedIsEditable { return false }
        // Concrete non-editable leaf/control hit -> already live, never retry.
        if !directHitRole.isEmpty && !opaqueContainerAXRoles.contains(directHitRole) {
            return false
        }
        // App focus has not settled onto the clicked window yet.
        if focusedPid != hitPid {
            return true
        }
        // Chromium/Electron tree is still populating after enabling AXManualAccessibility.
        if opaqueContainerAXRoles.contains(directHitRole) && !directHitHasChildren {
            return true
        }
        // Focused element is still an opaque wrapper while hit landed on nothing/opaque stub.
        return opaqueContainerAXRoles.contains(focusedRole)
    }

    /// Resets `AXManualAccessibility = false` for every PID enabled during the active remote session.
    /// Safe to invoke from any thread (dispatches actual AX IPC onto `axQueue` with 80ms timeout).
    public func releaseSessionManualAccessibility() {
        let pidsToRelease: [pid_t] = stateLock.withLock {
            let pids = Array(sessionManualAXPids)
            sessionManualAXPids.removeAll()
            manualAXAttemptedPids.removeAll()
            return pids
        }
        guard !pidsToRelease.isEmpty else { return }
        axQueue.async {
            var released = 0
            for pid in pidsToRelease {
                guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else { continue }
                let appEl = AXUIElementCreateApplication(pid)
                AXUIElementSetMessagingTimeout(appEl, 0.08)
                if AXUIElementSetAttributeValue(appEl, "AXManualAccessibility" as CFString, kCFBooleanFalse) == .success {
                    released += 1
                }
            }
            VelaDiagnosticLog.log("ax", "Released session-scoped AXManualAccessibility for \(released)/\(pidsToRelease.count) pid(s)")
        }
    }

    private func isManualAXAlreadyAttempted(pid: pid_t) -> Bool {
        stateLock.withLock { manualAXAttemptedPids.contains(pid) }
    }

    private func markSessionManualAXEnabled(pid: pid_t) {
        stateLock.withLock {
            manualAXAttemptedPids.insert(pid)
            sessionManualAXPids.insert(pid)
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

    private func cachedOnScreenWindowList() -> [[String: Any]]? {
        let now = currentUptime()
        let (cached, testProvider): ([[String: Any]]?, (@Sendable () -> [[String: Any]]?)?) = stateLock.withLock {
            let list: [[String: Any]]?
            if let existing = cachedWindowList,
               cachedWindowListUptime >= 0,
               now >= cachedWindowListUptime,
               (now - cachedWindowListUptime) < Self.windowListCacheTtlSec {
                list = existing
            } else {
                list = nil
            }
            return (list, windowListProviderForTest)
        }
        if let cached {
            return cached
        }
        let fetched: [[String: Any]]?
        if let testProvider {
            fetched = testProvider()
        } else {
            fetched = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]
        }
        if let fetched {
            stateLock.withLock {
                cachedWindowList = fetched
                cachedWindowListUptime = now
            }
        }
        return fetched
    }

    internal func hitTestWindowOwner(at pt: CGPoint) -> (pid: pid_t, bounds: CGRect)? {
        guard let list = cachedOnScreenWindowList() else {
            return nil
        }
        guard let owner = Self.findWindowOwner(at: pt, in: list, bundleIdForPid: { self.cachedBundleId(forPid: $0) }) else {
            return nil
        }
        if Self.shouldSkipSelfProcessAX(targetPid: owner.pid) {
            return nil
        }
        return owner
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

    internal func windowOwnerPidAtPoint(_ pt: CGPoint) -> pid_t? {
        guard let list = cachedOnScreenWindowList() else {
            return nil
        }
        return Self.topmostWindowOwnerPid(at: pt, in: list) { pid in
            self.cachedBundleId(forPid: pid)
        }
    }

    private func queryElementEditability(_ el: AXUIElement) -> (role: String, isEditable: Bool, isAXEditable: Bool, isSelectedTextSettable: Bool, rect: CGRect?) {
        guard !Self.isSelfProcessAXElement(el) else { return ("", false, false, false, nil) }
        AXUIElementSetMessagingTimeout(el, 0.08)

        var roleRef: CFTypeRef?
        let role = (AXUIElementCopyAttributeValue(el, kAXRoleAttribute as CFString, &roleRef) == .success ? (roleRef as? String) : nil) ?? ""

        var editableFlag = false
        var editableRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, "AXEditable" as CFString, &editableRef) == .success,
           let flag = editableRef as? Bool {
            editableFlag = flag
        }

        // Probe `kAXSelectedTextAttribute` settability for `AXGroup` too so Chromium/Electron
        // contenteditable editors (where `AXEditable` may return kAXErrorNoValue) are detected
        // without relying on `AXInsertionPointLineNumber` (which read-only groups also expose).
        var selectedSettable = DarwinBoolean(false)
        if !Self.editableAXRoles.contains(role) && !editableFlag && (role == "AXGroup" || !Self.nonEditableAXRoles.contains(role)) {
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
        return (role, isEditable, editableFlag, selectedSettable.boolValue, elRect)
    }

    /// Queries a hit-tested element, checks Chromium/Electron's native `AXEditableAncestor`,
    /// and walks up at most 6 `kAXParentAttribute` hops so clicks inside nested ProseMirror/Lexical/
    /// contenteditable editors are recognized as editable without ever misclassifying read-only
    /// paragraphs or full-page containers.
    private func queryHitElementAndEditableAncestor(
        _ el: AXUIElement
    ) -> (role: String, isEditable: Bool, rect: CGRect?, hasChildren: Bool) {
        let direct = queryElementEditability(el)
        if direct.isEditable {
            return (direct.role, true, direct.rect, true)
        }
        // Prefer Chromium/Electron's native `AXEditableAncestor` pointer when present.
        var edAncRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(el, "AXEditableAncestor" as CFString, &edAncRef) == .success,
           let edAnc = Self.safeAXUIElement(from: edAncRef),
           !Self.isSelfProcessAXElement(edAnc) {
            let ancInfo = queryElementEditability(edAnc)
            if Self.shouldAcceptEditableAncestor(
                role: ancInfo.role,
                isAXEditable: ancInfo.isAXEditable,
                isSelectedTextSettable: ancInfo.isSelectedTextSettable
            ) {
                return (ancInfo.role, true, ancInfo.rect, true)
            }
        }
        var directHasChildren = false
        if Self.opaqueContainerAXRoles.contains(direct.role) {
            var childrenRef: CFTypeRef?
            if AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &childrenRef) == .success,
               let children = childrenRef as? [AXUIElement],
               !children.isEmpty {
                directHasChildren = true
            }
        }
        // Only walk ancestors when the direct hit is a live DOM leaf/node (never on empty opaque stubs).
        if !Self.opaqueContainerAXRoles.contains(direct.role) || directHasChildren {
            var current = el
            for _ in 0..<6 {
                var parentRef: CFTypeRef?
                guard AXUIElementCopyAttributeValue(current, kAXParentAttribute as CFString, &parentRef) == .success,
                      let parent = Self.safeAXUIElement(from: parentRef),
                      !Self.isSelfProcessAXElement(parent) else {
                    break
                }
                let pInfo = queryElementEditability(parent)
                if Self.shouldAcceptEditableAncestor(
                    role: pInfo.role,
                    isAXEditable: pInfo.isAXEditable,
                    isSelectedTextSettable: pInfo.isSelectedTextSettable
                ) {
                    return (pInfo.role, true, pInfo.rect, true)
                }
                if pInfo.role == "AXWindow" || pInfo.role == "AXApplication" || pInfo.role == "AXScrollArea" || pInfo.role == "AXWebArea" {
                    break
                }
                current = parent
            }
        }
        return (direct.role, false, direct.rect, directHasChildren)
    }

    private struct EditableFocusProbeSnapshot {
        let focusedPid: pid_t
        let focusedRole: String
        let focusedIsEditable: Bool
        let directHitRole: String
        let directHitIsEditable: Bool
        let directHitHasChildren: Bool
    }

    private enum EditableFocusProbeOutcome {
        case resolved(editable: Bool, yNorm: Double, snapshot: EditableFocusProbeSnapshot)
        case needsManualAXEnable(pid: pid_t, snapshot: EditableFocusProbeSnapshot)
    }

    private func evaluateEditableFocusSyncOnAxQueue(
        clickPoint: CGPoint,
        clampedFallback: Double,
        displayBounds: CGRect,
        hitPid: pid_t,
        hitBundleId: String,
        windowBounds: CGRect,
        frontmostPid: pid_t
    ) -> EditableFocusProbeOutcome {
        // Query currently focused AX element (80ms fused), skipping system-wide AX IPC
        // when VelaHost itself is frontmost so HIServices never dispatches AppKit off-main.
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

        // Fall back to querying the clicked app's own `kAXFocusedUIElementAttribute` when
        // system-wide AX fails (e.g. kAXErrorCannotComplete) or lags behind frontmost transition.
        if Self.shouldFallbackToAppFocusedAX(sysFocusedPid: focusedPid, hitPid: hitPid) && !Self.shouldSkipSelfProcessAX(targetPid: hitPid) {
            let appEl = AXUIElementCreateApplication(hitPid)
            AXUIElementSetMessagingTimeout(appEl, 0.08)
            var appFocRef: CFTypeRef?
            if AXUIElementCopyAttributeValue(appEl, kAXFocusedUIElementAttribute as CFString, &appFocRef) == .success,
               let el = Self.safeAXUIElement(from: appFocRef),
               !Self.isSelfProcessAXElement(el) {
                var appFocPid: pid_t = 0
                AXUIElementGetPid(el, &appFocPid)
                if appFocPid == hitPid {
                    focusedPid = appFocPid
                    AXUIElementSetMessagingTimeout(el, 0.08)
                    let info = self.queryElementEditability(el)
                    focusedRole = info.role
                    focusedIsEditable = info.isEditable
                    focusedRect = info.rect
                }
            }
        }

        // Direct O(1) AX hit-test at clickPoint (+ native `AXEditableAncestor` & bounded <=6-hop check).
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
                let info = self.queryHitElementAndEditableAncestor(hitEl)
                directHitRole = info.role
                directHitIsEditable = info.isEditable
                directHitRect = info.rect
                directHitHasChildren = info.hasChildren
            }
        }

        let snap = EditableFocusProbeSnapshot(
            focusedPid: focusedPid,
            focusedRole: focusedRole,
            focusedIsEditable: focusedIsEditable,
            directHitRole: directHitRole,
            directHitIsEditable: directHitIsEditable,
            directHitHasChildren: directHitHasChildren
        )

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
            if Self.shouldEnableSessionManualAX(
                clickPoint: clickPoint,
                windowBounds: windowBounds,
                focusedPid: focusedPid,
                hitPid: hitPid,
                focusedRole: focusedRole,
                focusedIsEditable: focusedIsEditable,
                directHitRole: directHitRole,
                directHitHasChildren: directHitHasChildren,
                alreadyAttempted: self.isManualAXAlreadyAttempted(pid: hitPid)
            ) {
                return .needsManualAXEnable(pid: hitPid, snapshot: snap)
            }
            return .resolved(editable: false, yNorm: clampedFallback, snapshot: snap)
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
        return .resolved(editable: true, yNorm: resolvedY, snapshot: snap)
    }

    private func logFocusProbeOutcome(
        bundleId: String,
        hitPid: pid_t,
        editable: Bool,
        yNorm: Double,
        snapshot: EditableFocusProbeSnapshot,
        manualAXEnabled: Bool,
        attempt: Int
    ) {
        let safeBundle = bundleId.isEmpty ? "unknown" : bundleId
        let fRole = snapshot.focusedRole.isEmpty ? "none" : snapshot.focusedRole
        let hRole = snapshot.directHitRole.isEmpty ? "none" : snapshot.directHitRole
        VelaDiagnosticLog.log(
            "ax",
            "focusProbe bundle=\(safeBundle) pid=\(hitPid) focusedPid=\(snapshot.focusedPid) focusedRole=\(fRole) hitRole=\(hRole) focusedEd=\(snapshot.focusedIsEditable) hitEd=\(snapshot.directHitIsEditable) manualAX=\(manualAXEnabled) attempt=\(attempt) editable=\(editable) y=\(String(format: "%.3f", yNorm))"
        )
    }

    private func runBoundedFocusRetriesOnAxQueue(
        delaysMs: [Int],
        attemptIndex: Int,
        clickPoint: CGPoint,
        clampedFallback: Double,
        displayBounds: CGRect,
        hitPid: pid_t,
        hitBundleId: String,
        windowBounds: CGRect,
        initialFrontmostPid: pid_t,
        manualAXEnabled: Bool,
        completion: @escaping @Sendable (_ editable: Bool, _ yNorm: Double) -> Void
    ) {
        guard attemptIndex < delaysMs.count else { return }
        let delay = delaysMs[attemptIndex]
        axQueue.asyncAfter(deadline: .now() + .milliseconds(delay)) { [weak self] in
            guard let self else {
                completion(false, clampedFallback)
                return
            }
            let latestFrontmostPid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? initialFrontmostPid
            let outcome = self.evaluateEditableFocusSyncOnAxQueue(
                clickPoint: clickPoint,
                clampedFallback: clampedFallback,
                displayBounds: displayBounds,
                hitPid: hitPid,
                hitBundleId: hitBundleId,
                windowBounds: windowBounds,
                frontmostPid: latestFrontmostPid
            )
            let attemptNumber = attemptIndex + 1
            switch outcome {
            case let .resolved(editable, yNorm, snap):
                if !editable && Self.shouldRetryEditableFocusProbe(
                    focusedPid: snap.focusedPid,
                    hitPid: hitPid,
                    focusedRole: snap.focusedRole,
                    focusedIsEditable: snap.focusedIsEditable,
                    directHitRole: snap.directHitRole,
                    directHitIsEditable: snap.directHitIsEditable,
                    directHitHasChildren: snap.directHitHasChildren,
                    attempt: attemptIndex,
                    maxRetries: delaysMs.count - 1
                ) {
                    self.runBoundedFocusRetriesOnAxQueue(
                        delaysMs: delaysMs,
                        attemptIndex: attemptIndex + 1,
                        clickPoint: clickPoint,
                        clampedFallback: clampedFallback,
                        displayBounds: displayBounds,
                        hitPid: hitPid,
                        hitBundleId: hitBundleId,
                        windowBounds: windowBounds,
                        initialFrontmostPid: latestFrontmostPid,
                        manualAXEnabled: manualAXEnabled,
                        completion: completion
                    )
                    return
                }
                self.logFocusProbeOutcome(
                    bundleId: hitBundleId,
                    hitPid: hitPid,
                    editable: editable,
                    yNorm: yNorm,
                    snapshot: snap,
                    manualAXEnabled: manualAXEnabled,
                    attempt: attemptNumber
                )
                completion(editable, yNorm)
            case let .needsManualAXEnable(_, snap):
                self.logFocusProbeOutcome(
                    bundleId: hitBundleId,
                    hitPid: hitPid,
                    editable: false,
                    yNorm: clampedFallback,
                    snapshot: snap,
                    manualAXEnabled: manualAXEnabled,
                    attempt: attemptNumber
                )
                completion(false, clampedFallback)
            }
        }
    }

    /// On-demand 80ms-fused AX check run after a left tap (never after a drag) to determine whether
    /// the user specifically tapped an editable text box or terminal body on `displayBounds`.
    /// When an opaque Electron/Chromium app has DOM AX turned off, enables session-scoped
    /// `AXManualAccessibility = true` for that PID (reset to `false` on disconnect/stop) and performs
    /// bounded re-probes against the real AX tree — zero blind I-Beam cursor guessing.
    public func detectEditableFocusAfterClick(
        clickPoint: CGPoint,
        fallbackYNorm: Double,
        displayBounds: CGRect,
        completion: @escaping @Sendable (_ editable: Bool, _ yNorm: Double) -> Void
    ) {
        let clampedFallback = max(0.0, min(1.0, fallbackYNorm))
        axQueue.async { [weak self] in
            guard let self else {
                completion(false, clampedFallback)
                return
            }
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

            let outcome = self.evaluateEditableFocusSyncOnAxQueue(
                clickPoint: clickPoint,
                clampedFallback: clampedFallback,
                displayBounds: displayBounds,
                hitPid: hitPid,
                hitBundleId: hitBundleId,
                windowBounds: windowBounds,
                frontmostPid: frontmostPid
            )
            switch outcome {
            case let .resolved(editable, yNorm, snap):
                if !editable && Self.shouldRetryEditableFocusProbe(
                    focusedPid: snap.focusedPid,
                    hitPid: hitPid,
                    focusedRole: snap.focusedRole,
                    focusedIsEditable: snap.focusedIsEditable,
                    directHitRole: snap.directHitRole,
                    directHitIsEditable: snap.directHitIsEditable,
                    directHitHasChildren: snap.directHitHasChildren,
                    attempt: 0,
                    maxRetries: 1
                ) {
                    self.runBoundedFocusRetriesOnAxQueue(
                        delaysMs: [160],
                        attemptIndex: 0,
                        clickPoint: clickPoint,
                        clampedFallback: clampedFallback,
                        displayBounds: displayBounds,
                        hitPid: hitPid,
                        hitBundleId: hitBundleId,
                        windowBounds: windowBounds,
                        initialFrontmostPid: frontmostPid,
                        manualAXEnabled: false,
                        completion: completion
                    )
                    return
                }
                self.logFocusProbeOutcome(
                    bundleId: hitBundleId,
                    hitPid: hitPid,
                    editable: editable,
                    yNorm: yNorm,
                    snapshot: snap,
                    manualAXEnabled: false,
                    attempt: 0
                )
                completion(editable, yNorm)
            case let .needsManualAXEnable(pid, _):
                self.markSessionManualAXEnabled(pid: pid)
                let appEl = AXUIElementCreateApplication(pid)
                AXUIElementSetMessagingTimeout(appEl, 0.08)
                let setErr = AXUIElementSetAttributeValue(appEl, "AXManualAccessibility" as CFString, kCFBooleanTrue)
                VelaDiagnosticLog.log("ax", "Enabled session-scoped AXManualAccessibility for pid=\(pid) bundle=\(hitBundleId) err=\(setErr.rawValue)")
                guard setErr == .success else {
                    completion(false, clampedFallback)
                    return
                }
                self.runBoundedFocusRetriesOnAxQueue(
                    delaysMs: [180, 320],
                    attemptIndex: 0,
                    clickPoint: clickPoint,
                    clampedFallback: clampedFallback,
                    displayBounds: displayBounds,
                    hitPid: hitPid,
                    hitBundleId: hitBundleId,
                    windowBounds: windowBounds,
                    initialFrontmostPid: frontmostPid,
                    manualAXEnabled: true,
                    completion: completion
                )
            }
        }
    }

    /// Returns the current cursor's point inside `displayBounds`, reconciling against the live macOS
    /// cursor when settled so touchpads, HUD immunity, and FocusRequiredNotice share one source of truth.
    public func currentVirtualCursorPoint(in displayBounds: CGRect) -> CGPoint {
        let liveLoc = currentLiveCursorLocation()
        let nowUptime = currentUptime()
        return stateLock.withLock {
            let elapsedSinceSynthetic: TimeInterval? = (lastSyntheticCursorWriteUptime > 0 && nowUptime >= lastSyntheticCursorWriteUptime)
                ? (nowUptime - lastSyntheticCursorWriteUptime)
                : nil
            return Self.resolveEffectiveCursorPoint(
                cachedVirtualPos: virtualCursorPos,
                liveSystemCursor: liveLoc,
                displayBounds: displayBounds,
                elapsedSinceSyntheticWriteSec: elapsedSinceSynthetic
            )
        }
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
        let pt = currentVirtualCursorPoint(in: displayBounds)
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
            let subrole = copyStr(kAXSubroleAttribute)
            let title = copyStr(kAXTitleAttribute)
            // Hard OS-boundary security invariant: never read value attributes from secure password fields.
            if AxTreeSnapshotEngine.isSecureElement(role: role, subrole: subrole) {
                completion(role, title, "", [])
                return
            }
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

    /// Pure display metadata descriptor used by generalized cross-display spatial window orchestration.
    public struct VelaDisplayDescriptor: Sendable, Equatable {
        public let displayId: String
        public let cgDisplayID: CGDirectDisplayID
        public let name: String
        public let bounds: CGRect
        public let isPrimary: Bool
        public let isVirtual: Bool

        public init(
            displayId: String,
            cgDisplayID: CGDirectDisplayID,
            name: String,
            bounds: CGRect,
            isPrimary: Bool,
            isVirtual: Bool
        ) {
            self.displayId = displayId
            self.cgDisplayID = cgDisplayID
            self.name = name
            self.bounds = bounds
            self.isPrimary = isPrimary
            self.isVirtual = isVirtual
        }
    }

    private static let appAliasTable: [(key: String, aliases: [String], avoidTerms: [String])] = [
        ("wechat", ["wechat", "微信", "xinwechat", "com.tencent.xinwechat"], []),
        ("微信", ["wechat", "微信", "xinwechat", "com.tencent.xinwechat"], []),
        ("wecom", ["wecom", "wxwork", "企业微信", "com.tencent.weworkmac"], []),
        ("企业微信", ["wecom", "wxwork", "企业微信", "com.tencent.weworkmac"], []),
        ("google chrome", ["google chrome", "chrome", "谷歌", "谷歌浏览器", "com.google.chrome"], []),
        ("chrome", ["google chrome", "chrome", "谷歌", "谷歌浏览器", "com.google.chrome"], []),
        ("谷歌", ["google chrome", "chrome", "谷歌", "谷歌浏览器", "com.google.chrome"], []),
        ("谷歌浏览器", ["google chrome", "chrome", "谷歌", "谷歌浏览器", "com.google.chrome"], []),
        ("浏览器", ["google chrome", "chrome", "safari", "firefox", "microsoft edge", "edge", "arc", "brave", "chromium", "浏览器", "browser"], []),
        ("browser", ["google chrome", "chrome", "safari", "firefox", "microsoft edge", "edge", "arc", "brave", "chromium", "浏览器", "browser"], []),
        ("safari", ["safari", "safari浏览器", "com.apple.safari"], []),
        ("terminal", ["terminal", "终端", "com.apple.terminal"], []),
        ("终端", ["terminal", "终端", "iterm2", "iterm", "ghostty", "warp", "alacritty", "kitty", "wezterm", "com.apple.terminal", "com.googlecode.iterm2"], []),
        ("iterm", ["iterm", "iterm2", "com.googlecode.iterm2"], []),
        ("iterm2", ["iterm", "iterm2", "com.googlecode.iterm2"], []),
        ("finder", ["finder", "访达", "com.apple.finder"], []),
        ("访达", ["finder", "访达", "com.apple.finder"], []),
        ("notes", ["notes", "备忘录", "com.apple.notes"], []),
        ("备忘录", ["notes", "备忘录", "com.apple.notes"], []),
        ("feishu", ["feishu", "lark", "飞书", "com.electron.lark", "com.bytedance.feishu"], []),
        ("lark", ["feishu", "lark", "飞书", "com.electron.lark", "com.bytedance.feishu"], []),
        ("飞书", ["feishu", "lark", "飞书", "com.electron.lark", "com.bytedance.feishu"], []),
        ("dingtalk", ["dingtalk", "钉钉", "com.alibaba.dingtalkmac"], []),
        ("钉钉", ["dingtalk", "钉钉", "com.alibaba.dingtalkmac"], []),
        ("visual studio code", ["visual studio code", "vscode", "vs code", "code", "代码", "com.microsoft.vscode"], ["xcode"]),
        ("vscode", ["visual studio code", "vscode", "vs code", "code", "代码", "com.microsoft.vscode"], ["xcode"]),
        ("vs code", ["visual studio code", "vscode", "vs code", "code", "代码", "com.microsoft.vscode"], ["xcode"]),
        ("code", ["visual studio code", "vscode", "vs code", "code", "代码", "com.microsoft.vscode"], ["xcode"]),
        ("代码", ["visual studio code", "vscode", "vs code", "code", "代码", "com.microsoft.vscode"], ["xcode"]),
        ("calendar", ["calendar", "日历", "com.apple.ical"], []),
        ("日历", ["calendar", "日历", "com.apple.ical"], []),
        ("mail", ["mail", "邮件", "com.apple.mail"], []),
        ("邮件", ["mail", "邮件", "com.apple.mail"], []),
        ("music", ["music", "音乐", "com.apple.music"], []),
        ("音乐", ["music", "音乐", "com.apple.music"], []),
        ("system settings", ["system settings", "system preferences", "系统设置", "设置", "com.apple.systempreferences"], []),
        ("system preferences", ["system settings", "system preferences", "系统设置", "设置", "com.apple.systempreferences"], []),
        ("系统设置", ["system settings", "system preferences", "系统设置", "设置", "com.apple.systempreferences"], []),
        ("设置", ["system settings", "system preferences", "系统设置", "设置", "com.apple.systempreferences"], []),
    ]

    /// Pure fuzzy app matcher supporting case-insensitive substrings and CN/EN desktop app aliases.
    public static func matchesAppFilter(_ filter: String, appName: String, bundleId: String) -> Bool {
        let q = filter.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return true }
        let nameLower = appName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let bundleLower = bundleId.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        if let entry = appAliasTable.first(where: { $0.key == q }) {
            for avoid in entry.avoidTerms where nameLower == avoid || bundleLower.contains(avoid) {
                return false
            }
            for alias in entry.aliases {
                if nameLower == alias || nameLower.contains(alias) || bundleLower.contains(alias) {
                    return true
                }
            }
            return false
        }

        if nameLower.contains(q) || bundleLower.contains(q) {
            return true
        }
        // Reverse check: e.g. appName is localized ("微信") and filter is a partial/non-exact English query ("WeCh")
        for entry in appAliasTable where entry.aliases.contains(where: { $0.contains(q) }) {
            let matchesTarget = entry.aliases.contains { alias in
                nameLower == alias || nameLower.contains(alias) || bundleLower.contains(alias)
            }
            if matchesTarget {
                let isAvoided = entry.avoidTerms.contains { nameLower == $0 || bundleLower.contains($0) }
                if !isAvoided {
                    return true
                }
            }
        }
        return false
    }

    /// Enumerates active displays in Quartz global coordinates with canonical `display_id` and human names.
    public static func enumerateDisplayDescriptors(
        virtualDisplayID: CGDirectDisplayID?,
        screenNames: [CGDirectDisplayID: String] = [:]
    ) -> [VelaDisplayDescriptor] {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        guard count > 0 else {
            let mainID = CGMainDisplayID()
            return [
                VelaDisplayDescriptor(
                    displayId: "primary",
                    cgDisplayID: mainID,
                    name: screenNames[mainID] ?? "Built-in Display",
                    bounds: CGDisplayBounds(mainID),
                    isPrimary: true,
                    isVirtual: false
                ),
            ]
        }
        var displays = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &displays, &count)
        let mainID = CGMainDisplayID()
        var out: [VelaDisplayDescriptor] = []
        out.reserveCapacity(Int(count))
        var physicalExtraIdx = 1

        for did in displays.prefix(Int(count)) where did != kCGNullDirectDisplay {
            let bounds = CGDisplayBounds(did)
            guard bounds.width > 1 && bounds.height > 1 else { continue }
            if let vdid = virtualDisplayID, did == vdid {
                let vName = screenNames[did].flatMap { $0.isEmpty ? nil : $0 } ?? "Vela Virtual"
                out.append(VelaDisplayDescriptor(
                    displayId: "virtual",
                    cgDisplayID: did,
                    name: vName,
                    bounds: bounds,
                    isPrimary: false,
                    isVirtual: true
                ))
            } else {
                let isPrimary = (did == mainID)
                let idStr = isPrimary ? "primary" : "physical:\(did)"
                let resolvedName: String
                if let cached = screenNames[did], !cached.isEmpty {
                    resolvedName = cached
                } else if isPrimary {
                    resolvedName = CGDisplayIsBuiltin(did) != 0 ? "Built-in Display" : "Primary Display"
                } else {
                    resolvedName = "External Display \(physicalExtraIdx)"
                    physicalExtraIdx += 1
                }
                out.append(VelaDisplayDescriptor(
                    displayId: idStr,
                    cgDisplayID: did,
                    name: resolvedName,
                    bounds: bounds,
                    isPrimary: isPrimary,
                    isVirtual: false
                ))
            }
        }
        return out
    }

    /// Pure spatial display matcher resolving which display hosts `frame`.
    public static func resolveDisplayDescriptor(
        forWindowFrame frame: CGRect,
        displays: [VelaDisplayDescriptor]
    ) -> VelaDisplayDescriptor? {
        guard !displays.isEmpty else { return nil }
        let center = CGPoint(x: frame.midX, y: frame.midY)
        if let centerMatch = displays.first(where: { $0.bounds.contains(center) }) {
            return centerMatch
        }
        let anchor = CGPoint(
            x: frame.minX + min(24, frame.width * 0.25),
            y: frame.minY + min(40, frame.height * 0.25)
        )
        if let virt = displays.first(where: { $0.isVirtual && $0.bounds.contains(anchor) }) {
            return virt
        }
        if let overlapMatch = displays
            .compactMap({ d -> (VelaDisplayDescriptor, CGFloat)? in
                let inter = frame.intersection(d.bounds)
                guard !inter.isNull else { return nil }
                let area = inter.width * inter.height
                return area > 0 ? (d, area) : nil
            })
            .max(by: { $0.1 < $1.1 })?.0 {
            return overlapMatch
        }
        return displays.first(where: \.isPrimary) ?? displays.first
    }

    /// Pure testable builder converting a `CGWindowListCopyWindowInfo` snapshot into rich
    /// `VelaWindowLocation` entries with exact `display_id`, `display_name`, `moved_by_vela`,
    /// `original_display_id`, `is_frontmost`, and optional CN/EN fuzzy `appFilter`.
    private static func parseWindowBounds(_ raw: Any?) -> CGRect? {
        guard let dict = raw as? [String: Any] else { return nil }
        guard let x = (dict["X"] as? NSNumber)?.doubleValue ?? (dict["X"] as? Double) ?? (dict["X"] as? CGFloat).map(Double.init),
              let y = (dict["Y"] as? NSNumber)?.doubleValue ?? (dict["Y"] as? Double) ?? (dict["Y"] as? CGFloat).map(Double.init),
              let w = (dict["Width"] as? NSNumber)?.doubleValue ?? (dict["Width"] as? Double) ?? (dict["Width"] as? CGFloat).map(Double.init),
              let h = (dict["Height"] as? NSNumber)?.doubleValue ?? (dict["Height"] as? Double) ?? (dict["Height"] as? CGFloat).map(Double.init) else {
            return nil
        }
        return CGRect(x: x, y: y, width: w, height: h)
    }

    public static func buildWindowLocationList(
        from windowList: [[String: Any]],
        displays: [VelaDisplayDescriptor],
        virtualDisplayID: CGDirectDisplayID?,
        movedOrigins: [UInt32: WindowPlacementLedger.MovedWindowEntry],
        frontmostPid: pid_t,
        bundleIdForPid: (pid_t) -> String,
        appFilter: String? = nil,
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [VelaWindowLocation] {
        var result: [VelaWindowLocation] = []
        var markedFrontmost = false

        for info in windowList {
            let layer = (info[kCGWindowLayer as String] as? Int) ?? -1
            guard layer == 0 else { continue }
            guard let wid = (info[kCGWindowNumber as String] as? UInt32)
                    ?? (info[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                  let pid = (info[kCGWindowOwnerPID as String] as? pid_t)
                    ?? (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                  let rect = Self.parseWindowBounds(info[kCGWindowBounds as String]) else { continue }
            guard rect.width >= 120 && rect.height >= 80 else { continue }

            let ownerName = (info[kCGWindowOwnerName as String] as? String) ?? ""
            let rawTitle = (info[kCGWindowName as String] as? String) ?? ""
            let title = rawTitle.isEmpty ? ownerName : rawTitle
            let bundleId = bundleIdForPid(pid)
            if shouldExcludeManagedWindow(pid: pid, bundleId: bundleId, selfPid: selfPid) { continue }

            if let filter = appFilter, !filter.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                if !matchesAppFilter(filter, appName: ownerName, bundleId: bundleId) {
                    continue
                }
            }

            let matchedDisplay = resolveDisplayDescriptor(forWindowFrame: rect, displays: displays)
            let displayId = matchedDisplay?.displayId ?? "primary"
            let displayName = matchedDisplay?.name ?? "Built-in Display"
            let onVirtual: Bool
            if let matchedDisplay {
                onVirtual = matchedDisplay.isVirtual || (virtualDisplayID != nil && matchedDisplay.cgDisplayID == virtualDisplayID)
            } else {
                onVirtual = false
            }

            let movedEntry = movedOrigins[wid]
            let isFront: Bool
            if !markedFrontmost && frontmostPid > 0 && pid == frontmostPid {
                isFront = true
                markedFrontmost = true
            } else {
                isFront = false
            }

            result.append(VelaWindowLocation(
                windowId: wid,
                pid: pid >= 0 ? UInt32(pid) : 0,
                appName: ownerName,
                bundleId: bundleId,
                title: title,
                displayId: displayId,
                displayName: displayName,
                isOnVirtualDisplay: onVirtual,
                movedByVela: movedEntry != nil,
                originalDisplayId: movedEntry?.originalDisplayId,
                isFrontmost: isFront
            ))
        }
        return result
    }

    /// Resolves the best (frontmost) window matching a natural-language `app` filter.
    public static func resolveWindow(
        matchingApp appFilter: String,
        in locations: [VelaWindowLocation],
        preferMovedByVela: Bool = false
    ) -> VelaWindowLocation? {
        let trimmed = appFilter.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let matched = locations.filter { matchesAppFilter(trimmed, appName: $0.appName, bundleId: $0.bundleId) }
        guard !matched.isEmpty else { return nil }
        let qLower = trimmed.lowercased()
        if preferMovedByVela {
            if let movedFront = matched.first(where: { $0.movedByVela && $0.isFrontmost }) {
                return movedFront
            }
            if let movedExact = matched.first(where: { $0.movedByVela && $0.appName.lowercased() == qLower }) {
                return movedExact
            }
            if let moved = matched.first(where: \.movedByVela) {
                return moved
            }
        }
        if let front = matched.first(where: \.isFrontmost) {
            return front
        }
        if let exact = matched.first(where: { $0.appName.lowercased() == qLower }) {
            return exact
        }
        return matched.first
    }

    /// Lists windows across all active displays with rich `VelaWindowLocation` spatial metadata.
    public func listWindowLocations(
        virtualDisplayID: CGDirectDisplayID?,
        screenNames: [CGDirectDisplayID: String] = [:],
        appFilter: String? = nil
    ) -> [VelaWindowLocation] {
        let displays = Self.enumerateDisplayDescriptors(virtualDisplayID: virtualDisplayID, screenNames: screenNames)
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return []
        }
        let runningApps = Dictionary(
            NSWorkspace.shared.runningApplications
                .filter { $0.processIdentifier > 0 }
                .map { ($0.processIdentifier, $0) },
            uniquingKeysWith: { first, _ in first }
        )
        let frontPid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
        let movedOrigins = movedWindowOriginsSnapshot()
        return Self.buildWindowLocationList(
            from: list,
            displays: displays,
            virtualDisplayID: virtualDisplayID,
            movedOrigins: movedOrigins,
            frontmostPid: frontPid,
            bundleIdForPid: { runningApps[$0]?.bundleIdentifier ?? "" },
            appFilter: appFilter
        )
    }

    /// Resolves a `windowId` from a natural-language `app` name (frontmost matching non-self window).
    public func resolveWindowId(
        appFilter: String,
        virtualDisplayID: CGDirectDisplayID?,
        screenNames: [CGDirectDisplayID: String] = [:],
        preferMovedByVela: Bool = false
    ) -> UInt32? {
        let locations = listWindowLocations(
            virtualDisplayID: virtualDisplayID,
            screenNames: screenNames,
            appFilter: appFilter
        )
        return Self.resolveWindow(
            matchingApp: appFilter,
            in: locations,
            preferMovedByVela: preferMovedByVela
        )?.windowId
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

    public func pullWindowToVirtualDisplay(
        windowId: UInt32,
        virtualBounds: CGRect,
        targetDisplayId: String = "virtual"
    ) {
        guard AXIsProcessTrusted() else { return }
        axQueue.async {
            self.pullWindowOnAxQueue(
                windowId: windowId,
                virtualBounds: virtualBounds,
                forceRefit: false,
                targetDisplayId: targetDisplayId
            )
        }
    }

    public func focusWindow(
        windowId: UInt32,
        virtualBounds: CGRect,
        targetDisplayId: String = "virtual"
    ) {
        guard AXIsProcessTrusted() else { return }
        axQueue.async {
            guard let info = self.windowInfoSnapshot(windowId: windowId) else { return }
            guard !Self.shouldSkipSelfProcessAX(targetPid: info.pid) else { return }
            let isInsideTarget = Self.isWindowFrameOnDisplay(info.frame, displayBounds: virtualBounds)

            if !isInsideTarget {
                self.pullWindowOnAxQueue(
                    windowId: windowId,
                    virtualBounds: virtualBounds,
                    forceRefit: false,
                    targetDisplayId: targetDisplayId
                )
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
        if physical.isEmpty && mainBounds.width > 1 && mainBounds.height > 1 {
            return ([mainBounds], mainBounds)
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
            lastSyntheticCursorWriteUptime = 0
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

    public func trackedWindowOrigin(windowId: UInt32) -> WindowPlacementLedger.MovedWindowEntry? {
        stateLock.withLock {
            placementLedger.movedEntry(for: windowId)
        }
    }

    public func movedWindowOriginsSnapshot() -> [UInt32: WindowPlacementLedger.MovedWindowEntry] {
        stateLock.withLock {
            placementLedger.movedEntriesSnapshot()
        }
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

    private static func isWindowAlreadyFittedOnDisplay(
        currentFrame: CGRect,
        targetBounds: CGRect,
        targetPos: CGPoint,
        targetSize: CGSize,
        fitToDisplay: Bool
    ) -> Bool {
        guard isWindowFrameOnDisplay(currentFrame, displayBounds: targetBounds) else { return false }
        guard fitToDisplay else {
            return true
        }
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

    /// Pure target-frame planner for moving a window onto `targetDisplayBounds`.
    public static func computeTargetFrameOnDisplay(
        currentFrame: CGRect,
        targetDisplayBounds: CGRect,
        visibleBounds: CGRect? = nil,
        fitToDisplay: Bool
    ) -> CGRect {
        let usable: CGRect
        if let vis = visibleBounds, vis.width > 160, vis.height > 120, targetDisplayBounds.intersects(vis) {
            let minTop = targetDisplayBounds.minY + 26
            let top = max(vis.minY, minTop)
            let bottom = min(vis.maxY, targetDisplayBounds.maxY - 2)
            usable = CGRect(
                x: max(vis.minX, targetDisplayBounds.minX),
                y: top,
                width: min(vis.width, targetDisplayBounds.width),
                height: max(160, bottom - top)
            )
        } else {
            let topInset: CGFloat = 34
            usable = CGRect(
                x: targetDisplayBounds.origin.x,
                y: targetDisplayBounds.origin.y + topInset,
                width: targetDisplayBounds.width,
                height: max(200, targetDisplayBounds.height - topInset - 2)
            )
        }

        if fitToDisplay {
            return usable
        }

        let w = min(max(currentFrame.width, 160), usable.width)
        let h = min(max(currentFrame.height, 120), usable.height)
        let x = usable.minX + max(0, (usable.width - w) * 0.5)
        let y = usable.minY + max(0, (usable.height - h) * 0.5)
        return CGRect(x: floor(x), y: floor(y), width: floor(w), height: floor(h))
    }

    /// Generalized cross-display window mover reusing `placementLedger` (`pulledWindows[windowId]`).
    /// Snapshots original frame AND `original_display_id` on the FIRST move so multi-hop moves
    /// (`primary -> virtual -> physical:5`) never overwrite the true origin; enforces self-PID
    /// exclusion and 80ms `AXUIElementSetMessagingTimeout` on `axQueue`.
    public func moveWindow(
        windowId: UInt32,
        toTargetBounds targetBounds: CGRect,
        targetDisplayId: String,
        fitToDisplay: Bool = true,
        targetVisibleBounds: CGRect? = nil,
        virtualBounds: CGRect? = nil,
        displayDescriptors: [VelaDisplayDescriptor]? = nil,
        completion: (@Sendable (VelaAxActionResult) -> Void)? = nil
    ) {
        axQueue.async { [weak self] in
            guard let self else {
                completion?(.failure(code: "INTERNAL", message: "InputAndAXEngine deallocated", retryable: false))
                return
            }
            self.moveWindowOnAxQueue(
                windowId: windowId,
                toTargetBounds: targetBounds,
                targetDisplayId: targetDisplayId,
                fitToDisplay: fitToDisplay,
                targetVisibleBounds: targetVisibleBounds,
                virtualBounds: virtualBounds,
                displayDescriptors: displayDescriptors,
                completion: completion
            )
        }
    }

    internal func moveWindowOnAxQueue(
        windowId: UInt32,
        toTargetBounds targetBounds: CGRect,
        targetDisplayId: String,
        fitToDisplay: Bool,
        targetVisibleBounds: CGRect? = nil,
        virtualBounds: CGRect? = nil,
        displayDescriptors: [VelaDisplayDescriptor]? = nil,
        completion: (@Sendable (VelaAxActionResult) -> Void)? = nil
    ) {
        guard targetBounds.width > 1 && targetBounds.height > 1 else {
            completion?(.failure(code: "TARGET_NOT_FOUND", message: "Target display '\(targetDisplayId)' has invalid bounds", retryable: false))
            return
        }
        guard let info = windowInfoSnapshot(windowId: windowId) else {
            completion?(.failure(code: "TARGET_NOT_FOUND", message: "Window #\(windowId) not found", retryable: true))
            return
        }
        guard !Self.shouldSkipSelfProcessAX(targetPid: info.pid) else {
            VelaDiagnosticLog.log("window", level: "WARN", "Skipping move for self-process windowId=\(windowId) pid=\(info.pid)")
            completion?(.failure(code: "PERMISSION_DENIED", message: "Refused self-process window move on VelaHost", retryable: false))
            return
        }
        guard AXIsProcessTrusted() else {
            completion?(.failure(code: "PERMISSION_DENIED", message: "Grant Accessibility permission to Vela Host in System Settings", retryable: false))
            return
        }
        guard let axWin = findAXWindow(pid: info.pid, windowId: windowId, nearFrame: info.frame),
              !Self.isSelfProcessAXElement(axWin) else {
            completion?(.failure(code: "TARGET_NOT_FOUND", message: "AX window handle not found for window #\(windowId)", retryable: true))
            return
        }

        let effectiveVirtualBounds: CGRect? = virtualBounds ?? (targetDisplayId == "virtual" ? targetBounds : nil)
        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: effectiveVirtualBounds)
        let displays = displayDescriptors ?? Self.enumerateDisplayDescriptors(
            virtualDisplayID: nil,
            screenNames: [:]
        )
        let currentDisplayId: String
        if let vBounds = effectiveVirtualBounds, vBounds.width > 1, vBounds.height > 1,
           Self.isWindowFrameOnDisplay(info.frame, displayBounds: vBounds) {
            currentDisplayId = "virtual"
        } else {
            currentDisplayId = Self.resolveDisplayDescriptor(forWindowFrame: info.frame, displays: displays)?.displayId ?? "primary"
        }

        stateLock.lock()
        let decision = placementLedger.beginMove(
            windowId: windowId,
            pid: info.pid,
            currentFrame: info.frame,
            currentDisplayId: currentDisplayId,
            targetDisplayId: targetDisplayId,
            virtualBounds: effectiveVirtualBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary
        )
        let trackedOrigin = placementLedger.movedEntry(for: windowId)?.originalDisplayId
        stateLock.unlock()

        let alreadyAtSameTarget: Bool
        switch decision {
        case let .proceed(_, sameTarget):
            alreadyAtSameTarget = sameTarget
        }

        var minRef: CFTypeRef?
        let isMinimized = (AXUIElementCopyAttributeValue(axWin, kAXMinimizedAttribute as CFString, &minRef) == .success)
            && ((minRef as? Bool) == true)
        var fsRef: CFTypeRef?
        let isFullScreen = (AXUIElementCopyAttributeValue(axWin, "AXFullScreen" as CFString, &fsRef) == .success)
            && ((fsRef as? Bool) == true)

        let targetFrame = Self.computeTargetFrameOnDisplay(
            currentFrame: info.frame,
            targetDisplayBounds: targetBounds,
            visibleBounds: targetVisibleBounds,
            fitToDisplay: fitToDisplay
        )

        if alreadyAtSameTarget && !isMinimized && !isFullScreen &&
            Self.isWindowAlreadyFittedOnDisplay(
                currentFrame: info.frame,
                targetBounds: targetBounds,
                targetPos: targetFrame.origin,
                targetSize: targetFrame.size,
                fitToDisplay: fitToDisplay
            ) {
            bringWindowToFront(pid: info.pid, axWin: axWin, checkMinimized: false)
            completion?(.success(trackedOrigin ?? currentDisplayId))
            return
        }

        let gen = nextWindowGeneration(for: windowId)
        VelaDiagnosticLog.log(
            "window",
            "Moving windowId=\(windowId) to=\(targetDisplayId) fit=\(fitToDisplay) origin=\(trackedOrigin ?? currentDisplayId) from=(\(Int(info.frame.minX)),\(Int(info.frame.minY)),\(Int(info.frame.width))x\(Int(info.frame.height)))"
        )

        if isMinimized {
            AXUIElementSetAttributeValue(axWin, kAXMinimizedAttribute as CFString, kCFBooleanFalse)
        }

        if isFullScreen {
            AXUIElementSetAttributeValue(axWin, "AXFullScreen" as CFString, kCFBooleanFalse)
            waitForFullScreenExitThenMove(
                windowId: windowId,
                pid: info.pid,
                targetFrame: targetFrame,
                targetBounds: targetBounds,
                shouldResize: fitToDisplay || info.frame.width > targetFrame.width + 4 || info.frame.height > targetFrame.height + 4,
                generation: gen,
                remainingAttempts: 10,
                completion: completion
            )
            return
        }

        executeMovePlacementSteps(
            windowId: windowId,
            pid: info.pid,
            axWin: axWin,
            targetFrame: targetFrame,
            targetBounds: targetBounds,
            shouldResize: fitToDisplay || info.frame.width > targetFrame.width + 4 || info.frame.height > targetFrame.height + 4,
            generation: gen,
            completion: completion
        )
    }

    /// Idempotent, spaced cross-display placement (`POS -> 80ms -> SIZE -> 80ms -> POS`):
    /// Qt6/WeChat/Electron on macOS revert `AXPosition` to their stale pre-move origin whenever
    /// `AXSize` is written immediately or overflows the target display's visible height.
    /// Uses `WindowPlacementLedger` + per-window generation tokens so repeated or mid-return pulls
    /// preserve the exact physical-display anchor and avoid redundant jitter when already fitted.
    internal func pullWindowOnAxQueue(
        windowId: UInt32,
        virtualBounds: CGRect,
        forceRefit: Bool,
        targetDisplayId: String = "virtual"
    ) {
        guard let info = windowInfoSnapshot(windowId: windowId) else { return }
        guard !Self.shouldSkipSelfProcessAX(targetPid: info.pid) else {
            VelaDiagnosticLog.log("window", level: "WARN", "Skipping pull/refit for self-process windowId=\(windowId) pid=\(info.pid)")
            return
        }
        guard let axWin = findAXWindow(pid: info.pid, windowId: windowId, nearFrame: info.frame),
              !Self.isSelfProcessAXElement(axWin) else { return }

        var minRef: CFTypeRef?
        let isMinimized = (AXUIElementCopyAttributeValue(axWin, kAXMinimizedAttribute as CFString, &minRef) == .success)
            && ((minRef as? Bool) == true)
        var fsRef: CFTypeRef?
        let isFullScreen = (AXUIElementCopyAttributeValue(axWin, "AXFullScreen" as CFString, &fsRef) == .success)
            && ((fsRef as? Bool) == true)

        // Physical display same-monitor fast path: if already visible on the active physical
        // display, raise & focus cleanly without shrinking/centering or recording a fake move.
        if targetDisplayId != "virtual" && !forceRefit && !isMinimized && !isFullScreen &&
            Self.isWindowFrameOnDisplay(info.frame, displayBounds: virtualBounds) {
            bringWindowToFront(pid: info.pid, axWin: axWin, checkMinimized: false)
            return
        }

        let phys = Self.activePhysicalDisplayBounds(excludingVirtualBounds: virtualBounds)
        let descriptors = Self.enumerateDisplayDescriptors(virtualDisplayID: nil, screenNames: [:])
        let currentDisplayId = (targetDisplayId == "virtual" && Self.isWindowFrameOnDisplay(info.frame, displayBounds: virtualBounds))
            ? "virtual"
            : (Self.resolveDisplayDescriptor(forWindowFrame: info.frame, displays: descriptors)?.displayId ?? "primary")
        stateLock.lock()
        let decision = placementLedger.beginPull(
            windowId: windowId,
            pid: info.pid,
            currentFrame: info.frame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: phys.all,
            primaryDisplayBounds: phys.primary,
            originalDisplayId: currentDisplayId,
            targetDisplayId: targetDisplayId
        )
        stateLock.unlock()

        let alreadyPulled: Bool
        switch decision {
        case let .proceed(_, wasPulled):
            alreadyPulled = wasPulled
        }

        let topInset: CGFloat = 34
        let targetPos = CGPoint(x: virtualBounds.origin.x, y: virtualBounds.origin.y + topInset)
        let targetSize = CGSize(width: virtualBounds.width, height: max(200, virtualBounds.height - topInset - 2))
        let targetFrame = CGRect(origin: targetPos, size: targetSize)

        // Strict `P(P(W)) == P(W)` idempotency: if already pulled and fitted on virtualBounds
        // (and neither minimized, full-screen, nor an orientation refit), simply raise to front.
        if !forceRefit && alreadyPulled && !isMinimized && !isFullScreen &&
            Self.isWindowAlreadyFittedOnDisplay(
                currentFrame: info.frame,
                targetBounds: virtualBounds,
                targetPos: targetPos,
                targetSize: targetSize,
                fitToDisplay: true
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
                targetFrame: targetFrame,
                targetBounds: virtualBounds,
                shouldResize: true,
                generation: gen,
                remainingAttempts: 10,
                completion: nil
            )
            return
        }

        executeMovePlacementSteps(
            windowId: windowId,
            pid: info.pid,
            axWin: axWin,
            targetFrame: targetFrame,
            targetBounds: virtualBounds,
            shouldResize: true,
            generation: gen,
            completion: nil
        )
    }

    private func waitForFullScreenExitThenMove(
        windowId: UInt32,
        pid: pid_t,
        targetFrame: CGRect,
        targetBounds: CGRect,
        shouldResize: Bool,
        generation gen: UInt64,
        remainingAttempts: Int,
        completion: (@Sendable (VelaAxActionResult) -> Void)?
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid) else {
            completion?(.failure(code: "PERMISSION_DENIED", message: "Refused self-process window move", retryable: false))
            return
        }
        axQueue.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self,
                  self.isCurrentWindowGeneration(gen, for: windowId),
                  self.isWindowStillPulled(windowId) else {
                completion?(.failure(code: "CANCELLED", message: "Window move superseded", retryable: true))
                return
            }
            let curFrame = self.windowInfoSnapshot(windowId: windowId)?.frame
            guard let win = self.findAXWindow(pid: pid, windowId: windowId, nearFrame: curFrame) else {
                completion?(.failure(code: "TARGET_NOT_FOUND", message: "AX window lost during fullscreen exit", retryable: true))
                return
            }
            var fsRef: CFTypeRef?
            let stillFullScreen = (AXUIElementCopyAttributeValue(win, "AXFullScreen" as CFString, &fsRef) == .success)
                && ((fsRef as? Bool) == true)
            if stillFullScreen && remainingAttempts > 1 {
                self.waitForFullScreenExitThenMove(
                    windowId: windowId,
                    pid: pid,
                    targetFrame: targetFrame,
                    targetBounds: targetBounds,
                    shouldResize: shouldResize,
                    generation: gen,
                    remainingAttempts: remainingAttempts - 1,
                    completion: completion
                )
                return
            }
            self.executeMovePlacementSteps(
                windowId: windowId,
                pid: pid,
                axWin: win,
                targetFrame: targetFrame,
                targetBounds: targetBounds,
                shouldResize: shouldResize,
                generation: gen,
                completion: completion
            )
        }
    }

    internal func executePullPlacementSteps(
        windowId: UInt32,
        pid: pid_t,
        axWin: AXUIElement,
        virtualBounds: CGRect,
        generation gen: UInt64
    ) {
        let topInset: CGFloat = 34
        let targetFrame = CGRect(
            x: virtualBounds.origin.x,
            y: virtualBounds.origin.y + topInset,
            width: virtualBounds.width,
            height: max(200, virtualBounds.height - topInset - 2)
        )
        executeMovePlacementSteps(
            windowId: windowId,
            pid: pid,
            axWin: axWin,
            targetFrame: targetFrame,
            targetBounds: virtualBounds,
            shouldResize: true,
            generation: gen,
            completion: nil
        )
    }

    internal func executeMovePlacementSteps(
        windowId: UInt32,
        pid: pid_t,
        axWin: AXUIElement,
        targetFrame: CGRect,
        targetBounds: CGRect,
        shouldResize: Bool,
        generation gen: UInt64,
        completion: (@Sendable (VelaAxActionResult) -> Void)?
    ) {
        guard !Self.shouldSkipSelfProcessAX(targetPid: pid),
              !Self.isSelfProcessAXElement(axWin) else {
            completion?(.failure(code: "PERMISSION_DENIED", message: "Refused self-process window move", retryable: false))
            return
        }
        guard isCurrentWindowGeneration(gen, for: windowId), isWindowStillPulled(windowId) else {
            completion?(.failure(code: "CANCELLED", message: "Window move superseded", retryable: true))
            return
        }
        let handle = AXWindowHandle(element: axWin)
        let targetPos = targetFrame.origin
        let targetSize = targetFrame.size

        // Step 1 (t=0ms): Move position to target display FIRST (breaks tiling & triggers 1x->2x scale update)
        _ = setAXPosition(handle.element, targetPos)
        bringWindowToFront(pid: pid, axWin: handle.element, checkMinimized: false)

        // Step 2 (t=80ms): Fit size to target display usable bounds (when requested or oversized)
        axQueue.asyncAfter(deadline: .now() + 0.08) { [weak self] in
            guard let self,
                  self.isCurrentWindowGeneration(gen, for: windowId),
                  self.isWindowStillPulled(windowId) else {
                completion?(.failure(code: "CANCELLED", message: "Window move superseded", retryable: true))
                return
            }
            if shouldResize {
                _ = self.setAXSize(handle.element, targetSize)
            }

            // Step 3 (t=160ms): Always end on AXPosition + unconditional frontmost elevation
            // so Qt/WeChat/Electron cannot bounce back or stay buried under another full-screen app.
            self.axQueue.asyncAfter(deadline: .now() + 0.08) { [weak self] in
                guard let self,
                      self.isCurrentWindowGeneration(gen, for: windowId),
                      self.isWindowStillPulled(windowId) else {
                    completion?(.failure(code: "CANCELLED", message: "Window move superseded", retryable: true))
                    return
                }
                _ = self.setAXPosition(handle.element, targetPos)
                self.bringWindowToFront(pid: pid, axWin: handle.element, checkMinimized: false)
                completion?(.success())

                // Step 4 (t=320ms): Final position/fit guard + unconditional Z-order raise
                self.axQueue.asyncAfter(deadline: .now() + 0.16) { [weak self] in
                    guard let self,
                          self.isCurrentWindowGeneration(gen, for: windowId),
                          self.isWindowStillPulled(windowId),
                          let post = self.windowInfoSnapshot(windowId: windowId),
                          !Self.shouldSkipSelfProcessAX(targetPid: post.pid) else { return }
                    let offTarget = !Self.isWindowFrameOnDisplay(post.frame, displayBounds: targetBounds)
                    let originDrifted = abs(post.frame.origin.x - targetPos.x) > 24
                        || abs(post.frame.origin.y - targetPos.y) > 24
                    if offTarget || originDrifted {
                        let win = self.findAXWindow(pid: post.pid, windowId: windowId, nearFrame: post.frame) ?? handle.element
                        let retryHandle = AXWindowHandle(element: win)
                        _ = self.setAXPosition(retryHandle.element, targetPos)
                        self.axQueue.asyncAfter(deadline: .now() + 0.10) { [weak self] in
                            guard let self,
                                  self.isCurrentWindowGeneration(gen, for: windowId),
                                  self.isWindowStillPulled(windowId) else { return }
                            if shouldResize {
                                _ = self.setAXSize(retryHandle.element, targetSize)
                            }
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
