#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ziplyn native desktop entry point (CPUI + SingleInstance + Multi-Window).

use cpui_desktop::{Acquired, SingleInstance};
use std::path::PathBuf;
use ziplyn_desktop::desktop::{main_window_options, resolve_launch_paths, ZiplynDesktop, APP_ID};
use ziplyn_desktop::quick;

fn initial_archives_from_args() -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    resolve_launch_paths(&cwd, &args)
}

fn main() -> Result<(), cpui::Error> {
    let mut args = std::env::args_os().skip(1);
    if let Some(arg) = args.next() {
        match arg.to_str() {
            Some("compress-zip" | "extract-here") => {
                return quick::run(arg == "compress-zip", args.map(PathBuf::from).collect())
            }
            #[cfg(windows)]
            Some("--register" | "--unregister") if args.next().is_none() => {
                use ziplark_core::shell::windows;
                let result = if arg == "--register" {
                    windows::register_install()
                } else {
                    windows::unregister()
                };
                if let Err(e) = result {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
                return Ok(());
            }
            _ => {}
        }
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

    let desktop = ZiplynDesktop::new(initial, single_instance);
    let appearance = desktop.window_app(cpui::Window::MAIN).unwrap().appearance();
    cpui::run(
        main_window_options(initial_title).appearance(appearance),
        desktop,
    )
}
