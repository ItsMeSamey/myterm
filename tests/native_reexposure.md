# Optional native terminal re-exposure qualification

The ordinary release executable is tested against an independently supplied
native MyWM/Weston isolation harness. Never point these tests at a running
desktop or terminal. Use a fresh empty mode-0700 fixture directory and the
trusted synthetic Desktop adapter that provides native_myfm_dnd.py and
private_document_portal.py. Supply synthetic passwd/group/nsswitch/machine-id
files, a headless Weston prefix, and independently verified binary hashes.

The ordinary mode exercises actual focused PTY input during complete
synchronized output bursts, then a final update with no further output,
title, BEL, clipboard, exit or input until native commit and unique
screenshot pixels are verified. The optional pressure mode admits one
synthetic CPU consumer only inside an outer one-CPU cgroup.

Timeout mode is controlled fault injection, not a compositor benchmark. It
waits for an actual pending Wayland callback, verifies the newly launched
private MyWM process and pauses only its pidfd. A watchdog and finally
resume that same process. At the stock Qt exposure timeout it writes a
synthetic marker and verifies ordinary pixels on recovery. A no-output
diagnostic key may run only after recording failure; it cannot change a
failed acceptance test to a pass.

The optional observer is test-only, never installed or used by a normal
launch. Build against the same stock Qt 6.12.1 installation:

    c++ -std=c++17 -O1 -fPIC -shared tests/qt_event_observer.cpp \
      -o qt-event-observer.so $(pkg-config --cflags --libs Qt6Gui Qt6Core) \
      -I"$(qmake6 -query QT_INSTALL_HEADERS)/QtGui/6.12.1/QtGui" \
      -I"$(qmake6 -query QT_INSTALL_HEADERS)/QtGui/6.12.1" -ldl

The runner accepts the observer only in timeout mode and verifies its
SHA256. It forwards original Qt calls and records event types,
pending/exposure flags, FD operation sizes/results and monotonic times. It
does not inspect PTY payload or change Qt or terminal code. Its preload is
removed before the synthetic child is spawned.

Run:

    tests/run_native_reexposure.sh MODE APP APP_SHA WM WM_SHA WESTON_PREFIX \
      HARNESS_DIR SYNTHETIC_ETC WORK [--pressure] [--observer SO SHA]

Use a bounded outer systemd scope for CPU/RAM when available (for example,
CPUQuota=100% and a practical memory limit). The runner itself requires
independent PID, mount and network namespaces and no GPU device access.
