"""modules/selfupdate.write_script — папки компонентов (bin/sing-box, bin/zapret2, ...).

Старые сборки везли sing-box и winws в комплекте и вписали их в manifest.txt. Компоненты
теперь докачиваются программой сама, поэтому обновление не должно их удалять (иначе они
перекачивались бы заново), а прочие файлы старого манифеста удаляются как обычно.
"""

from pathlib import Path

from modules import selfupdate


def _write(p: Path, text: str = "x") -> None:
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text, encoding="utf-8")


def _script(tmp_path, old_files, new_files):
    app = tmp_path / "Программа Chimera"
    for rel in old_files:
        _write(app / rel)
    selfupdate.write_manifest(app)
    staged = tmp_path / "update" / "staged" / "Chimera"
    for rel in new_files:
        _write(staged / rel)
    selfupdate.write_manifest(staged)
    upd = tmp_path / "update"
    script = selfupdate.write_script(app, staged, 1, restart_service=False, relaunch=False,
                                     script=upd / "apply.cmd", log=upd / "update.log",
                                     rollback=upd / "rollback")
    deleted = {line for line in script.read_text(encoding="utf-8").splitlines() if line.startswith("del ")}
    return app, deleted


def _del(app: Path, rel: str) -> str:
    windows_rel = rel.replace("/", "\\")
    return f'del /F /Q "{app / windows_rel}" >nul 2>&1'


def test_component_folders_of_old_manifest_are_not_deleted(tmp_path):
    app, deleted = _script(
        tmp_path,
        old_files=["Chimera.exe", "old_only.txt",
                   "bin/sing-box/sing-box.exe", "bin/sing-box/libcronet.dll",
                   "bin/zapret2/winws2.exe", "bin/zapret2/lua/zapret-lib.lua",
                   "bin/tg-ws-proxy/proxy/__init__.py",
                   "bin/zapret-win-bundle/old.exe", "bin/zapret-win-bundle/sub/old.dll"],
        new_files=["Chimera.exe"])

    # обычное устаревшее и папка старого бандла — удаляются
    assert _del(app, "old_only.txt") in deleted
    assert _del(app, "bin/zapret-win-bundle/old.exe") in deleted
    assert _del(app, "bin/zapret-win-bundle/sub/old.dll") in deleted
    # компоненты — не трогаем
    for rel in ("bin/sing-box/sing-box.exe", "bin/sing-box/libcronet.dll", "bin/zapret2/winws2.exe",
                "bin/zapret2/lua/zapret-lib.lua", "bin/tg-ws-proxy/proxy/__init__.py"):
        assert _del(app, rel) not in deleted, rel
    assert not any("sing-box" in d or "zapret2" in d or "tg-ws-proxy" in d for d in deleted)
    assert len(deleted) == 3


def test_component_dir_prefix_is_exact(tmp_path):
    # «bin/sing-box-old/...» и «bin/zapret2.bak/...» — не папки компонентов
    app, deleted = _script(
        tmp_path,
        old_files=["Chimera.exe", "bin/sing-box-old/x.exe", "bin/zapret2.bak/y.exe", "bin/sing-box.exe"],
        new_files=["Chimera.exe"])
    assert deleted == {_del(app, "bin/sing-box-old/x.exe"), _del(app, "bin/zapret2.bak/y.exe"),
                       _del(app, "bin/sing-box.exe")}


def test_component_files_are_still_backed_up_for_rollback(tmp_path):
    app, _ = _script(tmp_path, old_files=["Chimera.exe", "bin/sing-box/sing-box.exe"],
                     new_files=["Chimera.exe"])
    assert (tmp_path / "update" / "rollback" / "bin" / "sing-box" / "sing-box.exe").is_file()
