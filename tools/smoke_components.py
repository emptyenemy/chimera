"""Check the Settings -> Updates "Components" card against a simulated components backend.

Настоящий Api, но components_state/check/install подменены: три компонента (с обновлением,
отсутствующий и своя сборка), загрузка держится на воротах, чтобы увидеть прогресс. Сеть и
bin/ не трогаются, система не меняется."""

import argparse
import contextlib
import json
import os
import sys
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from smoke_autotune import run_script  # noqa: E402


def _items():
    base = {"repo": "https://github.com/example/repo", "busy": False, "progress": None, "error": None}
    return {
        "winws": {**base, "name": "winws", "title": "winws2 (zapret2)", "present": True, "version": "v1.0.5.1",
                  "source": "pinned", "pinned": "v1.0.5.2", "latest": "v1.0.6", "update": True},
        "singbox": {**base, "name": "singbox", "title": "sing-box", "present": False, "version": None,
                    "source": None, "pinned": "v1.14.3", "latest": None, "update": False},
        "tgproxy": {**base, "name": "tgproxy", "title": "tg-ws-proxy", "present": True, "version": "v1.11.2",
                    "source": "manual", "pinned": "v1.11.2", "latest": None, "update": False},
    }


@contextlib.contextmanager
def stand(lang="ru", theme="dark"):
    with tempfile.TemporaryDirectory(prefix="chimera-components-ui-") as temporary:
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
        from ui import api as api_mod
        from ui.backend_browser import _Handler, _Hub
        hub = _Hub()
        gate = threading.Event()
        gate.set()
        lock = threading.Lock()
        model = {"items": _items(), "checked_at": None, "calls": [], "opened": []}

        class ComponentsApi(api_mod.Api):
            def components_state(self):
                with lock:
                    return api_mod._ok({"items": [dict(i) for i in model["items"].values()],
                                        "checked_at": model["checked_at"]})

            def components_check(self, name=None):
                with lock:
                    model["calls"].append(["check", name])
                    model["checked_at"] = 1700000000
                    model["items"]["singbox"]["latest"] = "v1.14.3"
                    result = {"items": [dict(i) for i in model["items"].values()], "checked_at": model["checked_at"]}
                    result["items"][2]["check_error"] = "offline"
                return api_mod._ok(result)

            def components_install(self, name, version="pinned"):
                with lock:
                    model["calls"].append(["install", name, version])
                    item = model["items"][name]
                    item["busy"], item["progress"] = True, {"done": 50, "total": 100}
                self.hub.poke("components")
                gate.wait(30)
                with lock:
                    item["busy"], item["progress"], item["present"] = False, None, True
                    item["version"] = item["latest"] if version == "latest" else item["pinned"]
                    item["source"] = "pinned" if version != "latest" else "upstream"
                    item["update"] = False
                    result = dict(item, restart_required=True, restarted=name == "winws")
                self.hub.poke("components")
                return api_mod._ok(result)

            def dispatch(self, method, args_json):
                if method == "__smoke_components":
                    action = json.loads(args_json)[0]
                    if action == "hold":
                        gate.clear()
                    elif action == "release":
                        gate.set()
                    with lock:
                        return json.dumps({"ok": True, "data": {"calls": model["calls"], "opened": model["opened"]}})
                if method == "open_url":
                    model["opened"].append(json.loads(args_json)[0])
                    return json.dumps({"ok": True, "data": None})
                allowed = {"hub_snapshot", "hub_watch", "hub_refresh", "components_check", "components_install"}
                if self.is_read(method) or method in allowed:
                    return super().dispatch(method, args_json)
                return json.dumps({"ok": False, "error": "Operation outside components check"})

        class QuietServer(ThreadingHTTPServer):
            def handle_error(self, request, address):
                pass

        api = ComponentsApi(push=hub.push, service_owned=True)
        server = QuietServer(("127.0.0.1", 0), _Handler)
        server.api, server.hub, server.token = api, hub, "components-test"
        server.web_dir, server.missing_next, server.daemon_threads = ROOT / "ui/web-next", False, True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{server.server_address[1]}/?t=components-test"
        finally:
            gate.set()
            server.shutdown()
            server.server_close()
            api.shutdown()


def main(screenshot=None):
    with stand() as url:
        run_script(url, ROOT / "tools/smoke_components.js", screenshot)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--screenshot", type=Path)
    main(parser.parse_args().screenshot)
