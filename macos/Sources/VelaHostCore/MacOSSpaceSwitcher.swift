import ColorSync
import CoreFoundation
import CoreGraphics
import Darwin
import Foundation

/// Reliable macOS Spaces (Virtual Desktop) switcher using native WindowServer Dock-swipe
/// `CGEvent`s posted to `.cgSessionEventTap`.
///
/// Why Dock-swipe instead of synthetic `⌃←` / `⌃→` keyboard `CGEvent`s:
/// 1. On modern macOS (verified on macOS 27.0.1), WindowServer/Dock ignores synthetic
///    keyboard `CGEvent`s for SymbolicHotKeys 79/81 (`⌃←`/`⌃→`) regardless of flags/tap.
/// 2. Posting keyboard events to `.cghidEventTap` resets `.hidSystemState` physical idle
///    telemetry, which tripped Vela's 1.5s single-seat HID guard on subsequent gestures.
/// 3. Dock-swipe `CGEvent`s posted to `.cgSessionEventTap` work regardless of user keyboard
///    shortcut settings, never risk stuck Control modifiers or app shortcut collisions,
///    preserve `.hidSystemState` idle time, and target the exact display under the cursor.
/// 4. On macOS 27+, Dock requires an appended IOHID fluid-touch queue attribute (`tag 4205`)
///    plus a companion gesture event (`type 29`) AND strict boundary clamping (overshooting
///    past Space 0 or Space N-1 can wedge Dock on macOS 27).
public final class MacOSSpaceSwitcher: @unchecked Sendable {
    public struct DisplaySpacesInfo: Equatable, Sendable {
        public let displayKey: String
        public let spaceIds: [UInt64]
        public let currentIndex: Int

        public init(displayKey: String, spaceIds: [UInt64], currentIndex: Int) {
            self.displayKey = displayKey
            self.spaceIds = spaceIds
            self.currentIndex = currentIndex
        }
    }

    public enum SwitchPlan: Equatable, Sendable {
        case proceed(targetIndex: Int)
        case blockedAtBoundary
    }

    private struct SpacePrediction {
        let index: Int
        let uptime: TimeInterval
    }

    private static let kCGSEventTypeField = CGEventField(rawValue: 55)!
    private static let kCGEventGestureHIDType = CGEventField(rawValue: 110)!
    private static let kCGEventGestureSwipeMotion = CGEventField(rawValue: 123)!
    private static let kCGEventGestureSwipeProgress = CGEventField(rawValue: 124)!
    private static let kCGEventGestureSwipePositionX = CGEventField(rawValue: 125)!
    private static let kCGEventGestureSwipeVelocityX = CGEventField(rawValue: 129)!
    private static let kCGEventGestureSwipeVelocityY = CGEventField(rawValue: 130)!
    private static let kCGEventGesturePhase = CGEventField(rawValue: 132)!
    private static let kCGEventGesturePhaseAlias = CGEventField(rawValue: 134)!
    private static let kCGEventGestureZoomDeltaY = CGEventField(rawValue: 138)!
    private static let kCGEventSourceTimestampAlias = CGEventField(rawValue: 169)!

    private static let kCGSEventGesture: Int64 = 29
    private static let kCGSEventDockControl: Int64 = 30
    private static let kIOHIDEventTypeVelocity: UInt32 = 9
    private static let kIOHIDEventTypeDockSwipe: UInt32 = 23
    private static let kIOHIDGestureFlavorDockPrimary: UInt16 = 3
    public static let kCGGestureMotionHorizontal: UInt16 = 1
    private static let kIOHIDQueueAttributeFieldId: UInt16 = 4205

    private static let kCGSGesturePhaseBegan: UInt8 = 1
    private static let kCGSGesturePhaseChanged: UInt8 = 2
    private static let kCGSGesturePhaseEnded: UInt8 = 4

    /// Smallest non-zero 16.16 fixed-point progress avoids visual bounce while preserving direction.
    public static let minimalSwipeProgress: Double = 0.000016
    /// Natural animated slide fling velocity: reliably commits Space switches on high-DPI Retina
    /// displays while preserving macOS's native smooth sliding Space transition (unlike `2000+`
    /// instant-jump flings that skip animation).
    public static let modernFlingVelocity: Double = 85.0
    public static let legacyFlingVelocity: Double = 60.0
    public static let predictionTtlSec: TimeInterval = 0.90

