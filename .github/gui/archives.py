"""One GUI archive per native runner, with a second check before publication."""
import argparse
import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import zipfile
from pathlib import Path

TARGETS = {
    "Windows": ("windows-x86_64.zip", "Chimera.exe"),
    "Linux": ("linux-x86_64.zip", "chimera"),
    "macOS": ("macos-arm64.app.zip", "Chimera.app/Contents/MacOS/chimera"),
}


def version():
    value = json.loads(Path("tauri.conf.json").read_text(encoding="utf-8"))["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?", value):
        raise ValueError("Invalid version")
    cargo = Path("Cargo.toml").read_text(encoding="utf-8")
    if not re.search(rf'^version\s*=\s*"{re.escape(value)}"$', cargo, re.MULTILINE):
        raise ValueError("Cargo and Tauri versions differ")
    return value


def filename(system, value):
    return f"Chimera-{value}-{TARGETS[system][0]}"


def verify(path, system, *, execute=False):
    executable = TARGETS[system][1]
    with zipfile.ZipFile(path) as archive:
        files = [entry for entry in archive.infolist() if not entry.is_dir()]
        names = {entry.filename for entry in files}
        if len(names) != len(files) or executable not in names or archive.testzip() is not None:
            raise ValueError(f"Invalid GUI archive: {path.name}")
        if system == "macOS" and "Chimera.app/Contents/Info.plist" not in names:
            raise ValueError("Missing .app bundle")
        for entry in files:
            name = entry.filename
            if name == executable:
                continue
            if (name.lower().endswith((".exe", ".appimage", ".zip"))
                    or Path(name).name.lower() in {"chimera", "chimera-cli", "cli"}
                    or (entry.create_system == 3 and entry.external_attr >> 16 & 0o111)):
                raise ValueError(f"Unexpected executable or nested archive: {name}")
        if execute:
            # Exercise only the native binary just built by this runner, with
            # no access to the runner's display or existing Chimera profile.
            with tempfile.TemporaryDirectory() as tmp:
                exe = Path(tmp) / Path(executable).name
                exe.write_bytes(archive.read(executable))
                exe.chmod(stat.S_IRWXU)
                env = dict(os.environ, HOME=tmp, CHIMERA_ROOT=tmp, CHIMERA_DATA=str(Path(tmp) / "data"))
                for var in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS"):
                    env.pop(var, None)
                for args in (["--help"], ["--version"], ["status", "--json"], ["tui"], ["tui", "--simple"],
                             ["lists", "show"], ["--headless"], ["service", "run"]):
                    result = subprocess.run([exe, *args], env=env, cwd=tmp, stdin=subprocess.DEVNULL,
                                            capture_output=True, timeout=15)
                    if result.returncode != 2 or result.stdout or result.stderr:
                        raise ValueError(f"Expected silent CLI rejection: {args}")
                if (Path(tmp) / "data").exists():
                    raise ValueError("Unexpected CLI side effects")


def stage(system):
    name = filename(system, version())
    src = Path("target/dist") / name
    verify(src, system, execute=True)
    dest = Path("gui-artifacts")
    dest.mkdir()
    shutil.copyfile(src, dest / name)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"archive={dest.as_posix()}/{name}", file=output)


def check_set(folder, value):
    expected = {filename(system, value) for system in TARGETS}
    if {entry.name for entry in folder.iterdir()} != expected:
        raise ValueError(f"Expected exactly {sorted(expected)}")
    for system in TARGETS:
        verify(folder / filename(system, value), system)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", choices=TARGETS)
    args = parser.parse_args()
    if args.stage:
        stage(args.stage)
    else:
        check_set(Path("archives"), version())
