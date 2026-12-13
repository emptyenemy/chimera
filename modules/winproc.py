"""Process inspection shared by Windows and Linux backends."""

import sys

if sys.platform == "win32":
    from .winproc_windows import image_path, pids_by_name, service_status, user_apps
else:
    from .proc_linux import image_path, pids_by_name, service_status, user_apps

__all__ = ("image_path", "pids_by_name", "service_status", "user_apps")
