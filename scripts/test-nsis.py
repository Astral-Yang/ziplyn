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


def value(scope, path, name="", write=None):
    try:
        operation = winreg.CreateKey if write is not None else winreg.OpenKey
        with operation(winreg.HKEY_CURRENT_USER, f"{KEY}\\{scope}\\{path}") as k:
            if write is not None:
                winreg.SetValueEx(k, name, 0, winreg.REG_SZ, write)
            return winreg.QueryValueEx(k, name)[0]
    except FileNotFoundError:
        return None


def cleanup(key):
    assert key == KEY or key.startswith(KEY + "\\")
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as k:
        for _ in range(winreg.QueryInfoKey(k)[0]):
            cleanup(key + "\\" + winreg.EnumKey(k, 0))
    winreg.DeleteKey(winreg.HKEY_CURRENT_USER, key)


def fixture(base):
    dest = base / "packaging/windows"
    dest.mkdir(parents=True)
    (dest.parent / "icons").mkdir()
    shutil.copy(SRC.parent / "icons/icon.ico", dest.parent / "icons")
    for name in ["LICENSE", "NOTICE", "THIRD_PARTY_LICENSES.md"]:
        (base / name).write_text("test")
    (dest / "payload").write_bytes(b"test binary")
    for name in ["ziplyn.nsi", "machine.nsh", "scope.nsh"]:
        s = (SRC / name).read_text("utf-8")
        s = s.replace("$LOCALAPPDATA", str(base / "local")).replace("$PROGRAMFILES64", str(base))
        s = s.replace("$SMPROGRAMS", str(base / "links"))
        s = s.replace("SetShellVarContext all", "SetShellVarContext current")
        s = s.replace("/REBOOTOK", "")
        # Exercise the real ShellExecuteExW and the parent/child exit status with 'open'.
        s = s.replace('"runas"', '"open"')
        s = s.replace("System::Call 'shell32::IsUserAnAdmin() i .r0'", 'StrCpy $0 $MachineChild')
        s = s.replace("System::Call 'shell32::IsUserAnAdmin() i .r1'",
                      'ReadRegDWORD $1 HKCU "Simulation" "ChildAdmin"')
        s = s.replace("System::Call 'shell32::IsUserAnAdmin() i .r6'", 'ReadRegDWORD $6 HKCU "Simulation" "Admin"')
        s = re.sub(r"^(\s*)ExecWait .*", r'\1ReadRegDWORD $0 HKCU "Simulation" "ExitCode"', s, flags=re.M)
        s = re.sub(r"^ *System::Call 'shell32::SHChangeNotify.*", "", s, flags=re.M)
        for hive, branch in [("HKCU", "CurrentUser"), ("HKLM", "AllUsers"), ("SHCTX", "$Scope")]:
            s = s.replace(f' {hive} "', f' HKCU "{KEY}\\{branch}\\')
        for line in s.splitlines():
            if re.match(r"\s*(?:WriteReg|DeleteReg|ReadReg)", line):
                assert f'HKCU "{KEY}\\' in line, line
        assert not any(t in s for t in ['"runas"', "ExecWait ", "$SMPROGRAMS", "$PROGRAMFILES", "/REBOOTOK"])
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
    return dest / "scope-test.exe"


def run(exe, *args, fail=False):
    # NSIS expects _?= and /D= paths unquoted, including spaces.
    if args and args[-1].startswith(("_?=", "/D=")):
        cmd = subprocess.list2cmdline([exe, "/S", *args[:-1]]) + " " + args[-1]
    else:
        cmd = [exe, "/S", *args]
    code = subprocess.run(cmd, timeout=30).returncode
    assert (code != 0) == fail, (exe, args, code)


def uninstall(folder):
    run(folder / "Uninstall.exe")
    for _ in range(100):
        if not folder.exists():
            return
        time.sleep(0.1)
    raise AssertionError(list(folder.iterdir()))


def test(base):
    setup = fixture(base)
    user, machine = "CurrentUser", "AllUsers"
    personal = base / "local/Programs/Ziplyn"
    shared = base / "Ziplyn"
    run(setup, "/AllUsersExtra", fail=True)
    run(setup, "/Other=/AllUsers", fail=True)
    run(setup, "/AllUsers", "/CurrentUser", fail=True)
    run(setup, "/MachineChild", fail=True)
    assert not personal.exists() and not shared.exists()
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, f"{KEY}\\CurrentUser\\Simulation") as sim:
        winreg.SetValueEx(sim, "ExitCode", 0, winreg.REG_DWORD, 0)
        winreg.SetValueEx(sim, "ChildAdmin", 0, winreg.REG_DWORD, 0)
        run(setup, "/AllUsers", fail=True)
        assert not shared.exists()
        winreg.SetValueEx(sim, "ChildAdmin", 0, winreg.REG_DWORD, 1)
        winreg.SetValueEx(sim, "Admin", 0, winreg.REG_DWORD, 1)
        run(setup, "/CurrentUser", fail=True)
        winreg.SetValueEx(sim, "Admin", 0, winreg.REG_DWORD, 0)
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
    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, f"{KEY}\\CurrentUser\\Simulation") as sim:
        winreg.SetValueEx(sim, "ExitCode", 0, winreg.REG_DWORD, 1)
        run(legacy / "Uninstall.exe", "_?=" + str(legacy), fail=True)
        assert dll.read_bytes() == b"test binary"
        assert value(user, ARP, "InstallLocation") == str(legacy)
        winreg.SetValueEx(sim, "ExitCode", 0, winreg.REG_DWORD, 0)
    uninstall(legacy)
    print("Legacy custom directory and locked DLL retry passed")

    shared.mkdir()
    run(setup, "/AllUsers", fail=True)
    shared.rmdir()
    run(setup, "/AllUsers", "/D=" + str(base / "ignored"))
    assert value(machine, ARP, "InstallLocation") == str(shared)
    assert value(machine, SERVER) == str(shared / "ziplyn_shell_ext.dll")
    assert value(machine, HANDLER) == SERVER.split("\\")[-2]
    assert not value(user, ARP, "InstallLocation")
    source = (ROOT / "crates/ziplark-core/src/shell_windows.rs").read_text("utf-8")
    extensions = re.findall(r'"\.(\w+)"', source.split("pub const EXTENSIONS:")[1].split("];")[0])
    for index, ext in enumerate(extensions, 101):
        progid = "Ziplyn." + ext
        assert value(machine, r"Software\Ziplyn\Capabilities\FileAssociations", "." + ext) == progid
        icon = value(machine, rf"Software\Classes\{progid}\DefaultIcon")
        assert icon == f'"{shared}\\ziplyn.exe",-{index}'
        assert not value(machine, rf"Software\Classes\.{ext}")
    run(setup, "/CurrentUser", fail=True)
    run(setup)
    assert not personal.exists()
    with (shared / "ziplyn_shell_ext.dll").open("rb"):
        run(shared / "Uninstall.exe", "_?=" + str(shared), fail=True)
        assert value(machine, SERVER) == str(shared / "ziplyn_shell_ext.dll")
        assert value(machine, ARP, "InstallLocation") == str(shared)
    # Another account can have installed the machine copy after this user's older EXE.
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
    print("Simulated machine install, upgrade, path protection and uninstall passed")


if __name__ == "__main__":
    winreg.CreateKey(winreg.HKEY_CURRENT_USER, KEY).Close()
    try:
        with tempfile.TemporaryDirectory(prefix="Ziplyn NSIS ") as directory:
            test(Path(directory))
    finally:
        cleanup(KEY)
