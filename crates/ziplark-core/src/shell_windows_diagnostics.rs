//! Read-only observations. Registry state cannot prove that Explorer loaded a DLL.
use super::*;
use winreg::HKEY;

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn";
const SYSTEM: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\System";
const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const SHELL: &str = r"Software\Microsoft\Windows\CurrentVersion\Shell Extensions";

pub(super) fn machine_directory() -> io::Result<Option<String>> {
    let machine = || RegKey::predef(HKEY_LOCAL_MACHINE);
    if get_in(machine(), UNINSTALL, "InstallScope")?.as_deref() != Some("AllUsers") {
        return Ok(None);
    }
    get_in(machine(), UNINSTALL, "InstallLocation")
}

/// A manually copied CLSID does not make this copy a machine installation.
pub fn is_machine_install() -> bool {
    let Ok(Some(dir)) = machine_directory() else {
        return false;
    };
    std::env::current_exe().is_ok_and(|bin| {
        bin.parent().is_some_and(|p| {
            p.as_os_str()
                .eq_ignore_ascii_case(Path::new(&dir).as_os_str())
        })
    })
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    #[default]
    Absent,
    ThisCopy,
    OtherCopy,
    Incomplete,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuWarning {
    Blocked,
    ApprovalRequired,
    UacDisabled,
    MachineInProfile,
    Conflict,
    Incomplete,
    Unknown,
}

#[derive(Debug, Default, Clone)]
pub struct MenuDiagnostics {
    pub machine_install: bool,
    pub user: Registration,
    pub machine: Registration,
    pub warnings: Vec<MenuWarning>,
}

fn registration(hive: HKEY, dll: &str, in_profile: &mut bool) -> io::Result<Registration> {
    let server = format!(r"{CLASSIC_CLASS}\InprocServer32");
    let handler = get_in(RegKey::predef(hive), HANDLER, "")?;
    let path = get_in(RegKey::predef(hive), &server, "")?;
    let model = get_in(RegKey::predef(hive), &server, "ThreadingModel")?;
    let Some(path) = path else {
        return Ok(if handler.is_none() && model.is_none() {
            Registration::Absent
        } else {
            Registration::Incomplete
        });
    };
    if hive == HKEY_LOCAL_MACHINE {
        let lower = path.to_lowercase();
        *in_profile = ["USERPROFILE", "LOCALAPPDATA", "APPDATA"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .any(|p| !p.is_empty() && Path::new(&lower).starts_with(p.to_lowercase()));
    }
    if !matches_class(handler.as_deref())
        || !model.is_some_and(|s| s.eq_ignore_ascii_case("Apartment"))
        || !Path::new(&path).is_absolute()
    {
        return Ok(Registration::Incomplete);
    }
    // Do not access arbitrary paths (including network shares) from another registration.
    if !path.eq_ignore_ascii_case(dll) {
        return Ok(Registration::OtherCopy);
    }
    match std::fs::metadata(dll) {
        Ok(m) if m.is_file() => Ok(Registration::ThisCopy),
        Ok(_) => Ok(Registration::Incomplete),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Registration::Incomplete),
        Err(e) => Err(e),
    }
}

fn optional<T>(res: io::Result<T>, unknown: &mut bool) -> Option<T> {
    match res {
        Ok(v) => Some(v),
        Err(e) => {
            *unknown |= e.kind() != io::ErrorKind::NotFound;
            None
        }
    }
}

#[derive(Default)]
struct Environment {
    uac_off: bool,
    blocked: bool,
    enforce: bool,
    approved: bool,
    profile: bool,
    unknown: bool,
}

impl MenuDiagnostics {
    fn evaluate(&mut self, env: Environment) {
        use MenuWarning::*;
        use Registration::{Absent, OtherCopy, ThisCopy};
        if env.profile {
            self.warnings.push(MachineInProfile);
        }
        if env.blocked {
            self.warnings.push(Blocked);
        }
        if env.enforce && !env.approved && !env.unknown {
            self.warnings.push(ApprovalRequired);
        }
        if env.uac_off
            && self.user == ThisCopy
            && matches!(self.machine, Absent | Registration::Incomplete | OtherCopy)
        {
            self.warnings.push(UacDisabled);
        }
        if self.user == OtherCopy || self.machine == OtherCopy {
            self.warnings.push(Conflict);
        }
        if self.user == Registration::Incomplete
            || self.machine == Registration::Incomplete
            || (self.machine_install && self.machine == Absent)
        {
            self.warnings.push(Incomplete);
        }
        if env.unknown
            || self.user == Registration::Unknown
            || self.machine == Registration::Unknown
        {
            self.warnings.push(Unknown);
        }
    }
}

pub fn menu_diagnostics() -> MenuDiagnostics {
    let mut d = MenuDiagnostics::default();
    if package_family().is_some() {
        return d;
    }
    d.machine_install = is_machine_install();
    let Ok(dll) = current_exe_string().and_then(|bin| Ok(menu_dll(&bin)?)) else {
        d.warnings.push(MenuWarning::Unknown);
        return d;
    };
    let mut env = Environment::default();
    d.user =
        registration(HKEY_CURRENT_USER, &dll, &mut env.profile).unwrap_or(Registration::Unknown);
    d.machine =
        registration(HKEY_LOCAL_MACHINE, &dll, &mut env.profile).unwrap_or(Registration::Unknown);
    if !d.machine_install && d.user == Registration::Absent && d.machine == Registration::Absent {
        return d;
    }
    let read = |hive, path: &str, name: &str| {
        RegKey::predef(hive)
            .open_subkey(path)
            .and_then(|k| k.get_value::<u32, _>(name))
    };
    env.uac_off = optional(
        read(HKEY_LOCAL_MACHINE, SYSTEM, "EnableLUA"),
        &mut env.unknown,
    ) == Some(0);
    env.enforce = unsafe { SHRestricted(REST_ENFORCESHELLEXTSECURITY) != 0 };
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let policy = optional(
            read(hive, EXPLORER, "EnforceShellExtensionSecurity"),
            &mut env.unknown,
        );
        // The ADMX setting is user-scoped. An HKLM value alone does not
        // establish enforcement. Report inconsistent observations as uncertain.
        if policy == Some(1) && !env.enforce {
            if hive == HKEY_CURRENT_USER {
                env.enforce = true;
            } else {
                env.unknown = true;
            }
        }
        let entry = |name| {
            RegKey::predef(hive)
                .open_subkey(format!(r"{SHELL}\{name}"))
                .and_then(|k| k.get_raw_value(CLASSIC_ID))
        };
        env.blocked |= optional(entry("Blocked"), &mut env.unknown).is_some();
        env.approved |= optional(entry("Approved"), &mut env.unknown).is_some();
    }
    d.evaluate(env);
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use MenuWarning::*;
    use Registration::{Absent, OtherCopy, ThisCopy};

    #[test]
    fn missing_and_unreadable_values_are_distinct() {
        let mut unknown = false;
        assert_eq!(
            optional::<u32>(Err(io::ErrorKind::NotFound.into()), &mut unknown),
            None
        );
        assert!(!unknown);
        assert_eq!(
            optional::<u32>(Err(io::ErrorKind::PermissionDenied.into()), &mut unknown),
            None
        );
        assert!(unknown);
        let mut d = MenuDiagnostics {
            machine_install: true,
            ..Default::default()
        };
        d.evaluate(Environment {
            enforce: true,
            unknown,
            ..Default::default()
        });
        assert_eq!(d.warnings, [Incomplete, Unknown]);
    }

    #[test]
    fn classic_scope_and_policy() {
        let check = |user, machine, env| {
            let mut d = MenuDiagnostics {
                user,
                machine,
                ..Default::default()
            };
            d.evaluate(env);
            d.warnings
        };
        let off = || Environment {
            uac_off: true,
            ..Default::default()
        };
        assert!(check(ThisCopy, Absent, Environment::default()).is_empty());
        assert_eq!(check(ThisCopy, Absent, off()), [UacDisabled]);
        assert!(check(ThisCopy, ThisCopy, off()).is_empty());
        assert!(check(Absent, ThisCopy, off()).is_empty());
        assert_eq!(check(ThisCopy, OtherCopy, off()), [UacDisabled, Conflict]);
        assert_eq!(
            check(
                ThisCopy,
                ThisCopy,
                Environment {
                    profile: true,
                    ..off()
                }
            ),
            [MachineInProfile]
        );
        assert_eq!(
            check(ThisCopy, Registration::Incomplete, off()),
            [UacDisabled, Incomplete]
        );
        assert_eq!(check(ThisCopy, Registration::Unknown, off()), [Unknown]);
        let enforced = || Environment {
            enforce: true,
            ..Default::default()
        };
        assert_eq!(check(ThisCopy, Absent, enforced()), [ApprovalRequired]);
        assert!(check(
            ThisCopy,
            Absent,
            Environment {
                approved: true,
                ..enforced()
            }
        )
        .is_empty());
        assert_eq!(
            check(
                ThisCopy,
                Absent,
                Environment {
                    approved: true,
                    blocked: true,
                    ..enforced()
                }
            ),
            [Blocked]
        );
    }
}
