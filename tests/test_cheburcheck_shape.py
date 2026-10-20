"""Разбор ответа cheburcheck.ru /check в компактный результат (без сети)."""

from modules import cheburcheck


def test_complaints_are_summed_per_period():
    d = {"blocked": False, "complaints": [{"date": "2026-10-19", "count": 2}, {"date": "2026-10-20", "count": 0},
                                          {"date": "2026-10-18", "count": "3"}]}
    shaped = cheburcheck._shape("discord.com", d)
    assert shaped["complaints"]["total"] == 5
    assert shaped["complaints"]["days"][0] == {"date": "2026-10-19", "count": 2}


def test_no_complaints_field_gives_none():
    assert cheburcheck._shape("x.example", {"blocked": True})["complaints"] is None
    assert cheburcheck._shape("x.example", {"complaints": [{"count": 1}]})["complaints"] is None
