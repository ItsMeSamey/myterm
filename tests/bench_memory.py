#!/usr/bin/env python3
"""Sample only processes launched on an explicitly private Wayland socket."""
import argparse, json, os, pathlib, re, shlex, shutil, signal, stat, statistics, subprocess, sys, tempfile, time
P = pathlib.Path

def smaps(pid):
    fields = {}
    try:
        for line in P(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith(("Pss:", "Rss:", "Pss_Anon:", "Pss_Shmem:")):
                key, value, *_ = line.split()
                fields[key[:-1].lower() + "_kib"] = int(value)
    except (OSError, ValueError):
        return None
    if not {"pss_kib","rss_kib"} <= fields.keys():
        return None
    try:
        maps=P(f"/proc/{pid}/smaps").read_text()
        sections=re.split(r"(?m)(?=^[0-9a-f]+-[0-9a-f]+\s)",maps)
        pools=[]
        for section in sections:
            if section and "memfd:wayland-shm" in section.splitlines()[0]:
                rss=re.search(r"(?m)^Rss:\s+(\d+)",section)
                if rss:pools.append(int(rss.group(1)))
        fields.update(shm_pools_kib=pools,shm_rss_kib=sum(pools))
    except OSError:
        pass
    return fields

def children(pid):
    seen, todo = {pid}, [pid]
    while todo:
        for file in P(f"/proc/{todo.pop()}/task").glob("*/children"):
            try:
                for child in map(int, file.read_text().split()):
                    if child not in seen:
                        seen.add(child); todo.append(child)
            except OSError:
                pass
    return seen

def gpu_sample(pids, enabled):
    if not enabled:
        return None
    try:
        command = subprocess.run(["nvidia-smi","pmon","-s","m","-c","1"], capture_output=True, text=True, timeout=6, check=True)
        if not any(line.lstrip().startswith("#") and line.lower().split()[1:5] == ["gpu", "pid", "type", "fb"] for line in command.stdout.splitlines()):
            return None
        if not any("mb" in line.lower() or "mib" in line.lower() for line in command.stdout.splitlines() if line.startswith("#")):
            return None
        rows = {}
        for line in command.stdout.splitlines():
            c = line.split()
            if len(c) >= 4 and c[0].isdigit() and c[1].isdigit() and int(c[1]) in pids and c[3].isdigit():
                key = int(c[0]), int(c[1])
                rows[key] = max(rows.get(key,0),int(c[3]))
        return {str(pid): sum(v for (g,p),v in rows.items() if p==pid) if any(p==pid for g,p in rows) else None for pid in pids}
    except (OSError, subprocess.SubprocessError):
        return None

def process_counters(pid):
    """Process CPU ticks and voluntary switches summed across live threads."""
    try:
        stat = P(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        ticks = int(stat[11]) + int(stat[12])
        voluntary, involuntary, thread_ids = 0, 0, []
        for task in P(f"/proc/{pid}/task").glob("*/status"):
            try:
                lines = task.read_text().splitlines()
            except OSError:
                continue
            thread_ids.append(int(task.parent.name))
            for line in lines:
                if line.startswith("voluntary_ctxt_switches:"):
                    voluntary += int(line.split()[1])
                elif line.startswith("nonvoluntary_ctxt_switches:"):
                    involuntary += int(line.split()[1])
        return {"at": time.monotonic(), "cpu_ticks": ticks, "voluntary": voluntary,
                "involuntary": involuntary, "thread_ids": sorted(thread_ids)}
    except (OSError, ValueError, IndexError):
        return None

def samples(proc, count, gpu, compositor=None):
    ans = []
    for _ in range(count):
        if proc.poll() is not None:
            raise RuntimeError("terminal exited during measurement")
        pids = children(proc.pid)
        data = {str(p): smaps(p) for p in sorted(pids)}
        if data[str(proc.pid)] is None:
            raise RuntimeError("host smaps unavailable")
        ans.append({"host": data.pop(str(proc.pid)), "counters":process_counters(proc.pid), "descendants":data, "gpu_fb_mib_by_pid":gpu_sample(pids|({compositor} if compositor else set()),gpu)})
        time.sleep(.5)
    return ans

def summary(raw):
    out = {}
    for key in ("rss_kib","pss_kib","pss_anon_kib","pss_shmem_kib","shm_rss_kib"):
        if not all(key in sample["host"] for sample in raw):continue
        values=[sample["host"][key] for sample in raw]
        out[key]={"min":min(values),"median":statistics.median(values),"max":max(values)}
    counters = [sample.get("counters") for sample in raw]
    if len(counters) >= 2 and all(counters):
        first,last = counters[0],counters[-1]
        duration = last["at"] - first["at"]
        if duration > 0:
            out["one_core_cpu_pct"] = round(100*(last["cpu_ticks"]-first["cpu_ticks"])/(os.sysconf("SC_CLK_TCK")*duration),3)
            if first["thread_ids"] == last["thread_ids"]:
                out["voluntary_switches"] = last["voluntary"]-first["voluntary"]
                out["nonvoluntary_switches"] = last["involuntary"]-first["involuntary"]
            out["counter_window_s"] = round(duration,3)
    return out

def markers(run, kind):
    return [json.loads(f.read_text()) for f in sorted(run.glob(kind+"-*.json"))]

def await_markers(proc, run, kind, count, timeout=35):
    deadline=time.monotonic()+timeout
    while time.monotonic()<deadline:
        if proc.poll() is not None:
            raise RuntimeError("terminal exited before payload markers")
        found=markers(run,kind)
        if len(found)>count:
            raise RuntimeError("unexpected pane count")
        if len(found)==count:
            if not all(x["pid"] in children(proc.pid) for x in found):
                raise RuntimeError("marker not from owned child")
            return found
        time.sleep(.05)
    raise RuntimeError(f"timed out waiting for {kind}: {len(markers(run,kind))}/{count}")

PAYLOAD = """import fcntl, json, os, pathlib, signal, struct, termios, time
run=pathlib.Path(os.environ['MYTERM_BENCH_RUN'])
def geom():
    r,c,x,y=struct.unpack('HHHH',fcntl.ioctl(1,termios.TIOCGWINSZ,bytes(8)))
    return {'rows':r,'cols':c,'width_px':x,'height_px':y}
def mark(kind, extra):
    f=run/f'{kind}-{os.getpid()}.json'; t=f.with_suffix('.tmp')
    t.write_text(json.dumps({'pid':os.getpid(), **extra})); os.replace(t,f)
mark('ready',geom())
while not (run/'start').exists(): time.sleep(.05)
before=geom(); lines=int(os.environ['MYTERM_BENCH_LINES'])
for i in range(lines):
    data=memoryview(f'\\x1b[38;5;{i%16}mline {i:06d} abcdef\\x1b[0m\\n'.encode())
    while data: data=data[os.write(1,data):]
termios.tcdrain(1)
mark('done',{'before':before,'after':geom(),'lines':lines})
while True: signal.pause()
"""

def main():
    ap=argparse.ArgumentParser(description="Private terminal memory benchmark, no desktop fallback")
    ap.add_argument("--kind",choices=["kitty","myterm"],required=True)
    ap.add_argument("--command",help="JSON argv template: {panes},{layout},{payload},{width},{height},{scrollback}")
    ap.add_argument("--runtime-dir",type=P,required=True)
    ap.add_argument("--display",required=True)
    ap.add_argument("--layout",choices=["grid","stack"],default="grid")
    ap.add_argument("--panes",type=int,default=1)
    ap.add_argument("--width",type=int,default=1280); ap.add_argument("--height",type=int,default=720)
    ap.add_argument("--scrollback",type=int,default=1000); ap.add_argument("--lines",type=int,default=1000)
    ap.add_argument("--samples",type=int,default=5); ap.add_argument("--settle",type=float,default=2)
    ap.add_argument("--gpu",action="store_true")
    ap.add_argument("--compositor-pid",type=int,help="PID of the expressly private compositor; measured but never signaled")
    a=ap.parse_args(); rd=a.runtime_dir.resolve()
    if ".tmp" not in rd.parts or rd==P(os.environ.get("XDG_RUNTIME_DIR","/run/user")).resolve() or P(a.display).name!=a.display:
        ap.error("use an explicitly private .tmp compositor runtime and socket")
    if not (rd/a.display).exists() or not stat.S_ISSOCK((rd/a.display).stat().st_mode):
        ap.error("private Wayland socket absent")
    if not (1<=a.panes<=16 and 1<=a.lines<=10000 and 1<=a.samples<=10 and 0<=a.settle<=30):
        ap.error("bounded workload required")
    if a.kind=="myterm" and not a.command:
        ap.error("explicit MyTerm argv required")
    base=P(__file__).resolve().parents[1]/".tmp"; base.mkdir(exist_ok=True)
    run=P(tempfile.mkdtemp(prefix="mem-",dir=base))
    payload=run/"payload"; payload.write_text(f"#!{sys.executable}\n"+PAYLOAD); payload.chmod(0o700)
    env=os.environ.copy()
    for key in ["DISPLAY","DBUS_SESSION_BUS_ADDRESS","KITTY_LISTEN_ON","KITTY_WINDOW_ID","KITTY_PID","WAYLAND_DISPLAY","WAYLAND_SOCKET"]:
        env.pop(key,None)
    for key,val in [("HOME","home"),("XDG_CONFIG_HOME","config"),("XDG_CACHE_HOME","cache"),("XDG_DATA_HOME","data"),("XDG_STATE_HOME","state"),("KITTY_CONFIG_DIRECTORY","config")]:
        (run/val).mkdir(exist_ok=True); env[key]=str(run/val)
    env.update({"XDG_RUNTIME_DIR":str(rd),"WAYLAND_DISPLAY":a.display,"QT_QPA_PLATFORM":"wayland","SHELL":str(payload),"MYTERM_BENCH_RUN":str(run),"MYTERM_BENCH_LINES":str(a.lines)})
    if a.kind=="kitty":
        session=run/"kitty.session"
        session.write_text(f"os_window_size {a.width} {a.height}\nlayout {a.layout}\n"+("launch "+shlex.quote(str(payload))+"\n")*a.panes)
        kitty=shutil.which("kitty")
        if not kitty: ap.error("kitty not installed")
        cmd=[kitty,"--config","NONE","-o","linux_display_server=wayland","-o","font_family=monospace","-o","font_size=11","-o",f"scrollback_lines={a.scrollback}","-o","scrollback_pager_history_size=0","-o","remember_window_size=no","-o","allow_remote_control=no","--session",str(session)]
    else:
        values={key:str(getattr(a,key)) for key in ["panes","layout","width","height","scrollback"]}
        values["payload"]=str(payload)
        cmd=[value.format(**values) for value in json.loads(a.command)]
        if not cmd or not P(cmd[0]).is_absolute(): ap.error("use direct absolute MyTerm binary")
    report={"kind":a.kind,"command":cmd,"claimed_layout":a.layout,"expected_panes":a.panes,"requested_surface_px":[a.width,a.height],"requested_scrollback_lines":a.scrollback,"payload_lines_per_pane":a.lines,"gpu_requested":a.gpu,"private_compositor_pid":a.compositor_pid,"compositor_socket":str(rd/a.display),"comparison_caveat":"Verify actual visibility, surface geometry, font and scrollback caps; marker means writes completed, not proof of presentation."}
    proc=None; fds={}
    try:
        with (run/"terminal.log").open("wb") as log:
            proc=subprocess.Popen(cmd,env=env,cwd=run/"home",stdout=log,stderr=log,start_new_session=True)
            report["ready"]=await_markers(proc,run,"ready",a.panes)
            if hasattr(os,"pidfd_open") and hasattr(signal,"pidfd_send_signal"):
                for p in children(proc.pid)-{proc.pid}:
                    try: fds[p]=os.pidfd_open(p)
                    except OSError: pass
            time.sleep(a.settle); report["idle"]=samples(proc,a.samples,a.gpu,a.compositor_pid)
            (run/"start").touch()
            report["done"]=await_markers(proc,run,"done",a.panes)
            time.sleep(a.settle); report["populated"]=samples(proc,a.samples,a.gpu,a.compositor_pid)
            report["idle_host_summary"]=summary(report["idle"])
            report["populated_host_summary"]=summary(report["populated"])
            report["status"]="sampled_not_yet_layout_qualified"
    except Exception as e:
        report["status"]="failed"; report["error"]=str(e)
    finally:
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try: proc.wait(timeout=4)
            except subprocess.TimeoutExpired: proc.kill(); proc.wait(timeout=4)
        for fd in fds.values():
            try: signal.pidfd_send_signal(fd,signal.SIGTERM)
            except OSError: pass
            os.close(fd)
        (run/"results.json").write_text(json.dumps(report,indent=2)+"\n")
    print(run/"results.json")
    return int(report["status"]=="failed")

if __name__=="__main__": raise SystemExit(main())
