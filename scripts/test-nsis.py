"""Windows-only NSIS lifecycle test. Compile a private fixture with no elevation,
no real app payload, no shell registration and no writes outside its sandbox.
Run with Python on Windows and makensis on PATH (or Debian WSL).
"""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
import uuid
import winreg

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "packaging/windows"
KEY = "Software\\ZiplynTest-" + uuid.uuid4().hex
ARP = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn"
SERVER = r"Software\Classes\CLSID\{E8A31B20-4C6F-4F92-9A51-7C1D8E30B407}\InprocServer32"
HANDLER = r"Software\Classes\AllFilesystemObjects\shellex\ContextMenuHandlers\Ziplyn"
EXPECTED_SDDL = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;AC)"
EXPECTED_ACL_FLAGS = 0x80000004


def value(scope, path, name="", write=None):
    try:
        operation = winreg.CreateKey if write is not None else winreg.OpenKey
        with operation(winreg.HKEY_CURRENT_USER, f"{KEY}\\{scope}\\{path}") as k:
            if write is not None:
                winreg.SetValueEx(k, name, 0, winreg.REG_SZ, write)
            return winreg.QueryValueEx(k, name)[0]
    except FileNotFoundError:
        return None


def sim_set(name, val, kind=winreg.REG_DWORD):
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, f"{KEY}\\CurrentUser\\Simulation") as sim:
        winreg.SetValueEx(sim, name, 0, kind, val)


def sim_get(subkey, name):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, f"{KEY}\\CurrentUser\\Simulation\\{subkey}") as k:
            return winreg.QueryValueEx(k, name)[0]
    except FileNotFoundError:
        return None


def sim_clear(subkey):
    try:
        winreg.DeleteKey(winreg.HKEY_CURRENT_USER, f"{KEY}\\CurrentUser\\Simulation\\{subkey}")
    except FileNotFoundError:
        pass


def cleanup(key):
    assert key == KEY or key.startswith(KEY + "\\")
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as k:
        for _ in range(winreg.QueryInfoKey(k)[0]):
            cleanup(key + "\\" + winreg.EnumKey(k, 0))
    winreg.DeleteKey(winreg.HKEY_CURRENT_USER, key)


