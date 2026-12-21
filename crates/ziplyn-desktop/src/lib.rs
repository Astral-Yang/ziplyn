//! Ziplyn Desktop library crate — exposes UI, tree index, preview, platform,
//! i18n, and background task runner for integration testing with `cpui-test`.

pub mod app;
pub mod desktop;
pub mod format;
pub mod i18n;
pub mod integration;
pub mod linux_assoc;
pub mod macos_assoc;
pub mod macos_open;
pub mod platform;
pub mod preferences;
pub mod preview;
pub mod quick;
pub mod task;
pub mod tree;
mod ui;
mod updates;

pub use app::ZiplynApp;
pub use desktop::ZiplynDesktop;
