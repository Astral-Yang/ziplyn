//! OS file-manager right-click integration (`Extract here` / `Compress to ZIP`),
//! shared by the Ziplyn desktop app and `ziplark` CLI.
//!
//! Per platform:
//!   • macOS   — Automator Quick Actions (Services) in `~/Library/Services`
//!   • Windows — `HKCU` shell verbs (per-user, no admin required)
//!   • Linux   — KDE Plasma service menus + GNOME Nautilus scripts

use crate::error::{Error, Result};
use crate::model::{CreateReport, ExtractReport, Format};
use crate::{create, extract, CreateOptions, ExtractOptions, Level};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Current status of the OS file-manager context menu integration.
#[derive(Debug, Clone, Serialize)]
pub struct ShellStatus {
    pub supported: bool,
    pub installed: bool,
    pub platform: &'static str,
    pub details: Vec<(String, bool)>,
}

/// Extract each archive into a sibling destination using smart anti-tarbomb
/// folder rules (used by the OS right-click "Extract here with Ziplark" action).
pub fn extract_here_batch(
    archives: &[String],
    password: Option<String>,
    keep_broken: bool,
) -> Result<Vec<ExtractReport>> {
    if archives.is_empty() {
        return Err(Error::other("extract-here requires at least one archive"));
    }
    let mut reports = Vec::new();
    let mut errors = Vec::new();

    for a in archives {
        let path = Path::new(a);
        let parent = path.parent().unwrap_or(Path::new("."));
        let opts = ExtractOptions {
            password: password.clone(),
            keep_broken,
            smart: true,
            ..ExtractOptions::new(parent)
        };
        match extract(path, &opts, None) {
            Ok(r) => reports.push(r),
            Err(e) => errors.push(format!("{a}: {e}")),
        }
    }

    if errors.is_empty() {
        notify("Ziplyn", &format!("Extracted {} archive(s)", reports.len()));
        Ok(reports)
    } else {
        let msg = errors.join("; ");
        notify("Ziplyn — extract failed", &msg);
        Err(Error::other(msg))
    }
}

/// Compress `items` into a sibling `.zip` archive (used by the OS right-click
/// "Compress to ZIP with Ziplark" action).
pub fn compress_zip_batch(
    items: &[String],
    level: Level,
    password: Option<String>,
) -> Result<CreateReport> {
    if items.is_empty() {
        return Err(Error::other(
            "compress-zip requires at least one file or folder",
        ));
    }
    let first = Path::new(&items[0]);
    let parent = first.parent().unwrap_or(Path::new(".")).to_path_buf();
    let out = if items.len() == 1 {
        let base = if first.is_dir() {
            first.file_name()
        } else {
            first.file_stem().or_else(|| first.file_name())
        }
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Archive");
        parent.join(format!("{base}.zip"))
    } else {
        let base = first
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Archive");
        parent.join(format!("{base}.zip"))
    };
    let out = unique_file_path(out);
    let inputs: Vec<PathBuf> = items.iter().map(PathBuf::from).collect();
    let opts = CreateOptions {
        format: Format::Zip,
        level,
        password,
        split_size: None,
        filter: crate::CreateFilter::default(),
    };
    let report = create(&out, &inputs, &opts, None)?;
    notify(
        "Ziplyn",
        &format!(
            "Created {}",
            out.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("archive")
        ),
    );
    Ok(report)
}

fn unique_file_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let parent = path.parent().unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = path.extension().and_then(|s| s.to_str());
    for n in 2..1000 {
        let name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let cand = parent.join(name);
        if !cand.exists() {
            return cand;
        }
    }
    path
}

fn notify(title: &str, body: &str) {
    if cfg!(target_os = "macos") {
        let script = format!("display notification {:?} with title {:?}", body, title);
        let _ = std::process::Command::new("osascript")
            .arg("-e")
            .arg(script)
            .status();
    }
}

fn current_exe_string() -> Result<String> {
    Ok(std::env::current_exe()?.to_string_lossy().into_owned())
}

