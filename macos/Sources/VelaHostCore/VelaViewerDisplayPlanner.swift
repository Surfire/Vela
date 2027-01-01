import Foundation

/// User-entered custom remote virtual display resolution (`width × height` + DPI scale `1x`/`2x`).
public struct VelaCustomDisplayResolution: Codable, Sendable, Equatable, Hashable {
    public var width: UInt16
    public var height: UInt16
    public var scale: UInt8

    public static let defaultValue = VelaCustomDisplayResolution(width: 2560, height: 1440, scale: 1)

    public init(width: UInt16, height: UInt16, scale: UInt8 = 1) {
        self.width = width
        self.height = height
        self.scale = scale
    }

    /// Clamps width to even `1280...3840`, height to even `720...2400`, and scale to `1...2`.
    public func normalized() -> VelaCustomDisplayResolution {
        let clampedW = max(VelaViewerDisplayPlanner.minWidth, min(VelaViewerDisplayPlanner.maxWidth, width))
        let clampedH = max(VelaViewerDisplayPlanner.minHeight, min(VelaViewerDisplayPlanner.maxHeight, height))
        let evenW = max(VelaViewerDisplayPlanner.minWidth, clampedW & ~1)
        let evenH = max(VelaViewerDisplayPlanner.minHeight, clampedH & ~1)
        let clampedScale: UInt8 = scale >= 2 ? 2 : 1
        return VelaCustomDisplayResolution(width: evenW, height: evenH, scale: clampedScale)
    }

    /// Compact display badge (e.g. `"2560×1440"` or `"3440×1440 @2x"`).
    public var badgeText: String {
        let normalized = self.normalized()
        return normalized.scale >= 2
            ? "\(normalized.width)×\(normalized.height) @2x"
            : "\(normalized.width)×\(normalized.height)"
    }
}

/// Display density & resolution policy for macOS Desktop Viewer sessions.
public enum VelaViewerDisplayMode: String, Codable, CaseIterable, Sendable, Equatable {
    /// Matches the local Mac's logical UI scale (`1:1` icon & font proportion):
    /// - macOS Host: exact Mac logical size × Retina scale (`CGVirtualDisplay`).
    /// - Windows Host: `3840×2160 @ 200%` (= `1920×1080` logical Retina, matching MacBook Pro's
    ///   `1512..1800pt` logical scale!) on Retina Macs, or `1920×1080 @ 100%` on 1x screens,
    ///   or `2560×1440 @ 100%` on >2100pt 5K/QHD monitors.
    case auto
    /// 1920×1080 @ 100% DPI (16:9, matches MacBook icon scale cleanly with lowest WAN bandwidth).
    case hd1080p
    /// 1920×1200 @ 100% DPI (16:10 WUXGA).
    case wuxga1200p
    /// 2560×1440 @ 100% DPI (16:9 QHD / 2K).
    case qhd1440p
    /// 2560×1600 @ 100% DPI (16:10 WQXGA).
    case wqxga1600p
    /// 3440×1440 @ 100% DPI (21:9 UWQHD ultrawide).
    case uwqhd1440p
    /// 3840×2160 @ 100% DPI (16:9 4K native 1x).
    case uhd4k1x
    /// 3840×2160 @ 200% DPI (4K Retina, 1920×1080 logical MacBook-matched icon scale).
    case uhd4k
    /// Adapts to canvas aspect ratio at 100% DPI (`scale = 1`, e.g. 2560×1600 more content).
    case native1x
    /// Forces full native Retina pixel dimensions at 200% DPI (`scale = 2`).
    case retina2x
    /// User-entered custom fixed resolution (`width × height` + `scale` 1x/2x).
    case custom

    public static let adaptiveModes: [VelaViewerDisplayMode] = [
        .auto,
        .native1x,
        .retina2x,
    ]

    public static let fixedPresetModes: [VelaViewerDisplayMode] = [
        .hd1080p,
        .wuxga1200p,
        .qhd1440p,
        .wqxga1600p,
        .uwqhd1440p,
        .uhd4k1x,
        .uhd4k,
    ]

