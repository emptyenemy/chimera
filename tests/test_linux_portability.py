"""Linux system boundaries stay usable without loading Windows-only modules."""

import importlib
import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path
from types import SimpleNamespace

import pytest


pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="Linux-specific paths")


def test_components_can_report_status_on_linux():
    components = importlib.import_module("modules.components")
    assert {item["name"] for item in components.status()["items"]} == set(components.NAMES)


def test_hosts_uses_linux_path_and_root_privilege(monkeypatch):
    manager = importlib.import_module("modules.hosts.manager")
    assert manager.HOSTS_PATH == Path("/etc/hosts")
    monkeypatch.setattr(os, "geteuid", lambda: 0)
    assert manager.is_admin()
    monkeypatch.setattr(os, "geteuid", lambda: 1000)
    assert not manager.is_admin()


def test_hosts_write_does_not_launch_windows_dns_flush(tmp_path, monkeypatch):
    manager = importlib.import_module("modules.hosts.manager")
    hosts = tmp_path / "hosts"
    hosts.write_text("127.0.0.1 localhost\n", encoding="utf-8")
    monkeypatch.setattr(manager.subprocess, "run", lambda *args, **kwargs: pytest.fail("unexpected subprocess"))
    instance = manager.HostsManager(state_path=tmp_path / "state.json", hosts_path=hosts)
    instance._write_hosts("127.0.0.1 localhost\n1.2.3.4 example.test\n")
    assert hosts.read_text(encoding="utf-8").endswith("1.2.3.4 example.test\n")


def test_linux_adapter_snapshot_excludes_loopback_and_matches_ui_contract(monkeypatch, tmp_path):
    netinfo = importlib.import_module("modules.dns_jumper.netinfo_linux")
    (tmp_path / "eth0" / "device").mkdir(parents=True)
    (tmp_path / "eth0" / "speed").write_text("1000\n")
    monkeypatch.setattr(netinfo, "SYS_NET", tmp_path)
    records = [
        {"ifindex": 1, "ifname": "lo", "operstate": "UNKNOWN"},
        {"ifindex": 2, "ifname": "eth0", "operstate": "UP", "address": "aa:bb:cc:dd:ee:ff",
         "addr_info": [{"family": "inet", "local": "192.0.2.2"}]},
    ]

    def run(command, **_kwargs):
        return SimpleNamespace(stdout=json.dumps(records) if command[0] == "ip"
                               else "Link 2 (eth0): 1.1.1.1 2606:4700:4700::1111\n")

    monkeypatch.setattr(netinfo.subprocess, "run", run)
    assert netinfo.adapters() == [{
        "index": 2, "name": "eth0", "desc": "eth0", "status": "Up", "physical": True,
        "mac": "AA-BB-CC-DD-EE-FF", "speed": "1 Gbps", "ipv4": ["192.0.2.2"],
        "dns": ["1.1.1.1", "2606:4700:4700::1111"], "guid": "eth0",
    }]


def test_linux_process_snapshot_finds_current_executable():
    proc = importlib.import_module("modules.proc_linux")
    executable = proc.image_path(os.getpid())
    assert executable and Path(executable).name
    assert os.getpid() in proc.pids_by_name(Path(executable).name)


@pytest.mark.parametrize("name,archive_name,contents", [
    ("winws", "zapret2", {"binaries/linux-x86_64/nfqws2": b"engine",
                           "lua/zapret-lib.lua": b"lib", "lua/zapret-antidpi.lua": b"antidpi"}),
    ("winws1", "zapret", {"binaries/linux-x86_64/nfqws": b"engine"}),
])
def test_linux_zapret_install_selects_native_binary(tmp_path, monkeypatch, name, archive_name, contents):
    components = importlib.import_module("modules.components")
    root = f"{archive_name}-{components.PINS[name]['pin']}/"
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as archive:
        for rel, payload in contents.items():
            archive.writestr(root + rel, payload)
        archive.writestr(root + "binaries/windows-x86_64/winws.exe", b"wrong platform")
    blob = buf.getvalue()
    monkeypatch.setattr(components, "BIN", tmp_path / "bin")
    monkeypatch.setattr(components, "STATE_PATH", tmp_path / "state.json")
    monkeypatch.setitem(components.PINS[name], "sha256", hashlib.sha256(blob).hexdigest())
    monkeypatch.setattr(components, "_download", lambda *_args: blob)
    components.install(name)
    installed = components.path(name)
    executable = installed / ("nfqws2" if name == "winws" else "nfqws")
    assert executable.read_bytes() == b"engine"
    assert os.access(executable, os.X_OK)
    assert not (installed / "winws.exe").exists()


