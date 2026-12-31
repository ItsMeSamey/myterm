#!/bin/sh
# The synthetic child never opens an interactive shell or a real clipboard.
set -eu
build=$(realpath "${1:?provide production qmake directory}")
src=$(realpath "$(dirname "$0")/pty_pressure.cpp")
test -s "$build/main.o"
tmp=$(realpath "$(mktemp -d)")
trap 'rm -rf "$tmp"' EXIT
make -s -C "$build" -f Makefile -f - PROBE="$src" OUT="$tmp" pressure <<'MAKE'
.PHONY: pressure
pressure:
	$(CXX) $(CXXFLAGS) $(INCPATH) -c "$(PROBE)" -o "$(OUT)/probe.o"
	$(LINK) $(LFLAGS) -Wl,--wrap=myterm_visit_images,--wrap=myterm_visit_images_at -o "$(OUT)/probe" "$(OUT)/probe.o" $(OBJECTS) $(OBJCOMP) $(LIBS)
MAKE
cd "$tmp"
mkdir -m700 home runtime
cat >producer <<'PY'
#!/usr/bin/python3 -I
import os, select, tty, time
tty.setraw(0)
def send(data):
    view=memoryview(data)
    while view:
        view=view[os.write(1,view):]
# Retain a real primary-screen Kitty image during text-only TUI output.
send(b'\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,q=2;/wAA/w==\x1b\\')
send(b'\x1b[?1004h\x1b[?1049h')
# Readiness follows an actual terminal response, after focus mode is live.
send(b'\x1b[5n')
buf=b''
while b'\x1b[0n' not in buf:
    buf+=os.read(0,4096)
open('ready','x').close()
data=buf.split(b'\x1b[0n',1)[1]
frame=b'\x1b[?2026h\x1b[H'+(b'\x1b[32m'+b'X'*70+b'\r\n')*24+b'\x1b[?2026l'
end=time.monotonic()+14
n=0
while data.count(b'x')<128:
    assert time.monotonic()<end
    # Change one row on every batch. The rest is stable background.
    send(frame*3 + b'\x1b[H%08d' % n)
    if n%16==0:
        send(b'\x1b]52;c;YQ==\x07\x1b]52;c;YWJj\x07'*8)
    n+=1
    if select.select([0],[],[],0)[0]:
        data+=os.read(0,4096)
# The first native window activation can precede or follow the DSR.
data=data.removeprefix(b'\x1b[I')
if data!=(b"\x1b[O\x1b[Ixxxx")*32:
    open("failed","x").close()
    raise SystemExit(1)
# Offscreen clipboard is isolated. Read queries must not echo its value.
send(b'\x1b[?1004l\x1b]52;c;dmlzaWJsZQ==\x07')
while not os.path.exists('entered'):
    assert time.monotonic()<end
    time.sleep(.001)
send(frame*32+b'\x1b[?2004h\x1b]52;c;aGlkZGVu\x07\x1b]52;c;?\x07')
expected=b'\x1b[200~'+b'p'*(48*1024)+b'\n\t\xc3\xa9 [201~\x1b[201~z'
reply=bytearray()
while len(reply)<len(expected) and not reply.endswith(b'z'):
    reply.extend(os.read(0,4096))
if reply!=expected:
    open('failed','x').close()
    raise SystemExit(1)
# Return to primary, place an opaque red pixel on the top row and
# scroll exactly seven lines beyond it regardless of current geometry.
send(b'\x1b[?1049l\x1b[3J\x1b[2J\x1b[H\x1b_Ga=d,d=A,q=2;\x1b\\'
     b'\x1b_Ga=T,t=d,f=32,s=1,v=1,i=43,c=1,r=1,C=1,q=2;/wAA/w==\x1b\\'
     b'\x1b[999;1H'+b'\r\n'*7+b'COMPLETE\x1b]52;c;c2Nyb2xs\x07')
open('done','x').close()
if os.read(0,1)!=b'q':
    open('failed','x').close()
    raise SystemExit(1)
# An interrupted synchronized frame must become visible even if the
# application stops producing output altogether.
send(b'\x1b[?2026h\x1b[H\x1b[48;2;1;230;4m    ')
os.read(0,1)
PY
chmod 700 producer
timeout 20s env -i PATH=/usr/bin LC_ALL=C.UTF-8 HOME="$tmp/home" XDG_RUNTIME_DIR="$tmp/runtime" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=$tmp/no-bus" QT_QPA_PLATFORM=offscreen \
    SHELL="$tmp/producer" "$tmp/probe" --shell "$tmp/producer" --cwd "$tmp"
test -f done
