import CoreGraphics
import CVelaCore
import Foundation

/// Manages a single session-scoped HiDPI virtual display with:
/// - Paired Portrait + Landscape modes on the same CGDirectDisplayID (zero replug flicker)
/// - 1px diagonal corner pinning to keep the physical Mac cursor from drifting in
/// - On-demand session lifecycle (immediate teardown on explicit disconnect, 20s grace on sudden drop)
public final class VirtualDisplayManager: @unchecked Sendable {
    private let lock = NSLock()
    private var shim: VelaVirtualDisplayShim?
    private var teardownWorkItem: DispatchWorkItem?
    private var logicalLong: UInt32 = 1200
    private var logicalShort: UInt32 = 540
    private var currentScale: UInt8 = 2
    private var currentOrientation: VelaOrientation = .portrait

    public init() {}

    public var displayID: CGDirectDisplayID? {
        lock.lock()
        defer { lock.unlock() }
        guard let s = shim, s.displayID != kCGNullDirectDisplay else { return nil }
        return s.displayID
    }

    public var currentBounds: CGRect {
        guard let id = displayID else { return CGDisplayBounds(CGMainDisplayID()) }
        return CGDisplayBounds(id)
    }

    /// Computes even-aligned logical dimensions clamped cleanly for Phone, Foldable, and 11"-13" Tablet
    /// readability & HEVC macroblock alignment (8pt logical = 16px physical @2x).
    public static func computeLogicalDims(physWidth: UInt16, physHeight: UInt16, scale: UInt8) -> (long: UInt32, short: UInt32, scale: UInt8) {
        let s: UInt32 = scale >= 2 ? 2 : 1
        let rawLong = max(UInt32(physWidth), UInt32(physHeight))
        let rawShort = min(UInt32(physWidth), UInt32(physHeight))
        // Support phones (640x360+) through foldables and 11"-13" tablets (up to 1920x1200 @2x = 3840x2400).
        let clampedLong = min(max(rawLong / s, 640), 1920)
        let clampedShort = min(max(rawShort / s, 360), 1200)
        // Round to multiples of 8 logical pts (= 16 physical px at @2x) for optimal VideoToolbox macroblocks.
        let alignedLong = (clampedLong / 8) * 8
        let alignedShort = (clampedShort / 8) * 8
        return (alignedLong, alignedShort, UInt8(s))
    }

    /// Ensures the virtual display exists and is configured to the requested orientation & aspect ratio.
    /// Returns `(displayID, pixelWidth, pixelHeight, scale)`.
    public func ensureDisplay(
        physWidth: UInt16,
        physHeight: UInt16,
        scale: UInt8,
        orientation: VelaOrientation
    ) -> (CGDirectDisplayID, UInt16, UInt16, UInt8)? {
        lock.lock()
        teardownWorkItem?.cancel()
        teardownWorkItem = nil

        let dims = Self.computeLogicalDims(physWidth: physWidth, physHeight: physHeight, scale: scale)

        if let existing = shim, existing.displayID != kCGNullDirectDisplay {
            // Always query LIVE CoreGraphics mode: WindowServer can silently reset a virtual display
            // from 2x HiDPI (e.g. 528x1120 @2x) down to 1x (1056x2240 @1x) after lock/unlock cycles!
            existing.refreshCurrentModeFromDisplay()
            let targetLogW = orientation == .portrait ? dims.short : dims.long
            let targetLogH = orientation == .portrait ? dims.long : dims.short
            let needsApply = (
                dims.long != logicalLong
                || dims.short != logicalShort
                || dims.scale != currentScale
                || dims.scale != existing.currentScale
                || existing.currentLogicalWidth != targetLogW
                || existing.currentLogicalHeight != targetLogH
                || orientation != currentOrientation
            )
            if needsApply {
                let ok = existing.applyOrientationPortrait(
                    orientation == .portrait,
                    logicalLong: dims.long,
                    logicalShort: dims.short,
                    scale: dims.scale
                )
                if ok {
                    logicalLong = dims.long
                    logicalShort = dims.short
                    currentScale = existing.currentScale
                    currentOrientation = orientation
                    _ = existing.pinToMainDisplayCorner()
                }
            }
            let res = (existing.displayID, UInt16(existing.currentWidth), UInt16(existing.currentHeight), existing.currentScale)
            lock.unlock()
            return res
        }

        let created = VelaVirtualDisplayShim(
            name: "Vela Display",
            logicalLong: dims.long,
            logicalShort: dims.short,
            scale: dims.scale,
            portrait: orientation == .portrait
        )
        guard let created, created.displayID != kCGNullDirectDisplay else {
            lock.unlock()
            return nil
        }

        self.shim = created
        self.logicalLong = dims.long
        self.logicalShort = dims.short
        self.currentScale = created.currentScale
        self.currentOrientation = orientation
        let res = (created.displayID, UInt16(created.currentWidth), UInt16(created.currentHeight), created.currentScale)
        lock.unlock()
        return res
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
                scale: currentScale
            )
            if ok {
                _ = existing.pinToMainDisplayCorner()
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

    /// Schedules short reconnect-grace teardown (default 20 seconds) after an unexpected disconnect;
    /// invokes `beforeTeardown` to return any pulled windows to their physical displays first.
    public func scheduleLazyTeardown(afterSeconds: TimeInterval = 20, beforeTeardown: @escaping @Sendable () -> Void) {
        lock.lock()
        teardownWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            beforeTeardown()
            self?.teardownNow()
        }
        teardownWorkItem = item
        lock.unlock()
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + afterSeconds, execute: item)
    }

    public func teardownNow() {
        lock.lock()
        teardownWorkItem?.cancel()
        teardownWorkItem = nil
        shim?.teardown()
        shim = nil
        lock.unlock()
    }
}