    public var label: String {
        switch self {
        case .auto: return "匹配本机比例（推荐）"
        case .hd1080p: return "1920×1080 (1080p · 16:9 · 100%)"
        case .wuxga1200p: return "1920×1200 (1200p · 16:10 · 100%)"
        case .qhd1440p: return "2560×1440 (2K · 16:9 · 100%)"
        case .wqxga1600p: return "2560×1600 (1600p · 16:10 · 100%)"
        case .uwqhd1440p: return "3440×1440 (21:9 宽屏 · 100%)"
        case .uhd4k1x: return "3840×2160 (4K · 16:9 · 100%)"
        case .uhd4k: return "3840×2160 (4K 视网膜 · 200%)"
        case .native1x: return "自适应 · 100% 缩放"
        case .retina2x: return "自适应视网膜 · 200% 缩放"
        case .custom: return "自定义分辨率"
        }
    }

    public var shortBadge: String {
        shortBadge(customResolution: nil)
    }

    public func shortBadge(customResolution: VelaCustomDisplayResolution?) -> String {
        switch self {
        case .auto: return "匹配本机"
        case .hd1080p: return "1080p"
        case .wuxga1200p: return "1920×1200"
        case .qhd1440p: return "1440p"
        case .wqxga1600p: return "2560×1600"
        case .uwqhd1440p: return "3440×1440"
        case .uhd4k1x: return "4K 100%"
        case .uhd4k: return "4K 视网膜"
        case .native1x: return "100%"
        case .retina2x: return "200%"
        case .custom:
            return (customResolution ?? .defaultValue).badgeText
        }
    }

    /// Whether window resizing / fullscreen transitions should dynamically send `SetOrientation`.
    public var adaptsToWindowResize: Bool {
        switch self {
        case .auto, .native1x, .retina2x:
            return true
        case .hd1080p, .wuxga1200p, .qhd1440p, .wqxga1600p, .uwqhd1440p, .uhd4k1x, .uhd4k, .custom:
            return false
        }
    }
}

/// Concrete remote display target computed by `VelaViewerDisplayPlanner`.
public struct VelaViewerDisplayTarget: Sendable, Equatable, Hashable {
    public let width: UInt16
    public let height: UInt16
    public let scale: UInt8
    public let orientation: VelaOrientation

    public init(width: UInt16, height: UInt16, scale: UInt8, orientation: VelaOrientation) {
        self.width = width
        self.height = height
        self.scale = scale
        self.orientation = orientation
    }
}

/// Pure, deterministic remote display resolution & DPI scale planner for macOS Desktop Viewer.
///
/// Aligns remote icon & text proportion closely with the local Mac's logical UI resolution
/// (`screenLogicalSize`, e.g. `1512×982` / `1800×1169` on MacBook Pro) while honoring real
/// Windows Virtual Display Driver (MTT VDD / SudoVDA) mode ladders and Retina sharpness.
public enum VelaViewerDisplayPlanner {
    /// Minimum physical width required before keeping `scale = 2` (200% DPI), guaranteeing
    /// at least `1440pt` logical horizontal desktop width (never cramped giant icons).
    public static let minRetinaAutoPhysicalWidth: UInt16 = 2880

    public static let minWidth: UInt16 = 1280
    public static let minHeight: UInt16 = 720
    public static let maxWidth: UInt16 = 3840
    public static let maxHeight: UInt16 = 2400

    /// Aspect-ratio threshold separating `16:10` / notched MacBook / `3:2` canvases (`< 1.69`)
    /// from `16:9` / ultra-wide canvases (`>= 1.69`).
    public static let aspect16x9Threshold: CGFloat = 1.69

