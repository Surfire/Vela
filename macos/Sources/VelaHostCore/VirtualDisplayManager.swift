import CoreGraphics
import CVelaCore
import Foundation

/// Relative placement of Vela's virtual display against the Mac's primary display.
public enum VelaDisplayPlacement: Int, Sendable, Equatable {
    /// 1px diagonal corner touch so physical Mac mouse never wanders off accidentally (default for phones).
    case corner = 0
    /// Flush right edge of main display — physical mouse & windows glide across like Sidecar (default for tablets).
    case right = 1
    /// Flush left edge of main display.
    case left = 2

    public init(wireValue: String) {
        switch wireValue.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "right": self = .right
        case "left": self = .left
        default: self = .corner
        }
    }

    public var wireValue: String {
        switch self {
        case .corner: return "corner"
        case .right: return "right"
        case .left: return "left"
        }
    }
}

/// Manages a single session-scoped HiDPI virtual display with:
/// - Paired Portrait + Landscape modes at 60Hz or 120Hz on the same CGDirectDisplayID (zero replug flicker)
/// - Configurable placement (`corner`, `right`, `left`) relative to the main display
/// - On-demand session lifecycle (immediate teardown on explicit disconnect, 20s grace on sudden drop)
public final class VirtualDisplayManager: @unchecked Sendable {
    private let lock = NSLock()
    private var shim: VelaVirtualDisplayShim?
    private var teardownWorkItem: DispatchWorkItem?
    private var teardownGeneration: UInt64 = 0
    private var logicalLong: UInt32 = 1200
    private var logicalShort: UInt32 = 540
    private var currentScale: UInt8 = 2
    private var currentOrientation: VelaOrientation = .portrait
    private var currentRefreshHz: UInt16 = 60
    private var currentPlacement: VelaDisplayPlacement = .corner

    public init() {}

    public var displayID: CGDirectDisplayID? {
        lock.lock()
        defer { lock.unlock() }
        guard let s = shim, s.displayID != kCGNullDirectDisplay else { return nil }
        return s.displayID
    }

    public var refreshHz: UInt16 {
        lock.withLock { currentRefreshHz }
    }

    public var placement: VelaDisplayPlacement {
        lock.withLock { currentPlacement }
    }

    public var currentBounds: CGRect {
        guard let id = displayID else { return CGDisplayBounds(CGMainDisplayID()) }
        return CGDisplayBounds(id)
    }

    /// Normalizes a requested refresh rate into supported macOS virtual display rates (`60` or `120` Hz).
    public static func normalizeRefreshHz(_ hz: UInt16) -> UInt16 {
        hz >= 90 ? 120 : 60
    }

    /// Pure placement origin math mirroring `VelaVirtualDisplayShim.applyPlacement:`.
    public static func origin(
        for placement: VelaDisplayPlacement,
        mainBounds: CGRect,
        virtualLogicalWidth: UInt32
    ) -> CGPoint {
        switch placement {
        case .corner:
            return CGPoint(x: mainBounds.maxX - 1, y: mainBounds.maxY - 1)
        case .right:
            return CGPoint(x: mainBounds.maxX, y: mainBounds.minY)
        case .left:
            return CGPoint(x: mainBounds.minX - CGFloat(virtualLogicalWidth), y: mainBounds.minY)
        }
    }

    /// Computes even-aligned logical dimensions clamped cleanly for Phone, Foldable, and 11"-13" Tablet
    /// readability & exact 1:1 native panel matching (2pt logical = 4px physical @2x, 2px @1x).
    public static func computeLogicalDims(physWidth: UInt16, physHeight: UInt16, scale: UInt8) -> (long: UInt32, short: UInt32, scale: UInt8) {
        let s: UInt32 = scale >= 2 ? 2 : 1
        let rawLong = max(UInt32(physWidth), UInt32(physHeight))
        let rawShort = min(UInt32(physWidth), UInt32(physHeight))
        // Support phones (640x360+) through foldables and 11"-13" tablets (up to 1920x1200 @2x = 3840x2400).
        let clampedLong = min(max(rawLong / s, 640), 1920)
        let clampedShort = min(max(rawShort / s, 360), 1200)
        // Align to even logical points so exact resolutions like 2800x1260 @2x (1400x630pt) match 1:1.
        let alignedLong = (clampedLong / 2) * 2
        let alignedShort = (clampedShort / 2) * 2
        return (alignedLong, alignedShort, UInt8(s))
    }

