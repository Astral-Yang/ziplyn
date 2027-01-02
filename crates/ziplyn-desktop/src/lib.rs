//! Ziplyn Desktop library crate — exposes UI, tree index, preview, platform,
//! i18n, and background task runner for integration testing with `cpui-test`.

#[cfg_attr(not(test), deny(clippy::disallowed_methods))]
pub mod app;
pub mod compression;
mod config_dir;
#[cfg_attr(not(test), deny(clippy::disallowed_methods))]
pub mod desktop;
mod external;
pub mod format;
pub mod i18n;
pub mod integration;
pub mod linux_assoc;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android"))))]
pub mod linux_clipboard;
pub mod macos_assoc;
#[cfg(target_os = "macos")]
pub mod macos_clipboard;
pub mod macos_open;
#[path = "../../ziplyn-shell-ext/src/menu.rs"]
pub mod menu;
pub mod menu_preview;
#[path = "../../ziplyn-shell-ext/src/preview.rs"]
pub mod menu_preview_schema;
pub mod platform;
pub mod preferences;
pub mod preview;
pub mod quick;
pub mod task;
pub mod tree;
#[cfg_attr(not(test), deny(clippy::disallowed_methods))]
mod ui;
pub mod updates;
pub mod vault;
#[cfg(any(target_os = "windows", test))]
pub mod windows_clipboard;

pub use app::ZiplynApp;
pub use desktop::ZiplynDesktop;
