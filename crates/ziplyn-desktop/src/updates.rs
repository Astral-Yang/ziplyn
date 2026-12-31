//! GitHub stable release checks. Only open URLs derived from this repository
//! and a parsed version, never launch an executable returned by the API.
use semver::Version;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};

const API: &str = "https://api.github.com/repos/Astral-Yang/ziplyn/releases/latest";
const RELEASES: &str = "https://github.com/Astral-Yang/ziplyn/releases";
pub const STORE_PROTOCOL_URL: &str = "ms-windows-store://pdp/?ProductId=9NQ523WH0WSG";
pub const STORE_WEB_URL: &str = "https://apps.microsoft.com/detail/9NQ523WH0WSG";
pub const CURRENT: &str = env!("ZIPLYN_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChannel {
    MicrosoftStore,
    #[cfg_attr(not(windows), allow(dead_code))]
    Portable,
    Standard,
}

impl Default for InstallChannel {
    fn default() -> Self {
        Self::detect()
    }
}

impl InstallChannel {
    pub fn detect() -> Self {
        #[cfg(windows)]
        {
            if ziplark_core::shell::windows::package_family().is_some() {
                return Self::MicrosoftStore;
            }
            if crate::config_dir::is_portable() {
                return Self::Portable;
            }
        }
        Self::Standard
    }
}

#[derive(Default, Debug, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    Current,
    Unpublished,
    Available {
        tag: String,
        package: Option<String>,
    },
    RateLimited,
    Failed,
}

fn package_name_for_env(
    channel: InstallChannel,
    os: &str,
    arch: &str,
    version: &Version,
    is_appimage: bool,
    is_debian: bool,
) -> Option<String> {
    if channel == InstallChannel::MicrosoftStore {
        return None;
    }
    match (os, arch) {
        ("windows", "x86_64") => match channel {
            InstallChannel::Portable => Some(format!("Ziplyn-{version}-windows-x64-portable.zip")),
            InstallChannel::Standard => Some(format!("Ziplyn-{version}-x64.msi")),
            InstallChannel::MicrosoftStore => None,
        },
        ("macos", "aarch64") => Some(format!("Ziplyn-{version}-macos-arm64.dmg")),
        ("macos", "x86_64") => Some(format!("Ziplyn-{version}-macos-x64.dmg")),
        ("linux", "x86_64") if is_appimage => Some(format!("Ziplyn-{version}-x86_64.AppImage")),
        ("linux", "x86_64") if is_debian => Some(format!("ziplyn_{version}_amd64.deb")),
        ("linux", "aarch64") if is_appimage => Some(format!("Ziplyn-{version}-aarch64.AppImage")),
        ("linux", "aarch64") if is_debian => Some(format!("ziplyn_{version}_arm64.deb")),
        _ => None,
    }
}

fn package_name_for_target(
    channel: InstallChannel,
    os: &str,
    arch: &str,
    version: &Version,
) -> Option<String> {
    let (is_appimage, is_debian) = if os == "linux" {
        (
            std::env::var_os("APPIMAGE").is_some(),
            std::path::Path::new("/etc/debian_version").exists(),
        )
    } else {
        (false, false)
    };
    package_name_for_env(channel, os, arch, version, is_appimage, is_debian)
}

pub fn package_name_for(channel: InstallChannel, version: &Version) -> Option<String> {
    package_name_for_target(
        channel,
        std::env::consts::OS,
        std::env::consts::ARCH,
        version,
    )
}

fn open_urls_with_fallback<F>(urls: &[&str], mut opener: F) -> bool
where
    F: FnMut(&str) -> Result<(), String>,
{
    for url in urls {
        if opener(url).is_ok() {
            return true;
        }
    }
    false
}

fn parse(code: &[u8], body: &[u8], current: &str, channel: InstallChannel) -> Status {
    match code {
        b"404" => return Status::Unpublished,
        b"403" | b"429" => return Status::RateLimited,
        b"200" => (),
        _ => return Status::Failed,
    }
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Status::Failed;
    };
    if data["draft"] != false || data["prerelease"] != false {
        return Status::Unpublished;
    }
    let Some(tag) = data["tag_name"].as_str() else {
        return Status::Failed;
    };
    let (Ok(version), Ok(installed)) = (
        Version::parse(tag.strip_prefix('v').unwrap_or(tag)),
        Version::parse(current),
    ) else {
        return Status::Failed;
    };
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Status::Failed;
    }
    if !version.cmp_precedence(&installed).is_gt() {
        return Status::Current;
    }
    let package = package_name_for(channel, &version).filter(|name| {
        data["assets"].as_array().is_some_and(|assets| {
            assets.iter().any(|asset| {
                asset["name"].as_str() == Some(name.as_str()) && asset["state"] == "uploaded"
            })
        })
    });
    Status::Available {
        tag: tag.to_owned(),
        package,
    }
}

