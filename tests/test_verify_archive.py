import json
import zipfile

import pytest

from tools.verify_archive import extract


BASE = ("Chimera.exe", "AGENTS.md", "skills/chimera/SKILL.md",
        "modules/locales/ru.json", "modules/locales/en.json", "versions.json", "data-manifest.json",
        "strategies/hosts/flowseal.txt", "lists/example.txt", "strategies/assets/example.bin")
WEB = ("ui/web-next/index.html", "ui/web-next/assets/index.js",
       "webview/lib/runtimes/win-x64/native/WebView2Loader.dll", "webview/lib/Microsoft.Web.WebView2.Core.dll",
       "clr_loader/ffi/dlls/amd64/ClrLoader.dll", "pythonnet/runtime/Python.Runtime.dll")


def archive(tmp_path, *, omit=None, flavor="web", extra=None, manifest_omit=False, names=None, folder="Chimera-web"):
    files = {name: b"file" for name in (names if names is not None else BASE + WEB)}
    files["flavor.json"] = json.dumps({"flavor": flavor}).encode()
    files["manifest.txt"] = "\n".join(files).encode()
    if omit:
        files.pop(omit)
        if manifest_omit:
            files["manifest.txt"] = "\n".join(name for name in files if name != "manifest.txt").encode()
    path = tmp_path / "app.zip"
    with zipfile.ZipFile(path, "w") as zipped:
        for name, data in files.items():
            zipped.writestr(f"{folder}/{name}", data)
        if extra:
            zipped.writestr(extra, b"extra")
    return path


def test_extract_complete_archive_into_unicode_path(tmp_path):
    app = extract(archive(tmp_path), tmp_path / "Тест с пробелом", "web")
    assert (app / "Chimera.exe").is_file()


def test_cli_archive_needs_no_interface(tmp_path):
    app = extract(archive(tmp_path, flavor="cli", names=BASE, folder="Chimera-cli"), tmp_path / "out", "cli")
    assert (app / "Chimera.exe").is_file()


@pytest.mark.parametrize("flavor,folder,unwanted", [
    ("cli", "Chimera-cli", "ui/web-next/index.html"),
    ("cli", "Chimera-cli", "PySide6/QtCore.pyd"),
    ("web", "Chimera-web", "bin/webview2/msedge.dll"),
])
def test_archive_must_not_carry_what_the_flavor_drops(tmp_path, flavor, folder, unwanted):
    names = (BASE if flavor == "cli" else BASE + WEB) + (unwanted,)
    with pytest.raises(ValueError, match="must not"):
        extract(archive(tmp_path, flavor=flavor, names=names, folder=folder), tmp_path / "out", flavor)


@pytest.mark.parametrize("missing", ["Chimera.exe", "modules/locales/ru.json", "ui/web-next/assets/index.js"])
def test_missing_file_in_archive_fails_manifest_check(tmp_path, missing):
    with pytest.raises(ValueError, match="Manifest mismatch"):
        extract(archive(tmp_path, omit=missing), tmp_path / "out", "web")


def test_wrong_flavor_is_rejected(tmp_path):
    with pytest.raises(ValueError, match="flavor mismatch"):
        extract(archive(tmp_path, flavor="qt"), tmp_path / "out", "web")


def test_unlisted_files_are_rejected(tmp_path):
    with pytest.raises(ValueError, match="unlisted"):
        extract(archive(tmp_path, extra="Chimera-web/extra.txt"), tmp_path / "out", "web")


def test_paths_outside_expected_program_folder_are_rejected_before_extraction(tmp_path):
    with pytest.raises(ValueError, match="outside Chimera-web"):
        extract(archive(tmp_path, extra="Chimera-web/../../outside.txt"), tmp_path / "out", "web")
    assert not (tmp_path / "outside.txt").exists()


@pytest.mark.parametrize("missing", ["ui/web-next/index.html", "pythonnet/runtime/Python.Runtime.dll",
                                    "webview/lib/runtimes/win-x64/native/WebView2Loader.dll"])
def test_manifest_cannot_hide_missing_window_dependencies(tmp_path, missing):
    with pytest.raises(ValueError, match="Archive is incomplete"):
        extract(archive(tmp_path, omit=missing, manifest_omit=True), tmp_path / "out", "web")
