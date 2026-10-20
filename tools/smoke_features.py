"""Check the engine switch, custom strategies, hosts sources, RKN complaints and the shared
"always direct" lists against a simulated backend.

Настоящий Api, но winws_state, свои стратегии (winws_strategy_*), источники hosts
(hosts_overview, hosts_source_*), проверка cheburcheck и запись «всегда напрямую» подменены:
вызовы со страницы складываются в журнал, который сценарий читает служебным методом
__smoke_features. Сеть, bin/, hosts, DNS и winws не трогаются, система не меняется."""

import argparse
import contextlib
import json
import os
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from smoke_autotune import run_script  # noqa: E402


def _providers():
    now = int(time.time())
    return [
        {"id": "flowseal-hosts", "name": "Flowseal (GitHub/Telegram/Discord)", "type": "static", "unblock": True,
         "builtin": True, "url": "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/main/.service/hosts",
         "auto": False, "available": True, "reason": None,
         "source": {"check": None, "updated_at": None, "copy": "shipped"}},
        {"id": "url-own1", "name": "Own source", "type": "static", "unblock": True, "builtin": False,
         "url": "https://example.com/own.hosts", "auto": False, "available": True, "reason": None,
         "source": {"check": {"fresh": False, "added": 3, "removed": 1, "count": 40, "checked_at": now - 3600},
                    "updated_at": now - 86400, "copy": "fresh"}},
        {"id": "dnsprov", "name": "Test DNS", "type": "dns", "unblock": True, "builtin": False,
         "servers": ["1.1.1.1"], "doh": "https://dns.example/dns-query"},
    ]


def _complaints(total_per_day):
    days = [{"date": f"2026-10-{7 + i:02d}", "count": count} for i, count in enumerate(total_per_day)]
    return {"total": sum(total_per_day), "days": days}


