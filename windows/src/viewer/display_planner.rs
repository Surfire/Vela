//! Thin re-export of shared pure-Rust display planning logic from `vela-client-core`.
//!
//! Keeps Windows Desktop Viewer callers (`ui_window`, `client_conn`, `saved_hosts`,
//! `session_pool`, `window`) 100% source-compatible while sharing a single deterministic
//! planner across macOS, Windows, and Android clients.

pub use vela_client_core::display_planner::{
    DisplayPlanAction, DisplaySurfaceDescriptor, DisplayTopologyMode, MAX_HEIGHT, MAX_WIDTH,
    MIN_HEIGHT, MIN_RETINA_AUTO_PHYSICAL_WIDTH, MIN_WIDTH, ViewerDisplayMode, ViewerDisplayTarget,
    clamp_even_dimensions, corrective_fallback_target, plan_display_target, plan_display_topology,
    recommended_auto_refresh_hz,
};
