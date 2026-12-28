//! Native Windows 10/11 Host library crate (`vela-win`) for Vela.
//!
//! Cross-platform modules compile and pass unit/integration tests on both macOS and Windows.
//! Native Win32/WGC/MediaFoundation/WASAPI/WebView2 backends are gated behind `#[cfg(windows)]`.

pub mod audio;
pub mod auto_update;
pub mod ax_tree;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod cursor;
pub mod diag_log;
pub mod display;
pub mod emergency_stop;
pub mod gamepad;
pub mod health;
pub mod input;
pub mod keymap;
pub mod lock_screen;
pub mod mdns;
pub mod pairing;
pub mod png_util;
pub mod service;
pub mod session;
pub mod tray;
pub mod ui_window;
pub mod updater;
pub mod usb_bridge;
pub mod viewer;
pub mod windows_mgr;