fn fetch(channel: InstallChannel) -> Status {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let Some(root) = std::env::var_os("SystemRoot") else {
            return Status::Failed;
        };
        let mut cmd = Command::new(std::path::PathBuf::from(root).join("System32/curl.exe"));
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = Command::new("/usr/bin/curl");
    // Ignore per-user curl configuration and bound both transfer time and size.
    let Ok(result) = cmd
        .args([
            "--disable",
            "--silent",
            "--connect-timeout",
            "5",
            "--max-time",
            "12",
            "--max-filesize",
            "1048576",
            "--user-agent",
            concat!("Ziplyn/", env!("ZIPLYN_VERSION")),
            "--header",
            "Accept: application/vnd.github+json",
            "--write-out",
            "%{http_code}",
            API,
        ])
        .output()
    else {
        return Status::Failed;
    };
    if !result.status.success() || result.stdout.len() < 3 {
        return Status::Failed;
    }
    let (body, code) = result.stdout.split_at(result.stdout.len() - 3);
    parse(code, body, CURRENT, channel)
}

#[derive(Default)]
pub struct Updates {
    pub status: Status,
    pub channel: InstallChannel,
    pub auto_checked: bool,
    pending: Option<Receiver<Status>>,
    browser: Option<Receiver<bool>>,
    pub browser_error: bool,
}

impl Updates {
    pub fn is_idle(&self) -> bool {
        self.status == Status::Idle
    }

    pub fn is_store(&self) -> bool {
        self.channel == InstallChannel::MicrosoftStore
    }

    pub fn available_tag(&self) -> Option<&str> {
        match &self.status {
            Status::Available { tag, .. } => Some(tag.as_str()),
            _ => None,
        }
    }

    pub fn maybe_auto_check(&mut self, enabled: bool, waker: Option<cpui::Waker>) -> bool {
        if !enabled || self.auto_checked || !self.is_idle() {
            return false;
        }
        self.auto_checked = true;
        self.check(waker);
        true
    }