def test_linux_singbox_install_keeps_cronet_library(tmp_path, monkeypatch):
    components = importlib.import_module("modules.components")
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as archive:
        for name, payload in {"sing-box": b"engine", "libcronet.so": b"library"}.items():
            member = tarfile.TarInfo(f"sing-box-1.14.3-linux-amd64/{name}")
            member.size = len(payload)
            archive.addfile(member, io.BytesIO(payload))
    blob = buf.getvalue()
    monkeypatch.setattr(components, "BIN", tmp_path / "bin")
    monkeypatch.setattr(components, "STATE_PATH", tmp_path / "state.json")
    monkeypatch.setitem(components.PINS["singbox"], "linux_sha256", hashlib.sha256(blob).hexdigest())
    monkeypatch.setattr(components, "_download", lambda *_args: blob)
    components.install("singbox")
    installed = components.path("singbox")
    assert (installed / "libcronet.so").read_bytes() == b"library"
    assert os.access(installed / "sing-box", os.X_OK)


def test_linux_autostart_installs_and_removes_only_its_own_entry(tmp_path, monkeypatch):
    from modules import autostart

    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    assert autostart.set_enabled(True)
    entry = autostart._desktop_entry()
    assert entry.is_relative_to(tmp_path)
    assert '"--headless"' in entry.read_text(encoding="utf-8")
    assert not autostart.refresh()
    assert not autostart.set_enabled(False)
    assert not entry.exists()


def test_linux_headless_cli_start_restart_stop(tmp_path):
    root = Path(__file__).resolve().parents[1]
    env = {**os.environ, "CHIMERA_DATA": str(tmp_path), "CHIMERA_SMOKE": "1"}
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)

    def run(command):
        result = subprocess.run([sys.executable, str(root / "main.py"), command, "--json"],
                                env=env, capture_output=True, text=True, timeout=15, check=True)
        return json.loads(result.stdout)["data"]

    try:
        assert run("start")["started"]
        assert not run("start")["started"]
        assert run("restart")["restarted"]
        assert run("status")
    finally:
        assert not run("stop")["running"]


def test_linux_capture_merges_overlapping_ports_and_rejects_reserved_options():
    from modules.winws import linux

    native, rules = linux.prepare(["--wf-tcp-out=443,1024-65535,2053",
                                   "--wf-tcp=80", "--filter-tcp=443"])
    assert native == ["--qnum=201", "--filter-tcp=443"]
    assert "{ 80, 443, 1024-65535 }" in rules
    with pytest.raises(ValueError, match="--qnum"):
        linux.prepare(["--qnum=22", "--wf-tcp=443"])


def test_engine_inputs_copy_private_files_and_atomically_refresh_lists(tmp_path, monkeypatch):
    from modules.winws import linux
    from tempfile import TemporaryDirectory

    monkeypatch.setattr(linux, "TemporaryDirectory", lambda **kw: TemporaryDirectory(dir=tmp_path))
    monkeypatch.setattr(linux.os, "chown", lambda *_: None)
    source = tmp_path / "private.txt"
    source.write_text("old.example\n")
    source.chmod(0o600)
    inputs = linux.EngineInputs(["--hostlist=private.txt", "--ipset-exclude=private.txt",
                                 "--lua-init=inline = true"], tmp_path)
    copy = Path(inputs.args[0].partition("=")[2])
    try:
        assert copy != source and copy.read_text() == "old.example\n"
        assert inputs.args[1] == f"--ipset-exclude={copy}"
        assert inputs.args[2] == "--lua-init=inline = true"
        assert copy.stat().st_mode & 0o777 == 0o640
        assert copy.parent.stat().st_mode & 0o777 == 0o750
        source.write_text("changed.example\n")
        inputs.sync()
        assert copy.read_text() == "changed.example\n"
        assert source.stat().st_mode & 0o777 == 0o600
    finally:
        inputs.close()
    assert not copy.parent.exists()


def test_linux_path_launcher_runs_the_source_cli(tmp_path):
    from modules.cli import pathenv

    root = pathenv.app_dir()
    assert pathenv.add(root)
    wrapper = tmp_path / ".local/bin/chimera"
    assert subprocess.check_output([wrapper, "--version"], text=True, timeout=5).startswith("Chimera ")
    assert not pathenv.add(root)
    assert pathenv.remove(root)
    assert not wrapper.exists()
    wrapper.write_text("other application", encoding="utf-8")
    assert not pathenv.remove(root)
    with pytest.raises(FileExistsError):
        pathenv.add(root)


def test_linux_frozen_relaunch_does_not_use_nuitkas_interpreter_path(monkeypatch):
    from modules import control, paths

    entry = Path("/proc/self/exe").resolve()
    monkeypatch.setattr(paths, "IS_FROZEN", True)
    monkeypatch.setattr(sys, "executable", "/standalone/python")
    assert control.relaunch_command() == [str(entry), "--window"]