@contextlib.contextmanager
def stand(lang="ru", theme="dark"):
    with tempfile.TemporaryDirectory(prefix="chimera-features-ui-") as temporary:
        work = Path(temporary)
        os.environ.update(CHIMERA_DATA=str(work / "data"), CHIMERA_SMOKE="1", CHIMERA_LANG=lang)
        from modules import paths
        paths.migrate = lambda *args: None
        from modules import appconfig, domains, i18n
        i18n.set_lang(lang)
        appconfig.CONFIG_PATH = work / "config.json"
        appconfig.CONFIG_PATH.write_text(json.dumps({"auto_elevate": False, "lang": lang, "update_check": False,
                                                    "theme": theme}), encoding="utf-8")
        domains.LISTS_DIR = work / "lists"
        domains.LISTS_DIR.mkdir()
        for name in ("sample", "russia-direct", "russia-tld"):
            domains.save_raw(name, f"{name}.example\n")
        from modules.errors import ChimeraValueError
        from modules.proxy.manager import ProxyManager
        from modules.winws import filters, manager
        filters.IPSET_FILE, filters.IPSET_BACKUP = work / "ipset.txt", work / "ipset.backup"
        manager.USER_HOSTLIST_PATH, manager.USER_IPSET_PATH = work / "user-hosts.txt", work / "user-ips.txt"
        # чужой и свой sing-box на этой машине не трогаем
        ProxyManager._system_pids = staticmethod(lambda: [])
        ProxyManager._own_pids = lambda self: []
        from ui import api as api_mod
        from ui.backend_browser import _Handler, _Hub
        hub = _Hub()
        lock = threading.Lock()
        model = {
            "calls": [],
            "engine": "zapret2",
            "engines": {"zapret2": True, "zapret1": False},
            "custom": {
                "user-mine": {"name": "Mine", "desc": "Своя на winws1", "format": "zapret1",
                              "text": "--filter-tcp=443\n--dpi-desync=fake\n"},
                "user-w2": {"name": "Lua one", "desc": "", "format": "zapret2", "text": "--lua-init=@x.lua\n"},
            },
            "providers": _providers(),
            "updated": set(),
            "pending_id": 0,
            "source_id": 0,
        }

        def note(*call):
            with lock:
                model["calls"].append(list(call))

        def strategies():
            engine = model["engine"]
            rows = [{"id": sid, "name": name, "desc": f"{name} strategy", "format": engine, "custom": False, "runnable": True}
                    for sid, name in (("general", "General"), ("alt", "Alt"))]
            for sid, c in model["custom"].items():
                rows.append({"id": sid, "name": c["name"], "desc": c["desc"], "format": c["format"], "custom": True,
                             "runnable": not (engine == "zapret1" and c["format"] == "zapret2")})
            return rows

        def doc(sid):
            if sid in model["custom"]:
                c = model["custom"][sid]
                return {"id": sid, "name": c["name"], "desc": c["desc"], "format": c["format"], "custom": True,
                        "text": c["text"]}
            name = {"general": "General", "alt": "Alt"}[sid]
            return {"id": sid, "name": name, "desc": f"{name} strategy", "format": model["engine"], "custom": False,
                    "text": "--filter-tcp=443\n--dpi-desync=fake\n"}

        def provider(source_id):
            return next(p for p in model["providers"] if p["id"] == source_id)

        class FeaturesApi(api_mod.Api):
            # --- стратегии ---
            def winws_state(self):
                with lock:
                    return api_mod._ok({
                        "strategies": strategies(), "running": False, "external": False, "current": None,
                        "last_strategy": "general", "autostart": False, "lists": [], "all_lists": [], "windivert": None,
                        "version": None, "engine": model["engine"], "engines": dict(model["engines"]), "error": None,
                    })

            def winws_set_engine(self, engine):
                note("winws_set_engine", engine)
                with lock:
                    model["engine"] = engine
                return self.winws_state()

            def winws_strategy_get(self, strategy_id):
                note("winws_strategy_get", strategy_id)
                return api_mod._ok(doc(strategy_id))

            def winws_strategy_import(self, text):
                note("winws_strategy_import", text)
                return api_mod._ok({"format": "zapret1", "text": "--wf-tcp=443\n--dpi-desync=fake\n"})

            def winws_strategy_check(self, text, fmt, engine=None):
                note("winws_strategy_check", text, fmt, engine)
                engine = engine or model["engine"]
                if "bad-option" in text:
                    return api_mod._ok({"ok": False, "engine": engine, "message": "winws: unknown option bad-option",
                                        "translated": fmt != engine})
                return api_mod._ok({"ok": True, "engine": engine, "message": "winws: options OK", "translated": fmt != engine})

            def winws_strategy_save(self, strategy_id, name, desc, fmt, text):
                note("winws_strategy_save", strategy_id, name, desc, fmt, text)
                bad = next((ln for ln in text.splitlines() if ln.strip() and not ln.strip().startswith("--")), None)
                if bad is not None:
                    return api_mod._err(ChimeraValueError("err.winws.strategy_bad_line", p0=bad))
                with lock:
                    if strategy_id is None:
                        model["pending_id"] += 1
                        strategy_id = f"user-new{model['pending_id']}"
                    model["custom"][strategy_id] = {"name": name, "desc": desc, "format": fmt, "text": text}
                return api_mod._ok({**doc(strategy_id), "warning": "translation is not possible" if "warn" in text else None})

            def winws_strategy_delete(self, strategy_id):
                note("winws_strategy_delete", strategy_id)
                with lock:
                    model["custom"].pop(strategy_id, None)
                return self.winws_state()

            # --- источники hosts ---
            def hosts_overview(self):
                with lock:
                    return api_mod._ok({"providers": [dict(p) for p in model["providers"]], "lists": [],
                                        "state": self.hosts.state()})

            def hosts_ping_one(self, provider_id):
                return api_mod._ok({"ok": True, "ms": 1})

            def hosts_source_add(self, name, url):
                note("hosts_source_add", name, url)
                if not url.startswith("https://"):
                    return api_mod._err(ChimeraValueError("err.hosts.source_https_only"))
                with lock:
                    model["source_id"] += 1
                    new = {"id": f"url-new{model['source_id']}", "name": name, "type": "static", "unblock": True,
                           "builtin": False, "url": url, "auto": False, "available": True, "reason": None,
                           "source": {"check": {"fresh": True, "added": 0, "removed": 0, "count": 7,
                                                "checked_at": int(time.time())},
                                      "updated_at": int(time.time()), "copy": "fresh"}}
                    model["providers"].append(new)
                return api_mod._ok(dict(new))

            def hosts_source_check(self, source_id):
                note("hosts_source_check", source_id)
                with lock:
                    p = provider(source_id)
                    fresh = source_id == "url-own1"
                    p["source"] = {**p["source"], "check": {"fresh": fresh, "added": 0 if fresh else 2, "removed": 0,
                                                           "count": 40, "checked_at": int(time.time())}}
                    return api_mod._ok(dict(p))

            def hosts_source_update(self, source_id):
                note("hosts_source_update", source_id)
                with lock:
                    p = provider(source_id)
                    changed = source_id not in model["updated"]
                    model["updated"].add(source_id)
                    now = int(time.time())
                    p["source"] = {"check": {"fresh": True, "added": 0, "removed": 0, "count": 41, "checked_at": now},
                                   "updated_at": now, "copy": "fresh"}
                    return api_mod._ok({**p, "changed": changed, "applied": changed and source_id == "flowseal-hosts"})

            def hosts_source_set_auto(self, source_id, value):
                note("hosts_source_set_auto", source_id, value)
                with lock:
                    provider(source_id)["auto"] = bool(value)
                    return api_mod._ok(dict(provider(source_id)))

            def hosts_delete_provider(self, provider_id):
                note("hosts_delete_provider", provider_id)
                with lock:
                    model["providers"] = [p for p in model["providers"] if p["id"] != provider_id]
                return api_mod._ok(self.hosts.state())

            # --- проверка сайтов ---
            def chebur_status(self):
                return api_mod._ok({"version": "fixture"})

            def block_check_one(self, target):
                return api_mod._ok({"target": target, "status": "blocked" if target.startswith("dpi") else "ok",
                                    "ip": "203.0.113.5", "ms": 12, "reason": "TLS" if target.startswith("dpi") else None})

            def chebur_check_one(self, target):
                base = {"target": target, "status": "free", "blocked": False, "rkn_domain": None,
                        "subnets": [], "cdn": [], "complaints": None}
                if target == "dpi.example":
                    base["complaints"] = _complaints([0, 1, 0, 2, 5, 9, 12, 20, 18, 7, 3, 0, 1, 4])
                elif target == "reg.example":
                    base.update(status="blocked", blocked=True, rkn_domain=True,
                                complaints=_complaints([1, 1, 2, 0, 0, 1, 0, 0, 2, 1, 0, 0, 0, 1]))
                return api_mod._ok(base)

            # --- «всегда напрямую» ---
            def proxy_set_direct_lists(self, names):
                note("proxy_set_direct_lists", list(names))
                result = self.proxy.set_direct_lists(names)
                if "russia-tld" in names:
                    result = {**result, "apply_errors": [{"module": "hosts", "error": "Simulated apply failure"}]}
                return api_mod._ok(result)

            def dispatch(self, method, args_json):
                if method == "__smoke_features":
                    with lock:
                        return json.dumps({"ok": True, "data": {"calls": [list(c) for c in model["calls"]]}})
                allowed = {"hub_snapshot", "hub_watch", "hub_refresh", "winws_set_engine", "winws_strategy_get",
                           "winws_strategy_import", "winws_strategy_check", "winws_strategy_save",
                           "winws_strategy_delete", "hosts_source_add", "hosts_source_check", "hosts_source_update",
                           "hosts_source_set_auto", "hosts_delete_provider", "chebur_check_one", "block_check_one",
                           "proxy_set_direct_lists", "proxy_set_mode", "open_url"}
                if self.is_read(method) or method in allowed:
                    return super().dispatch(method, args_json)
                return json.dumps({"ok": False, "error": "Operation outside features check"})

        class QuietServer(ThreadingHTTPServer):
            def handle_error(self, request, address):
                pass

        api = FeaturesApi(push=hub.push, service_owned=True)
        server = QuietServer(("127.0.0.1", 0), _Handler)
        server.api, server.hub, server.token = api, hub, "features-test"
        server.web_dir, server.missing_next, server.daemon_threads = ROOT / "ui/web-next", False, True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{server.server_address[1]}/?t=features-test"
        finally:
            server.shutdown()
            server.server_close()
            api.shutdown()


def main(screenshot=None):
    with stand() as url:
        run_script(url, ROOT / "tools/smoke_features.js", screenshot)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--screenshot", type=Path)
    main(parser.parse_args().screenshot)