pub fn install() -> Result<()> {
    imp::install()
}

/// Install OS file-manager right-click actions localized for Chinese (`zh == true`)
/// or English (`zh == false`).
pub fn install_localized(zh: bool) -> Result<()> {
    imp::install_localized(zh)
}

pub fn uninstall() -> Result<()> {
    imp::uninstall()
}

pub fn status() -> Result<ShellStatus> {
    imp::status()
}

#[cfg(any(target_os = "macos", test))]
mod macos_menu {
    use super::{Result, ShellStatus};
    use std::fs;
    use std::path::Path;

    pub(super) struct WorkflowSpec {
        pub dir_name: &'static str,
        pub menu_name: &'static str,
        pub send_type: &'static str,
        pub action: &'static str,
    }

    pub(super) const EN_WORKFLOWS: [WorkflowSpec; 4] = [
        WorkflowSpec {
            dir_name: "Extract here with Ziplyn.workflow",
            menu_name: "Extract here with Ziplyn",
            send_type: "public.data",
            action: "extract-here",
        },
        WorkflowSpec {
            dir_name: "Extract to with Ziplyn.workflow",
            menu_name: "Extract to with Ziplyn",
            send_type: "public.data",
            action: "extract-to",
        },
        WorkflowSpec {
            dir_name: "Compress to ZIP with Ziplyn.workflow",
            menu_name: "Compress to ZIP with Ziplyn",
            send_type: "public.item",
            action: "compress-zip",
        },
        WorkflowSpec {
            dir_name: "Compress to with Ziplyn.workflow",
            menu_name: "Compress to with Ziplyn",
            send_type: "public.item",
            action: "compress-to",
        },
    ];

    pub(super) const ZH_WORKFLOWS: [WorkflowSpec; 4] = [
        WorkflowSpec {
            dir_name: "使用 Ziplyn 智能解压.workflow",
            menu_name: "使用 Ziplyn 智能解压",
            send_type: "public.data",
            action: "extract-here",
        },
        WorkflowSpec {
            dir_name: "使用 Ziplyn 解压到….workflow",
            menu_name: "使用 Ziplyn 解压到…",
            send_type: "public.data",
            action: "extract-to",
        },
        WorkflowSpec {
            dir_name: "使用 Ziplyn 压缩为 ZIP.workflow",
            menu_name: "使用 Ziplyn 压缩为 ZIP",
            send_type: "public.item",
            action: "compress-zip",
        },
        WorkflowSpec {
            dir_name: "使用 Ziplyn 压缩为….workflow",
            menu_name: "使用 Ziplyn 压缩为…",
            send_type: "public.item",
            action: "compress-to",
        },
    ];

