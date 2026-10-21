"""Фон без окна для варианта cli: модули, автозапуски и канал управления.

То же, что окно в трее, только без окна и значка: `chimera start` и автозапуск с Windows
(--tray) поднимают этот процесс, команды `chimera …` и TUI говорят с ним по каналу
управления (modules/control.py), `chimera stop` его гасит.
"""

import threading

from ui.api import Api


def run():
    from modules import control, instance

    api = Api()
    stop = threading.Event()
    api.request_quit = stop.set
    listener = None
    try:
        control.start_for(api)
        # повторный запуск exe без окна показать нечего: он просто выходит (main.py)
        listener = instance.listen(lambda: None)
        while not stop.wait(0.5):
            pass
    except KeyboardInterrupt:
        pass
    finally:
        if listener:
            listener.close()
        api.shutdown()
        control.stop_current()
