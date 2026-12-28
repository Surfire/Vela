import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

@_silgen_name("_AXUIElementGetWindow")
private func _velaAxTreeGetWindow(_ element: AXUIElement, _ windowId: UnsafeMutablePointer<CGWindowID>) -> AXError

/// Structured error payload returned by on-demand snapshot and sparse AX engines.
public struct VelaAgentErrorPayload: Error, Sendable, Equatable {
    public let code: String
    public let message: String
    public let retryable: Bool

    public init(code: String, message: String, retryable: Bool) {
        self.code = code
        self.message = message
        self.retryable = retryable
    }
}

/// Result of a bounded sparse accessibility tree capture.
public struct VelaAxTreeResult: Sendable, Equatable {
    public let generation: UInt32
    public let windowId: UInt32?
    public let truncated: Bool
    public let elapsedMs: UInt16
    public let elements: [VelaAxElementNode]

    public init(
        generation: UInt32,
        windowId: UInt32?,
        truncated: Bool,
        elapsedMs: UInt16,
        elements: [VelaAxElementNode]
    ) {
        self.generation = generation
        self.windowId = windowId
        self.truncated = truncated
        self.elapsedMs = elapsedMs
        self.elements = elements
    }
}

/// Result of executing a semantic action against a snapshot-bound `element_token`.
public struct VelaAxActionResult: Sendable, Equatable {
    public let ok: Bool
    public let errorCode: String?
    public let message: String
    public let retryable: Bool

    public init(ok: Bool, errorCode: String?, message: String, retryable: Bool) {
        self.ok = ok
        self.errorCode = errorCode
        self.message = message
        self.retryable = retryable
    }

    public static func success(_ message: String = "") -> VelaAxActionResult {
        VelaAxActionResult(ok: true, errorCode: nil, message: message, retryable: false)
    }

    public static func failure(code: String, message: String, retryable: Bool) -> VelaAxActionResult {
        VelaAxActionResult(ok: false, errorCode: code, message: message, retryable: retryable)
    }
}

/// On-demand, 80ms-fused, bounded sparse Accessibility tree capture & token-bound semantic executor.
///
/// Hard engineering invariants:
/// - Runs exclusively on a dedicated serial queue (`app.vela.axtree.serial`) — zero main-thread or video hot-path tax.
/// - Never creates persistent `AXObserver` subscriptions or forces `AXManualAccessibility` on Electron/Chromium.
/// - Enforces macOS 27 self-PID AX crash guard (`InputAndAXEngine.shouldSkipSelfProcessAX` / `isSelfProcessAXElement`).
/// - Enforces hard zero-read on secure password controls (`AXSecureTextField` / `AXPasswordField`):
///   never calls `kAXValueAttribute` / `kAXSelectedTextAttribute` on secure elements.
/// - Bounds traversal to `maxDepth <= 6`, `maxNodes <= 150`, wall-clock budget `<= 250ms`, and `80ms` per AX IPC call.
public final class AxTreeSnapshotEngine: @unchecked Sendable {
    public static let hardMaxDepth: Int = 6
    public static let hardMaxNodes: Int = 150
    public static let hardWallBudgetSec: TimeInterval = 0.250
    public static let perCallTimeoutSec: Float = 0.08

    private struct CachedNode {
        let element: AXUIElement
        let isSecure: Bool
    }

    private let axTreeQueue = DispatchQueue(label: "app.vela.axtree.serial", qos: .userInitiated)
    private let epochLock = NSLock()
    private var _sessionEpoch: UInt64 = 0
    private var currentGeneration: UInt32 = 0
    private var cachedNodes: [Int: CachedNode] = [:]

    private func currentSessionEpoch() -> UInt64 {
        epochLock.withLock { _sessionEpoch }
    }

    public init() {}

    // MARK: - Pure Testable Policies