    const LEGACY_WORKFLOWS: [&str; 2] = [
        "Extract here with Ziplark.workflow",
        "Compress to ZIP with Ziplark.workflow",
    ];

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    fn write_workflow(dir: &Path, menu_name: &str, send_type: &str, command: &str) -> Result<()> {
        let contents = dir.join("Contents");
        fs::create_dir_all(&contents)?;
        let info = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>NSServices</key>
  <array>
    <dict>
      <key>NSMenuItem</key>
      <dict><key>default</key><string>{name}</string></dict>
      <key>NSMessage</key><string>runWorkflowAsService</string>
      <key>NSRequiredContext</key>
      <dict><key>NSApplicationIdentifier</key><string>com.apple.finder</string></dict>
      <key>NSSendFileTypes</key>
      <array><string>{stype}</string></array>
    </dict>
  </array>
</dict>
</plist>
"#,
            name = xml_escape(menu_name),
            stype = send_type
        );
        let wflow = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>AMApplicationBuild</key><string>523</string>
  <key>AMApplicationVersion</key><string>2.10</string>
  <key>AMDocumentVersion</key><string>2</string>
  <key>actions</key>
  <array>
    <dict>
      <key>action</key>
      <dict>
        <key>AMAccepts</key>
        <dict><key>Container</key><string>List</string><key>Optional</key><false/><key>Types</key><array><string>com.apple.cocoa.path</string></array></dict>
        <key>AMActionVersion</key><string>2.0.3</string>
        <key>AMApplication</key><array><string>Automator</string></array>
        <key>AMProvides</key>
        <dict><key>Container</key><string>List</string><key>Types</key><array><string>com.apple.cocoa.path</string></array></dict>
        <key>ActionBundlePath</key><string>/System/Library/Automator/Run Shell Script.action</string>
        <key>ActionName</key><string>Run Shell Script</string>
        <key>ActionParameters</key>
        <dict>
          <key>COMMAND_STRING</key><string>{cmd}</string>
          <key>CheckedForUserDefaultShell</key><true/>
          <key>inputMethod</key><integer>1</integer>
          <key>shell</key><string>/bin/bash</string>
          <key>source</key><string></string>
        </dict>
        <key>BundleIdentifier</key><string>com.apple.RunShellScript</string>
        <key>Class Name</key><string>RunShellScriptAction</string>
        <key>InputUUID</key><string>11111111-1111-1111-1111-111111111111</string>
        <key>UUID</key><string>22222222-2222-2222-2222-222222222222</string>
        <key>arguments</key><dict/>
        <key>isViewVisible</key><integer>1</integer>
      </dict>
    </dict>
  </array>
  <key>connectors</key><dict/>
  <key>workflowMetaData</key>
  <dict>
    <key>serviceInputTypeIdentifier</key><string>com.apple.Automator.fileSystemObject</string>
    <key>serviceOutputTypeIdentifier</key><string>com.apple.Automator.nothing</string>
    <key>serviceApplicationBundleID</key><string>com.apple.finder</string>
    <key>serviceApplicationPath</key><string>/System/Library/CoreServices/Finder.app</string>
    <key>workflowTypeIdentifier</key><string>com.apple.Automator.servicesMenu</string>
  </dict>
</dict>
</plist>
"#,
            cmd = xml_escape(command)
        );
        fs::write(contents.join("Info.plist"), info)?;
        fs::write(contents.join("document.wflow"), wflow)?;
        Ok(())
    }

    pub(super) fn install_in(dir: &Path, bin: &str, zh: bool) -> Result<()> {
        let (active, stale) = if zh {
            (&ZH_WORKFLOWS, &EN_WORKFLOWS)
        } else {
            (&EN_WORKFLOWS, &ZH_WORKFLOWS)
        };
        // Write all target workflows before removing stale ones so a mid-install
        // failure never leaves the user without any working context menu.
        for wf in active {
            write_workflow(
                &dir.join(wf.dir_name),
                wf.menu_name,
                wf.send_type,
                &format!("\"{bin}\" {} \"$@\"", wf.action),
            )?;
        }
        for wf in stale.iter().map(|w| w.dir_name).chain(LEGACY_WORKFLOWS) {
            let p = dir.join(wf);
            if p.exists() {
                fs::remove_dir_all(&p)?;
            }
        }
        Ok(())
    }

    pub(super) fn uninstall_in(dir: &Path) -> Result<()> {
        for wf in EN_WORKFLOWS
            .iter()
            .chain(ZH_WORKFLOWS.iter())
            .map(|w| w.dir_name)
            .chain(LEGACY_WORKFLOWS)
        {
            let p = dir.join(wf);
            if p.exists() {
                fs::remove_dir_all(&p)?;
            }
        }
        Ok(())
    }

    pub(super) fn status_in(dir: &Path) -> ShellStatus {
        let has_action = |action: &str| {
            EN_WORKFLOWS
                .iter()
                .chain(ZH_WORKFLOWS.iter())
                .any(|w| w.action == action && dir.join(w.dir_name).exists())
        };
        let en_complete = EN_WORKFLOWS.iter().all(|w| dir.join(w.dir_name).exists());
        let zh_complete = ZH_WORKFLOWS.iter().all(|w| dir.join(w.dir_name).exists());
        ShellStatus {
            supported: true,
            installed: en_complete || zh_complete,
            platform: "macOS Finder Quick Actions",
            details: vec![
                ("compress-zip".into(), has_action("compress-zip")),
                ("compress-to".into(), has_action("compress-to")),
                ("extract-here".into(), has_action("extract-here")),
                ("extract-to".into(), has_action("extract-to")),
            ],
        }
    }
}