    public static let missionControlNotificationName = "com.apple.expose.awake"
    public static let appExposeNotificationName = "com.apple.expose.front.awake"

    private let lock = NSLock()
    private var predictions: [String: SpacePrediction] = [:]

    public init() {}

    // MARK: - Pure Testable Logic

    /// Returns true on macOS 27+ where WindowServer/Dock requires IOHID queue augmentation
    /// (`tag 4205`) and companion gesture events on DockSwipe `CGEvent`s.
    public static func requiresAugmentedDockSwipe(osMajorVersion: Int) -> Bool {
        osMajorVersion >= 27
    }

    /// Reads the true OS product major version via `kern.osproductversion` (immune to SDK
    /// compatibility shimming), falling back to `ProcessInfo.operatingSystemVersion`.
    public static func currentMacOSMajorVersion() -> Int {
        var size: Int = 0
        if sysctlbyname("kern.osproductversion", nil, &size, nil, 0) == 0, size > 0 {
            var buf = [CChar](repeating: 0, count: size)
            if sysctlbyname("kern.osproductversion", &buf, &size, nil, 0) == 0 {
                let bytes = buf.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }
                let version = String(decoding: bytes, as: UTF8.self)
                if let first = version.split(separator: ".").first, let major = Int(first) {
                    return major
                }
            }
        }
        return ProcessInfo.processInfo.operatingSystemVersion.majorVersion
    }

    /// Computes the DockSwipe progress/velocity sign on macOS 27+ respecting natural scrolling.
    /// `direction > 0` always switches to the right/next Space; `direction < 0` switches left/prev.
    public static func modernDockSwipeSign(direction: Int8, naturalScrolling: Bool) -> Double {
        let baseSign: Double = (direction > 0) ? -1.0 : 1.0
        return naturalScrolling ? baseSign : -baseSign
    }

    /// Computes the classic DockSwipe progress/velocity sign on macOS 14-26.
    public static func legacyDockSwipeSign(direction: Int8) -> Double {
        (direction > 0) ? 1.0 : -1.0
    }

    /// Converts a floating-point value to signed 16.16 fixed-point, preserving a minimal non-zero
    /// step (`±1`) whenever `value != 0`.
    public static func fixedPoint16_16(_ value: Double) -> Int32 {
        guard value.isFinite else { return 0 }
        let scaled = value * 65536.0
        if scaled >= Double(Int32.max) { return Int32.max }
        if scaled <= Double(Int32.min) { return Int32.min }
        let truncated = Int32(scaled)
        if truncated == 0 && value != 0.0 {
            return value > 0.0 ? 1 : -1
        }
        return truncated
    }

    /// Pure boundary + rapid-burst Space-index planner ensuring we never overshoot `< 0` or
    /// `>= spaceCount` (which can wedge Dock on macOS 27).
    public static func planSpaceSwitchStep(
        spaceCount: Int,
        currentIndex: Int,
        predictedIndex: Int?,
        predictedAgeSec: TimeInterval?,
        direction: Int8,
        predictionTtlSec: TimeInterval = MacOSSpaceSwitcher.predictionTtlSec
    ) -> SwitchPlan {
        guard spaceCount > 1, direction != 0 else {
            return .blockedAtBoundary
        }
        let clampedCurrent = max(0, min(spaceCount - 1, currentIndex))
        let baseIndex: Int
        if let predictedIndex,
           let age = predictedAgeSec,
           age >= 0,
           age < predictionTtlSec {
            baseIndex = max(0, min(spaceCount - 1, predictedIndex))
        } else {
            baseIndex = clampedCurrent
        }
        let step = direction > 0 ? 1 : -1
        let target = baseIndex + step
        guard target >= 0 && target < spaceCount else {
            return .blockedAtBoundary
        }
        return .proceed(targetIndex: target)
    }

    /// Builds the little-endian `IOHIDSystemQueueElement` binary payload (`68` bytes without
    /// velocity child, `96` bytes with velocity child) expected by macOS 27+ DockSwipe events.
    public static func buildDockSwipeIOHIDPayload(
        timestamp: UInt64,
        phase: UInt8,
        motion: UInt16 = kCGGestureMotionHorizontal,
        progress: Double,
        positionX: Double = 0.1,
        velocityX: Double
    ) -> Data {
        let includeVelocity = (velocityX != 0.0 || phase == kCGSGesturePhaseEnded)
        let eventCount: UInt32 = includeVelocity ? 2 : 1
        var out = Data()
        out.reserveCapacity(includeVelocity ? 96 : 68)

        // IOHIDSystemQueueElementHeader (28 bytes)
        appendLE(&out, timestamp)
        appendLE(&out, UInt64(0)) // sender_id
        appendLE(&out, UInt32(0)) // options
        appendLE(&out, UInt32(0)) // attribute_length
        appendLE(&out, eventCount)

        // IOHIDFluidTouchGestureData (40 bytes)
        appendLE(&out, UInt32(40)) // base.size
        appendLE(&out, kIOHIDEventTypeDockSwipe) // base.type (23)
        appendLE(&out, UInt32(phase) << 24) // base.options
        out.append(contentsOf: [0, 0, 0, 0]) // base.depth (0) + reserved[3]
        appendLE(&out, fixedPoint16_16(positionX)) // position_x
        appendLE(&out, Int32(0)) // position_y
        appendLE(&out, Int32(0)) // position_z
        appendLE(&out, UInt32(0)) // swipe_mask
        appendLE(&out, motion) // gesture_motion
        appendLE(&out, kIOHIDGestureFlavorDockPrimary) // gesture_flavor (3)
        appendLE(&out, fixedPoint16_16(progress)) // swipe_progress

        // Optional IOHIDVelocityEventData (28 bytes)
        if includeVelocity {
            appendLE(&out, UInt32(28)) // base.size
            appendLE(&out, kIOHIDEventTypeVelocity) // base.type (9)
            appendLE(&out, UInt32(0)) // base.options
            out.append(contentsOf: [1, 0, 0, 0]) // base.depth (1) + reserved[3]
            appendLE(&out, fixedPoint16_16(velocityX)) // velocity_x
            appendLE(&out, Int32(0)) // velocity_y
            appendLE(&out, Int32(0)) // velocity_z
        }

        return out
    }

    /// Appends the 4-byte big-endian Tag `(payloadLength, 4205)` and `iohidPayload` onto a
    /// format-version-2 serialized `CGEvent` buffer (`CGEventCreateData`).
    public static func augmentCGEventData(_ rawEventData: Data, iohidPayload: Data) -> Data? {
        guard rawEventData.count >= 4,
              rawEventData[rawEventData.startIndex] == 0,
              rawEventData[rawEventData.startIndex + 1] == 0,
              rawEventData[rawEventData.startIndex + 2] == 0,
              rawEventData[rawEventData.startIndex + 3] == 2 else {
            return nil
        }
        guard !iohidPayload.isEmpty, iohidPayload.count <= Int(UInt16.max) else {
            return nil
        }
        let len16 = UInt16(iohidPayload.count)
        let field16 = kIOHIDQueueAttributeFieldId
        var out = Data(capacity: rawEventData.count + 4 + iohidPayload.count)
        out.append(rawEventData)
        out.append(UInt8((len16 >> 8) & 0xFF))
        out.append(UInt8(len16 & 0xFF))
        out.append(UInt8((field16 >> 8) & 0xFF))
        out.append(UInt8(field16 & 0xFF))
        out.append(iohidPayload)
        return out
    }

    // MARK: - Live Execution

    /// Switches Spaces left (`-1`) or right (`+1`) on the specified display.
    /// Returns `false` if blocked at the first/last Space boundary or on a single-Space display.
    @discardableResult
    public func switchSpace(
        direction: Int8,
        displayID: CGDirectDisplayID? = nil,
        displayBounds: CGRect? = nil,
        cursorPoint: CGPoint? = nil
    ) -> Bool {
        guard direction != 0 else { return false }

        let now = ProcessInfo.processInfo.systemUptime
        let displaySpaces = Self.queryDisplaySpaces(for: displayID)
        var plannedTarget: (key: String, index: Int)?

        if let info = displaySpaces {
            let existingPred: SpacePrediction? = lock.withLock { predictions[info.displayKey] }
            let predAge = existingPred.map { now - $0.uptime }
            let plan = Self.planSpaceSwitchStep(
                spaceCount: info.spaceIds.count,
                currentIndex: info.currentIndex,
                predictedIndex: existingPred?.index,
                predictedAgeSec: predAge,
                direction: direction
            )
            switch plan {
            case .blockedAtBoundary:
                return false
            case let .proceed(targetIndex):
                plannedTarget = (info.displayKey, targetIndex)
            }
        }

        // Ensure cursor sits inside target display bounds so multi-display ("Displays have
        // separate Spaces") switches the streamed monitor rather than another physical monitor.
        var eventLocation: CGPoint?
        if let bounds = displayBounds, bounds.width > 0, bounds.height > 0 {
            let fallbackPt = cursorPoint ?? CGPoint(x: bounds.midX, y: bounds.midY)
            if let liveLoc = CGEvent(source: nil)?.location, bounds.contains(liveLoc) {
                eventLocation = liveLoc
            } else {
                CGWarpMouseCursorPosition(fallbackPt)
                eventLocation = fallbackPt
            }
        }

        let ok: Bool
        if Self.requiresAugmentedDockSwipe(osMajorVersion: Self.currentMacOSMajorVersion()) {
            let natural = Self.isNaturalScrollingEnabled()
            let sign = Self.modernDockSwipeSign(direction: direction, naturalScrolling: natural)
            ok = postModernDockSwipeSequence(sign: sign, location: eventLocation)
        } else {
            let sign = Self.legacyDockSwipeSign(direction: direction)
            ok = postLegacyDockSwipeSequence(sign: sign, location: eventLocation)
        }

        if ok, let target = plannedTarget {
            lock.withLock {
                predictions[target.key] = SpacePrediction(index: target.index, uptime: now)
            }
        }
        return ok
    }

    /// Triggers a native macOS Dock notification (e.g. Mission Control `"com.apple.expose.awake"`
    /// or App Exposé `"com.apple.expose.front.awake"`) via dynamically loaded
    /// `CoreDockSendNotification` without synthesizing `Control` keyboard events that can leak
    /// into Electron/Chromium apps or poison modifier flags.
    @discardableResult
    public func triggerDockNotification(_ notificationName: String) -> Bool {
        guard !notificationName.isEmpty,
              let coreDock = CoreDockFunctions.shared else {
            return false
        }
        coreDock.sendNotification(notificationName as CFString, nil)
        return true
    }

    // MARK: - DockSwipe Posting

    private func postModernDockSwipeSequence(sign: Double, location: CGPoint?) -> Bool {
        let phases: [UInt8] = [Self.kCGSGesturePhaseBegan, Self.kCGSGesturePhaseChanged, Self.kCGSGesturePhaseEnded]
        for phase in phases {
            guard postModernDockSwipePhase(phase: phase, sign: sign, location: location) else {
                return false
            }
        }
        return true
    }

    private func postModernDockSwipePhase(phase: UInt8, sign: Double, location: CGPoint?) -> Bool {
        guard let baseEvent = CGEvent(source: nil) else { return false }
        let progress = sign * Self.minimalSwipeProgress
        let velocity = (phase == Self.kCGSGesturePhaseEnded) ? (sign * Self.modernFlingVelocity) : 0.0
        let nowTicks = mach_absolute_time()

        if let location {
            baseEvent.location = location
        }
        baseEvent.setIntegerValueField(Self.kCGSEventTypeField, value: Self.kCGSEventDockControl)
        baseEvent.setIntegerValueField(Self.kCGEventGestureHIDType, value: Int64(Self.kIOHIDEventTypeDockSwipe))
        baseEvent.setIntegerValueField(Self.kCGEventGesturePhase, value: Int64(phase))
        baseEvent.setIntegerValueField(Self.kCGEventGestureSwipeMotion, value: Int64(Self.kCGGestureMotionHorizontal))
        baseEvent.setDoubleValueField(Self.kCGEventGestureSwipeProgress, value: progress)
        baseEvent.setIntegerValueField(Self.kCGEventGesturePhaseAlias, value: Int64(phase))
        baseEvent.setDoubleValueField(Self.kCGEventGestureZoomDeltaY, value: 3.0)
        baseEvent.setDoubleValueField(Self.kCGEventSourceTimestampAlias, value: Double(nowTicks))
        baseEvent.setDoubleValueField(Self.kCGEventGestureSwipePositionX, value: 0.1)
        if phase == Self.kCGSGesturePhaseEnded {
            baseEvent.setDoubleValueField(Self.kCGEventGestureSwipeVelocityX, value: velocity)
        }

        guard let rawData = baseEvent.data else { return false }
        let timestamp = baseEvent.timestamp != 0 ? baseEvent.timestamp : nowTicks
        let payload = Self.buildDockSwipeIOHIDPayload(
            timestamp: timestamp,
            phase: phase,
            progress: progress,
            velocityX: velocity
        )
        guard let augmentedData = Self.augmentCGEventData(rawData as Data, iohidPayload: payload),
              let augmentedEvent = CGEvent(withDataAllocator: kCFAllocatorDefault, data: augmentedData as CFData),
              let companionEvent = CGEvent(source: nil) else {
            return false
        }

        if let location {
            augmentedEvent.location = location
            companionEvent.location = location
        }
        companionEvent.setIntegerValueField(Self.kCGSEventTypeField, value: Self.kCGSEventGesture)

        augmentedEvent.post(tap: .cgSessionEventTap)
        companionEvent.post(tap: .cgSessionEventTap)
        return true
    }

    private func postLegacyDockSwipeSequence(sign: Double, location: CGPoint?) -> Bool {
        let phases: [UInt8] = [Self.kCGSGesturePhaseBegan, Self.kCGSGesturePhaseChanged, Self.kCGSGesturePhaseEnded]
        let progress = sign * Self.minimalSwipeProgress
        let velocity = sign * Self.legacyFlingVelocity
        for phase in phases {
            guard let ev = CGEvent(source: nil) else { return false }
            if let location {
                ev.location = location
            }
            ev.setIntegerValueField(Self.kCGSEventTypeField, value: Self.kCGSEventDockControl)
            ev.setIntegerValueField(Self.kCGEventGestureHIDType, value: Int64(Self.kIOHIDEventTypeDockSwipe))
            ev.setIntegerValueField(Self.kCGEventGesturePhase, value: Int64(phase))
            ev.setIntegerValueField(Self.kCGEventGestureSwipeMotion, value: Int64(Self.kCGGestureMotionHorizontal))
            ev.setDoubleValueField(Self.kCGEventGestureSwipeProgress, value: progress)
            ev.setDoubleValueField(Self.kCGEventGestureSwipeVelocityX, value: velocity)
            ev.setDoubleValueField(Self.kCGEventGestureSwipeVelocityY, value: velocity)
            ev.post(tap: .cgSessionEventTap)
        }
        return true
    }

    // MARK: - Dynamic SkyLight / Preferences Queries

    private static func isNaturalScrollingEnabled() -> Bool {
        CFPreferencesAppSynchronize(kCFPreferencesAnyApplication)
        var valid: DarwinBoolean = false
        let natural = CFPreferencesGetAppBooleanValue(
            "com.apple.swipescrolldirection" as CFString,
            kCFPreferencesAnyApplication,
            &valid
        )
        return valid.boolValue ? natural : true
    }

    private struct CoreDockFunctions {
        typealias SendNotificationFn = @convention(c) (CFString, UnsafeMutableRawPointer?) -> Void

        let sendNotification: SendNotificationFn

        static let shared: CoreDockFunctions? = {
            let paths = [
                "/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices",
                "/System/Library/Frameworks/ApplicationServices.framework/Frameworks/HIServices.framework/HIServices",
            ]
            for path in paths {
                if let handle = dlopen(path, RTLD_LAZY),
                   let sym = dlsym(handle, "CoreDockSendNotification") {
                    return CoreDockFunctions(
                        sendNotification: unsafeBitCast(sym, to: SendNotificationFn.self)
                    )
                }
            }
            return nil
        }()
    }

    private struct SkyLightFunctions {
        typealias MainConnectionIDFn = @convention(c) () -> Int32
        typealias CopyManagedDisplaySpacesFn = @convention(c) (Int32) -> UnsafeRawPointer?

        let mainConnectionID: MainConnectionIDFn
        let copyManagedDisplaySpaces: CopyManagedDisplaySpacesFn

        static let shared: SkyLightFunctions? = {
            guard let handle = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY),
                  let cidSym = dlsym(handle, "SLSMainConnectionID"),
                  let spacesSym = dlsym(handle, "SLSCopyManagedDisplaySpaces") else {
                return nil
            }
            return SkyLightFunctions(
                mainConnectionID: unsafeBitCast(cidSym, to: MainConnectionIDFn.self),
                copyManagedDisplaySpaces: unsafeBitCast(spacesSym, to: CopyManagedDisplaySpacesFn.self)
            )
        }()
    }

    private static func displayUUIDString(for displayID: CGDirectDisplayID) -> String? {
        guard let uuidUnmanaged = CGDisplayCreateUUIDFromDisplayID(displayID) else {
            return nil
        }
        let uuid = uuidUnmanaged.takeRetainedValue()
        guard let cfStr = CFUUIDCreateString(kCFAllocatorDefault, uuid) else {
            return nil
        }
        return cfStr as String
    }

    /// Queries the live Spaces list and active Space index for `displayID` via dynamically loaded
    /// SkyLight symbols (`SLSCopyManagedDisplaySpaces`). Returns `nil` if unavailable.
    public static func queryDisplaySpaces(for displayID: CGDirectDisplayID?) -> DisplaySpacesInfo? {
        guard let sl = SkyLightFunctions.shared else { return nil }
        let cid = sl.mainConnectionID()
        guard cid != 0, let rawArray = sl.copyManagedDisplaySpaces(cid) else { return nil }
        let cfArray = Unmanaged<CFArray>.fromOpaque(rawArray).takeRetainedValue()
        guard let displayDicts = cfArray as? [[String: Any]], !displayDicts.isEmpty else {
            return nil
        }

        let targetDisplayID = displayID ?? CGMainDisplayID()
        let targetUUID = displayUUIDString(for: targetDisplayID)?.uppercased()
        let isMainTarget = (targetDisplayID == CGMainDisplayID())

        let matched: [String: Any]? = displayDicts.first { dict in
            guard let rawId = dict["Display Identifier"] as? String else { return false }
            let upper = rawId.uppercased()
            if let targetUUID, upper == targetUUID { return true }
            if isMainTarget && upper == "MAIN" { return true }
            return false
        } ?? (displayDicts.count == 1 ? displayDicts[0] : nil)

        guard let entry = matched else { return nil }
        let displayKey = (entry["Display Identifier"] as? String) ?? targetUUID ?? "Main"
        let currentDict = entry["Current Space"] as? [String: Any]
        let currentSpaceId = extractSpaceID(from: currentDict)
        let rawSpaces = entry["Spaces"] as? [[String: Any]] ?? []
        let spaceIds = rawSpaces.compactMap { extractSpaceID(from: $0) }
        guard !spaceIds.isEmpty else { return nil }

        let currentIndex: Int
        if let currentSpaceId, let idx = spaceIds.firstIndex(of: currentSpaceId) {
            currentIndex = idx
        } else {
            currentIndex = 0
        }
        return DisplaySpacesInfo(displayKey: displayKey, spaceIds: spaceIds, currentIndex: currentIndex)
    }

    private static func extractSpaceID(from dict: [String: Any]?) -> UInt64? {
        guard let dict else { return nil }
        if let num = dict["id64"] as? NSNumber { return num.uint64Value }
        if let num = dict["ManagedSpaceID"] as? NSNumber { return num.uint64Value }
        return nil
    }

    private static func appendLE<T: FixedWidthInteger>(_ data: inout Data, _ value: T) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { bytes in
            data.append(contentsOf: bytes)
        }
    }
}
