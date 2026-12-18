//! GitHub stable release checks. Only open URLs derived from this repository
//! and a parsed version, never launch an executable returned by the API.
use semver::Version;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};

const API: &str = "https://api.github.com/repos/Astral-Yang/ziplyn/releases/latest";
const RELEASES: &str = "https://github.com/Astral-Yang/ziplyn/releases";
pub const CURRENT: &str = env!("ZIPLYN_VERSION");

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

fn package_name(version: &Version) -> Option<String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some(format!("Ziplyn-{version}-x64.msi")),
        ("macos", "aarch64") => Some(format!("Ziplyn-{version}-macos-arm64.dmg")),
        ("macos", "x86_64") => Some(format!("Ziplyn-{version}-macos-x64.dmg")),
        ("linux", "x86_64") if std::env::var_os("APPIMAGE").is_some() => {
            Some(format!("Ziplyn-{version}-x86_64.AppImage"))
        }
        ("linux", "x86_64") if std::path::Path::new("/etc/debian_version").exists() => {
            Some(format!("ziplyn_{version}_amd64.deb"))
        }
        _ => None,
    }
}

fn parse(code: &[u8], body: &[u8], current: &str) -> Status {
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
    let package = package_name(&version).filter(|name| {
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

fn fetch() -> Status {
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
    parse(code, body, CURRENT)
}

#[derive(Default)]
pub struct Updates {
    pub status: Status,
    pending: Option<Receiver<Status>>,
    browser: Option<Receiver<bool>>,
    pub browser_error: bool,
}

impl Updates {
    pub fn is_idle(&self) -> bool {
        self.status == Status::Idle
    }

    pub fn check(&mut self, waker: Option<cpui::Waker>) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.status = Status::Checking;
        self.browser_error = false;
        std::thread::spawn(move || {
            let _ = tx.send(fetch());
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn open(&mut self, download: bool, waker: Option<cpui::Waker>) {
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
            parse(b"200", &body, "1.0.9"),
            Status::Available { package: None, .. }
        ));
        for current in ["1.0.10", "1.0.10+build", "2.0.0"] {
            assert_eq!(parse(b"200", &body, current), Status::Current);
        }
        assert!(matches!(
            parse(b"200", &release("1.1.0", serde_json::json!([])), "1.0.0"),
            Status::Available { .. }
        ));
    }

    #[test]
    fn no_release_and_network_errors_are_distinct() {
        assert_eq!(parse(b"404", b"", CURRENT), Status::Unpublished);
        assert_eq!(parse(b"429", b"", CURRENT), Status::RateLimited);
        assert_eq!(parse(b"500", b"", CURRENT), Status::Failed);
        assert_eq!(parse(b"200", b"invalid", CURRENT), Status::Failed);
        for flag in ["draft", "prerelease"] {
            let mut data: serde_json::Value =
                serde_json::from_slice(&release("v3.0.0", serde_json::json!([]))).unwrap();
            data[flag] = true.into();
            assert_eq!(
                parse(b"200", data.to_string().as_bytes(), CURRENT),
                Status::Unpublished
            );
        }
        for tag in ["v1.2.3/../other", "v2.0.0-rc.1", "latest"] {
            assert_eq!(
                parse(b"200", &release(tag, serde_json::json!([])), CURRENT),
                Status::Failed
            );
        }
    }

    #[test]
    fn downloads_only_match_current_platform_and_published_assets() {
        let name = package_name(&Version::new(2, 0, 0));
        let body = release(
            "v2.0.0",
            serde_json::json!([
                {"name":"other.exe", "state":"uploaded"},
                {"name":name, "state":"uploaded","browser_download_url":"https://example.invalid/untrusted"}
            ]),
        );
        assert_eq!(
            parse(b"200", &body, "1.0.0"),
            Status::Available {
                tag: "v2.0.0".into(),
                package: name
            }
        );
    }
}