// ───────────────────────────── macOS ─────────────────────────────
#[cfg(target_os = "macos")]
mod imp {
    use super::{current_exe_string, macos_menu, Error, Result, ShellStatus};
    use crate::locale::{self, SystemLocale};
    use std::path::PathBuf;

    fn services_dir() -> Result<PathBuf> {
        let home = std::env::var("HOME").map_err(|_| Error::other("HOME is not set"))?;
        Ok(PathBuf::from(home).join("Library/Services"))
    }

    fn detect_macos_zh() -> bool {
        if let Ok(output) = std::process::Command::new("/usr/bin/defaults")
            .args(["read", "-g", "AppleLanguages"])
            .output()
        {
            if output.status.success() {
                let langs =
                    locale::parse_apple_languages_output(&String::from_utf8_lossy(&output.stdout));
                if !langs.is_empty() {
                    return locale::match_preferred_languages(&langs) == Some(SystemLocale::Zh);
                }
            }
        }
        locale::from_posix_env(|key| std::env::var(key).ok()) == Some(SystemLocale::Zh)
    }

    fn refresh() {
        let _ = std::process::Command::new("/System/Library/CoreServices/pbs")
            .arg("-flush")
            .status();
        let _ = std::process::Command::new("/System/Library/CoreServices/pbs")
            .arg("-update")
            .status();
    }

    pub fn install() -> Result<()> {
        install_localized(detect_macos_zh())
    }

    pub fn install_localized(zh: bool) -> Result<()> {
        let bin = current_exe_string()?;
        let dir = services_dir()?;
        macos_menu::install_in(&dir, &bin, zh)?;
        refresh();
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let dir = services_dir()?;
        macos_menu::uninstall_in(&dir)?;
        refresh();
        Ok(())
    }

    pub fn status() -> Result<ShellStatus> {
        let dir = services_dir()?;
        Ok(macos_menu::status_in(&dir))
    }
}

// ───────────────────────────── Windows ─────────────────────────────
#[cfg(target_os = "windows")]
#[path = "shell_windows.rs"]
pub mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(any(target_os = "linux", test))]
mod linux_menu {
    use super::{quote_desktop_exec, quote_posix_shell, Result, ShellStatus};
    use std::fs;
    use std::path::Path;

    const ARCHIVE_MIMES: &str = "application/zip;application/x-7z-compressed;application/vnd.rar;\
application/x-tar;application/gzip;application/x-bzip2;application/x-xz;application/zstd;\
application/x-compressed-tar;application/x-bzip-compressed-tar;application/x-xz-compressed-tar;\
application/vnd.debian.binary-package;application/x-rpm;application/x-cpio;application/vnd.ms-cab-compressed;";

    pub(super) const EN_NAUTILUS: [(&str, &str); 4] = [
        ("Extract here with Ziplyn", "extract-here"),
        ("Extract to with Ziplyn", "extract-to"),
        ("Compress to ZIP with Ziplyn", "compress-zip"),
        ("Compress to with Ziplyn", "compress-to"),
    ];

    pub(super) const ZH_NAUTILUS: [(&str, &str); 4] = [
        ("使用 Ziplyn 智能解压", "extract-here"),
        ("使用 Ziplyn 解压到…", "extract-to"),
        ("使用 Ziplyn 压缩为 ZIP", "compress-zip"),
        ("使用 Ziplyn 压缩为…", "compress-to"),
    ];

    const LEGACY_KDE: [&str; 2] = ["ziplark-extract.desktop", "ziplark-compress.desktop"];

    const LEGACY_NAUTILUS: [&str; 2] =
        ["Extract here with Ziplark", "Compress to ZIP with Ziplark"];