    /// Hard OS-boundary security predicate: returns `true` for password / secure text controls.
    /// Callers MUST invoke this BEFORE reading `kAXValueAttribute` or `kAXSelectedTextAttribute`.
    public static func isSecureElement(role: String, subrole: String) -> Bool {
        if role == "AXSecureTextField" || subrole == "AXSecureTextField" || subrole == "AXPasswordField" {
            return true
        }
        let lowerRole = role.lowercased()
        let lowerSubrole = subrole.lowercased()
        return lowerRole.contains("securetextfield")
            || lowerSubrole.contains("securetextfield")
            || lowerSubrole.contains("password")
    }

    /// Clamps requested tree traversal bounds to hard host safety limits (`depth <= 6`, `nodes <= 150`).
    public static func clampLimits(maxDepth: UInt8, maxNodes: UInt16) -> (depth: Int, nodes: Int) {
        let depth = maxDepth == 0 ? 5 : min(Int(maxDepth), hardMaxDepth)
        let nodes = maxNodes == 0 ? 120 : min(Int(maxNodes), hardMaxNodes)
        return (max(1, depth), max(1, nodes))
    }

    /// Formats a snapshot-bound element token as `"s<8hex>:<index>"`.
    public static func formatToken(generation: UInt32, index: Int) -> String {
        String(format: "s%08x:%d", generation, index)
    }

    /// Parses `"s<8hex>:<index>"` into `(generation, index)`.
    public static func parseToken(_ token: String) -> (generation: UInt32, index: Int)? {
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("s") else { return nil }
        let rest = trimmed.dropFirst()
        guard let colon = rest.firstIndex(of: ":") else { return nil }
        let genStr = String(rest[..<colon])
        let idxStr = String(rest[rest.index(after: colon)...])
        guard genStr.count == 8,
              let gen = UInt32(genStr, radix: 16),
              gen > 0,
              let idx = Int(idxStr),
              idx >= 0
        else { return nil }
        return (gen, idx)
    }

    /// Lightweight metadata for an on-screen window candidate used by pure cross-display culling
    /// and target selection before any Accessibility traversal begins.
    public struct WindowCandidate: Sendable, Equatable {
        public let windowId: UInt32
        public let pid: pid_t
        public let layer: Int
        public let bounds: CGRect

        public init(windowId: UInt32, pid: pid_t, layer: Int = 0, bounds: CGRect) {
            self.windowId = windowId
            self.pid = pid
            self.layer = layer
            self.bounds = bounds
        }
    }

    /// Returns `true` strictly when `frame` has a non-empty geometric intersection with `displayBounds`.
    /// Used to cull cross-display windows before Accessibility traversal.
    public static func intersectsDisplay(_ frame: CGRect, displayBounds: CGRect) -> Bool {
        guard displayBounds.width > 0, displayBounds.height > 0,
              frame.width > 0, frame.height > 0
        else {
            return false
        }
        let overlap = frame.intersection(displayBounds)
        return !overlap.isNull && !overlap.isEmpty && overlap.width > 0 && overlap.height > 0
    }

    /// Filters out windows whose frames have no intersection with target `displayBounds`,
    /// eliminating cross-display pollution prior to AX tree traversal.
    public static func filterWindowsOnDisplay(
        _ candidates: [WindowCandidate],
        displayBounds: CGRect
    ) -> [WindowCandidate] {
        candidates.filter { intersectsDisplay($0.bounds, displayBounds: displayBounds) }
    }

