#!/bin/bash
# Verify structural release/QA separation without launching either program.
set -euo pipefail
if (( $# != 1 && $# != 2 )); then
    echo "Usage: $0 product-myterm [uninstalled-myterm-qa]" >&2
    exit 2
fi
test -x "$1"
if (( $# == 2 )); then
    test -x "$2"
    test ! "$2" -ef "$1"
fi
# QStringLiteral may store fixture names as UTF-16 rather than ASCII.
python3 - "$@" <<'PY'
from pathlib import Path
import sys
def contains(data, marker):
    return any(marker.encode(codec) in data for codec in ("utf-8", "utf-16-le", "utf-16-be"))

product = Path(sys.argv[1]).read_bytes()
markers = ("protocol-test", "self-test", "damage-test", "theme-test",
    "retire-test", "file-drop-test", "close-confirmation-test", "selection-bench",
    "MYTERM_PRIVATE_TEST_BUS", "MYTERM_PRIVATE_CLOSE_TEST", "MYTERM_PRIVATE_DROP_TEST",
    "MYTERM_TEST_FRAME_RETIRE_ONLY", "MYTERM_TEST_EXITED_PANE_ONLY",
    "MYTERM_TEST_OVERVIEW_RETENTION_ONLY", "MYTERM_TEST_SCROLL_THUMB_ONLY",
    "MYTERM_TEST_CURSOR_COLOR_ONLY", "MYTERM_TEST_TEXT_SCRATCH_ONLY", "MYTERM_TEXT_SCRATCH_REUSE",
    "MYTERM_NATIVE_FILE_DROP", "MYTERM_EXPECT_ICON_THEME",
    "MYTERM_PRIVATE_ICON_CONFIG", "MYTERM_CHECK_DROP_SELECTION", "MYTERM_MOUSE_READY",
    "MYTERM_UI_PASS", "MYTERM_SELECTION_READY", "pure black and white defaults",
    "ANSI/truecolor and background", "myterm_protocol_test")
for marker in markers:
    if contains(product, marker):
        raise SystemExit(f"MyTerm production executable contains QA fixture marker: {marker}")
# The gallery is a documented ordinary user-facing CLI; keep it.
for marker in ("--emit-test", "MyTerm live protocol gallery"):
    if not contains(product, marker):
        raise SystemExit(f"MyTerm production gallery marker missing: {marker}")
if len(sys.argv) == 3:
    qa = Path(sys.argv[2]).read_bytes()
    for marker in ("self-test", "MYTERM_PRIVATE_TEST_BUS", "MYTERM_TEST_FRAME_RETIRE_ONLY",
                   "MYTERM_TEST_TEXT_SCRATCH_ONLY", "MYTERM_TEXT_SCRATCH_REUSE"):
        if not contains(qa, marker):
            raise SystemExit(f"MyTerm QA fixture marker missing: {marker}")
PY
printf 'MyTerm release/QA fixture separation passed\n'