    fn remove_file_if_present(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn install_in(kde: &Path, naut: &Path, bin: &str, zh: bool) -> Result<()> {
        let desktop_bin = quote_desktop_exec(bin);
        let shell_bin = quote_posix_shell(bin);
        fs::create_dir_all(kde)?;
        let (lbl_extract, lbl_extract_to, lbl_compress, lbl_compress_to) = if zh {
            (
                "使用 Ziplyn 智能解压",
                "使用 Ziplyn 解压到…",
                "使用 Ziplyn 压缩为 ZIP",
                "使用 Ziplyn 压缩为…",
            )
        } else {
            (
                "Extract here with Ziplyn",
                "Extract to… with Ziplyn",
                "Compress to ZIP with Ziplyn",
                "Compress to… with Ziplyn",
            )
        };
        fs::write(
            kde.join("ziplyn-extract.desktop"),
            format!(
                "[Desktop Entry]\nType=Service\nServiceTypes=KonqPopupMenu/Plugin\n\
MimeType={ARCHIVE_MIMES}\nActions=ziplynExtract;ziplynExtractTo;\nX-KDE-Priority=TopLevel\n\n\
[Desktop Action ziplynExtract]\nName={lbl_extract}\nIcon=ziplyn\n\
Exec={desktop_bin} extract-here %F\n\n\
[Desktop Action ziplynExtractTo]\nName={lbl_extract_to}\nIcon=ziplyn\n\
Exec={desktop_bin} extract-to %F\n"
            ),
        )?;
        fs::write(
            kde.join("ziplyn-compress.desktop"),
            format!(
                "[Desktop Entry]\nType=Service\nServiceTypes=KonqPopupMenu/Plugin\n\
MimeType=all/allfiles;inode/directory;\nActions=ziplynCompress;ziplynCompressTo;\nX-KDE-Priority=TopLevel\n\n\
[Desktop Action ziplynCompress]\nName={lbl_compress}\nIcon=ziplyn\n\
Exec={desktop_bin} compress-zip %F\n\n\
[Desktop Action ziplynCompressTo]\nName={lbl_compress_to}\nIcon=ziplyn\n\
Exec={desktop_bin} compress-to %F\n"
            ),
        )?;
        for legacy in LEGACY_KDE {
            remove_file_if_present(&kde.join(legacy))?;
        }

        fs::create_dir_all(naut)?;
        let (active, stale) = if zh {
            (&ZH_NAUTILUS, &EN_NAUTILUS)
        } else {
            (&EN_NAUTILUS, &ZH_NAUTILUS)
        };
        // Write all target scripts before removing stale/legacy ones.
        for &(name, action) in active {
            write_script(
                &naut.join(name),
                &format!(
                    "#!/usr/bin/env bash\nset -euo pipefail\nargs=()\n\
while IFS= read -r line; do\n  [ -n \"$line\" ] && args+=(\"$line\")\ndone <<< \"${{NAUTILUS_SCRIPT_SELECTED_FILE_PATHS:-}}\"\n\
[ ${{#args[@]}} -gt 0 ] || exit 0\n\
exec {shell_bin} {action} \"${{args[@]}}\"\n"
                ),
            )?;
        }
        for name in stale.iter().map(|&(n, _)| n).chain(LEGACY_NAUTILUS) {
            remove_file_if_present(&naut.join(name))?;
        }
        Ok(())
    }

    fn write_script(path: &Path, body: &str) -> Result<()> {
        fs::write(path, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = fs::metadata(path)?.permissions();
            perm.set_mode(0o755);
            fs::set_permissions(path, perm)?;
        }
        Ok(())
    }

    pub(super) fn uninstall_in(kde: &Path, naut: &Path) -> Result<()> {
        for name in [
            "ziplyn-extract.desktop",
            "ziplyn-compress.desktop",
            "ziplark-extract.desktop",
            "ziplark-compress.desktop",
        ] {
            let p = kde.join(name);
            if p.exists() {
                let _ = fs::remove_file(&p);
            }
        }
        for name in EN_NAUTILUS
            .iter()
            .chain(ZH_NAUTILUS.iter())
            .map(|&(n, _)| n)
            .chain(LEGACY_NAUTILUS)
        {
            let p = naut.join(name);
            if p.exists() {
                let _ = fs::remove_file(&p);
            }
        }
        Ok(())
    }

    pub(super) fn status_in(kde: &Path, naut: &Path) -> ShellStatus {
        let kde_ok = kde.join("ziplyn-extract.desktop").exists()
            && kde.join("ziplyn-compress.desktop").exists();
        let en_naut = EN_NAUTILUS.iter().all(|&(n, _)| naut.join(n).exists());
        let zh_naut = ZH_NAUTILUS.iter().all(|&(n, _)| naut.join(n).exists());
        let naut_ok = en_naut || zh_naut;
        ShellStatus {
            supported: true,
            installed: kde_ok && naut_ok,
            platform: "KDE & Nautilus menus",
            details: vec![
                ("KDE service menu".into(), kde_ok),
                ("Nautilus script".into(), naut_ok),
            ],
        }
    }
}

// ───────────────────────────── Linux ─────────────────────────────
#[cfg(target_os = "linux")]
mod imp {
    use super::{current_exe_string, linux_menu, Result, ShellStatus};
    use crate::locale::{self, SystemLocale};
    use std::path::PathBuf;

