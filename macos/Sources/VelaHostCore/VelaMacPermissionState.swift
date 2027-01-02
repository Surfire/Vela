import Foundation

/// Single prioritized permission recovery action surfaced in the macOS MenuBar Popover so users
/// always see one clear, truthful next fix instead of contradictory status banners.
public enum VelaMacPermissionStep: Equatable, Sendable {
    case relaunchForScreenRecording
    case grantScreenRecording
    case grantAccessibility
}

/// Pure, launch-baseline-anchored state machine for macOS TCC permissions (Screen Recording,
/// Accessibility, and optional on-demand Screen Sharing).
///
/// Hard invariants (regression-guards Surfire/Vela#158):
/// 1. `initialScreenRecordingGranted` is captured ONCE at process launch BEFORE any live poll;
///    when already granted at launch, `needsScreenRecordingRelaunch` MUST remain `false` forever.
/// 2. `needsScreenRecordingRelaunch` becomes `true` ONLY when this process launched without
///    Screen Recording access (`!initialScreenRecordingGranted`) AND a subsequent live poll
///    observes `CGPreflightScreenCaptureAccess() == true`.
/// 3. Opening System Settings (`markOpenedScreenRecordingSettings()`) NEVER fakes
///    `needsScreenRecordingRelaunch = true` while `hasScreenRecording == false`; instead it
///    exposes `shouldOfferManualRelaunchFallback` so users on macOS builds that cache TCC
///    preflight still have an honest secondary relaunch path without contradicting the row state.
public struct VelaMacPermissionState: Equatable, Sendable {
    public let initialScreenRecordingGranted: Bool
    public private(set) var hasScreenRecording: Bool
    public private(set) var hasAccessibility: Bool
    public private(set) var hasScreenSharing: Bool
    public private(set) var hasOpenedScreenRecordingSettings: Bool
    public private(set) var needsScreenRecordingRelaunch: Bool

    public init(
        initialScreenRecordingGranted: Bool,
        initialAccessibilityGranted: Bool = false,
        initialScreenSharingGranted: Bool = false
    ) {
        self.initialScreenRecordingGranted = initialScreenRecordingGranted
        self.hasScreenRecording = initialScreenRecordingGranted
        self.hasAccessibility = initialAccessibilityGranted
        self.hasScreenSharing = initialScreenSharingGranted
        self.hasOpenedScreenRecordingSettings = false
        self.needsScreenRecordingRelaunch = false
    }

    public mutating func update(screenRecording: Bool, accessibility: Bool) {
        hasScreenRecording = screenRecording
        hasAccessibility = accessibility
        if !initialScreenRecordingGranted && screenRecording {
            needsScreenRecordingRelaunch = true
        } else if !screenRecording {
            needsScreenRecordingRelaunch = false
        }
    }

    public mutating func updateScreenSharing(_ available: Bool) {
        hasScreenSharing = available
    }

    public mutating func markOpenedScreenRecordingSettings() {
        if !hasScreenRecording {
            hasOpenedScreenRecordingSettings = true
        }
    }

    public var corePermissionsGranted: Bool {
        hasScreenRecording && hasAccessibility
    }

    public var missingCorePermissionCount: Int {
        (hasScreenRecording ? 0 : 1) + (hasAccessibility ? 0 : 1)
    }

    public var allPermissionsGranted: Bool {
        hasScreenRecording && hasAccessibility && hasScreenSharing
    }

    public var missingPermissionCount: Int {
        (hasScreenRecording ? 0 : 1) + (hasAccessibility ? 0 : 1) + (hasScreenSharing ? 0 : 1)
    }

    /// True when the popover should keep running 1s live TCC polling (core permissions only).
    public var shouldPollCorePermissions: Bool {
        missingCorePermissionCount > 0
    }

    /// Single prioritized next action. Never returns `.relaunchForScreenRecording` unless
    /// `hasScreenRecording` is genuinely `true` and a mid-session grant occurred.
    public var nextCriticalStep: VelaMacPermissionStep? {
        if hasScreenRecording && needsScreenRecordingRelaunch {
            return .relaunchForScreenRecording
        }
        if !hasScreenRecording {
            return .grantScreenRecording
        }
        if !hasAccessibility {
            return .grantAccessibility
        }
        return nil
    }

    /// Honest secondary fallback CTA shown beneath "前往开启屏幕录制" after the user has opened
    /// System Settings, for macOS builds where `CGPreflightScreenCaptureAccess()` stays cached
    /// `false` in-process until the app restarts.
    public var shouldOfferManualRelaunchFallback: Bool {
        !hasScreenRecording && hasOpenedScreenRecordingSettings
    }
}
