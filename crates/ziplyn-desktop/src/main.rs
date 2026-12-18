#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ziplyn native desktop entry point (CPUI + SingleInstance + Multi-Window).

use cpui_desktop::{Acquired, SingleInstance};
use std::path::PathBuf;
use ziplark_core::{shell, Level};
use ziplyn_desktop::desktop::{resolve_launch_paths, window_options, ZiplynDesktop, APP_ID};

/// Intercept headless OS right-click context menu invocations (`extract-here`,
/// `compress-zip`) BEFORE acquiring single-instance lock so Explorer/Finder/Nautilus
/// batch commands complete immediately without flashing or focusing a GUI window.
fn handle_headless_menu_command() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("extract-here") => {
            if let Err(e) = shell::extract_here_batch(&args[1..], None, false) {
                eprintln!("ziplyn: extract-here failed: {e}");
                std::process::exit(1);
            }
            true
        }
        Some("compress-zip") => {
            if let Err(e) = shell::compress_zip_batch(&args[1..], Level::Default, None) {
                eprintln!("ziplyn: compress-zip failed: {e}");
                std::process::exit(1);
            }
            true
        }
        _ => false,
    }
}

fn initial_archives_from_args() -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    resolve_launch_paths(&cwd, &args)
}

fn main() -> Result<(), cpui::Error> {
    if handle_headless_menu_command() {
        return Ok(());
    }

    let single_instance = match SingleInstance::acquire(APP_ID) {
        Ok(Acquired::Held(instance)) => Some(instance),
        Ok(Acquired::Forwarded) => return Ok(()),
        Err(err) => {
            eprintln!("ziplyn: continuing without single-instance lock: {err}");
            None
        }
    };

    let initial = initial_archives_from_args();
    let initial_title = initial
        .first()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map_or_else(|| "Ziplyn".to_string(), |n| format!("{n} — Ziplyn"));

    cpui::run(
        window_options(initial_title),
        ZiplynDesktop::new(initial, single_instance),
    )
}