    fn data_home() -> PathBuf {
        std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
            })
    }

    fn kde_dir() -> PathBuf {
        data_home().join("kio/servicemenus")
    }
    fn nautilus_dir() -> PathBuf {
        data_home().join("nautilus/scripts")
    }

    pub fn install() -> Result<()> {
        install_localized(
            locale::from_posix_env(|key| std::env::var(key).ok()) == Some(SystemLocale::Zh),
        )
    }

    pub fn install_localized(zh: bool) -> Result<()> {
        let bin = current_exe_string()?;
        linux_menu::install_in(&kde_dir(), &nautilus_dir(), &bin, zh)
    }

    pub fn uninstall() -> Result<()> {
        linux_menu::uninstall_in(&kde_dir(), &nautilus_dir())
    }

    pub fn status() -> Result<ShellStatus> {
        Ok(linux_menu::status_in(&kde_dir(), &nautilus_dir()))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod imp {
    use super::{Error, Result, ShellStatus};
    pub fn install() -> Result<()> {
        Err(Error::other(
            "shell integration is not supported on this platform",
        ))
    }
    pub fn install_localized(_zh: bool) -> Result<()> {
        install()
    }
    pub fn uninstall() -> Result<()> {
        Ok(())
    }
    pub fn status() -> Result<ShellStatus> {
        Ok(ShellStatus {
            supported: false,
            installed: false,
            platform: "unsupported",
            details: Vec::new(),
        })
    }
}

/// Quote an executable path for a Freedesktop `.desktop` `Exec=` key.
///
/// Per the Desktop Entry Specification, reserved characters inside double quotes
/// (`"`, `` ` ``, `$`, `\`) must be backslash-escaped, and literal `%` doubled as `%%`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn quote_desktop_exec(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '\\' | '"' | '$' | '`' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Quote an argument safely for POSIX `/bin/sh` / `bash` using single quotes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn quote_posix_shell(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::{
        compress_zip_batch, linux_menu, macos_menu, quote_desktop_exec, quote_posix_shell,
    };
    use crate::Level;

    #[test]
    fn compress_zip_batch_matches_desktop_default_naming() {
        let dir = tempfile::tempdir().unwrap();

        // Single file: foo.txt -> foo.zip
        let file = dir.path().join("foo.txt");
        std::fs::write(&file, b"hello").unwrap();
        let report =
            compress_zip_batch(&[file.to_string_lossy().into_owned()], Level::Store, None).unwrap();
        assert_eq!(report.output, dir.path().join("foo.zip"));
        assert!(report.output.is_file());

        // Single directory with dot: my.dir -> my.dir.zip
        let sub = dir.path().join("my.dir");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.txt"), b"a").unwrap();
        let report =
            compress_zip_batch(&[sub.to_string_lossy().into_owned()], Level::Store, None).unwrap();
        assert_eq!(report.output, dir.path().join("my.dir.zip"));
        assert!(report.output.is_file());

        // Multiple items: named after parent folder
        let f2 = dir.path().join("bar.txt");
        std::fs::write(&f2, b"world").unwrap();
        let expected_base = dir
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Archive");
        let report = compress_zip_batch(
            &[
                file.to_string_lossy().into_owned(),
                f2.to_string_lossy().into_owned(),
            ],
            Level::Store,
            None,
        )
        .unwrap();
        assert_eq!(
            report.output,
            dir.path().join(format!("{expected_base}.zip"))
        );
        assert!(report.output.is_file());
    }

    #[test]
    fn desktop_exec_quoting_handles_spaces_and_special_chars() {
        assert_eq!(quote_desktop_exec("/usr/bin/ziplyn"), "\"/usr/bin/ziplyn\"");
        assert_eq!(
            quote_desktop_exec("/opt/My Apps/ziplyn$100%/bin"),
            "\"/opt/My Apps/ziplyn\\$100%%/bin\""
        );
        assert_eq!(
            quote_desktop_exec("/tmp/a\"b`c\\d"),
            "\"/tmp/a\\\"b\\`c\\\\d\""
        );
    }

    #[test]
    fn posix_shell_quoting_handles_spaces_and_single_quotes() {
        assert_eq!(quote_posix_shell("/usr/bin/ziplyn"), "'/usr/bin/ziplyn'");
        assert_eq!(
            quote_posix_shell("/opt/Alice's Apps/ziplyn $(id)"),
            "'/opt/Alice'\\''s Apps/ziplyn $(id)'"
        );
    }

    #[test]
    fn macos_workflows_install_localize_switch_and_uninstall_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let services = dir.path();

        // Seed a legacy Ziplark workflow to verify cleanup on install.
        std::fs::create_dir_all(services.join("Compress to ZIP with Ziplark.workflow/Contents"))
            .unwrap();

        macos_menu::install_in(
            services,
            "/Applications/Ziplyn.app/Contents/MacOS/ziplyn",
            true,
        )
        .unwrap();
        assert!(!services
            .join("Compress to ZIP with Ziplark.workflow")
            .exists());
        assert!(macos_menu::status_in(services).installed);
        for wf in &macos_menu::ZH_WORKFLOWS {
            let plist = std::fs::read_to_string(
                services
                    .join(wf.dir_name)
                    .join("Contents")
                    .join("Info.plist"),
            )
            .unwrap();
            assert!(plist.contains(wf.menu_name), "missing {}", wf.menu_name);
        }
        for wf in &macos_menu::EN_WORKFLOWS {
            assert!(!services.join(wf.dir_name).exists());
        }

        // If writing a target workflow fails midway, existing workflows remain intact.
        std::fs::write(
            services.join(macos_menu::EN_WORKFLOWS[1].dir_name),
            b"block",
        )
        .unwrap();
        assert!(macos_menu::install_in(
            services,
            "/Applications/Ziplyn.app/Contents/MacOS/ziplyn",
            false,
        )
        .is_err());
        for wf in &macos_menu::ZH_WORKFLOWS {
            assert!(
                services.join(wf.dir_name).is_dir(),
                "existing workflow {} should survive failed switch",
                wf.dir_name
            );
        }
        std::fs::remove_file(services.join(macos_menu::EN_WORKFLOWS[1].dir_name)).unwrap();

        // Switching language to English replaces Chinese workflows without duplicates.
        macos_menu::install_in(
            services,
            "/Applications/Ziplyn.app/Contents/MacOS/ziplyn",
            false,
        )
        .unwrap();
        assert!(macos_menu::status_in(services).installed);
        for wf in &macos_menu::EN_WORKFLOWS {
            let plist = std::fs::read_to_string(
                services
                    .join(wf.dir_name)
                    .join("Contents")
                    .join("Info.plist"),
            )
            .unwrap();
            assert!(plist.contains(wf.menu_name), "missing {}", wf.menu_name);
        }
        for wf in &macos_menu::ZH_WORKFLOWS {
            assert!(!services.join(wf.dir_name).exists());
        }

        macos_menu::uninstall_in(services).unwrap();
        assert!(!macos_menu::status_in(services).installed);
    }

    #[test]
    fn linux_menus_install_localize_switch_and_uninstall_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let kde = dir.path().join("kio/servicemenus");
        let naut = dir.path().join("nautilus/scripts");

        // Seed legacy Ziplark KDE .desktop and Nautilus files to verify install cleanup.
        std::fs::create_dir_all(&kde).unwrap();
        std::fs::create_dir_all(&naut).unwrap();
        std::fs::write(kde.join("ziplark-extract.desktop"), b"legacy").unwrap();
        std::fs::write(kde.join("ziplark-compress.desktop"), b"legacy").unwrap();
        std::fs::write(naut.join("Compress to ZIP with Ziplark"), b"legacy").unwrap();

        linux_menu::install_in(&kde, &naut, "/usr/bin/ziplyn", true).unwrap();
        assert!(linux_menu::status_in(&kde, &naut).installed);
        assert!(!kde.join("ziplark-extract.desktop").exists());
        assert!(!kde.join("ziplark-compress.desktop").exists());
        assert!(!naut.join("Compress to ZIP with Ziplark").exists());
        let compress_desktop =
            std::fs::read_to_string(kde.join("ziplyn-compress.desktop")).unwrap();
        assert!(compress_desktop.contains("Name=使用 Ziplyn 压缩为 ZIP"));
        assert!(compress_desktop.contains("Name=使用 Ziplyn 压缩为…"));
        let extract_desktop = std::fs::read_to_string(kde.join("ziplyn-extract.desktop")).unwrap();
        assert!(extract_desktop.contains("Name=使用 Ziplyn 智能解压"));
        assert!(extract_desktop.contains("Name=使用 Ziplyn 解压到…"));
        for &(name, _) in &linux_menu::ZH_NAUTILUS {
            assert!(naut.join(name).is_file(), "missing Nautilus script {name}");
        }
        for &(name, _) in &linux_menu::EN_NAUTILUS {
            assert!(!naut.join(name).exists());
        }

        // Removing a stale Nautilus entry that cannot be unlinked as a file must return an error.
        let blocking_dir = naut.join(linux_menu::ZH_NAUTILUS[0].0);
        std::fs::remove_file(&blocking_dir).unwrap();
        std::fs::create_dir_all(blocking_dir.join("nested")).unwrap();
        assert!(linux_menu::install_in(&kde, &naut, "/usr/bin/ziplyn", false).is_err());
        std::fs::remove_dir_all(&blocking_dir).unwrap();

        // Switching to English removes Chinese Nautilus scripts and updates KDE .desktop files.
        linux_menu::install_in(&kde, &naut, "/usr/bin/ziplyn", false).unwrap();
        assert!(linux_menu::status_in(&kde, &naut).installed);
        let compress_desktop =
            std::fs::read_to_string(kde.join("ziplyn-compress.desktop")).unwrap();
        assert!(compress_desktop.contains("Name=Compress to ZIP with Ziplyn"));
        assert!(compress_desktop.contains("Name=Compress to… with Ziplyn"));
        for &(name, _) in &linux_menu::EN_NAUTILUS {
            assert!(naut.join(name).is_file(), "missing Nautilus script {name}");
        }
        for &(name, _) in &linux_menu::ZH_NAUTILUS {
            assert!(!naut.join(name).exists());
        }

        linux_menu::uninstall_in(&kde, &naut).unwrap();
        assert!(!linux_menu::status_in(&kde, &naut).installed);
    }
}
