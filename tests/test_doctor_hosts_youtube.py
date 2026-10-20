"""Диагностика: чужие записи YouTube в системном hosts (как предупреждает service.bat Flowseal)."""

from modules import doctor
from modules.hosts.manager import BEGIN_MARK, END_MARK


def test_foreign_youtube_entries_are_found_outside_chimera_block():
    text = (f"127.0.0.1 localhost\n1.2.3.4 www.youtube.com # закреплено руками\n"
            f"{BEGIN_MARK}\n5.5.5.5 youtube.com\n{END_MARK}\n2.2.2.2 r1.googlevideo.com i.ytimg.com\n")
    assert doctor.foreign_youtube_hosts(text) == ["1.2.3.4 www.youtube.com", "2.2.2.2 r1.googlevideo.com i.ytimg.com"]


def test_comments_and_lookalikes_are_ignored():
    text = "# 1.2.3.4 youtube.com\n3.3.3.3 notyoutube.com\n"
    assert doctor.foreign_youtube_hosts(text) == []


def _ids(report, status):
    return [c["id"] for c in report["checks"] if c["status"] == status]


def test_evaluate_warns_only_when_entries_found():
    base = {"admin": True}
    assert "hosts_youtube" in _ids(doctor.evaluate({**base, "hosts_youtube": ["1.2.3.4 youtube.com"]}), "warn")
    assert "hosts_youtube" in _ids(doctor.evaluate({**base, "hosts_youtube": []}), "ok")
    assert not any(c["id"] == "hosts_youtube" for c in doctor.evaluate({**base, "hosts_youtube": None})["checks"])