    /// Computes aspect-accurate physical panel dimensions in millimeters from client logical geometry and scale
    /// (~110 pt/in @2x Retina, ~96 pt/in @1x) instead of a hardcoded square 155x155mm panel.
    public static func computeSizeInMillimeters(
        logicalLong: UInt32,
        logicalShort: UInt32,
        scale: UInt8,
        portrait: Bool
    ) -> CGSize {
        let logW = portrait ? logicalShort : logicalLong
        let logH = portrait ? logicalLong : logicalShort
        let nominalLogicalDpi: Double = (scale >= 2) ? 110.0 : 96.0
        let mmPerPt = 25.4 / nominalLogicalDpi
        return CGSize(
            width: max(50.0, Double(logW) * mmPerPt),
            height: max(50.0, Double(logH) * mmPerPt)
        )
    }

    /// Ensures the virtual display exists and is configured to the requested orientation, aspect ratio,
    /// refresh rate (`60` or `120` Hz), and placement (`corner`, `right`, `left`).
    /// Returns `(displayID, pixelWidth, pixelHeight, scale)`.
    public func ensureDisplay(
        physWidth: UInt16,
        physHeight: UInt16,
        scale: UInt8,
        orientation: VelaOrientation,
        refreshHz: UInt16 = 60,
        placement: VelaDisplayPlacement = .corner
    ) -> (CGDirectDisplayID, UInt16, UInt16, UInt8)? {
        lock.lock()
        teardownGeneration &+= 1
        teardownWorkItem?.cancel()
        teardownWorkItem = nil

        let dims = Self.computeLogicalDims(physWidth: physWidth, physHeight: physHeight, scale: scale)
        let normalizedHz = Self.normalizeRefreshHz(refreshHz)

        let result: (CGDirectDisplayID, UInt16, UInt16, UInt8)? = autoreleasepool {
            if let existing = shim, existing.displayID != kCGNullDirectDisplay {
                // Always query LIVE CoreGraphics mode: WindowServer can silently reset a virtual display
                // from 2x HiDPI (e.g. 528x1120 @2x) down to 1x (1056x2240 @1x) after lock/unlock cycles!
                existing.refreshCurrentModeFromDisplay()
                let targetLogW = orientation == .portrait ? dims.short : dims.long
                let targetLogH = orientation == .portrait ? dims.long : dims.short
                let needsModeApply = (
                    dims.long != logicalLong
                    || dims.short != logicalShort
                    || dims.scale != currentScale
                    || dims.scale != existing.currentScale
                    || existing.currentLogicalWidth != targetLogW
                    || existing.currentLogicalHeight != targetLogH
                    || orientation != currentOrientation
                    || normalizedHz != currentRefreshHz
                )
                let placementChanged = (placement != currentPlacement || existing.currentPlacement != placement.rawValue)
                currentPlacement = placement

                if needsModeApply {
                    // Keep the underlying virtual display mode at 120Hz (refreshDeadline = 1/120s)
                    // so upgrading 60fps -> 120fps capture never drops WindowServer to 60Hz cadence.
                    let ok = existing.applyOrientationPortrait(
                        orientation == .portrait,
                        logicalLong: dims.long,
                        logicalShort: dims.short,
                        scale: dims.scale,
                        refreshRate: 120.0
                    )
                    if ok {
                        logicalLong = dims.long
                        logicalShort = dims.short
                        currentScale = existing.currentScale
                        currentOrientation = orientation
                        currentRefreshHz = normalizedHz
                        _ = existing.applyPlacement(placement.rawValue)
                    }
                } else if placementChanged {
                    _ = existing.applyPlacement(placement.rawValue)
                }
                return (existing.displayID, UInt16(existing.currentWidth), UInt16(existing.currentHeight), existing.currentScale)
            }

            // Always birth the CGVirtualDisplay at 120Hz (refreshDeadline = 1/120s): macOS WindowServer
            // locks a virtual display's compositor cadence at creation time (later in-place applySettings:
            // upgrades from 60Hz -> 120Hz advertise 120Hz but keep ScreenCaptureKit capped at 60fps!).
            // A 120Hz-born virtual display captures cleanly at BOTH 120fps (1/120) and exact 60fps (1/60).
            let creationHz: Double = 120.0
            let created = VelaVirtualDisplayShim(
                name: "Vela Display",
                logicalLong: dims.long,
                logicalShort: dims.short,
                scale: dims.scale,
                portrait: orientation == .portrait,
                refreshRate: creationHz,
                placement: placement.rawValue
            )
            guard let created, created.displayID != kCGNullDirectDisplay else {
                return nil
            }

            self.shim = created
            self.logicalLong = dims.long
            self.logicalShort = dims.short
            self.currentScale = created.currentScale
            self.currentOrientation = orientation
            self.currentRefreshHz = normalizedHz
            self.currentPlacement = placement
            return (created.displayID, UInt16(created.currentWidth), UInt16(created.currentHeight), created.currentScale)
        }
        lock.unlock()
        return result
    }

