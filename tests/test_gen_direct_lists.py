"""Генератор списков «напрямую» tools/gen_direct_lists.py: без сети, загрузка data/<имя> подменена."""

import importlib.util
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("gen_direct_lists", ROOT / "tools" / "gen_direct_lists.py")
gen = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gen)

SHA = "a" * 40


def loader(files):
    calls = []

    def load(name):
        calls.append(name)
        if name not in files:
            raise gen.GenError(f"не скачалось {name}")
        return files[name]
    load.calls = calls
    return load


def entries(text):
    return [line for line in text.splitlines() if line and not line.startswith("#")]


# --- синтаксис v2fly ------------------------------------------------------------------


def test_parse_handles_comments_prefixes_and_attributes():
    lines = gen.parse_text(
        "# весь комментарий\n"
        "\n"
        "example.ru  # хвост\n"
        "domain:suffix.ru @cn @ads\n"
        "full:exact.ru\n"
        "keyword:bank\n"
        "regexp:^a[0-9]+\\.ru$\n"
        "include:other @cn @-ads\n"
        "  spaced.ru   \n"
    )
    assert [(i.kind, i.value, i.attrs) for i in lines] == [
        ("domain", "example.ru", ()),
        ("domain", "suffix.ru", ("cn", "ads")),
        ("full", "exact.ru", ()),
        ("keyword", "bank", ()),
        ("regexp", "^a[0-9]+\\.ru$", ()),
        ("include", "other", ("cn", "-ads")),
        ("domain", "spaced.ru", ()),
    ]


@pytest.mark.parametrize("text", ["foo:bar.ru", "example.ru ads", "domain:", "include:../etc"])
def test_parse_rejects_what_it_does_not_understand(text):
    with pytest.raises(gen.GenError):
        gen.parse_text(text)


def test_collect_drops_ads_keyword_regexp_and_counts_them():
    items = gen.parse_text(
        "keep.ru\n"
        "full:exact.ru\n"
        "domain:tracker.ru @ads\n"
        "domain:other.ru @cn\n"
        "keyword:bank\n"
        "regexp:^x\\.ru$\n"
        "regexp:^y\\.ru$\n"
        "Кириллица.рф\n"
        "keep.ru\n"
    )
    result = gen.collect(items)
    assert result.domains == ["keep.ru", "exact.ru", "other.ru", "кириллица.рф".encode("idna").decode()]
    assert (result.ads, result.keyword, result.regexp) == (1, 1, 2)


def test_collect_reports_entries_the_lists_cannot_hold():
    result = gen.collect(gen.parse_text("good.ru\nfull:10.0.0.1\nbad$host.ru\n"))
    assert result.domains == ["good.ru"]
    assert [v for v, _ in result.invalid] == ["10.0.0.1", "bad$host.ru"]


# --- include --------------------------------------------------------------------------


def test_include_is_expanded_recursively():
    resolver = gen.Resolver(loader({"root": "a.ru\ninclude:mid\n", "mid": "b.ru\ninclude:leaf\n", "leaf": "c.ru\n"}))
    assert [i.value for i in resolver.expand("root")] == ["a.ru", "b.ru", "c.ru"]


def test_include_with_attribute_takes_only_matching_entries():
    files = {
        "root": "include:src @cn\ninclude:src @-ads\n",
        "src": "plain.ru\ncn.ru @cn\nboth.ru @cn @ads\nads.ru @ads\n",
    }
    values = [i.value for i in gen.Resolver(loader(files)).expand("root")]
    assert values == ["cn.ru", "both.ru", "plain.ru", "cn.ru"]


def test_include_attribute_filter_applies_through_nested_includes():
    files = {"root": "include:mid @cn\n", "mid": "include:leaf\nown.ru @cn\nnot.ru\n", "leaf": "deep.ru @cn\nshallow.ru\n"}
    assert [i.value for i in gen.Resolver(loader(files)).expand("root")] == ["deep.ru", "own.ru"]


def test_include_cycle_is_cut_not_followed_forever():
    files = {"a": "a.ru\ninclude:b\n", "b": "b.ru\ninclude:a\n"}
    resolver = gen.Resolver(loader(files))
    assert [i.value for i in resolver.expand("a")] == ["a.ru", "b.ru"]
    assert resolver.cycles == ["a -> b -> a"]


def test_a_file_included_twice_is_fetched_once():
    load = loader({"root": "include:x\ninclude:y\n", "x": "include:z\n", "y": "include:z\n", "z": "z.ru\n"})
    gen.Resolver(load).expand("root")
    assert sorted(load.calls) == ["root", "x", "y", "z"]


def test_missing_include_is_an_error():
    with pytest.raises(gen.GenError):
        gen.Resolver(loader({"root": "include:gone\n"})).expand("root")


def test_skip_leaves_out_the_named_include():
    files = {"root": "a.ru\ninclude:tld\n", "tld": "ru\n"}
    assert [i.value for i in gen.Resolver(loader(files), skip={"tld"}).expand("root")] == ["a.ru"]


# --- сборка списков -------------------------------------------------------------------


def test_dedupe_drops_entries_covered_by_a_parent_and_sorts():
    assert gen.dedupe_suffix(["sub.example.ru", "z.ru", "example.ru", "a.b.example.ru", "notexample.ru", "z.ru"]) == [
        "example.ru", "notexample.ru", "z.ru"]