    /// Pure target window resolver executed before AX traversal:
    /// 1. Culls all windows that do not intersect `displayBounds` (even when `windowId != nil`).
    /// 2. Enforces the self-PID AX crash guard (`skipPid`).
    /// 3. Resolves either the explicitly requested `windowId` or the topmost normal layer-0 window
    ///    with meaningful overlap on `displayBounds`.
    public static func selectTargetWindow(
        from candidates: [WindowCandidate],
        windowId: UInt32?,
        displayBounds: CGRect,
        skipPid: (pid_t) -> Bool = { InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: $0) }
    ) -> WindowCandidate? {
        let onDisplay = filterWindowsOnDisplay(candidates, displayBounds: displayBounds)
        if let requestedWid = windowId {
            return onDisplay.first { $0.windowId == requestedWid && !skipPid($0.pid) }
        }
        return onDisplay.first { candidate in
            guard candidate.layer == 0,
                  !skipPid(candidate.pid),
                  candidate.bounds.width >= 80,
                  candidate.bounds.height >= 60
            else { return false }
            let overlap = candidate.bounds.intersection(displayBounds)
            return !overlap.isNull && (overlap.width * overlap.height) >= 1000
        }
    }

    /// Normalizes a screen-space element rectangle into `[x, y, width, height]` inside `displayBounds`,
    /// clamped cleanly to `[0.0, 1.0]`. Supports negative-origin secondary monitors cleanly.
    public static func normalizeRect(_ rect: CGRect, in containerBounds: CGRect) -> [Double] {
        guard containerBounds.width > 0, containerBounds.height > 0 else {
            return [0.0, 0.0, 0.0, 0.0]
        }
        let x0 = max(0.0, min(1.0, (rect.minX - containerBounds.minX) / containerBounds.width))
        let y0 = max(0.0, min(1.0, (rect.minY - containerBounds.minY) / containerBounds.height))
        let x1 = max(x0, min(1.0, (rect.maxX - containerBounds.minX) / containerBounds.width))
        let y1 = max(y0, min(1.0, (rect.maxY - containerBounds.minY) / containerBounds.height))
        return [x0, y0, max(0.0, x1 - x0), max(0.0, y1 - y0)]
    }

    /// Quantizes a normalized `[x, y, width, height]` rect in `[0.0, 1.0]` into `norm1000` (`0...1000`)
    /// using dual-endpoint quantization: quantizes `(x0, y0)` and `(x1, y1)` independently first, then
    /// computes `w = x1 - x0`, `h = y1 - y0` to prevent +/-2pt right/bottom edge rounding drift.
    public static func quantizeRectNormToNorm1000(
        _ rectNorm: [Double]
    ) -> (x: UInt16, y: UInt16, w: UInt16, h: UInt16) {
        guard rectNorm.count == 4 else { return (0, 0, 0, 0) }
        let rawX0 = rectNorm[0].isFinite ? rectNorm[0] : 0.0
        let rawY0 = rectNorm[1].isFinite ? rectNorm[1] : 0.0
        let rawW = rectNorm[2].isFinite ? max(0.0, rectNorm[2]) : 0.0
        let rawH = rectNorm[3].isFinite ? max(0.0, rectNorm[3]) : 0.0
        let fx0 = max(0.0, min(1.0, rawX0))
        let fy0 = max(0.0, min(1.0, rawY0))
        let fx1 = max(fx0, min(1.0, rawX0 + rawW))
        let fy1 = max(fy0, min(1.0, rawY0 + rawH))
        let x0 = UInt16((fx0 * 1000.0).rounded())
        let y0 = UInt16((fy0 * 1000.0).rounded())
        let x1 = max(x0, UInt16((fx1 * 1000.0).rounded()))
        let y1 = max(y0, UInt16((fy1 * 1000.0).rounded()))
        return (x: x0, y: y0, w: x1 - x0, h: y1 - y0)
    }

    /// Normalizes a screen-space `CGRect` relative to target `displayBounds` and converts it into
    /// dual-endpoint quantized `norm1000` coordinates (`[x, y, w, h]` in `0...1000`).
    public static func normalizeRectToNorm1000(
        _ rect: CGRect,
        in displayBounds: CGRect
    ) -> (x: UInt16, y: UInt16, w: UInt16, h: UInt16) {
        quantizeRectNormToNorm1000(normalizeRect(rect, in: displayBounds))
    }

    /// Maps canonical cross-platform action names (`press`, `show_menu`, etc.) to macOS `AX*` action identifiers.
    public static func mapActionName(_ action: String) -> String? {
        let trimmed = action.trimmingCharacters(in: .whitespacesAndNewlines)
        switch trimmed.lowercased() {
        case "press", "click", "invoke":
            return kAXPressAction
        case "show_menu", "context_menu":
            return kAXShowMenuAction
        case "increment":
            return kAXIncrementAction
        case "decrement":
            return kAXDecrementAction
        case "confirm":
            return kAXConfirmAction
        case "cancel":
            return kAXCancelAction
        case "raise":
            return kAXRaiseAction
        case "pick":
            return kAXPickAction
        default:
            return trimmed.hasPrefix("AX") ? trimmed : nil
        }
    }

    /// Resets cached snapshot tokens when a session ends, restarts, or emergency-stops.
    /// Synchronously bumps the session epoch so any already-queued `performAction` closures
    /// waiting on `axTreeQueue` immediately cancel without executing OS Accessibility actions.
    public func resetSession() {
        epochLock.withLock { _sessionEpoch &+= 1 }
        axTreeQueue.async {
            self.cachedNodes.removeAll(keepingCapacity: false)
        }
    }

    /// Collects normalized `[0...1]` bounding rects of any secure (`AXSecureTextField` / `AXPasswordField`)
    /// controls visible on `displayBounds` (both focused system element and bounded sparse top-window tree).
    /// Strictly obeys 80ms per-call AX timeout, self-PID guard, zero `kAXValueAttribute` reads,
    /// zero `AXObserver`, and zero Electron `AXManualAccessibility`.
    public func captureSecureFieldRectsNorm(
        displayBounds: CGRect,
        completion: @escaping @Sendable ([CGRect]) -> Void
    ) {
        axTreeQueue.async {
            guard AXIsProcessTrusted(), displayBounds.width > 0, displayBounds.height > 0 else {
                completion([])
                return
            }

            let start = ProcessInfo.processInfo.systemUptime
            let budgetSec: TimeInterval = 0.16
            var rects: [CGRect] = []

            func appendIfSecure(_ el: AXUIElement) {
                guard !InputAndAXEngine.isSelfProcessAXElement(el) else { return }
                AXUIElementSetMessagingTimeout(el, Self.perCallTimeoutSec)
                let role = Self.copyStringAttribute(el, kAXRoleAttribute)
                let subrole = Self.copyStringAttribute(el, kAXSubroleAttribute)
                guard Self.isSecureElement(role: role, subrole: subrole) else { return }
                guard let frame = Self.copyFrame(el),
                      frame.width > 0,
                      frame.height > 0,
                      !frame.intersection(displayBounds).isNull
                else { return }
                let norm = Self.normalizeRect(frame, in: displayBounds)
                if norm.count == 4, norm[2] > 0, norm[3] > 0 {
                    rects.append(CGRect(x: norm[0], y: norm[1], width: norm[2], height: norm[3]))
                }
            }

            // 1. Check the currently focused system element first (catches deep secure fields immediately).
            let sys = AXUIElementCreateSystemWide()
            AXUIElementSetMessagingTimeout(sys, Self.perCallTimeoutSec)
            var focusedRef: CFTypeRef?
            if AXUIElementCopyAttributeValue(sys, kAXFocusedUIElementAttribute as CFString, &focusedRef) == .success,
               let rawFocused = focusedRef,
               CFGetTypeID(rawFocused) == AXUIElementGetTypeID()
            {
                let focusedEl = unsafeDowncast(rawFocused, to: AXUIElement.self)
                appendIfSecure(focusedEl)
            }

            // 2. Bounded BFS over topmost normal window on `displayBounds` (never reading kAXValueAttribute).
            if let resolved = self.resolveTargetRoot(windowId: nil, displayBounds: displayBounds) {
                var queue: [(element: AXUIElement, depth: Int)] = [(resolved.root, 0)]
                var head = 0
                var visited = 0
                let maxVisited = Self.hardMaxNodes * 4

                while head < queue.count {
                    if (ProcessInfo.processInfo.systemUptime - start) >= budgetSec || visited >= maxVisited {
                        break
                    }
                    let (el, depth) = queue[head]
                    head += 1
                    visited += 1
                    guard !InputAndAXEngine.isSelfProcessAXElement(el) else { continue }
                    AXUIElementSetMessagingTimeout(el, Self.perCallTimeoutSec)
                    let role = Self.copyStringAttribute(el, kAXRoleAttribute)
                    let subrole = Self.copyStringAttribute(el, kAXSubroleAttribute)
                    if Self.isSecureElement(role: role, subrole: subrole),
                       let frame = Self.copyFrame(el),
                       frame.width > 0,
                       frame.height > 0,
                       !frame.intersection(displayBounds).isNull
                    {
                        let norm = Self.normalizeRect(frame, in: displayBounds)
                        if norm.count == 4, norm[2] > 0, norm[3] > 0 {
                            rects.append(CGRect(x: norm[0], y: norm[1], width: norm[2], height: norm[3]))
                        }
                    }
                    if depth < Self.hardMaxDepth {
                        let children = Self.copyChildren(el, maxChildren: 48)
                        for child in children {
                            queue.append((child, depth + 1))
                        }
                    }
                }
            }

            completion(rects)
        }
    }

    // MARK: - Live On-Demand Tree Capture & Semantic Execution

    public func captureTree(
        windowId: UInt32?,
        displayBounds: CGRect,
        maxDepth: UInt8,
        maxNodes: UInt16,
        completion: @escaping @Sendable (Result<VelaAxTreeResult, VelaAgentErrorPayload>) -> Void
    ) {
        let limits = Self.clampLimits(maxDepth: maxDepth, maxNodes: maxNodes)
        axTreeQueue.async {
            let start = ProcessInfo.processInfo.systemUptime
            guard AXIsProcessTrusted() else {
                completion(.failure(VelaAgentErrorPayload(
                    code: "PERMISSION_DENIED",
                    message: "Grant Accessibility permission to Vela Host in System Settings",
                    retryable: false
                )))
                return
            }

            guard let resolved = self.resolveTargetRoot(windowId: windowId, displayBounds: displayBounds) else {
                completion(.failure(VelaAgentErrorPayload(
                    code: "TARGET_NOT_FOUND",
                    message: windowId.map { "Window #\($0) not found or excluded" }
                        ?? "No accessible window found on target display",
                    retryable: true
                )))
                return
            }

            self.currentGeneration &+= 1
            if self.currentGeneration == 0 {
                self.currentGeneration = 1
            }
            let generation = self.currentGeneration
            var nextCache: [Int: CachedNode] = [:]
            nextCache.reserveCapacity(limits.nodes)
            var outElements: [VelaAxElementNode] = []
            outElements.reserveCapacity(limits.nodes)

            // BFS traversal so top-level toolbars, buttons, and inputs are captured before deep scroll containers.
            var queue: [(element: AXUIElement, depth: Int)] = [(resolved.root, 0)]
            var head = 0
            var truncated = false
            var visitedCount = 0
            let maxVisited = limits.nodes * 6

            while head < queue.count {
                let elapsed = ProcessInfo.processInfo.systemUptime - start
                if elapsed >= Self.hardWallBudgetSec || outElements.count >= limits.nodes || visitedCount >= maxVisited {
                    truncated = true
                    break
                }

                let (el, depth) = queue[head]
                head += 1
                visitedCount += 1

                if InputAndAXEngine.isSelfProcessAXElement(el) {
                    continue
                }
                AXUIElementSetMessagingTimeout(el, Self.perCallTimeoutSec)

                let role = Self.copyStringAttribute(el, kAXRoleAttribute)
                let subrole = Self.copyStringAttribute(el, kAXSubroleAttribute)
                let isSecure = Self.isSecureElement(role: role, subrole: subrole)

                let title = Self.copyStringAttribute(el, kAXTitleAttribute)
                let desc = title.isEmpty ? Self.copyStringAttribute(el, kAXDescriptionAttribute) : ""
                let name = Self.truncateString(!title.isEmpty ? title : desc, maxChars: 240)

                // HARD SECURITY INVARIANT: never touch kAXValueAttribute on password/secure fields.
                let value: String
                if isSecure {
                    value = ""
                } else if Self.shouldReadValue(forRole: role) {
                    value = Self.truncateString(Self.copyStringAttribute(el, kAXValueAttribute), maxChars: 256)
                } else {
                    value = ""
                }

                let actions: [String]
                if isSecure {
                    actions = []
                } else {
                    var actionsRef: CFArray?
                    _ = AXUIElementCopyActionNames(el, &actionsRef)
                    actions = ((actionsRef as? [String]) ?? []).filter { Self.interestingActions.contains($0) }
                }

                let enabled = Self.copyBoolAttribute(el, kAXEnabledAttribute, defaultValue: true)
                let focused = Self.copyBoolAttribute(el, kAXFocusedAttribute, defaultValue: false)
                let frame = Self.copyFrame(el)
                if role == "AXWindow",
                   let frame,
                   frame.width > 0,
                   frame.height > 0,
                   !Self.intersectsDisplay(frame, displayBounds: resolved.containerBounds)
                {
                    continue
                }
                let rectNorm = frame.map { Self.normalizeRect($0, in: resolved.containerBounds) } ?? [0.0, 0.0, 0.0, 0.0]

                if Self.shouldEmitNode(role: role, name: name, value: value, actions: actions, isSecure: isSecure, focused: focused) {
                    let idx = outElements.count
                    let token = Self.formatToken(generation: generation, index: idx)
                    nextCache[idx] = CachedNode(element: el, isSecure: isSecure)
                    outElements.append(VelaAxElementNode(
                        token: token,
                        role: role,
                        subrole: subrole,
                        name: name,
                        value: value,
                        rectNorm: rectNorm,
                        actions: actions,
                        enabled: enabled,
                        focused: focused,
                        isSecure: isSecure
                    ))
                    if outElements.count >= limits.nodes {
                        truncated = head < queue.count
                        break
                    }
                }

                if depth < limits.depth {
                    let children = Self.copyChildren(el, maxChildren: 48)
                    if children.count >= 48 {
                        truncated = true
                    }
                    for child in children {
                        queue.append((child, depth + 1))
                    }
                }
            }

            self.cachedNodes = nextCache
            let elapsedMs = UInt16(clamping: Int(((ProcessInfo.processInfo.systemUptime - start) * 1000.0).rounded()))
            completion(.success(VelaAxTreeResult(
                generation: generation,
                windowId: resolved.windowId,
                truncated: truncated,
                elapsedMs: elapsedMs,
                elements: outElements
            )))
        }
    }

    public func performAction(
        token: String,
        action: String,
        text: String?,
        completion: @escaping @Sendable (VelaAxActionResult) -> Void
    ) {
        let enqueuedEpoch = currentSessionEpoch()
        axTreeQueue.async {
            guard enqueuedEpoch == self.currentSessionEpoch() else {
                completion(.failure(
                    code: "STALE_ELEMENT",
                    message: "AX action cancelled because the session was reset or emergency-stopped",
                    retryable: false
                ))
                return
            }
            guard AXIsProcessTrusted() else {
                completion(.failure(
                    code: "PERMISSION_DENIED",
                    message: "Grant Accessibility permission to Vela Host in System Settings",
                    retryable: false
                ))
                return
            }
            guard let parsed = Self.parseToken(token) else {
                completion(.failure(
                    code: "TARGET_NOT_FOUND",
                    message: "Malformed element token: \(token)",
                    retryable: false
                ))
                return
            }
            guard parsed.generation == self.currentGeneration else {
                completion(.failure(
                    code: "STALE_ELEMENT",
                    message: "Element token \(token) belongs to an outdated snapshot (current generation: \(self.currentGeneration))",
                    retryable: true
                ))
                return
            }
            guard let cached = self.cachedNodes[parsed.index] else {
                completion(.failure(
                    code: "TARGET_NOT_FOUND",
                    message: "Element index \(parsed.index) not found in generation \(parsed.generation)",
                    retryable: true
                ))
                return
            }
            if cached.isSecure {
                completion(.failure(
                    code: "SECURE_FIELD_BLOCKED",
                    message: "Direct AX actions against secure password fields are blocked by host policy",
                    retryable: false
                ))
                return
            }
            guard !InputAndAXEngine.isSelfProcessAXElement(cached.element) else {
                completion(.failure(
                    code: "PERMISSION_DENIED",
                    message: "Refused self-process AX action on VelaHost",
                    retryable: false
                ))
                return
            }

            let el = cached.element
            AXUIElementSetMessagingTimeout(el, Self.perCallTimeoutSec)
            let normalizedAction = action.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

            let err: AXError
            if normalizedAction == "focus" {
                err = AXUIElementSetAttributeValue(el, kAXFocusedAttribute as CFString, kCFBooleanTrue)
            } else if normalizedAction == "set_value" {
                guard let payload = text else {
                    completion(.failure(
                        code: "NOT_SUPPORTED",
                        message: "set_value requires a non-nil text payload",
                        retryable: false
                    ))
                    return
                }
                err = AXUIElementSetAttributeValue(el, kAXValueAttribute as CFString, payload as CFString)
            } else if let axAction = Self.mapActionName(action) {
                err = AXUIElementPerformAction(el, axAction as CFString)
            } else {
                completion(.failure(
                    code: "NOT_SUPPORTED",
                    message: "Unsupported AX action: \(action)",
                    retryable: false
                ))
                return
            }

            switch err {
            case .success:
                completion(.success())
            case .invalidUIElement:
                completion(.failure(
                    code: "STALE_ELEMENT",
                    message: "Target UI element is no longer valid",
                    retryable: true
                ))
            case .cannotComplete:
                completion(.failure(
                    code: "TIMEOUT_80MS",
                    message: "AX action timed out or could not complete within 80ms",
                    retryable: true
                ))
            case .apiDisabled, .notImplemented:
                completion(.failure(
                    code: "PERMISSION_DENIED",
                    message: "Accessibility API unavailable or not implemented on target control",
                    retryable: false
                ))
            case .actionUnsupported, .attributeUnsupported:
                completion(.failure(
                    code: "NOT_SUPPORTED",
                    message: "Control does not support action '\(action)'",
                    retryable: false
                ))
            default:
                completion(.failure(
                    code: "NOT_SUPPORTED",
                    message: "AX action '\(action)' failed with AXError(\(err.rawValue))",
                    retryable: true
                ))
            }
        }
    }

    // MARK: - Private Helpers

    private static let interestingActions: Set<String> = [
        kAXPressAction,
        kAXShowMenuAction,
        kAXConfirmAction,
        kAXCancelAction,
        kAXIncrementAction,
        kAXDecrementAction,
        kAXRaiseAction,
        kAXPickAction,
    ]

    private static let interactiveRoles: Set<String> = [
        "AXButton",
        "AXTextField",
        "AXTextArea",
        "AXSearchField",
        "AXComboBox",
        "AXCheckBox",
        "AXRadioButton",
        "AXPopUpButton",
        "AXMenuButton",
        "AXMenuItem",
        "AXTab",
        "AXLink",
        "AXSlider",
        "AXStaticText",
        "AXDisclosureTriangle",
        "AXSegmentedControl",
        "AXToolbar",
    ]

    private static func shouldReadValue(forRole role: String) -> Bool {
        switch role {
        case "AXTextField", "AXSearchField", "AXComboBox", "AXCheckBox", "AXRadioButton", "AXStaticText", "AXSlider":
            return true
        default:
            return false
        }
    }

    private static func shouldEmitNode(
        role: String,
        name: String,
        value: String,
        actions: [String],
        isSecure: Bool,
        focused: Bool
    ) -> Bool {
        if isSecure || focused || !actions.isEmpty {
            return true
        }
        if interactiveRoles.contains(role) && (!name.isEmpty || !value.isEmpty) {
            return true
        }
        return false
    }

    private struct ResolvedRoot {
        let root: AXUIElement
        let windowId: UInt32?
        let containerBounds: CGRect
    }

    private func resolveTargetRoot(windowId: UInt32?, displayBounds: CGRect) -> ResolvedRoot? {
        guard displayBounds.width > 0, displayBounds.height > 0 else {
            return nil
        }
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }

        let candidates: [WindowCandidate] = list.compactMap { info in
            guard let wid = info[kCGWindowNumber as String] as? UInt32,
                  let pid = info[kCGWindowOwnerPID as String] as? pid_t,
                  let boundsDict = info[kCGWindowBounds as String] as? [String: CGFloat]
            else { return nil }
            let layer = (info[kCGWindowLayer as String] as? Int) ?? -1
            let rect = CGRect(
                x: boundsDict["X"] ?? 0,
                y: boundsDict["Y"] ?? 0,
                width: boundsDict["Width"] ?? 0,
                height: boundsDict["Height"] ?? 0
            )
            return WindowCandidate(windowId: wid, pid: pid, layer: layer, bounds: rect)
        }

        // Cull cross-display windows BEFORE resolving/traversing, and normalize ALL `rectNorm`
        // strictly relative to the target display's `displayBounds` (never window-relative).
        guard let chosen = Self.selectTargetWindow(
            from: candidates,
            windowId: windowId,
            displayBounds: displayBounds
        ) else {
            return nil
        }
        guard !InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: chosen.pid) else { return nil }

        let appEl = AXUIElementCreateApplication(chosen.pid)
        AXUIElementSetMessagingTimeout(appEl, Self.perCallTimeoutSec)

        var winsRef: CFTypeRef?
        let containerBounds = displayBounds
        if AXUIElementCopyAttributeValue(appEl, kAXWindowsAttribute as CFString, &winsRef) == .success,
           let wins = winsRef as? [AXUIElement]
        {
            for win in wins {
                var wid: CGWindowID = 0
                if _velaAxTreeGetWindow(win, &wid) == .success && wid == chosen.windowId {
                    AXUIElementSetMessagingTimeout(win, Self.perCallTimeoutSec)
                    return ResolvedRoot(root: win, windowId: chosen.windowId, containerBounds: containerBounds)
                }
            }
            if let onDisplayFallback = wins.first(where: { win in
                AXUIElementSetMessagingTimeout(win, Self.perCallTimeoutSec)
                guard let frame = Self.copyFrame(win) else { return false }
                return Self.intersectsDisplay(frame, displayBounds: displayBounds)
            }) {
                return ResolvedRoot(root: onDisplayFallback, windowId: chosen.windowId, containerBounds: containerBounds)
            }
        }
        return ResolvedRoot(root: appEl, windowId: chosen.windowId, containerBounds: containerBounds)
    }

    private static func copyStringAttribute(_ el: AXUIElement, _ attr: String) -> String {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attr as CFString, &ref) == .success else { return "" }
        if let str = ref as? String {
            return str
        }
        if let num = ref as? NSNumber {
            return num.stringValue
        }
        return ""
    }

    private static func copyBoolAttribute(_ el: AXUIElement, _ attr: String, defaultValue: Bool) -> Bool {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, attr as CFString, &ref) == .success else { return defaultValue }
        if let num = ref as? NSNumber {
            return num.boolValue
        }
        return defaultValue
    }

    private static func copyFrame(_ el: AXUIElement) -> CGRect? {
        var posRef: CFTypeRef?
        var sizeRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXPositionAttribute as CFString, &posRef) == .success,
              AXUIElementCopyAttributeValue(el, kAXSizeAttribute as CFString, &sizeRef) == .success,
              let posVal = posRef,
              let sizeVal = sizeRef,
              CFGetTypeID(posVal) == AXValueGetTypeID(),
              CFGetTypeID(sizeVal) == AXValueGetTypeID()
        else { return nil }
        var pt = CGPoint.zero
        var sz = CGSize.zero
        let axPos = unsafeDowncast(posVal, to: AXValue.self)
        let axSize = unsafeDowncast(sizeVal, to: AXValue.self)
        guard AXValueGetValue(axPos, .cgPoint, &pt),
              AXValueGetValue(axSize, .cgSize, &sz)
        else { return nil }
        return CGRect(origin: pt, size: sz)
    }

    private static func copyChildren(_ el: AXUIElement, maxChildren: Int) -> [AXUIElement] {
        var ref: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &ref) == .success,
              let arr = ref as? [AXUIElement]
        else { return [] }
        if arr.count <= maxChildren {
            return arr
        }
        return Array(arr.prefix(maxChildren))
    }

    private static func truncateString(_ str: String, maxChars: Int) -> String {
        let trimmed = str.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.count <= maxChars {
            return trimmed
        }
        return String(trimmed.prefix(maxChars))
    }
}
