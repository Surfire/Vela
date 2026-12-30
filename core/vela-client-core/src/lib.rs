//! Pure headless, clock-injectable Rust client state machines for Vela viewers (macOS, Windows,
//! Android, iPadOS). Zero UI, OS, or async runtime dependencies.
//!
//! - [`display_planner`]: Remote display resolution/DPI/refresh planning and virtual/mirror/extend
//!   topology reducer.
//! - [`reconnect`]: Deterministic [`ReconnectBackoff`], [`StreamHealthWatchdog`], and
//!   [`StillOverlayStabilityGate`].
//! - [`gop_guard`]: Zero-allocation [`AnnexBScanner`] and strict IPPP `(gop_id, frame_id)`
//!   [`GopContinuityGuard`].

pub mod display_planner;
pub mod gop_guard;
pub mod reconnect;

pub use display_planner::{
    DisplayPlanAction, DisplaySurfaceDescriptor, DisplayTopologyMode, MAX_HEIGHT, MAX_WIDTH,
    MIN_HEIGHT, MIN_RETINA_AUTO_PHYSICAL_WIDTH, MIN_WIDTH, ViewerDisplayMode, ViewerDisplayTarget,
    clamp_even_dimensions, corrective_fallback_target, plan_display_target, plan_display_topology,
    recommended_auto_refresh_hz,
};
pub use gop_guard::{
    AccessUnitSummary, AnnexBNalu, AnnexBScanner, ContinuityDecision, GopContinuityGuard,
    extract_parameter_sets, inspect_access_unit,
};
pub use reconnect::{
    ReconnectBackoff, StillAcceptDecision, StillOverlayStabilityGate, StreamHealthAction,
    StreamHealthWatchdog, should_auto_reconnect_on_disconnect,
};