    /// Discrete `16:10` HiDPI (`200%` DPI) VDD rungs supported by Windows virtual displays
    /// (`MttVdd` / `SudoVDA`), ordered ascending by physical width.
    public static let windowsVdd16x10RetinaRungs: [VelaViewerDisplayTarget] = [
        VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 2, orientation: .landscape),
        VelaViewerDisplayTarget(width: 2880, height: 1800, scale: 2, orientation: .landscape),
        VelaViewerDisplayTarget(width: 3200, height: 2000, scale: 2, orientation: .landscape),
        VelaViewerDisplayTarget(width: 3840, height: 2400, scale: 2, orientation: .landscape),
    ]

    /// Discrete `16:9` HiDPI (`200%` DPI) VDD rungs supported by Windows virtual displays.
    public static let windowsVdd16x9RetinaRungs: [VelaViewerDisplayTarget] = [
        VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape),
    ]

    /// Discrete `16:10` `100%` DPI (`scale = 1`) VDD rungs supported by Windows virtual displays.
    public static let windowsVdd16x10StandardRungs: [VelaViewerDisplayTarget] = [
        VelaViewerDisplayTarget(width: 1920, height: 1200, scale: 1, orientation: .landscape),
        VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 1, orientation: .landscape),
    ]

    /// Discrete `16:9` `100%` DPI (`scale = 1`) VDD rungs supported by Windows virtual displays.
    public static let windowsVdd16x9StandardRungs: [VelaViewerDisplayTarget] = [
        VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape),
        VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape),
    ]

    /// Picks the nearest discrete rung by target physical width from a non-empty ladder.
    private static func nearestRung(
        in rungs: [VelaViewerDisplayTarget],
        targetWidth: CGFloat
    ) -> VelaViewerDisplayTarget {
        var best = rungs[0]
        var bestDiff = abs(CGFloat(best.width) - targetWidth)
        for rung in rungs.dropFirst() {
            let diff = abs(CGFloat(rung.width) - targetWidth)
            if diff < bestDiff {
                best = rung
                bestDiff = diff
            }
        }
        return best
    }

    /// Quantizes a macOS viewer canvas to a discrete Windows VDD rung (`16:10` vs `16:9`) so
    /// dragging a window never spams arbitrary invalid pixel dimensions into `MttVdd`
    /// (`DISP_CHANGE_BADMODE`) or causes DWM black flashes.
    public static func quantizedWindowsVddTarget(
        aspect: CGFloat,
        targetPhysicalWidth: CGFloat,
        scale: UInt8
    ) -> VelaViewerDisplayTarget {
        let is16x10Family = aspect < aspect16x9Threshold
        if scale >= 2 {
            let ladder = is16x10Family ? windowsVdd16x10RetinaRungs : windowsVdd16x9RetinaRungs
            return nearestRung(in: ladder, targetWidth: targetPhysicalWidth)
        }
        let ladder = is16x10Family ? windowsVdd16x10StandardRungs : windowsVdd16x9StandardRungs
        return nearestRung(in: ladder, targetWidth: targetPhysicalWidth)
    }

    /// Computes target remote `(width, height, scale, orientation)` for the viewer canvas.
    ///
    /// - Parameters:
    ///   - mode: User's display mode preference.
    ///   - logicalSize: Viewer canvas (or full-screen) size in macOS logical points.
    ///   - backingScale: Target display `backingScaleFactor` (`1.0` or `2.0`).
    ///   - isFullScreen: Whether the viewer is currently in full-screen mode.
    ///   - hostOs: Remote host OS (`"windows"`, `"macos"`, or `"unknown"`).
    ///   - screenLogicalSize: Optional full logical point size of the local Mac screen (used to
    ///     anchor icon density to the user's Mac UI scale even while windowed).
    ///   - preferLowBandwidth: True on WAN/Tailscale links where 1080p@1x avoids unnecessary
    ///     4K bandwidth bloat when windowed.
    ///   - customResolution: Optional user-configured custom resolution used when `mode == .custom`.
    public static func plan(
        mode: VelaViewerDisplayMode,
        logicalSize: CGSize,
        backingScale: CGFloat,
        isFullScreen: Bool,
        hostOs: String = "unknown",
        screenLogicalSize: CGSize? = nil,
        preferLowBandwidth: Bool = false,
        customResolution: VelaCustomDisplayResolution? = nil
    ) -> VelaViewerDisplayTarget {
        switch mode {
        case .hd1080p:
            return VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)
        case .wuxga1200p:
            return VelaViewerDisplayTarget(width: 1920, height: 1200, scale: 1, orientation: .landscape)
        case .qhd1440p:
            return VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape)
        case .wqxga1600p:
            return VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 1, orientation: .landscape)
        case .uwqhd1440p:
            return VelaViewerDisplayTarget(width: 3440, height: 1440, scale: 1, orientation: .landscape)
        case .uhd4k1x:
            return VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 1, orientation: .landscape)
        case .uhd4k:
            return VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape)
        case .custom:
            let custom = (customResolution ?? .defaultValue).normalized()
            return VelaViewerDisplayTarget(
                width: custom.width,
                height: custom.height,
                scale: custom.scale,
                orientation: custom.height > custom.width ? .portrait : .landscape
            )
        case .auto, .native1x, .retina2x:
            break
        }

        let safeW = (logicalSize.width.isFinite && logicalSize.width >= 320) ? logicalSize.width : 1440
        let safeH = (logicalSize.height.isFinite && logicalSize.height >= 240) ? logicalSize.height : 900
        let safeBacking = (backingScale.isFinite && backingScale >= 1.0) ? min(backingScale, 2.0) : 1.0
        let aspect = safeW / safeH
        let rawPhysW = safeW * safeBacking
        let rawPhysH = safeH * safeBacking
        let normalizedOs = hostOs.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        switch mode {
        case .native1x:
            let targetLong = isFullScreen
                ? min(max(safeW, 1920), 2560)
                : min(max(safeW * (safeBacking >= 1.5 ? 1.5 : 1.0), 1680), 2560)
            if normalizedOs == "windows" {
                return quantizedWindowsVddTarget(aspect: aspect, targetPhysicalWidth: targetLong, scale: 1)
            }
            let dims = clampEvenDimensions(width: targetLong, height: targetLong / aspect)
            return VelaViewerDisplayTarget(
                width: dims.width,
                height: dims.height,
                scale: 1,
                orientation: dims.height > dims.width ? .portrait : .landscape
            )

        case .retina2x:
            if normalizedOs == "windows" {
                return quantizedWindowsVddTarget(aspect: aspect, targetPhysicalWidth: rawPhysW, scale: 2)
            }
            let dims = clampEvenDimensions(width: rawPhysW, height: rawPhysH)
            return VelaViewerDisplayTarget(
                width: dims.width,
                height: dims.height,
                scale: 2,
                orientation: dims.height > dims.width ? .portrait : .landscape
            )

        case .auto:
            // macOS Hosts support arbitrary CGVirtualDisplay pixel dimensions -> exact 1:1 Retina match.
            if normalizedOs == "macos" {
                let physDims = clampEvenDimensions(width: rawPhysW, height: rawPhysH)
                if safeBacking >= 1.5 && physDims.width >= minRetinaAutoPhysicalWidth {
                    return VelaViewerDisplayTarget(
                        width: physDims.width,
                        height: physDims.height,
                        scale: 2,
                        orientation: physDims.height > physDims.width ? .portrait : .landscape
                    )
                }
                let dims = clampEvenDimensions(width: max(safeW, 1440), height: max(safeW, 1440) / aspect)
                return VelaViewerDisplayTarget(
                    width: dims.width,
                    height: dims.height,
                    scale: 1,
                    orientation: dims.height > dims.width ? .portrait : .landscape
                )
            }

            // Windows (and unknown desktop) Hosts:
            // Match the client canvas aspect family (`16:10` vs `16:9`) and quantize strictly onto
            // discrete VDD rungs so MacBook Pro `16:10` displays get native-aspect Retina sharpness
            // without letterboxing or `DISP_CHANGE_BADMODE` resize spam.
            let macLogicalW: CGFloat = {
                if let scr = screenLogicalSize, scr.width.isFinite, scr.width >= 640 {
                    return scr.width
                }
                return isFullScreen ? safeW : max(safeW, 1512)
            }()

            if macLogicalW > 2100 {
                // 27" 5K / 2560pt logical desktop Mac -> 2560×1440 (16:9) or 2560×1600 (16:10) @ 100%.
                return quantizedWindowsVddTarget(aspect: aspect, targetPhysicalWidth: 2560, scale: 1)
            }

            // Retina MacBook Air/Pro or 4K Display:
            // Use discrete `16:10` (`2560×1600`..`3840×2400 @ 2x`) or `16:9` (`3840×2160 @ 2x`)
            // Retina VDD rungs on LAN or fullscreen; drop to matching-aspect `1920×1200` / `1920×1080`
            // `@ 1x` on non-Retina screens or low-bandwidth WAN windowed sessions.
            if safeBacking >= 1.5 && (isFullScreen || !preferLowBandwidth) {
                return quantizedWindowsVddTarget(aspect: aspect, targetPhysicalWidth: rawPhysW, scale: 2)
            }
            return quantizedWindowsVddTarget(aspect: aspect, targetPhysicalWidth: 1920, scale: 1)

        case .hd1080p, .wuxga1200p, .qhd1440p, .wqxga1600p, .uwqhd1440p, .uhd4k1x, .uhd4k, .custom:
            return VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)
        }
    }

    /// Detects when the remote host applied a mismatched/oversized DPI scale (e.g. fell back to
    /// `1920×1080` or `2560×1440` while retaining `scale >= 2`, or restored a stale `scale = 2`
    /// workspace profile when the client explicitly requested `scale = 1`), and returns a
    /// corrective `scale = 1` target. Returns `nil` if no correction is needed.
    public static func correctiveFallbackTarget(
        mode: VelaViewerDisplayMode,
        requestedTarget: VelaViewerDisplayTarget? = nil,
        resolvedWidth: UInt16,
        resolvedHeight: UInt16,
        resolvedScale: UInt8
    ) -> VelaViewerDisplayTarget? {
        guard resolvedWidth >= 640, resolvedHeight >= 360 else { return nil }

        // 1. If the viewer explicitly requested 100% DPI (`scale == 1`) and the host restored a
        // stale saved profile with `scale >= 2`, correct it back to `scale = 1`.
        if let requested = requestedTarget, requested.scale == 1, resolvedScale >= 2 {
            return VelaViewerDisplayTarget(
                width: resolvedWidth & ~1,
                height: resolvedHeight & ~1,
                scale: 1,
                orientation: resolvedHeight > resolvedWidth ? .portrait : .landscape
            )
        }

        // 2. Symmetric guard: if the viewer requested 200% Retina DPI (`scale == 2`) on a >=2880px
        // display (or on an intentionally requested discrete Retina rung like `2560×1600 @ 2x`) and
        // Windows restored a stale saved profile with `scale == 1` (microscopic 100% icons!),
        // immediately send `SetOrientation(..., scale: 2)` so the host applies 200% DPI cleanly.
        let longEdge = max(resolvedWidth, resolvedHeight)
        let hostHonoredRequestedResolution = requestedTarget.map {
            $0.width == resolvedWidth && $0.height == resolvedHeight
        } ?? false
        if let requested = requestedTarget,
           requested.scale >= 2,
           resolvedScale == 1,
           (longEdge >= minRetinaAutoPhysicalWidth || hostHonoredRequestedResolution) {
            return VelaViewerDisplayTarget(
                width: resolvedWidth & ~1,
                height: resolvedHeight & ~1,
                scale: requested.scale,
                orientation: resolvedHeight > resolvedWidth ? .portrait : .landscape
            )
        }

        // 3. If we requested a larger Retina target in `.auto` mode and the host fell back to
        // a smaller resolution (e.g. `1920×1080` or `2560×1600`) while keeping `scale = 2` (giant icons!),
        // drop to `scale = 1`. Do NOT downscale when the host honored our intentionally requested
        // discrete Retina rung (such as `2560×1600 @ 2x`).
        guard mode == .auto else { return nil }
        guard resolvedScale >= 2 else { return nil }
        if let requested = requestedTarget,
           requested.scale >= 2,
           hostHonoredRequestedResolution {
            return nil
        }
        guard longEdge < minRetinaAutoPhysicalWidth else { return nil }
        if resolvedWidth >= 2400 {
            return VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)
        }
        return VelaViewerDisplayTarget(
            width: resolvedWidth & ~1,
            height: resolvedHeight & ~1,
            scale: 1,
            orientation: resolvedHeight > resolvedWidth ? .portrait : .landscape
        )
    }

    /// Computes automatic refresh rate ceiling based on live network RTT when user selected Auto (`0`).
    /// - LAN / low-jitter links (`<= 15ms` RTT): unlocks full Mac display rate (`90/120Hz` ProMotion).
    /// - WAN / Tailscale / P2P links (`> 15ms` RTT): uses steady `60Hz` to prevent packet-reorder stalls.
    public static func recommendedAutoRefreshHz(
        screenMaxHz: UInt16,
        rttMs: Int?,
        isLikelyWanRoute: Bool
    ) -> UInt16 {
        if let rttMs {
            return rttMs <= 15 ? min(120, max(60, screenMaxHz)) : 60
        }
        return isLikelyWanRoute ? 60 : min(120, max(60, screenMaxHz))
    }

    /// Clamps `(width, height)` into `[minWidth..maxWidth] × [minHeight..maxHeight]` while
    /// preserving aspect ratio and rounding both dimensions to even numbers for NV12/HEVC.
    public static func clampEvenDimensions(width: CGFloat, height: CGFloat) -> (width: UInt16, height: UInt16) {
        var w = max(CGFloat(minWidth), width)
        var h = max(CGFloat(minHeight), height)

        let downScale = min(1.0, min(CGFloat(maxWidth) / w, CGFloat(maxHeight) / h))
        w *= downScale
        h *= downScale

        let evenW = max(minWidth, min(maxWidth, UInt16(w.rounded()) & ~1))
        let evenH = max(minHeight, min(maxHeight, UInt16(h.rounded()) & ~1))
        return (evenW, evenH)
    }
}
