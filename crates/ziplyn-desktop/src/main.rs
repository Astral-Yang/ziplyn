#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ziplyn native desktop entry point (CPUI + SingleInstance + Multi-Window).

use cpui_desktop::{Acquired, SingleInstance};
use std::path::PathBuf;
use ziplyn_desktop::desktop::{
    main_window_options, parse_launch_command, LaunchCommand, ZiplynDesktop, APP_ID,
};
use ziplyn_desktop::quick;

fn initial_command_from_args() -> LaunchCommand {
    let cwd = std::env::current_dir().unwrap_or_default();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    parse_launch_command(&cwd, &args)
}

fn main() -> Result<(), cpui::Error> {
    let mut args = std::env::args_os().skip(1);
    if let Some(arg) = args.next() {
        match arg.to_str() {
            Some("compress-zip") => {
                return quick::run(quick::Mode::CompressZip, args.map(PathBuf::from).collect());
            }
            Some("extract-here") => {
                return quick::run(quick::Mode::ExtractHere, args.map(PathBuf::from).collect());
            }
            Some("extract-to") => {
                let (dest, paths) = quick::parse_extract_to_args(args);
                return quick::run(quick::Mode::ExtractTo { dest }, paths);
            }
            #[cfg(windows)]
            Some("--register" | "--unregister" | "--unregister-interactive")
                if args.next().is_none() =>
            {
                use ziplark_core::shell::windows;
                let result = if arg == "--register" {
                    windows::register_install()
                } else {
                    let result = windows::unregister();
                    if result.is_ok() && arg == "--unregister-interactive" {
                        prompt_defaults(&windows::protected_ziplyn_choices());
                    }
                    result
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

    let command = initial_command_from_args();
    let initial_title = match &command {
        LaunchCommand::OpenArchives(initial) => initial
            .first()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map_or_else(|| "Ziplyn".to_string(), |n| format!("{n} — Ziplyn")),
        LaunchCommand::CreateFrom(_) => "Ziplyn".to_string(),
    };

    let desktop = ZiplynDesktop::from_launch(command, single_instance);
    let appearance = desktop.window_app(cpui::Window::MAIN).unwrap().appearance();
    ziplyn_desktop::macos_open::install_before_run();
    cpui::run(
        main_window_options(initial_title).appearance(appearance),
        desktop,
    )
}

#[cfg(windows)]
fn prompt_defaults(extensions: &[&str]) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONINFORMATION, MB_YESNO,
    };
    if extensions.is_empty() {
        return;
    }
    let list = extensions.join(", ");
    let message = if matches!(
        ziplyn_desktop::preferences::Preferences::load().0,
        ziplyn_desktop::i18n::Lang::ZhCn
    ) {
        format!("Windows 的默认应用记录中仍有 Ziplyn：\n{list}\n\n如果文件图标或打开方式未恢复，可重新选择应用。现在打开“默认应用”设置吗？")
    } else {
        format!("Windows still has Ziplyn in the default app records for:\n{list}\n\nIf icons or file associations did not revert, you can choose another app. Open Default apps?")
    };
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "Ziplyn".encode_utf16().chain([0]).collect();
    if unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONINFORMATION,
        )
    } == IDYES
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg("ms-settings:defaultapps")
            .spawn();
    }
}
