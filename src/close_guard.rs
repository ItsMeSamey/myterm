//! Close-time process admission only; no shell commands, arguments, files,
//! periodic polling, or extra PTY/file-descriptor ownership.
use std::{fs::{self,File},io::{self,Read},os::unix::fs::MetadataExt,path::Path};

pub(crate) const SAFE:u32=0;
pub(crate) const RUNNING:u32=1;
pub(crate) const UNKNOWN:u32=2;
const STAT_LIMIT:usize=4096;
const MAX_THREADS:usize=64;
const MAX_CHILDREN:usize=1024;

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct ProcStat{state:u8,parent:u32,group:u32,session:u32,tty:i32,foreground:i32,start:u64}
fn parse_stat(raw:&[u8])->Option<ProcStat>{
    // Kernel comm can contain spaces and closing parentheses. Never use
    // that field; find the final delimiter, then parse numeric identity.
    let end=raw.iter().rposition(|&c|c==b')')?;
    let rest=std::str::from_utf8(raw.get(end+1..)?).ok()?;
    let mut f=rest.split_ascii_whitespace();
    let state=f.next()?.as_bytes();
    if state.len()!=1{return None;}
    let parent=f.next()?.parse().ok()?;
    let group=f.next()?.parse().ok()?;
    let session=f.next()?.parse().ok()?;
    let tty=f.next()?.parse().ok()?;
    let foreground=f.next()?.parse().ok()?;
    let start=f.nth(13)?.parse().ok()?; // field 22, after tpgid (field 8)
    Some(ProcStat{state:state[0],parent,group,session,tty,foreground,start})
}
fn limited(path:impl AsRef<Path>,limit:usize)->io::Result<Vec<u8>>{
    let mut bytes=Vec::with_capacity(256);
    File::open(path)?.take((limit+1) as u64).read_to_end(&mut bytes)?;
    if bytes.len()>limit{return Err(io::Error::other("oversized process identity"));}
    Ok(bytes)
}
fn read_stat(pid:u32)->Option<ProcStat>{
    parse_stat(&limited(format!("/proc/{pid}/stat"),STAT_LIMIT).ok()?)
}
fn executable(pid:u32)->Option<(u64,u64)>{
    let m=fs::metadata(format!("/proc/{pid}/exe")).ok()?;
    Some((m.dev(),m.ino()))
}
fn interactive_shell(pid:u32)->bool{
    // Only the exact owned root executable basename, no arguments or
    // arbitrary process paths. Unknown/custom root programs are protected.
    let Ok(path)=fs::read_link(format!("/proc/{pid}/exe"))else{return false;};
    matches!(path.file_name().and_then(|n|n.to_str()),
        Some("sh"|"bash"|"dash"|"zsh"|"fish"|"ksh"|"ksh93"|"mksh"|"ash"|"csh"|"tcsh"|"yash"|"nu"))
}
pub(crate) struct Identity{pid:u32,start:u64,tty:i32,exe:(u64,u64),shell:bool}
impl Identity{
    pub(crate) fn capture(pid:u32)->Option<Self>{
        // Child is still unreaped and was spawned after setsid/TIOCSCTTY.
        let root=read_stat(pid)?;
        if root.session!=pid||root.group!=pid||root.tty==0{return None;}
        Some(Self{pid,start:root.start,tty:root.tty,exe:executable(pid)?,shell:interactive_shell(pid)})
    }
    fn owns(&self,root:ProcStat)->bool{
        root.start==self.start&&root.group==self.pid&&root.session==self.pid&&root.tty==self.tty
    }
    fn root_risk(&self,root:ProcStat,same_exe:bool)->u32{
        if !self.owns(root)||matches!(root.state,b'Z'|b'X'|b'x')||root.foreground<=0{return UNKNOWN;}
        if root.foreground as u32!=self.pid||!self.shell||!same_exe{return RUNNING;}
        // CPU-active/stopped/otherwise unrecognized shell is not proof of
        // an idle prompt. Shell built-ins awaiting input are inherently
        // indistinguishable from an idle shell without shell integration.
        if root.state!=b'S'{return UNKNOWN;}
        SAFE
    }
    fn root(&self)->Option<ProcStat>{
        let root=read_stat(self.pid)?;
        self.owns(root).then_some(root)
    }
    pub(crate) fn risk(&self)->u32{
        let Some(root)=self.root()else{return UNKNOWN;};
        let Some(exe)=executable(self.pid)else{return UNKNOWN;};
        let risk=self.root_risk(root,exe==self.exe);
        if risk!=SAFE{return risk;}
        // Ordinary shell jobs are direct children even for background
        // pipelines, no-job-control shells and stopped processes. Inspect
        // only owned root threads/children, not a system-wide /proc scan.
        let Some(snapshot)=children(self.pid)else{return UNKNOWN;};
        for &pid in &snapshot.1{
            let Some(child)=read_stat(pid)else{return UNKNOWN;};
            let risk=child_risk(self.pid,self.start,child);
            if risk!=SAFE{return risk;}
        }
        // Protect process-ID reuse, changed foreground ownership, and
        // concurrent forks/reaps within the bounded observation. Detached
        // or reparented daemons are not shell jobs. No signal is sent.
        if children(self.pid).as_ref()!=Some(&snapshot){return UNKNOWN;}
        let Some(after)=self.root()else{return UNKNOWN;};
        let Some(after_exe)=executable(self.pid)else{return UNKNOWN;};
        self.root_risk(after,after_exe==self.exe)
    }
}
fn child_risk(root:u32,start:u64,child:ProcStat)->u32{
    if child.parent!=root||child.start<start{return UNKNOWN;}
    if matches!(child.state,b'Z'|b'X'|b'x'){SAFE}else{RUNNING}
}
fn children(pid:u32)->Option<(Vec<u32>,Vec<u32>)>{
    let mut tids=Vec::new();
    for entry in fs::read_dir(format!("/proc/{pid}/task")).ok()?{
        if tids.len()>=MAX_THREADS{return None;}
        let tid=entry.ok()?.file_name().to_str()?.parse::<u32>().ok()?;
        if tid==0{return None;}
        tids.push(tid);
    }
    tids.sort_unstable();
    if !tids.contains(&pid)||tids.windows(2).any(|w|w[0]==w[1]){return None;}
    let mut jobs=Vec::new();
    for tid in &tids{
        let raw=limited(format!("/proc/{pid}/task/{tid}/children"),MAX_CHILDREN*12).ok()?;
        for word in std::str::from_utf8(&raw).ok()?.split_ascii_whitespace(){
            if jobs.len()>=MAX_CHILDREN{return None;}
            let child=word.parse::<u32>().ok()?;
            if child==0||child==pid{return None;}
            jobs.push(child);
        }
    }
    jobs.sort_unstable();
    jobs.dedup();
    Some((tids,jobs))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn close_guard_numeric_identity_and_conservative_policy(){
        let parsed=parse_stat(b"42 (name ) with spaces) S 1 42 42 34817 42 0 0 0 0 0 0 0 0 0 20 0 1 0 1234 0 0").unwrap();
        assert_eq!(parsed,ProcStat{state:b'S',parent:1,group:42,session:42,tty:34817,foreground:42,start:1234});
        let guard=Identity{pid:42,start:1234,tty:34817,exe:(1,2),shell:true};
        assert_eq!(guard.root_risk(parsed,true),SAFE);
        assert_eq!(guard.root_risk(ProcStat{foreground:99,..parsed},true),RUNNING);
        assert_eq!(guard.root_risk(parsed,false),RUNNING);
        assert_eq!(guard.root_risk(ProcStat{start:1235,..parsed},true),UNKNOWN);
        assert_eq!(guard.root_risk(ProcStat{tty:0,..parsed},true),UNKNOWN);
        assert_eq!(guard.root_risk(ProcStat{state:b'R',..parsed},true),UNKNOWN);
        assert_eq!(guard.root_risk(ProcStat{foreground:-1,..parsed},true),UNKNOWN);
        let child=ProcStat{parent:42,group:55,start:1240,..parsed};
        assert_eq!(child_risk(42,1234,child),RUNNING);
        assert_eq!(child_risk(42,1234,ProcStat{state:b'T',..child}),RUNNING);
        assert_eq!(child_risk(42,1234,ProcStat{state:b'Z',..child}),SAFE);
        assert_eq!(child_risk(42,1234,ProcStat{parent:7,..child}),UNKNOWN);
        assert_eq!(child_risk(42,1234,ProcStat{start:1233,..child}),UNKNOWN);
        assert!(parse_stat(b"42 (truncated) S 1 42").is_none());
    }

    #[test]
    #[ignore = "requires isolated synthetic PTY HOME and explicit fixture grant"]
    fn close_guard_actual_owned_pty_idle_foreground_background_and_cleanup(){
        assert_eq!(std::env::var("MYTERM_PRIVATE_CLOSE_TEST").as_deref(),Ok("1"));
        assert_eq!(std::env::var("HOME").as_deref(),Ok("/fixture/home"));
        assert!(!Path::new("/home/a").exists());
        use crate::{spawn_pty,shutdown_child,Size};
        use std::{io::Write,process::Child,thread,time::{Duration,Instant}};
        struct Pty{master:Option<File>,child:Option<Child>}
        impl Drop for Pty{fn drop(&mut self){
            if let (Some(child),Some(master))=(self.child.take(),self.master.take()){
                let _=shutdown_child(child,master);
            }
        }}
        let (master,child)=spawn_pty(Size::new(80,24).unwrap(),Some("/".into()),Some("/bin/bash".into())).unwrap();
        let identity=Identity::capture(child.id()).unwrap();
        let mut p=Pty{master:Some(master),child:Some(child)};
        let wait=|wanted|{
            let until=Instant::now()+Duration::from_secs(3);
            loop{
                if identity.risk()==wanted{return;}
                assert!(Instant::now()<until,"owned synthetic PTY did not reach close-risk {wanted}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        // Wait for the owned shell to execute the command. Echoed input
        // doesn't contain the marker because printf joins the two halves.
        let barrier = |p: &mut Pty, command: &[u8]| {
            let master = p.master.as_mut().unwrap();
            master.write_all(command).unwrap();
            master.write_all(b"printf '%s%s\\n' MYTERM_ BARRIER\n").unwrap();
            let until = Instant::now() + Duration::from_secs(3);
            let mut buf = [0u8; 1024];
            let mut output = Vec::new();
            while !output.windows(14).any(|w| w == b"MYTERM_BARRIER") {
                assert!(Instant::now() < until && output.len() < 65536);
                match master.read(&mut buf) {
                    Ok(0) => panic!("synthetic shell closed"),
                    Ok(n) => output.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                    Err(e) => panic!("synthetic PTY read: {e}"),
                }
            }
        };
        // Kernels without CONFIG_CHECKPOINT_RESTORE cannot certify the
        // absence of background jobs. They must still detect a foreground
        // job and request confirmation for uncertain shell states.
        let has_children = Path::new("/proc/thread-self/children").try_exists().unwrap();
        let idle = if has_children { SAFE } else { UNKNOWN };
        barrier(&mut p, b"");
        wait(idle);
        p.master.as_mut().unwrap().write_all(b"sleep 30\n").unwrap();
        wait(RUNNING);
        wait(RUNNING); // observation never signals or consumes the job
        p.master.as_mut().unwrap().write_all(&[3]).unwrap();
        barrier(&mut p, b"");
        wait(idle);
        barrier(&mut p, b"sleep 30 & ");
        wait(if has_children { RUNNING } else { UNKNOWN });
        barrier(&mut p, b"kill $!; wait $! 2>/dev/null; ");
        wait(idle);
    }
}