def create_junction(link: Path, target: Path):
    target.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["cmd.exe", "/c", "mklink", "/J", str(link), str(target)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def remove_junction(link: Path):
    if link.exists() or link.is_symlink():
        subprocess.run(
            ["cmd.exe", "/c", "rmdir", str(link)],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )


def fixture(base: Path):
    dest = base / "packaging/windows"
    dest.mkdir(parents=True)
    (dest.parent / "icons").mkdir()
    shutil.copy(SRC.parent / "icons/icon.ico", dest.parent / "icons")
    for name in ["LICENSE", "NOTICE", "THIRD_PARTY_LICENSES.md"]:
        (base / name).write_text("test")
    (dest / "payload").write_bytes(b"test binary")

    # Sandbox directory roots so Python's %TEMP% base doesn't collide with AllUsers guards.
    env_dir = base / "env"
    env_map = {
        "USERPROFILE": str(env_dir / "users" / "alice"),
        "LOCALAPPDATA": str(env_dir / "users" / "alice" / "AppData" / "Local"),
        "APPDATA": str(env_dir / "users" / "alice" / "AppData" / "Roaming"),
        "TEMP": str(env_dir / "temp"),
        "TMP": str(env_dir / "tmp"),
        "PUBLIC": str(env_dir / "users" / "Public"),
        "SystemRoot": str(env_dir / "windows"),
        "WINDIR": str(env_dir / "windows"),
        "SYSDIR": str(env_dir / "windows" / "System32"),
    }
    for p in env_map.values():
        Path(p).mkdir(parents=True, exist_ok=True)

    for name in ["ziplyn.nsi", "machine.nsh", "scope.nsh"]:
        s = (SRC / name).read_text("utf-8")
        # Redirect NSIS built-in directory variables into the sandbox.
        s = s.replace("$LOCALAPPDATA", str(base / "local"))
        s = s.replace("$PROGRAMFILES64", str(base))
        s = s.replace("$SMPROGRAMS", str(base / "links"))
        s = s.replace("$PROFILE", env_map["USERPROFILE"])
        s = s.replace("$APPDATA", env_map["APPDATA"])
        s = s.replace("$TEMP", env_map["TEMP"])
        s = s.replace("$WINDIR", env_map["WINDIR"])
        s = s.replace("$SYSDIR", env_map["SYSDIR"])
        s = s.replace("SetShellVarContext all", "SetShellVarContext current")
        s = s.replace("/REBOOTOK", "")
        # Exercise real ShellExecuteExW and parent/child exit status with 'open'.
        s = s.replace('"runas"', '"open"')
        # Record non-admin AllUsers custom-dir uninstall handoff and elevate the simulated child.
        if name == "scope.nsh":
            un_exec = 'ExecShell "open" "$INSTDIR\\Uninstall.exe" "$0"'
            assert un_exec in s
            s = s.replace(
                un_exec,
                'WriteRegStr HKCU "Simulation\\LastUninst" "Exe" "$INSTDIR\\Uninstall.exe"\n'
                '      WriteRegStr HKCU "Simulation\\LastUninst" "Args" "$0"\n'
                '      WriteRegDWORD HKCU "Simulation" "ChildAdmin" 1\n'
                f'      {un_exec}',
            )

        # Redirect ReadEnvStr calls in AllUsers checks to sandbox values.
        for var_name, val in env_map.items():
            s = s.replace(f'ReadEnvStr $R1 "{var_name}"', f'StrCpy $R1 "{val}"')

        # Simulate elevation states without real UAC elevation.
        # SaveScope check (.r0):
        s = s.replace(
            "    ; SaveScope admin check\n    System::Call 'shell32::IsUserAnAdmin() i .r0'",
            '    ; SaveScope admin check\n    ReadRegDWORD $0 HKCU "Simulation" "ParentAdmin"',
        )
        # Section "Ziplyn" check (.r0):
        s = s.replace(
            "System::Call 'shell32::IsUserAnAdmin() i .r0'",
            'ReadRegDWORD $0 HKCU "Simulation" "SectionAdmin"',
        )
        # Non-admin silent /AllUsers /D= check (.r1):
        s = s.replace(
            "    ; Non-admin silent /AllUsers /D=... must fail immediately; never forward /D=.\n    System::Call 'shell32::IsUserAnAdmin() i .r1'",
            '    ; Non-admin silent /AllUsers /D=... must fail immediately; never forward /D=.\n    ReadRegDWORD $1 HKCU "Simulation" "ParentAdmin"',
        )
        # /MachineChild & un.onInit checks (.r1):
        s = s.replace(
            "System::Call 'shell32::IsUserAnAdmin() i .r1'",
            'ReadRegDWORD $1 HKCU "Simulation" "ChildAdmin"',
        )
        # CheckPersonalToken check (.r6):
        s = s.replace(
            "System::Call 'shell32::IsUserAnAdmin() i .r6'",
            'ReadRegDWORD $6 HKCU "Simulation" "Admin"',
        )

        # Keep real ConvertStringSecurityDescriptorToSecurityDescriptorW,
        # GetSecurityDescriptorDacl, and LocalFree running against advapi32/kernel32!
        # Only intercept SetNamedSecurityInfoW so the non-admin sandbox doesn't lock
        # itself out of its own temp directory, while capturing path, SDDL, and flags.
        acl_hook = (
            'WriteRegStr HKCU "Simulation\\LastAcl" "Path" "$R0"\n'
            '  WriteRegStr HKCU "Simulation\\LastAcl" "Sddl" "$R1"\n'
            '  WriteRegDWORD HKCU "Simulation\\LastAcl" "Flags" 0x80000004\n'
            '  ReadRegDWORD $R6 HKCU "Simulation" "AclFail"'
        )
        assert "System::Call 'advapi32::SetNamedSecurityInfoW(w r10, i 1, i 0x80000004, p 0, p 0, p r14, p 0) i.r16'" in s or name != "scope.nsh"
        s = s.replace(
            "System::Call 'advapi32::SetNamedSecurityInfoW(w r10, i 1, i 0x80000004, p 0, p 0, p r14, p 0) i.r16'",
            acl_hook,
        )

        # For Section "Ziplyn" we want non-admin parent to delegate to child when
        # SectionAdmin=0 and MachineChild=0, AND elevated parent to install directly
        # when SectionAdmin=1 (or MachineChild=1).
        if name == "ziplyn.nsi":
            s = s.replace(
                'ReadRegDWORD $0 HKCU "Simulation" "SectionAdmin"',
                'ReadRegDWORD $0 HKCU "Simulation" "ParentAdmin"\n    StrCmp $MachineChild 1 0 +2\n      StrCpy $0 1',
            )

        s = re.sub(r"^(\s*)ExecWait .*", r'\1ReadRegDWORD $0 HKCU "Simulation" "ExitCode"', s, flags=re.M)
        s = re.sub(r"^ *System::Call 'shell32::SHChangeNotify.*", "", s, flags=re.M)
        for hive, branch in [("HKCU", "CurrentUser"), ("HKLM", "AllUsers"), ("SHCTX", "$Scope")]:
            s = s.replace(f' {hive} "', f' HKCU "{KEY}\\{branch}\\')
        for line in s.splitlines():
            if re.match(r"\s*(?:WriteReg|DeleteReg|ReadReg)", line):
                assert f'HKCU "{KEY}\\' in line, line
        assert not any(t in s for t in ['"runas"', "ExecWait ", "$SMPROGRAMS", "$PROGRAMFILES", "/REBOOTOK", "SetNamedSecurityInfoW"])
        (dest / name).write_text(s, encoding="utf-8-sig")

    args = ["DBIN_PATH=payload", "DDLL_PATH=payload", "DOUT_FILE=scope-test.exe"]
    if shutil.which("makensis"):
        cmd = ["makensis", "/V2", *["/" + arg for arg in args]]
    else:
        cmd = ["wsl.exe", "-d", "Debian", "--exec", "bash", "-lc",
               'export NSISDIR="$HOME/.cache/ziplyn-nsis/usr/share/nsis"; '
               'exec "$HOME/.cache/ziplyn-nsis/usr/bin/makensis" "$@"', "bash",
               "-V2", *["-" + arg for arg in args]]
    subprocess.run([*cmd, "ziplyn.nsi"], cwd=dest, check=True)
    return dest / "scope-test.exe", env_map


def run(exe, *args, fail=False):
    # NSIS expects _?= and /D= paths unquoted, including spaces.
    if args and args[-1].startswith(("_?=", "/D=")):
        cmd = subprocess.list2cmdline([str(exe), "/S", *args[:-1]]) + " " + args[-1]
    else:
        cmd = [str(exe), "/S", *args]
    code = subprocess.run(cmd, timeout=30).returncode
    assert (code != 0) == fail, (exe, args, code)


def uninstall(folder: Path):
    run(folder / "Uninstall.exe")
    for _ in range(100):
        if not folder.exists():
            return
        time.sleep(0.1)
    raise AssertionError(list(folder.iterdir()))


def assert_file_types(scope, install_dir: Path):
    source = (ROOT / "crates/ziplark-core/src/shell_windows.rs").read_text("utf-8")
    extensions = re.findall(r'"\.(\w+)"', source.split("pub const EXTENSIONS:")[1].split("];")[0])
    assert len(extensions) == 32
    for index, ext in enumerate(extensions, 101):
        progid = "Ziplyn." + ext
        assert value(scope, r"Software\Ziplyn\Capabilities\FileAssociations", "." + ext) == progid
        icon = value(scope, rf"Software\Classes\{progid}\DefaultIcon")
        assert icon == f'"{install_dir}\\ziplyn.exe",-{index}', icon
        assert not value(scope, rf"Software\Classes\.{ext}")


def test(base: Path):
    setup, env_map = fixture(base)
    user, machine = "CurrentUser", "AllUsers"
    personal = base / "local/Programs/Ziplyn"
    shared = base / "Ziplyn"

    sim_set("ExitCode", 0)
    sim_set("Admin", 0)
    sim_set("ParentAdmin", 0)
    sim_set("ChildAdmin", 0)
    sim_set("AclFail", 0)

    # 1. Invalid flags & non-admin checks
    run(setup, "/AllUsersExtra", fail=True)
    run(setup, "/Other=/AllUsers", fail=True)
    run(setup, "/AllUsers", "/CurrentUser", fail=True)
    run(setup, "/MachineChild", fail=True)
    assert not personal.exists() and not shared.exists()

    run(setup, "/AllUsers", fail=True)
    assert not shared.exists()
    # Non-admin silent /AllUsers with explicit /D= MUST be rejected immediately.
    custom_unauth = base / "Unauth Custom Dir"
    run(setup, "/AllUsers", "/D=" + str(custom_unauth), fail=True)
    assert not custom_unauth.exists()
    assert not value(machine, ARP, "InstallLocation")

    sim_set("ChildAdmin", 1)
    sim_set("Admin", 1)
    run(setup, "/CurrentUser", fail=True)
    sim_set("Admin", 0)

    # 2. Default per-user install, upgrade, scope conflict and uninstall
    value(user, ARP, "UninstallString", f'"{base}\\orphan\\Uninstall.exe"')
    run(setup)
    assert not (base / "orphan").exists()
    assert value(user, ARP, "InstallLocation") == str(personal)
    assert not shared.exists() and not value(machine, SERVER)
    run(setup, "/AllUsers", fail=True)
    run(setup)
    uninstall(personal)
    assert not value(user, ARP, "UninstallString")
    print("Default per-user install, upgrade, scope conflict and uninstall passed")

    # 3. CurrentUser custom /D= with spaces: install, upgrade keeps dir, uninstall
    user_custom = base / "My User Ziplyn Dir"
    run(setup, "/CurrentUser", "/D=" + str(user_custom))
    assert value(user, ARP, "InstallLocation") == str(user_custom)
    assert (user_custom / "ziplyn.exe").exists()
    # Upgrade without /D= keeps custom dir
    run(setup, "/CurrentUser")
    assert value(user, ARP, "InstallLocation") == str(user_custom)
    assert not personal.exists()
    uninstall(user_custom)
    assert not value(user, ARP, "UninstallString")
    assert not value(user, ARP, "InstallLocation")
    print("CurrentUser custom path with spaces install, upgrade, uninstall passed")

    # 4. Legacy custom directory and locked DLL retry
    legacy = base / "old custom path"
    legacy.mkdir()
    (legacy / "Uninstall.exe").write_bytes(b"previous uninstaller")
    unrelated = legacy / "ziplyn_shell_ext.notes.old"
    unrelated.write_bytes(b"not an installer backup")
    value(user, ARP, "UninstallString", f'"{legacy}\\Uninstall.exe"')
    run(setup)
    assert value(user, ARP, "InstallLocation") == str(legacy)
    dll = legacy / "ziplyn_shell_ext.dll"
    dll.write_bytes(b"old")
    with dll.open("rb"):
        run(setup, fail=True)
        assert dll.read_bytes() == b"old"
    with (legacy / "ziplyn.exe").open("rb"):
        run(setup, fail=True)
        assert dll.read_bytes() == b"old"
    run(setup)
    assert dll.read_bytes() == b"test binary"
    assert unrelated.read_bytes() == b"not an installer backup"
    unrelated.unlink()
    with dll.open("rb"):
        run(legacy / "Uninstall.exe", "_?=" + str(legacy), fail=True)
        assert value(user, ARP, "InstallLocation") == str(legacy)
        assert (legacy / "ziplyn.exe").exists()
    with (legacy / "ziplyn.exe").open("rb"):
        run(legacy / "Uninstall.exe", "_?=" + str(legacy), fail=True)
        assert dll.exists()
    sim_set("ExitCode", 1)
    run(legacy / "Uninstall.exe", "_?=" + str(legacy), fail=True)
    assert dll.read_bytes() == b"test binary"
    assert value(user, ARP, "InstallLocation") == str(legacy)
    sim_set("ExitCode", 0)
    uninstall(legacy)
    print("Legacy custom directory and locked DLL retry passed")

    # 5. Simulated non-admin silent /AllUsers (no /D=) delegates to child at default MACHINE_DIR
    shared.mkdir()
    run(setup, "/AllUsers", fail=True)
    shared.rmdir()
    sim_clear("LastAcl")
    run(setup, "/AllUsers")
    assert value(machine, ARP, "InstallLocation") == str(shared)
    assert value(machine, SERVER) == str(shared / "ziplyn_shell_ext.dll")
    assert value(machine, HANDLER) == SERVER.split("\\")[-2]
    assert sim_get("LastAcl", "Path") == str(shared)
    assert sim_get("LastAcl", "Sddl") == EXPECTED_SDDL
    assert sim_get("LastAcl", "Flags") == EXPECTED_ACL_FLAGS
    assert not value(user, ARP, "InstallLocation")
    assert_file_types(machine, shared)
    run(setup, "/CurrentUser", fail=True)
    run(setup)
    assert not personal.exists()
    with (shared / "ziplyn_shell_ext.dll").open("rb"):
        run(shared / "Uninstall.exe", "_?=" + str(shared), fail=True)
        assert value(machine, SERVER) == str(shared / "ziplyn_shell_ext.dll")
        assert value(machine, ARP, "InstallLocation") == str(shared)

    # Both scopes coexist when installed in different directories.
    legacy.mkdir()
    (legacy / "Uninstall.exe").write_bytes(b"previous uninstaller")
    value(user, ARP, "UninstallString", f'"{legacy}\\Uninstall.exe"')
    run(setup, "/AllUsers")
    assert not (legacy / "ziplyn.exe").exists()
    run(setup, "/CurrentUser")
    assert value(user, ARP, "InstallLocation") == str(legacy)
    run(legacy / "Uninstall.exe", "/MachineChild", "_?=" + str(legacy), fail=True)
    uninstall(legacy)
    assert value(machine, SERVER) == str(shared / "ziplyn_shell_ext.dll")
    assert value(machine, ARP, "InstallLocation") == str(shared)
    value(machine, r"Software\Classes\Ziplyn.zip\shell\other", write="unrelated")
    value(machine, r"Software\Ziplyn\Capabilities\FileAssociations", ".other", "OtherApp")
    uninstall(shared)
    assert not value(machine, SERVER) and not value(machine, HANDLER)
    assert not value(machine, ARP, "InstallLocation")
    assert not value(machine, r"Software\RegisteredApplications", "Ziplyn")
    assert not value(machine, r"Software\Classes\Ziplyn.zip\shell\open\command")
    assert value(machine, r"Software\Classes\Ziplyn.zip\shell\other") == "unrelated"
    assert value(machine, r"Software\Ziplyn\Capabilities\FileAssociations", ".other") == "OtherApp"
    run(setup, "/AllUsers")
    value(machine, SERVER, write="another copy")
    run(setup, "/AllUsers", fail=True)
    assert value(machine, SERVER) == "another copy"
    uninstall(shared)
    assert value(machine, SERVER) == "another copy"
    assert value(machine, HANDLER) == SERVER.split("\\")[-2]
    # Clean leftover foreign marker before custom AllUsers tests.
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, f"{KEY}\\{machine}\\{SERVER}", 0, winreg.KEY_SET_VALUE) as k:
        winreg.DeleteValue(k, "")
    print("Simulated machine default install, upgrade, path protection and uninstall passed")

    # /AllUsers /MachineChild with /D= MUST be rejected (even when elevated).
    sim_set("ParentAdmin", 1)
    sim_set("ChildAdmin", 1)
    mc_custom = base / "MachineChild Custom Dir"
    run(setup, "/AllUsers", "/MachineChild", "/D=" + str(mc_custom), fail=True)
    assert not mc_custom.exists()
    assert not value(machine, ARP, "InstallLocation")
    sim_set("ParentAdmin", 0)
    sim_set("ChildAdmin", 0)

    # 6. Simulated elevated AllUsers custom path with spaces, nested missing parent, ACL check & cleanup
    sim_set("ParentAdmin", 1)
    sim_set("ChildAdmin", 1)

    # 6-pre. Orphan HKLM\InstallLocation (deleted folder) must allow fresh AllUsers reinstall
    # at both a new custom path and the default MACHINE_DIR.
    orphan_machine = base / "Deleted Machine Dir"
    value(machine, ARP, "InstallScope", "AllUsers")
    value(machine, ARP, "InstallLocation", str(orphan_machine))
    value(machine, ARP, "UninstallString", f'"{orphan_machine}\\Uninstall.exe"')
    reinstall_custom = base / "Orphan Reinstall Custom"
    run(setup, "/AllUsers", "/D=" + str(reinstall_custom))
    assert value(machine, ARP, "InstallLocation") == str(reinstall_custom)
    assert (reinstall_custom / "ziplyn.exe").exists()
    uninstall(reinstall_custom)
    assert not value(machine, ARP, "InstallLocation")

    value(machine, ARP, "InstallScope", "AllUsers")
    value(machine, ARP, "InstallLocation", str(orphan_machine))
    value(machine, ARP, "UninstallString", f'"{orphan_machine}\\Uninstall.exe"')
    run(setup, "/AllUsers")
    assert value(machine, ARP, "InstallLocation") == str(shared)
    assert (shared / "ziplyn.exe").exists()
    uninstall(shared)
    assert not value(machine, ARP, "InstallLocation")
    print("Orphan HKLM InstallLocation reinstall (custom and default) passed")

    # 6a. ACL failure must abort, remove newly created empty dir, and NOT write HKLM.
    acl_fail_dir = base / "ACL Fail Dir"
    sim_set("AclFail", 1)
    sim_clear("LastAcl")
    run(setup, "/AllUsers", "/D=" + str(acl_fail_dir), fail=True)
    assert not acl_fail_dir.exists()
    assert not value(machine, ARP, "InstallLocation")
    sim_set("AclFail", 0)

    # 6b. Path validation rejections for AllUsers (elevated).
    forbidden_targets = [
        Path(env_map["USERPROFILE"]) / "Ziplyn",
        Path(env_map["LOCALAPPDATA"]) / "Programs" / "Ziplyn",
        Path(env_map["APPDATA"]) / "Ziplyn",
        Path(env_map["TEMP"]) / "Ziplyn",
        Path(env_map["TMP"]) / "Ziplyn",
        Path(env_map["PUBLIC"]).parent / "bob" / "Ziplyn",
        Path(env_map["WINDIR"]) / "Ziplyn",
        Path(env_map["SYSDIR"]) / "Ziplyn",
        Path("C:\\"),
        Path(r"\\server\share\Ziplyn"),
        Path(r"relative\Ziplyn"),
    ]
    for bad in forbidden_targets:
        run(setup, "/AllUsers", "/D=" + str(bad), fail=True)
        assert not value(machine, ARP, "InstallLocation"), bad

    # 6c. Existing non-empty directory rejected on first-time AllUsers install.
    preexisting = base / "Existing Folder"
    preexisting.mkdir()
    (preexisting / "keep.txt").write_text("existing")
    run(setup, "/AllUsers", "/D=" + str(preexisting), fail=True)
    assert not (preexisting / "ziplyn.exe").exists()
    assert (preexisting / "keep.txt").exists()
    shutil.rmtree(preexisting)

    # 6d. Reparse point / junction rejected (both target and parent) for both scopes.
    junc_target = base / "junc_target"
    junc_link = base / "junc_link"
    create_junction(junc_link, junc_target)
    try:
        run(setup, "/AllUsers", "/D=" + str(junc_link), fail=True)
        run(setup, "/AllUsers", "/D=" + str(junc_link / "child"), fail=True)
        run(setup, "/CurrentUser", "/D=" + str(junc_link), fail=True)
        run(setup, "/CurrentUser", "/D=" + str(junc_link / "child"), fail=True)
        assert not value(machine, ARP, "InstallLocation")
        assert not value(user, ARP, "InstallLocation")
    finally:
        remove_junction(junc_link)
        if junc_target.exists():
            junc_target.rmdir()

    # 6e. Boundary check: "users2" must NOT be falsely rejected as inside "users"!
    boundary_ok = base / "env" / "users2" / "Custom Ziplyn"
    sim_clear("LastAcl")
    run(setup, "/AllUsers", "/D=" + str(boundary_ok))
    assert value(machine, ARP, "InstallLocation") == str(boundary_ok)
    assert sim_get("LastAcl", "Path") == str(boundary_ok)
    assert sim_get("LastAcl", "Sddl") == EXPECTED_SDDL
    assert sim_get("LastAcl", "Flags") == EXPECTED_ACL_FLAGS
    assert value(machine, SERVER) == str(boundary_ok / "ziplyn_shell_ext.dll")
    assert_file_types(machine, boundary_ok)

    # CurrentUser must refuse installing into the custom AllUsers directory.
    sim_set("ParentAdmin", 0)
    run(setup, "/CurrentUser", "/D=" + str(boundary_ok), fail=True)

    # Upgrade without /D= keeps the custom AllUsers directory.
    sim_set("ParentAdmin", 1)
    run(setup, "/AllUsers")
    assert value(machine, ARP, "InstallLocation") == str(boundary_ok)
    assert not shared.exists()

    # Uninstall custom AllUsers installation as non-admin: verify un.onInit delegates via
    # runas to the custom path's Uninstall.exe with /S /MachineChild and removes it cleanly.
    sim_set("ParentAdmin", 0)
    sim_set("ChildAdmin", 0)
    sim_clear("LastUninst")
    # /MachineChild without admin must fail immediately (anti-recursion guard).
    run(boundary_ok / "Uninstall.exe", "/MachineChild", "_?=" + str(boundary_ok), fail=True)
    assert (boundary_ok / "ziplyn.exe").exists()
    # Non-admin uninstall relaunches custom Uninstall.exe with /S /MachineChild and completes.
    run(boundary_ok / "Uninstall.exe")
    for _ in range(100):
        if not boundary_ok.exists():
            break
        time.sleep(0.1)
    assert not boundary_ok.exists(), list(boundary_ok.iterdir())
    assert sim_get("LastUninst", "Exe") == str(boundary_ok / "Uninstall.exe")
    assert sim_get("LastUninst", "Args") == "/S /MachineChild"
    assert not value(machine, ARP, "InstallLocation")
    assert not value(machine, SERVER)
    assert not value(machine, HANDLER)
    print("Elevated AllUsers custom path, boundary, junction, ACL and non-admin uninstall handoff passed")


if __name__ == "__main__":
    winreg.CreateKey(winreg.HKEY_CURRENT_USER, KEY).Close()
    try:
        with tempfile.TemporaryDirectory(prefix="Ziplyn NSIS ") as directory:
            test(Path(directory))
    finally:
        cleanup(KEY)
