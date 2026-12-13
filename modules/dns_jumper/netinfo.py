"""Network adapter snapshot for the current platform."""

import sys

if sys.platform == "win32":
    from .netinfo_windows import _format_speed as _format_speed
    from .netinfo_windows import _mac_str as _mac_str
    from .netinfo_windows import adapters
else:
    from .netinfo_linux import adapters

__all__ = ("adapters",)
