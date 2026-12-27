#!/usr/bin/python3
"""Run the actual native notification policy, owner and spoof fixtures privately."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

app = Path(sys.argv[1]).resolve(strict=True)
with tempfile.TemporaryDirectory(prefix="myterm-notifications-") as tmp:
    root = Path(tmp)
    env = os.environ.copy()
    for name in ("DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
                 "DBUS_SYSTEM_BUS_ADDRESS", "QT_QPA_PLATFORMTHEME", "MYTERM_DESKTOP_THEME"):
        env.pop(name, None)
    for name, relative in (("HOME", "home"), ("TMPDIR", "tmp"),
                           ("XDG_RUNTIME_DIR", "runtime"), ("XDG_CONFIG_HOME", "config"),
                           ("XDG_CACHE_HOME", "cache"), ("XDG_DATA_HOME", "data"),
                           ("XDG_STATE_HOME", "state"), ("XDG_CONFIG_DIRS", "config")):
        directory = root / relative
        directory.mkdir(mode=0o700, exist_ok=True)
        env[name] = str(directory)
    env.update(QT_QPA_PLATFORM="offscreen", MYTERM_PRIVATE_TEST_BUS="1", SHELL="/bin/sh",
               DBUS_SYSTEM_BUS_ADDRESS="unix:path=" + str(root / "no-system-bus"))
    subprocess.run(["dbus-run-session", "--", str(app), "--self-test-notifications",
                    "--size", "900x400", "--panes", "1"], env=env, timeout=40, check=True)
