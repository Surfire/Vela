import Foundation

/// Display density & resolution policy for macOS Desktop Viewer sessions.
public enum VelaViewerDisplayMode: String, Codable, CaseIterable, Sendable, Equatable {
    /// Matches the local Mac's logical UI scale (`1:1` icon & font proportion):
    /// - macOS Host: exact Mac logical size × Retina scale (`CGVirtualDisplay`).
    /// - Windows Host: `3840×2160 @ 200%` (= `1920×1080` logical Retina, matching MacBook Pro's
    ///   `1512..1800pt` logical scale!) on Retina Macs, or `1920×1080 @ 100%` on 1x screens,
    ///   or `2560×1440 @ 100%` on >2100pt 5K/QHD monitors.
    case auto
    /// 1920×1080 @ 100% DPI (matches MacBook icon scale cleanly with lowest WAN bandwidth).
    case hd1080p
    /// 3840×2160 @ 200% DPI (4K Retina, 1920×1080 logical MacBook-matched icon scale).
    case uhd4k
    /// 2560×1440 @ 100% DPI (more workspace density).
    case qhd1440p
    /// Adapts to canvas aspect ratio at 100% DPI (`scale = 1`, e.g. 2560×1600 more content).
    case native1x
    /// Forces full native Retina pixel dimensions at 200% DPI (`scale = 2`).
    case retina2x

    public var label: String {
        switch self {
        case .auto: return "匹配本机比例（推荐）"
        case .hd1080p: return "1080p · 100%（匹配图标 · 省流）"
        case .uhd4k: return "4K 视网膜 · 200%（匹配图标 · 极清）"
        case .qhd1440p: return "2K (1440p) · 100%（更多内容）"
        case .native1x: return "自适应 · 100% 缩放"
        case .retina2x: return "自适应视网膜 · 200% 缩放"
        }
    }

    public var shortBadge: String {
        switch self {
        case .auto: return "匹配本机"
        case .hd1080p: return "1080p"
        case .uhd4k: return "4K 视网膜"
        case .qhd1440p: return "1440p"
        case .native1x: return "100%"
        case .retina2x: return "200%"
        }
    }

    /// Whether window resizing / fullscreen transitions should dynamically send `SetOrientation`.
    public var adaptsToWindowResize: Bool {
        switch self {
        case .auto, .native1x, .retina2x:
            return true
        case .hd1080p, .qhd1440p, .uhd4k:
            return false
        }
    }
}

/// Concrete remote display target computed by `VelaViewerDisplayPlanner`.
public struct VelaViewerDisplayTarget: Sendable, Equatable {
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
    public static func plan(
        mode: VelaViewerDisplayMode,
        logicalSize: CGSize,
        backingScale: CGFloat,
        isFullScreen: Bool,
        hostOs: String = "unknown",
        screenLogicalSize: CGSize? = nil,
        preferLowBandwidth: Bool = false
    ) -> VelaViewerDisplayTarget {
        switch mode {
        case .hd1080p:
            return VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)
        case .qhd1440p:
            return VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape)
        case .uhd4k:
            return VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape)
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
            let dims = clampEvenDimensions(width: targetLong, height: targetLong / aspect)
            return VelaViewerDisplayTarget(
                width: dims.width,
                height: dims.height,
                scale: 1,
                orientation: dims.height > dims.width ? .portrait : .landscape
            )

        case .retina2x:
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
            // Standard Windows VDD drivers expose {1920×1080, 2560×1440, 2560×1600, 3840×2160}
            // with integer scale {1 = 100%, 2 = 200%}. Match the Mac's logical desktop width so
            // icons & text look nearly 1:1 identical to macOS (never 70%-tiny 2560@1x on a 14" MBP,
            // and never 141%-giant 2560@2x!).
            let macLogicalW: CGFloat = {
                if let scr = screenLogicalSize, scr.width.isFinite, scr.width >= 640 {
                    return scr.width
                }
                return isFullScreen ? safeW : max(safeW, 1512)
            }()

            if macLogicalW > 2100 {
                // 27" 5K / 2560×1440 logical desktop Mac -> 2560×1440 @ 100% matches Mac 1:1.
                return VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape)
            }

            // MacBook Air/Pro (1440..1800pt logical) or 4K Display (1920pt logical):
            // Both `3840×2160 @ 200%` and `1920×1080 @ 100%` yield an exact `1920×1080` logical
            // Windows desktop (~94% match to 1800pt MBP — virtually identical icon size to macOS!).
            // Use true Retina `3840×2160 @ 200%` on Retina displays (unless explicitly on a low-bandwidth
            // windowed link where `1920×1080 @ 100%` delivers 4x lighter stream with identical icon size).
            if safeBacking >= 1.5 && (isFullScreen || !preferLowBandwidth) {
                return VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape)
            }
            return VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)

        case .hd1080p, .qhd1440p, .uhd4k:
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
        // display (e.g. 3840×2160) and Windows restored a stale saved profile with `scale == 1`
        // (microscopic 100% icons on 4K!), immediately send `SetOrientation(..., scale: 2)` so the
        // host applies 200% DPI AND updates its persisted workspace profile cleanly.
        let longEdge = max(resolvedWidth, resolvedHeight)
        if let requested = requestedTarget,
           requested.scale >= 2,
           resolvedScale == 1,
           longEdge >= minRetinaAutoPhysicalWidth {
            return VelaViewerDisplayTarget(
                width: resolvedWidth & ~1,
                height: resolvedHeight & ~1,
                scale: requested.scale,
                orientation: resolvedHeight > resolvedWidth ? .portrait : .landscape
            )
        }

        // 3. If we requested 4K Retina (`3840×2160 @ 2x`) in `.auto` mode and the host fell back to
        // a smaller resolution (e.g. `1920×1080` or `2560×1600`) while keeping `scale = 2` (giant icons!),
        // drop to `1920×1080 @ scale = 1` (preserving the Mac-matched logical icon size cleanly).
        guard mode == .auto else { return nil }
        guard resolvedScale >= 2 else { return nil }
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