    pub fn check(&mut self, waker: Option<cpui::Waker>) {
        if self.pending.is_some() {
            return;
        }
        let channel = self.channel;
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.status = Status::Checking;
        self.browser_error = false;
        std::thread::spawn(move || {
            let _ = tx.send(fetch(channel));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn open_store(&mut self, waker: Option<cpui::Waker>) {
        if self.browser.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.browser = Some(rx);
        self.browser_error = false;
        std::thread::spawn(move || {
            let ok = open_urls_with_fallback(
                &[STORE_PROTOCOL_URL, STORE_WEB_URL],
                crate::platform::open_release_url,
            );
            let _ = tx.send(ok);
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn open(&mut self, download: bool, waker: Option<cpui::Waker>) {
        if download && self.is_store() {
            self.open_store(waker);
            return;
        }
        if self.browser.is_some() {
            return;
        }
        let url = match &self.status {
            Status::Available {
                tag,
                package: Some(name),
            } if download => format!("{RELEASES}/download/{tag}/{name}"),
            Status::Available { tag, .. } => format!("{RELEASES}/tag/{tag}"),
            _ => RELEASES.to_owned(),
        };
        let (tx, rx) = mpsc::channel();
        self.browser = Some(rx);
        self.browser_error = false;
        std::thread::spawn(move || {
            let _ = tx.send(crate::platform::open_release_url(&url).is_ok());
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn poll(&mut self) -> Option<String> {
        if let Some(rx) = &self.browser {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => (),
                result => {
                    self.browser_error = result != Ok(true);
                    self.browser = None;
                }
            }
        }
        self.status = match self.pending.as_ref()?.try_recv() {
            Ok(status) => status,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Status::Failed,
        };
        self.pending = None;
        match &self.status {
            Status::Available { tag, .. } => Some(tag.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, assets: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag, "draft": false, "prerelease": false, "assets": assets
        }))
        .unwrap()
    }

    #[test]
    fn numeric_versions_and_no_downgrades() {
        let body = release("v1.0.10", serde_json::json!([]));
        assert!(matches!(
            parse(b"200", &body, "1.0.9", InstallChannel::Standard),
            Status::Available { package: None, .. }
        ));
        for current in ["1.0.10", "1.0.10+build", "2.0.0"] {
            assert_eq!(
                parse(b"200", &body, current, InstallChannel::Standard),
                Status::Current
            );
        }
        assert!(matches!(
            parse(
                b"200",
                &release("1.1.0", serde_json::json!([])),
                "1.0.0",
                InstallChannel::Standard
            ),
            Status::Available { .. }
        ));
    }

    #[test]
    fn no_release_and_network_errors_are_distinct() {
        assert_eq!(
            parse(b"404", b"", CURRENT, InstallChannel::Standard),
            Status::Unpublished
        );
        assert_eq!(
            parse(b"429", b"", CURRENT, InstallChannel::Standard),
            Status::RateLimited
        );
        assert_eq!(
            parse(b"500", b"", CURRENT, InstallChannel::Standard),
            Status::Failed
        );
        assert_eq!(
            parse(b"200", b"invalid", CURRENT, InstallChannel::Standard),
            Status::Failed
        );
        for flag in ["draft", "prerelease"] {
            let mut data: serde_json::Value =
                serde_json::from_slice(&release("v3.0.0", serde_json::json!([]))).unwrap();
            data[flag] = true.into();
            assert_eq!(
                parse(
                    b"200",
                    data.to_string().as_bytes(),
                    CURRENT,
                    InstallChannel::Standard
                ),
                Status::Unpublished
            );
        }
        for tag in ["v1.2.3/../other", "v2.0.0-rc.1", "latest"] {
            assert_eq!(
                parse(
                    b"200",
                    &release(tag, serde_json::json!([])),
                    CURRENT,
                    InstallChannel::Standard
                ),
                Status::Failed
            );
        }
    }

    #[test]
    fn downloads_only_match_current_platform_and_published_assets() {
        let name = package_name_for(InstallChannel::Standard, &Version::new(2, 0, 0));
        let body = release(
            "v2.0.0",
            serde_json::json!([
                {"name":"other.exe", "state":"uploaded"},
                {"name":name, "state":"uploaded","browser_download_url":"https://example.invalid/untrusted"}
            ]),
        );
        assert_eq!(
            parse(b"200", &body, "1.0.0", InstallChannel::Standard),
            Status::Available {
                tag: "v2.0.0".into(),
                package: name
            }
        );
    }

    #[test]
    fn channels_match_expected_windows_assets_and_store_has_no_msi() {
        let v = Version::new(2, 1, 0);
        assert_eq!(
            package_name_for_target(InstallChannel::MicrosoftStore, "windows", "x86_64", &v),
            None
        );
        assert_eq!(
            package_name_for_target(InstallChannel::Portable, "windows", "x86_64", &v),
            Some("Ziplyn-2.1.0-windows-x64-portable.zip".into())
        );
        assert_eq!(
            package_name_for_target(InstallChannel::Standard, "windows", "x86_64", &v),
            Some("Ziplyn-2.1.0-x64.msi".into())
        );

        let body = release(
            "v2.1.0",
            serde_json::json!([
                {"name": "Ziplyn-2.1.0-x64.msi", "state": "uploaded"},
                {"name": "Ziplyn-2.1.0-windows-x64-portable.zip", "state": "uploaded"}
            ]),
        );
        assert_eq!(
            parse(b"200", &body, "1.0.0", InstallChannel::MicrosoftStore),
            Status::Available {
                tag: "v2.1.0".into(),
                package: None
            }
        );
    }

    #[test]
    fn linux_assets_match_x86_64_and_aarch64_environments() {
        let v = Version::new(2, 1, 0);
        // x86_64: AppImage takes precedence over Debian .deb, other distros return None.
        assert_eq!(
            package_name_for_env(InstallChannel::Standard, "linux", "x86_64", &v, true, false),
            Some("Ziplyn-2.1.0-x86_64.AppImage".into())
        );
        assert_eq!(
            package_name_for_env(InstallChannel::Standard, "linux", "x86_64", &v, true, true),
            Some("Ziplyn-2.1.0-x86_64.AppImage".into())
        );
        assert_eq!(
            package_name_for_env(InstallChannel::Standard, "linux", "x86_64", &v, false, true),
            Some("ziplyn_2.1.0_amd64.deb".into())
        );
        assert_eq!(
            package_name_for_env(
                InstallChannel::Standard,
                "linux",
                "x86_64",
                &v,
                false,
                false
            ),
            None
        );

        // aarch64: AppImage takes precedence over Debian .deb, other distros return None.
        assert_eq!(
            package_name_for_env(
                InstallChannel::Standard,
                "linux",
                "aarch64",
                &v,
                true,
                false
            ),
            Some("Ziplyn-2.1.0-aarch64.AppImage".into())
        );
        assert_eq!(
            package_name_for_env(InstallChannel::Standard, "linux", "aarch64", &v, true, true),
            Some("Ziplyn-2.1.0-aarch64.AppImage".into())
        );
        assert_eq!(
            package_name_for_env(
                InstallChannel::Standard,
                "linux",
                "aarch64",
                &v,
                false,
                true
            ),
            Some("ziplyn_2.1.0_arm64.deb".into())
        );
        assert_eq!(
            package_name_for_env(
                InstallChannel::Standard,
                "linux",
                "aarch64",
                &v,
                false,
                false
            ),
            None
        );

        // Unsupported architectures return None.
        assert_eq!(
            package_name_for_env(InstallChannel::Standard, "linux", "riscv64", &v, true, true),
            None
        );
    }

    #[test]
    fn auto_check_respects_toggle_and_store_url_fallback_order() {
        let mut updates = Updates::default();
        assert!(!updates.maybe_auto_check(false, None));
        assert_eq!(updates.status, Status::Idle);
        assert!(!updates.auto_checked);

        let mut attempts = Vec::new();
        let ok = open_urls_with_fallback(&[STORE_PROTOCOL_URL, STORE_WEB_URL], |url| {
            attempts.push(url.to_owned());
            if url == STORE_PROTOCOL_URL {
                Err("protocol unavailable".into())
            } else {
                Ok(())
            }
        });
        assert!(ok);
        assert_eq!(attempts, vec![STORE_PROTOCOL_URL, STORE_WEB_URL]);
    }
}
