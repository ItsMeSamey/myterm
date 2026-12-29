#!/usr/bin/env python3
"""Ordinary MyTerm input/render proof: no target-phase protocol mailboxes or later output."""
import argparse, hashlib, json, os, pathlib, re, signal, subprocess, sys, threading, time
sys.path.insert(0, '/source/harness')
from native_myfm_dnd import Desktop, wait
p=argparse.ArgumentParser()
p.add_argument('--root', type=pathlib.Path, required=True)
for name in ('app','wm','weston'):
    p.add_argument('--'+name, type=pathlib.Path, required=True)
for name in ('pid','mnt','net'):
    p.add_argument('--parent-'+name, required=True)
p.add_argument('--pressure', action='store_true')
a=p.parse_args(); root=a.root
assert root.resolve()==root and not any(root.iterdir())
for name in ('pid','mnt','net'):
    assert os.readlink('/proc/self/ns/'+name)!=getattr(a,'parent_'+name)
assert not any(pathlib.Path(x).exists() for x in ('/dev/dri','/dev/nvidiactl','/dev/snd','/dev/bus/usb','/dev/fuse'))
assert re.search(r'^CapEff:\s+0+$',pathlib.Path('/proc/self/status').read_text(),re.M)
d=Desktop(root,a.wm,str(a.weston),a.parent_pid,a.parent_mnt,use_portal=False)
base=root/'client';base.mkdir(mode=0o700)
colors=(((17,207,93),(43,193,211)),((201,39,177),(211,131,27)),((47,119,225),(131,67,203)))
burn=None
try:
    env=dict(d.env,WAYLAND_DEBUG='client',XDG_CURRENT_DESKTOP='MyWM',
             QT_LOGGING_RULES='qt.qpa.wayland.debug=true;qt.qpa.wayland.backingstore.debug=true;qt.qpa.backingstore.debug=true',
             QT_MESSAGE_PATTERN='%{time process} %{category}: %{message}',
             LD_PRELOAD='/inputs/trace.so')
    for k,name in (('HOME','home'),('XDG_CONFIG_HOME','config'),('XDG_DATA_HOME','data'),
                   ('XDG_CACHE_HOME','cache'),('XDG_STATE_HOME','state'),('TMPDIR','tmp')):
        path=base/name;path.mkdir(mode=0o700);env[k]=str(path)
    shell=base/'shell'
    shell.write_text(r'''#!/usr/bin/python3
import json,os,threading,time,tty
base='/fixture/client'
colors=(((17,207,93),(43,193,211)),((201,39,177),(211,131,27)),((47,119,225),(131,67,203)))
lock=threading.Lock()
def row(kind,n,**extra):
    with open(base+'/receipt','a') as f:
        f.write(json.dumps(dict(kind=kind,n=n,t=time.monotonic_ns(),**extra))+'\n')
def output(b):
    with lock:
        while b:
            count=os.write(1,b);b=b[count:]
def read_key(want,n=None,phase=None):
    while True:
        b=os.read(0,1)
        if phase and b==b'x':
            # Diagnostic-only key: record privately, never feed a PTY byte
            # back, change title, or cause child exit.
            row('diagnostic_key',n,phase=phase)
            continue
        if b!=want:raise RuntimeError('fixture received unexpected byte')
        return
def frame(i):
    return b'\x1b[?2026h'+b''.join(f'\x1b[{y};1H'.encode()+bytes([65+(i+y)%26])*72 for y in range(8,28))+b'\x1b[?2026l'
def swatch(c):
    r,g,b=c
    return b'\x1b[?2026h'+b''.join(f'\x1b[{y};5H\x1b[48;2;{r};{g};{b}m'.encode()+b' '*34+b'\x1b[0m' for y in range(2,7))+b'\x1b[?2026l'
tty.setcbreak(0)
# Only startup changes the title. No target-phase OSC/BEL/selection, no cursor
# blink, and no final child-exit mailbox until the driver has verified pixels.
output(b'\x1b[2J\x1b[H\x1b[?25l\x1b]0;OwnedNoMailboxReady\x07')
row('ready',0)
for n,(first,last) in enumerate(colors[:1],1):
    read_key(b's');active=threading.Event();key_seen=threading.Event();done=threading.Event()
    def storm():
        # Concatenate complete synchronized frames in one write. This
        # crosses the core's 16KiB read chunks without assuming exact boundaries.
        for i in range(180):
            block=b''.join(frame(16*i+j) for j in range(12))
            assert len(block)>16384
            output(block)
            if i==0:active.set();row('storm',n)
            if key_seen.is_set() and i>=32:break
            time.sleep(.001)
        done.set()
    t=threading.Thread(target=storm);t.start()
    if not active.wait(3):raise RuntimeError('owned storm failed to start')
    read_key(b'a');row('input',n,active=not done.is_set());key_seen.set()
    output(swatch(first));row('active_swatch',n)
    t.join(3)
    if t.is_alive():raise RuntimeError('owned output worker failed to retire')
    row('storm_done',n)
    # Nothing else feeds the PTY while the driver checks the earlier frame.
    # The last swatch has the harder contract: no output follows until the
    # driver sees its actual pixels and acknowledges it.
    read_key(b'g',n,'active');row('quiet_input',n)
    # Produce ordinary frames until the driver confirms an actual pending
    # callback and stops ONLY its own private WM. The final swatch follows
    # a private fixture gate, no terminal input or mailbox required.
    gate=base+'/emit-final'
    for i in range(800):
        if os.path.exists(gate):break
        output(frame(777+i))
        if i==0:row('prime',n)
        time.sleep(.002)
    if not os.path.exists(gate):raise RuntimeError('owned final gate not admitted')
    output(swatch(last));row('quiet_swatch',n)
    read_key(b'v',n,'final-no-mailbox');row('pixel_seen',n)
row('exit',0)
''')
    # Construct child script text with raw embedded literals, not fixture
    # data from an actual terminal. Verify parser without running it.
    compile(shell.read_text(),str(shell),'exec')
    shell.chmod(0o700)
    wire=root/'term.log'
    def log():return wire.read_text(errors='replace')
    def rec(kind,n):
        try:
            for line in (base/'receipt').read_text().splitlines():
                item=json.loads(line)
                if item['kind']==kind and item['n']==n:return item
        except (FileNotFoundError,json.JSONDecodeError):pass
        return None
    def key(code):
        d.ipc('key',code=code,pressed=True)
        try:time.sleep(.025)
        finally:d.ipc('key',code=code,pressed=False)
    def capture():
        ident=d.ipc('screenshot')['capture_id']
        raw=wait(lambda:d.ipc('screenshot_result',capture_id=ident).get('path'),'actual private screenshot',4)
        path=pathlib.Path(raw).resolve(strict=True)
        assert path.is_relative_to(root) and path.is_file()
        digest=hashlib.sha256(path.read_bytes()).hexdigest()
        out=subprocess.check_output(['/usr/bin/ffmpeg','-v','error','-threads','1','-filter_threads','1','-i',str(path),
          '-frames:v','1','-f','rawvideo','-pix_fmt','rgb24','-'],timeout=5)
        path.unlink();return out,digest
    def next_commit(offset):
        tail=log()[offset:]
        # Exact same-surface attachment followed by commit; initial title
        # cannot establish proof, and a callback from another surface is not
        # silently accepted as the target commit.
        for attach in re.finditer(r'wl_surface#(\d+)\.attach\(wl_buffer#',tail):
            end=attach.end()
            commit=re.search(r'wl_surface#'+attach.group(1)+r'\.commit\(',tail[end:])
            if commit:
                return offset+end+commit.end()
        return None
    class NoMarker(AssertionError):
        def __init__(self,phase,n,best,attempts):
            self.commits=attempts;self.best=best
            super().__init__(f'{phase} {n}: no exact target pixels; matching={best}, commits={attempts}')
    def visible_marker(offset,color,phase,n):
        # Never request a screenshot before at least one actual new native
        # terminal buffer commit. If that commit was older damage, a later
        # one must follow before we sample again; no extra keys or clipboard.
        end=time.monotonic()+5.0
        attempts=0;submitted=None;best=0
        while time.monotonic()<end:
            commit=next_commit(offset)
            if not commit:
                time.sleep(.01);continue
            if submitted is None:submitted=time.monotonic_ns()
            offset=commit;attempts+=1
            pixels,digest=capture();needle=bytes(color)
            count=sum(pixels[i:i+3]==needle for i in range(0,len(pixels),3))
            best=max(best,count)
            if count>500:
                return dict(phase=phase,round=n,attempts=attempts,pixels=count,sha256=digest,
                            submit_observed_ns=submitted,pixel_observed_ns=time.monotonic_ns())
        raise NoMarker(phase,n,best,attempts)
    def pending_frame_callbacks(text):
        pending={}
        for line in text.splitlines():
            m=re.search(r'wl_surface#(\d+)\.frame\(new id wl_callback#(\d+)\)',line)
            if m:pending[m.group(2)]=m.group(1)
            done=re.search(r'wl_callback#(\d+)\.done\(',line)
            if done:pending.pop(done.group(1),None)
        return pending
    def check_or_diagnose(offset,color,phase,n):
        try:return visible_marker(offset,color,phase,n)
        except NoMarker as failure:
            # A later extra key is never admissible to the normal acceptance
            # result. Record failure first, then test whether the retained
            # model can be presented by a synthetic no-output key alone.
            print(json.dumps(dict(phase=phase,round=n,normal_failure=str(failure),
                commits=failure.commits,pending_callbacks=pending_frame_callbacks(log()),
                monotonic_ns=time.monotonic_ns())),flush=True)
            if phase=='active':
                wait(lambda:rec('storm_done',n),'owned output fully retired before diagnostic')
            diagnostic_offset=len(log())
            key(45)
            ack=wait(lambda:rec('diagnostic_key',n),'exact diagnostic no-output key')
            assert ack['phase']==phase
            try:
                result=visible_marker(diagnostic_offset,color,'diagnostic-no-output-key',n)
                print(json.dumps(dict(result,normal_failed=True,diagnostic_ack=ack['t'])),flush=True)
            except NoMarker as no_rescue:
                print(json.dumps(dict(phase='diagnostic-no-output-key',round=n,normal_failed=True,
                    diagnostic_ack=ack['t'],rescue_failed=str(no_rescue))),flush=True)
            raise failure
    old=set(d.windows())
    d.launch([str(a.app),'--shell',str(shell),'--cwd',str(base),'--size','900x600'],env,'term')
    ident=wait(lambda:next(iter(set(d.windows())-old),None),'actual private terminal mapped')
    wait(lambda:rec('ready',0) and re.search(r'wl_keyboard#\d+\.enter\(',log()) and
         re.search(r'wl_surface#\d+\.attach\(wl_buffer#',log()),'real ready frame/focus')
    d.ipc('focus',id=ident)
    print(json.dumps(dict(initial_pending_callbacks=pending_frame_callbacks(log()))),flush=True)
    if a.pressure:
        # One owned synthetic CPU consumer in outer CPU-capped scope;
        # timeout and explicit reap prevent detached background work.
        burn=subprocess.Popen(['/usr/bin/python3','-c','import time; deadline=time.monotonic()+45; x=1\nwhile time.monotonic()<deadline:x=(x*1664525+1013904223)&0xffffffff'],
                              stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    for n,(first,last) in enumerate(colors[:1],1):
        key(31)
        wait(lambda n=n:rec('storm',n),'owned output actively running')
        overlap_until=time.monotonic()+.30;pending={}
        while time.monotonic()<overlap_until:
            pending=pending_frame_callbacks(log())
            if pending:break
            time.sleep(.004)
        print(json.dumps(dict(round=n,pre_key_pending_callbacks=pending,
                              key_dispatch_monotonic_ns=time.monotonic_ns())),flush=True)
        before=len(log());key(30)
        got=wait(lambda n=n:rec('input',n),'exact focused PTY key')
        assert got['active'],'input did not overlap controlled high output'
        sw=wait(lambda n=n:rec('active_swatch',n),'ordinary active swatch accepted')
        result=check_or_diagnose(before,first,'active',n)
        result['active']=True;result['pressure']=a.pressure
        result['key_to_pixels_ms']=round((result['pixel_observed_ns']-got['t'])/1e6,2)
        print(json.dumps(result),flush=True)
        wait(lambda n=n:rec('storm_done',n),'owned output fully stopped')
        # Unique distinct final swatch; no background stream, title, exit
        # or subsequent key can mask a lost final rendering readiness edge.
        before=len(log());key(34)
        got=wait(lambda n=n:rec('quiet_input',n),'exact quiet PTY key')
        wait(lambda n=n:rec('prime',n),'actual ordinary priming output')
        # Desktop owns weston, then MyWM, then terminal. Verify the exact
        # private child identity before using a kernel pidfd for signaling.
        wm_proc=d.procs[1]
        assert wm_proc.poll() is None
        proc=pathlib.Path('/proc')/str(wm_proc.pid)
        assert os.readlink(proc/'exe')==str(a.wm)
        assert proc.stat().st_uid==os.getuid()
        pidfd=os.pidfd_open(wm_proc.pid,0)
        assert wm_proc.poll() is None and os.readlink(proc/'exe')==str(a.wm)
        def proc_state():
            return (proc/'stat').read_text().rsplit(')',1)[-1].split()[0]
        pending={}
        until=time.monotonic()+1.5
        while time.monotonic()<until:
            pending=pending_frame_callbacks(log())
            if pending:break
            time.sleep(.003)
        assert pending, 'fault injection precondition: no exact outstanding callback'
        paused_at=time.monotonic_ns();wire_before_stop=len(log())
        stopped=threading.Event()
        watchdog_fired=threading.Event()
        def watchdog():
            watchdog_fired.set()
            if stopped.is_set():
                try:signal.pidfd_send_signal(pidfd,signal.SIGCONT)
                except ProcessLookupError:pass
        timer=threading.Timer(1.0,watchdog);timer.start()
        timed_out=False
        try:
            signal.pidfd_send_signal(pidfd,signal.SIGSTOP);stopped.set()
            end=time.monotonic()+.10
            while proc_state()!='T' and time.monotonic()<end:time.sleep(.003)
            assert proc_state()=='T', 'owned WM stop not observed'
            # The native callback must genuinely remain pending after stop.
            still=pending_frame_callbacks(log())
            assert set(pending).intersection(still), 'callback already delivered before owned stop'
            print(json.dumps(dict(injection='owned-wm-scheduling-pause',pending_before=pending,
                still_pending=still,stop_monotonic_ns=paused_at)),flush=True)
            end=time.monotonic()+.55
            while time.monotonic()<end:
                trace=log()[wire_before_stop:]
                if re.search(r'platform_expose_before .* a=1 ',trace):
                    timed_out=True;break
                if watchdog_fired.is_set():break
                time.sleep(.005)
            assert proc_state()=='T' and not watchdog_fired.is_set()
            (base/'emit-final').touch(exist_ok=False)
            sw=wait(lambda n=n:rec('quiet_swatch',n),'plain final swatch while private callback withheld',.20)
            assert proc_state()=='T' and not watchdog_fired.is_set()
            assert pending_frame_callbacks(log()), 'callback arrived during verified private stop'
            print(json.dumps(dict(injection='final-pty-accepted-during-owned-stop',stock_qt_expose_empty=timed_out,
                marker_monotonic_ns=sw['t'],stop_ms=round((time.monotonic_ns()-paused_at)/1e6,2))),flush=True)
        finally:
            # Resume only the same pidfd. The watchdog independently
            # guarantees a bounded pause if the main fixture stalls.
            try:signal.pidfd_send_signal(pidfd,signal.SIGCONT)
            except ProcessLookupError:pass
            stopped.clear();timer.cancel();timer.join();os.close(pidfd)
        print(json.dumps(dict(injection='owned-wm-resumed',resume_monotonic_ns=time.monotonic_ns(),
              stock_qt_expose_empty=timed_out,watchdog=watchdog_fired.is_set())),flush=True)
        assert rec('pixel_seen',n) is None and rec('exit',0) is None
        result=check_or_diagnose(before,last,'final-no-mailbox',n)
        result['stock_qt_expose_empty']=timed_out
        assert timed_out,'fault injection did not exercise stock exposure timeout'
        assert rec('pixel_seen',n) is None and rec('exit',0) is None
        result['pressure']=a.pressure
        result['key_to_pixels_ms']=round((result['pixel_observed_ns']-got['t'])/1e6,2)
        if a.pressure:assert burn.poll() is None,'pressure retired before proof'
        print(json.dumps(result),flush=True)
        key(47);wait(lambda n=n:rec('pixel_seen',n),'actual acknowledgment after verified pixels')
    wait(lambda:rec('exit',0),'owned terminal child exit')
    print('NATIVE_TERMINAL_NO_MAILBOX_INPUT_AND_FINAL_PIXEL_PASS',flush=True)
finally:
    if burn and burn.poll() is None:
        burn.terminate()
        try:burn.wait(2)
        except subprocess.TimeoutExpired:burn.kill();burn.wait()
    d.close()
