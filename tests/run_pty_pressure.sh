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
	$(LINK) $(LFLAGS) -Wl,--wrap=myterm_visit_images,--wrap=myterm_visit_images_at,--wrap=ghostty_kitty_graphics_image -o "$(OUT)/probe" "$(OUT)/probe.o" $(OBJECTS) $(OBJCOMP) $(LIBS)
MAKE
cd "$tmp"
runs=single
case ${2:-single} in
    single|multi|large) ;;
    cache-pair) runs="fresh reused" ;;
    *) exit 2 ;;
esac
cat >producer <<'PY'
#!/usr/bin/python3 -I
import os, select, tty, time
tty.setraw(0)
# Require a real frontend paint and keyboard input before any output.
open('waiting','x').close()
assert os.read(0,1)==b'e'
def send(data):
    view=memoryview(data)
    while view:
        view=view[os.write(1,view):]
# Retain a real primary-screen Kitty image during text-only TUI output.
send(b'\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,q=2;/wAA/w==\x1b\\')
send(b'\x1b[?1004h\x1b[?1049h')
# Readiness follows an actual terminal response, after focus mode is live.
send(b'\x1b[H\x1b[48;2;14;56;96m\x1b[38;2;255;255;255mREADY\x1b[0m\x1b[5n')
buf=b''
while b'\x1b[0n' not in buf:
    buf+=os.read(0,4096)
open('ready','x').close()
data=buf.split(b'\x1b[0n',1)[1]
frame=b'\x1b[?2026h\x1b[H'+(b'\x1b[32m'+b'X'*70+b'\r\n')*24+b'\x1b[?2026l'
end=time.monotonic()+14
n=0
# Hold the first useful frame until the native driver sees its pixels.
while b'x' not in data:
    data+=os.read(0,4096)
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
# Keep the reader stalled after the first input until a further burst
# and the terminal status request have been processed behind the paste.
while not os.path.exists('queued'):
    assert time.monotonic()<end
    time.sleep(.001)
assert select.select([0],[],[],5)[0]
send(frame*512+b'\x1b[5n')
expected+=b'\x1b[0n'
reply=bytearray()
while len(reply)<len(expected):
    reply.extend(os.read(0,4096))
if reply.startswith(b'STALE'):
    open('stale','x').close()
    raise SystemExit(1)
if reply!=expected:
    open('failed','x').close()
    raise SystemExit(1)
# Return to primary, place an opaque red pixel on the top row and
# scroll exactly seven lines beyond it regardless of current geometry.
send(b'\x1b[?1049l\x1b[3J\x1b[2J\x1b[H\x1b_Ga=d,d=A,q=2;\x1b\\')
if os.path.exists('large'):
    import base64
    payload=base64.b64encode(b'\xff\0\0\xff'*(65*64))
    header=b'a=T,t=d,f=32,s=65,v=64,i=43,c=1,r=1,C=1,q=2,'
    for start in range(0,len(payload),4096):
        flag=b'1' if start+4096<len(payload) else b'0'
        send(b'\x1b_G'+header+b'm='+flag+b';'+payload[start:start+4096]+b'\x1b\\')
        header=b''
else:
    send(b'\x1b_Ga=T,t=d,f=32,s=1,v=1,i=43,c=1,r=1,C=1,q=2;/wAA/w==\x1b\\')
    if os.path.exists('multi'):
        for i in range(1,257):
            send(b'\x1b[1;%dH\x1b_Ga=p,i=43,p=%d,c=1,r=1,C=1,q=2;\x1b\\' % (5+i%40,i))
        send(b'\x1b[1;3H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=44,c=1,r=1,C=1,q=2;AAD//w==\x1b\\')
send(b'\x1b[999;1H'+b'\r\n'*7+b'COMPLETE\x1b]52;c;c2Nyb2xs\x07')
open('done','x').close()
for n in range(20):
    if os.read(0,1)!=b'q':
        raise SystemExit(1)
    send(b'\x1b[H\x1b[48;2;90;40;%dm    ' % (100+n))
if os.read(0,1)!=b'q':
    open('failed','x').close()
    raise SystemExit(1)
# An interrupted synchronized frame must become visible even if the
# application stops producing output altogether.
send(b'\x1b[?2026h\x1b[H\x1b[48;2;1;230;4m    ')
os.read(0,1)
PY
chmod 700 producer
for run in $runs; do
    mkdir -m700 "$tmp/$run"
    cd "$tmp/$run"
    mkdir -m700 home runtime
    case ${2:-single} in multi|large) touch "$2" ;; esac
    echo "PTY startup $run"
    timeout 20s env -i PATH=/usr/bin LC_ALL=C.UTF-8 HOME="$PWD/home" XDG_RUNTIME_DIR="$PWD/runtime" \
        XDG_CACHE_HOME="$tmp/cache" DBUS_SESSION_BUS_ADDRESS="unix:path=$tmp/no-bus" QT_QPA_PLATFORM=offscreen QT_SCALE_FACTOR="${QT_SCALE_FACTOR:-1}" \
        SHELL="$tmp/producer" "$tmp/probe" --shell "$tmp/producer" --cwd "$PWD"
    test -f done
done
