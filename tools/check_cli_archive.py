"""Exercise a packaged CLI with a fresh profile and no graphical session."""
import argparse
import json
import os
import platform
import statistics
import subprocess
import tempfile
import time
import zipfile
from pathlib import Path


def check(archive: Path, version: str) -> None:
    with tempfile.TemporaryDirectory(prefix="chimera-cli-") as directory:
        root = Path(directory)
        with zipfile.ZipFile(archive) as package:
            assert "strategies/default.txt" not in package.namelist()
            assert "strategies/general.txt" in package.namelist()
            assert "lists/whatsapp.txt" in package.namelist()
            assert "config.json" not in package.namelist()
            package.extractall(root)
        exe = root / ("Chimera.exe" if os.name == "nt" else "chimera")
        if os.name != "nt":
            exe.chmod(0o700)
        env = {k: v for k, v in os.environ.items() if not k.startswith(
            ("CHIMERA_", "DISPLAY", "WAYLAND_", "APPIMAGE", "APPDIR", "DBUS_", "XDG_")
        )}
        env.update(HOME=directory, XDG_CONFIG_HOME=directory, XDG_DATA_HOME=directory,
                   XDG_CACHE_HOME=directory, SSH_CONNECTION="192.0.2.1 1234 192.0.2.2 22", CHIMERA_LANG="en")

        def command(*args, expected=0, data=b""):
            output = subprocess.run([exe, *args, "--json"], cwd=root, env=env, input=data,
                                    capture_output=True, timeout=20)
            assert output.returncode == expected, (args, output.returncode, output.stderr[:300])
            assert len(output.stdout.splitlines()) == 1 and not output.stderr, args
            value = json.loads(output.stdout)
            assert value["schema"] == 1 and value["ok"] == (expected == 0), args
            return value["data" if expected == 0 else "error"]

        def benchmark(*args):
            timings = []
            for _ in range(20):
                start = time.perf_counter()
                command(*args)
                timings.append((time.perf_counter() - start) * 1000)
            print(f"{' '.join(args)}  p50={statistics.median(timings):.2f} ms  "
                  f"p95={sorted(timings)[18]:.2f} ms", flush=True)

        print(f"{archive.name}  {platform.machine()}  {archive.stat().st_size} bytes", flush=True)
        assert command("--version")["version"] == version
        assert command()["help"] and command("help", "lists", "find")["lang"] == "en"
        assert command("status", expected=3)["code"] == "not_running"
        assert command("lists", "find", "YouTube", "Music")[0]["name"] == "youtube"
        assert command("lists", "find", "Ватсап")[0]["name"] == "whatsapp"
        assert command("tui", expected=2)["code"] == "usage"
        command("config", "set", "update_check", "false")
        benchmark("version")
        benchmark("lists", "find", "whatsapp")
        with subprocess.Popen([exe, "--headless"], cwd=root, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL) as owner:
            try:
                end = time.monotonic() + 20
                while not (root / "data/control.json").is_file():
                    assert owner.poll() is None and time.monotonic() < end, "owner failed to start"
                    time.sleep(0.05)
                assert command("start")["started"] is False
                assert command("status")["app"]["version"] == version
                assert all(row["id"] != "default" for row in command("winws", "strategies"))
                command("lists", "save", "qa", data=b"test.example\n")
                command("lists", "save", "qa", expected=1)
                assert command("lists", "show", "qa")["content"] == "test.example\n"
                benchmark("status")
                command("stop")
                assert owner.wait(timeout=15) == 0
            finally:
                if owner.poll() is None:
                    owner.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flavor", choices=("cli", "desktop"))
    parser.add_argument("--dist", type=Path, default=Path("target/dist"))
    args = parser.parse_args()
    version = next(line.split('"')[1] for line in Path("Cargo.toml").read_text().splitlines()
                   if line.startswith("version = "))
    system = {"Darwin": "macos", "Windows": "windows", "Linux": "linux"}[platform.system()]
    arch = "aarch64" if platform.machine().lower() in {"arm64", "aarch64"} else "x86_64"
    suffix = "-cli" if args.flavor == "cli" else ""
    check(args.dist / f"Chimera-{version}-{system}-{arch}{suffix}.zip", version)
