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
            Some("--menu-preview") => {
                std::process::exit(ziplyn_desktop::menu_preview::run_cli(args));
            }
            Some(action) => {
                if let Some((mode, delete_after)) = quick::parse_shell_extract_action(action) {
                    if matches!(mode, quick::Mode::ExtractTo { .. }) {
                        let (dest, paths) = quick::parse_extract_to_args(args);
                        return quick::run_with_delete(
                            quick::Mode::ExtractTo { dest },
                            paths,
                            delete_after,
                        );
                    }
                    return quick::run_with_delete(
                        mode,
                        args.map(PathBuf::from).collect(),
                        delete_after,
                    );
                }
                if let Some(suffix) = action.strip_prefix("compress-") {
                    let separate = suffix.starts_with("separate-");
                    let ext = suffix.strip_prefix("separate-").unwrap_or(suffix);
                    if let Some(format) = ziplyn_desktop::app::CreateFormat::OPTIONS
                        .into_iter()
                        .map(|(format, _)| format)
                        .find(|format| format.default_extension() == ext)
                    {
                        let cwd = std::env::current_dir().unwrap_or_default();
                        let raw_args: Vec<_> = args.collect();
                        let paths =
                            ziplyn_desktop::desktop::resolve_existing_paths(&cwd, &raw_args);
                        return quick::run(quick::Mode::Compress { separate, format }, paths);
                    }
                }
                #[cfg(windows)]
                if matches!(
                    action,
                    "--register" | "--unregister" | "--unregister-interactive"
                ) && args.next().is_none()
                {
                    use ziplark_core::shell::windows;
                    let result = if action == "--register" {
                        windows::register_install()
                    } else {
                        let result = windows::unregister();
                        if result.is_ok() && action == "--unregister-interactive" {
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
            }
            None => {}
        }
    }

    ziplyn_desktop::platform::allow_set_foreground_any();
    let single_instance = match SingleInstance::acquire(APP_ID) {
        Ok(Acquired::Held(instance)) => Some(instance),
        Ok(Acquired::Forwarded) => return Ok(()),
        Err(err) => {
            eprintln!("ziplyn: continuing without single-instance lock: {err}");
            None
        }
    };

    let command = initial_command_from_args();
    if let LaunchCommand::Association(_) = &command {
        let settings = ziplyn_desktop::preferences::Preferences::load().settings;
        if let Some(initial_paths) = command.smart_extract_paths(&settings) {
            let mut paths = initial_paths.to_vec();
            // Drain any queued activations that raced in before releasing the desktop lock.
            let mut leftover = Vec::new();
            if let Some(instance) = &single_instance {
                for act in instance.activations() {
                    let next = parse_launch_command(act.cwd(), act.args());
                    if let Some(more) = next.smart_extract_paths(&settings) {
                        for p in more {
                            if !paths.contains(p) {
                                paths.push(p.clone());
                            }
                        }
                    } else {
                        leftover.push((act.cwd().to_path_buf(), act.args().to_vec()));
                    }
                }
            }
            // A standalone progress window cannot service the desktop instance mailbox.
            drop(single_instance);
            for (cwd, args) in leftover {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe)
                        .current_dir(cwd)
                        .args(args)
                        .spawn();
                }
            }
            return quick::run(quick::Mode::ExtractHere, paths);
        }
    }
    let initial_title = match &command {
        LaunchCommand::OpenArchives(initial) | LaunchCommand::Association(initial) => initial
            .first()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map_or_else(|| "Ziplyn".to_string(), |n| format!("{n} — Ziplyn")),
        LaunchCommand::OpenArchiveEntry { archive, .. } => archive
            .file_name()
            .and_then(|n| n.to_str())
            .map_or_else(|| "Ziplyn".to_string(), |n| format!("{n} — Ziplyn")),
        LaunchCommand::CreateFrom(_) | LaunchCommand::Compress { .. } => "Ziplyn".to_string(),
    };

    let desktop = ZiplynDesktop::from_launch(command, single_instance);
    let appearance = desktop.window_app(cpui::Window::MAIN).unwrap().appearance();
    ziplyn_desktop::macos_open::install_before_run();
    let res = cpui::run(
        main_window_options(initial_title).appearance(appearance),
        desktop,
    );
    ziplyn_desktop::platform::clear_file_clipboard();
    res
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
        ziplyn_desktop::preferences::Preferences::load().resolved_lang(),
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
