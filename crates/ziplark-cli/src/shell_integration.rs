//! CLI wrapper around `ziplark_core::shell`.

use std::process::ExitCode;
use ziplark_core::shell;

pub fn run(args: &[String]) -> anyhow::Result<ExitCode> {
    let action = args.first().map(String::as_str).unwrap_or("status");
    match action {
        "install" => {
            shell::install()?;
            #[cfg(windows)]
            if shell::windows::is_machine_install() {
                println!("Ziplyn machine menu shown for this user.");
                return Ok(ExitCode::SUCCESS);
            }
            println!("Ziplyn right-click menu installed.");
            #[cfg(target_os = "linux")]
            println!("(Log out/in or restart the file manager if items don't appear yet.)");
        }
        "uninstall" => {
            shell::uninstall()?;
            #[cfg(windows)]
            if shell::windows::is_machine_install() {
                println!("Ziplyn machine menu hidden for this user.");
                return Ok(ExitCode::SUCCESS);
            }
            println!("Ziplyn right-click menu removed.");
        }
        "status" => {
            let st = shell::status()?;
            if !st.supported {
                println!("  (unsupported platform)");
            } else {
                for (label, present) in st.details {
                    let state = if !present {
                        "—"
                    } else if cfg!(windows) {
                        "registered"
                    } else {
                        "installed"
                    };
                    println!("  {label:<18} {state}");
                }
                #[cfg(windows)]
                if shell::windows::package_family().is_none() {
                    let d = shell::windows::menu_diagnostics();
                    if d.machine_install {
                        println!("  Show for this user: {}", st.installed);
                    }
                    println!("  Classic: HKCU={:?}, HKLM={:?}", d.user, d.machine);
                    for warning in d.warnings {
                        println!("  Warning: {warning:?}");
                    }
                }
            }
        }
        "-h" | "--help" | "help" => {
            println!("usage: ziplark shell-integration <install|uninstall|status>");
        }
        other => anyhow::bail!("unknown action '{other}' (install|uninstall|status)"),
    }
    Ok(ExitCode::SUCCESS)
}