    /// Updates virtual display placement live without tearing down or recreating the display.
    @discardableResult
    public func setPlacement(_ placement: VelaDisplayPlacement) -> Bool {
        lock.lock()
        currentPlacement = placement
        let existing = shim
        lock.unlock()
        guard let existing, existing.displayID != kCGNullDirectDisplay else { return true }
        return existing.applyPlacement(placement.rawValue)
    }

    /// Updates target capture refresh rate (`60` or `120` Hz) without downgrading the 120Hz-born
    /// WindowServer virtual display compositor cadence.
    @discardableResult
    public func setRefreshHz(_ hz: UInt16) -> Bool {
        let normalizedHz = Self.normalizeRefreshHz(hz)
        lock.lock()
        currentRefreshHz = normalizedHz
        lock.unlock()
        return true
    }

    /// Verifies the live CoreGraphics mode of the active virtual display against the desired HiDPI
    /// target and repairs it in-place if WindowServer silently drifted to 1x after lock/unlock.
    public func verifyAndRepairHiDPI() -> (repaired: Bool, displayID: CGDirectDisplayID, pixelWidth: UInt16, pixelHeight: UInt16, scale: UInt8)? {
        lock.lock()
        guard let existing = shim, existing.displayID != kCGNullDirectDisplay else {
            lock.unlock()
            return nil
        }
        existing.refreshCurrentModeFromDisplay()
        let targetLogW = currentOrientation == .portrait ? logicalShort : logicalLong
        let targetLogH = currentOrientation == .portrait ? logicalLong : logicalShort
        let drifted = (
            existing.currentScale != currentScale
            || existing.currentLogicalWidth != targetLogW
            || existing.currentLogicalHeight != targetLogH
        )
        var repaired = false
        if drifted {
            let ok = existing.applyOrientationPortrait(
                currentOrientation == .portrait,
                logicalLong: logicalLong,
                logicalShort: logicalShort,
                scale: currentScale,
                refreshRate: 120.0
            )
            if ok {
                _ = existing.applyPlacement(currentPlacement.rawValue)
                repaired = true
            }
        }
        let result = (
            repaired: repaired,
            displayID: existing.displayID,
            pixelWidth: UInt16(existing.currentWidth),
            pixelHeight: UInt16(existing.currentHeight),
            scale: existing.currentScale
        )
        lock.unlock()
        return result
    }

    internal var currentTeardownGeneration: UInt64 {
        lock.withLock { teardownGeneration }
    }

    private func isTeardownGenerationCurrent(_ expected: UInt64) -> Bool {
        lock.withLock { teardownGeneration == expected }
    }

    /// Schedules short reconnect-grace teardown (default 20 seconds) after an unexpected disconnect;
    /// invokes `beforeTeardown` to return any pulled windows to their physical displays first.
    /// Fenced by a monotonic `teardownGeneration` checked BOTH before `beforeTeardown` AND inside
    /// `teardownNow(expectedGeneration:)` so concurrent reconnects can never be torn down.
    public func scheduleLazyTeardown(
        afterSeconds: TimeInterval = 20,
        beforeTeardown: @escaping @Sendable () -> Void,
        afterTeardown: (@Sendable () -> Void)? = nil
    ) {
        lock.lock()
        teardownWorkItem?.cancel()
        teardownGeneration &+= 1
        let expectedGen = teardownGeneration
        let item = DispatchWorkItem { [weak self] in
            guard let self, self.isTeardownGenerationCurrent(expectedGen) else { return }
            beforeTeardown()
            if self.teardownNow(expectedGeneration: expectedGen) {
                afterTeardown?()
            }
        }
        teardownWorkItem = item
        lock.unlock()
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + afterSeconds, execute: item)
    }

    /// Tears down the virtual display immediately. When `expectedGeneration` is supplied,
    /// returns `false` without tearing down if a newer `ensureDisplay`, `teardownNow`, or
    /// `scheduleLazyTeardown` call has already superseded that generation.
    @discardableResult
    public func teardownNow(expectedGeneration: UInt64? = nil) -> Bool {
        autoreleasepool {
            lock.lock()
            defer { lock.unlock() }
            if let expected = expectedGeneration, teardownGeneration != expected {
                return false
            }
            teardownGeneration &+= 1
            teardownWorkItem?.cancel()
            teardownWorkItem = nil
            shim?.teardown()
            shim = nil
            return true
        }
    }
}
