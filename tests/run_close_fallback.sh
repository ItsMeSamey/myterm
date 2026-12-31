#!/bin/sh
# Use the existing qmake compile and link flags, with a separate test target.
set -eu
build=$(realpath "${1:?provide completed production qmake build directory}")
src=$(realpath "$(dirname "$0")/close_fallback.cpp")
test -s "$build/main.o"
if test -e /proc/thread-self/children; then
    echo "procfs child lists present; use the regular close-confirmation fixture"
    exit 0
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
make -C "$build" -f Makefile -f - PROBE="$src" OUT="$tmp" close-fallback <<'MAKE'
.PHONY: close-fallback
close-fallback:
	$(CXX) $(CXXFLAGS) $(INCPATH) -c "$(PROBE)" -o "$(OUT)/probe.o"
	$(LINK) $(LFLAGS) -o "$(OUT)/probe" "$(OUT)/probe.o" $(OBJECTS) $(OBJCOMP) $(LIBS)
MAKE
mkdir -m700 "$tmp/home" "$tmp/runtime"
cd "$tmp"
timeout 12s env -i PATH=/usr/bin LC_ALL=C.UTF-8 HOME="$tmp/home" XDG_RUNTIME_DIR="$tmp/runtime" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=$tmp/no-bus" QT_QPA_PLATFORM=offscreen \
    SHELL=/bin/sh "$tmp/probe" --shell /bin/sh
