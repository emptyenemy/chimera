"""Apply the GUI-only entry point in a disposable Actions build tree."""
from pathlib import Path


def replace(path: str, original: str, replacement: str) -> None:
    target = Path(path)
    text = target.read_text(encoding="utf-8")
    if text.count(original) != 1:
        raise SystemExit(f"Unexpected packaging input: {path}")
    target.write_text(text.replace(original, replacement), encoding="utf-8")


# The public CLI and TUI are still exercised in the unmodified source tests.
replace("src/main.rs", "fn main()", '#![cfg_attr(windows, windows_subsystem = "windows")]\n\nfn main()')
replace("src/main.rs", "chimera::cli::run_process()", "chimera::cli::run_gui()")
replace("src/cli.rs", "mod usage;", 'mod usage;\ninclude!("../.github/gui/entry.rs");')
replace("src/lib.rs", '            "tui" => tui::run(self, &argv),\n', "")

# A signed .app has no lists command. Check its resources and signature directly.
replace("tools/package_macos.sh", '''HOME="$stage/test-home" "$contents/MacOS/chimera" lists validate --json >"$stage/check.json"
test -f "$stage/test-home/Library/Application Support/Chimera/assets/zapret-mac/general.txt"''',
        '''test -s "$resources/assets/zapret-mac/general.txt"''')
