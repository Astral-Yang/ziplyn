//! Ziplyn Desktop library crate — exposes UI, tree index, preview, platform,
//! i18n, and background task runner for integration testing with `cpui-test`.

pub mod app;
pub mod desktop;
pub mod format;
pub mod i18n;
pub mod platform;
pub mod preview;
pub mod task;
pub mod tree;
mod ui;

pub use app::ZiplynApp;
pub use desktop::ZiplynDesktop;