FILES = {
    "category-ru": "include:tld-ru\nsber.ru\nkeyword:bank\ninclude:sub\nsub.sber.ru\n",
    "tld-ru": "ru\nsu\nxn--p1ai\n",
    "sub": "ya.ru\nads.ya.ru @ads\nfull:www.ozon.ru\nmail.ru\n",
}


def test_generate_splits_zones_from_services_and_merges_the_base():
    files, stats = gen.generate(loader(FILES), SHA, ["mail.ru", "login.mail.ru", "vtb.ru"])
    assert entries(files["russia-tld"]) == ["ru", "su", "xn--p1ai"]
    assert entries(files["russia-direct"]) == ["mail.ru", "ozon.ru", "sber.ru", "vtb.ru", "ya.ru"]
    assert (stats["direct"], stats["tld"], stats["base"], stats["keyword"], stats["ads"]) == (5, 3, 3, 1, 1)


def test_generate_writes_the_header_with_the_pinned_commit():
    files, _ = gen.generate(loader(FILES), SHA, ["vtb.ru"])
    head = [line for line in files["russia-direct"].splitlines() if line.startswith("#")]
    assert head[0].startswith("# Всегда напрямую:")
    text = "\n".join(head)
    assert SHA in text and "MIT" in text and "tools/gen_direct_lists.py" in text and "russia-direct-base.txt" in text
    assert files["russia-direct"].endswith("\n") and "\r" not in files["russia-direct"]


def test_generate_is_deterministic():
    assert gen.generate(loader(FILES), SHA, ["vtb.ru"])[0] == gen.generate(loader(dict(reversed(FILES.items()))), SHA, ["vtb.ru"])[0]


def test_a_zone_label_among_services_moves_to_the_zone_list_instead_of_swallowing_everything():
    files = {"category-ru": "include:tld-ru\nexample.ru\nstray\n", "tld-ru": "ru\n"}
    out, _ = gen.generate(loader(files), SHA, [])
    assert entries(out["russia-direct"]) == ["example.ru"]
    assert entries(out["russia-tld"]) == ["ru", "stray"]


@pytest.mark.parametrize("files", [
    {"category-ru": "a.ru\n", "tld-ru": ""},
    {"category-ru": "include:tld-ru\n", "tld-ru": "ru\n"},
], ids=["empty-tld", "no-services"])
def test_an_empty_source_is_an_error(files):
    with pytest.raises(gen.GenError):
        gen.generate(loader(files), SHA, [])


def test_generated_text_passes_the_list_validator(tmp_path, monkeypatch):
    from modules import domains
    files, _ = gen.generate(loader(FILES), SHA, ["vtb.ru"])
    monkeypatch.setattr(domains, "LISTS_DIR", tmp_path)
    gen.write_files(files, tmp_path)
    for name in files:
        report = domains.validate_list(name)
        assert report["ok"] and not report["warnings"], report
    assert domains.validate_list("russia-tld")["domains"] == 3


def test_the_shipped_base_is_valid_and_present():
    base = gen.read_base()
    assert len(base) > 40 and "sberbank.ru" in base
    assert gen.clean_base(base) == base


# --- атомарность ----------------------------------------------------------------------


def test_a_failed_download_leaves_the_files_untouched(tmp_path, monkeypatch):
    out = tmp_path / "lists"
    out.mkdir()
    (out / "russia-direct.txt").write_text("old.ru\n", encoding="utf-8")
    (out / "russia-tld.txt").write_text("old\n", encoding="utf-8")
    base = tmp_path / "base.txt"
    base.write_text("vtb.ru\n", encoding="utf-8")
    broken = {k: v for k, v in FILES.items() if k != "sub"}
    monkeypatch.setattr(gen, "resolve_ref", lambda ref: SHA)
    monkeypatch.setattr(gen, "make_loader", lambda sha: loader(broken))
    monkeypatch.setattr(gen, "read_base", lambda: ["vtb.ru"])
    assert gen.main(["--out", str(out)]) == 1
    assert (out / "russia-direct.txt").read_text(encoding="utf-8") == "old.ru\n"
    assert (out / "russia-tld.txt").read_text(encoding="utf-8") == "old\n"
    assert sorted(p.name for p in out.iterdir()) == ["russia-direct.txt", "russia-tld.txt"]   # без заготовок .tmp


def test_main_writes_both_lists_and_dry_run_writes_nothing(tmp_path, monkeypatch, capsys):
    out = tmp_path / "lists"
    monkeypatch.setattr(gen, "resolve_ref", lambda ref: SHA)
    monkeypatch.setattr(gen, "make_loader", lambda sha: loader(FILES))
    monkeypatch.setattr(gen, "read_base", lambda: ["vtb.ru"])
    assert gen.main(["--out", str(out), "--dry-run"]) == 0
    assert not out.exists()
    assert gen.main(["--out", str(out)]) == 0
    assert entries((out / "russia-tld.txt").read_text(encoding="utf-8")) == ["ru", "su", "xn--p1ai"]
    assert "vtb.ru" in (out / "russia-direct.txt").read_text(encoding="utf-8")
    assert "keyword 1" in capsys.readouterr().out


def test_resolve_ref_keeps_a_full_sha_without_the_network(monkeypatch):
    monkeypatch.setattr(gen, "_get", lambda *a, **k: pytest.fail("сеть не нужна"))
    assert gen.resolve_ref(SHA) == SHA


def test_resolve_ref_rejects_a_non_sha_answer(monkeypatch):
    monkeypatch.setattr(gen, "_get", lambda *a, **k: "<html>rate limited</html>")
    with pytest.raises(gen.GenError):
        gen.resolve_ref("master")
