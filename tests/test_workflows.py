"""Contract for the release workflow and its combined GUI and CLI assets."""
import importlib.util
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github" / "workflows"
RELEASE = (WORKFLOWS / "release.yml").read_text(encoding="utf-8")
RUST = (WORKFLOWS / "rust.yml").read_text(encoding="utf-8")
spec = importlib.util.spec_from_file_location("gui_archives", ROOT / ".github" / "gui" / "archives.py")
archives = importlib.util.module_from_spec(spec)
spec.loader.exec_module(archives)
VERSION = "3.2.1"
EXPECTED = {
    "Chimera-3.2.1-windows-x86_64.zip": "Chimera.exe",
    "Chimera-3.2.1-linux-x86_64.zip": "chimera",
    "Chimera-3.2.1-macos-arm64.app.zip": "Chimera.app/Contents/MacOS/chimera",
}


def test_only_tag_dispatch_can_publish():
    assert "workflow_dispatch:" in RELEASE
    assert "uses: ./.github/workflows/rust.yml" in RELEASE
    assert "workflow_call:" in RUST
    assert "github.ref_type == 'tag'" in RELEASE
    assert "needs: verify" in RELEASE
    assert RELEASE.index("python3 .github/gui/archives.py") < RELEASE.index("gh release create")
    assert "--verify-tag" in RELEASE and "--notes-file" in RELEASE
    assert "--clobber" not in RELEASE
    assert "contents: write" not in RUST


def test_native_build_checks_one_gui_archive_per_runner():
    assert "os: [ubuntu-22.04, windows-latest, macos-15]" in RUST
    assert RUST.index("cargo test") < RUST.index("--example package")
    assert RUST.index("--example package") < RUST.index("tools/check_cli_archive.py desktop")
    assert RUST.index("tools/check_cli_archive.py desktop") < RUST.index("archives.py --stage")
    assert "--no-default-features" not in RUST
    assert "prepare.py" not in RUST
    assert RUST.index("tools/package_macos.sh") < RUST.index("archives.py --stage")
    assert RUST.index("archives.py --stage") < RUST.index("actions/upload-artifact")
    assert "path: ${{ steps.gui.outputs.archive }}" in RUST
    assert "PYTHONUTF8:" in RUST
    assert "matrix.flavor" not in RUST
    for extra in ("*.zip", "-cli.zip", "AppImage", "SHA256SUMS", "package_appimage", "checksums.txt"):
        assert extra not in RUST + RELEASE
    for name in EXPECTED:
        assert name.replace(VERSION, "$version") in RELEASE


def populate(folder):
    for name, exe in EXPECTED.items():
        with zipfile.ZipFile(folder / name, "w") as archive:
            archive.writestr(exe, b"fixture")
            if ".app/" in exe:
                archive.writestr("Chimera.app/Contents/Info.plist", b"fixture")


def test_gui_archive_set(tmp_path):
    populate(tmp_path)
    archives.check_set(tmp_path, VERSION)
    (tmp_path / next(iter(EXPECTED))).unlink()
    with pytest.raises(ValueError):
        archives.check_set(tmp_path, VERSION)


@pytest.mark.parametrize("extra", [
    "Chimera-3.2.1-linux-x86_64.AppImage", "Chimera-3.2.1-linux-x86_64-cli.zip",
    "Chimera-3.2.1-macos-aarch64.zip", "SHA256SUMS", "other.txt",
])
def test_rejects_unexpected_release_files(tmp_path, extra):
    populate(tmp_path)
    (tmp_path / extra).touch()
    with pytest.raises(ValueError):
        archives.check_set(tmp_path, VERSION)


@pytest.mark.parametrize("extra", ["tools/chimera-cli", "bin/Chimera-cli.exe", "cli.zip"])
def test_rejects_second_binary_inside_zip(tmp_path, extra):
    populate(tmp_path)
    with zipfile.ZipFile(tmp_path / next(iter(EXPECTED)), "a") as archive:
        archive.writestr(extra, b"fixture")
    with pytest.raises(ValueError):
        archives.check_set(tmp_path, VERSION)


def test_ci_checks_new_frontend():
    ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    assert "actions/setup-node" in ci
    assert ci.index("npm ci") < ci.index("npm run typecheck") < ci.index("npm run build") < ci.index("-m pytest")
