//! The daemon: owns the PTYs of managed harness instances so they survive the
//! popup being closed. Clients connect over a Unix socket.

pub mod proto;

use crate::config::Config;
use crate::model::HarnessKind;
use crate::store::Store;
use anyhow::{Context, Result};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize};
use proto::*;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type ClientId = u64;

struct Instance {
    info: InstanceInfo,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    parser: vt100::Parser,
    attached: Vec<ClientId>,
}

struct Client {
    stream: UnixStream,
}

struct State {
    instances: HashMap<u32, Instance>,
    clients: HashMap<ClientId, Client>,
    next_instance: u32,
    next_client: ClientId,
    store: Option<Store>,
    scrollback: usize,
    shutting_down: bool,
}

type Shared = Arc<Mutex<State>>;

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn log(msg: &str) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    eprintln!("[{ts}] {msg}");
}

impl State {
    fn send(&mut self, cid: ClientId, ev: &Event) {
        let dead = match self.clients.get_mut(&cid) {
            Some(c) => write_frame(&mut c.stream, ev).is_err(),
            None => false,
        };
        if dead {
            self.drop_client(cid);
        }
    }

    fn broadcast(&mut self, ev: &Event) {
        let ids: Vec<ClientId> = self.clients.keys().copied().collect();
        for cid in ids {
            self.send(cid, ev);
        }
    }

    fn drop_client(&mut self, cid: ClientId) {
        if self.clients.remove(&cid).is_some() {
            for inst in self.instances.values_mut() {
                inst.attached.retain(|c| *c != cid);
                inst.info.attached_clients = inst.attached.len() as u32;
            }
        }
    }

    fn infos(&self) -> Vec<InstanceInfo> {
        let mut v: Vec<InstanceInfo> = self.instances.values().map(|i| i.info.clone()).collect();
        v.sort_by_key(|i| i.id);
        v
    }

    fn broadcast_instances(&mut self) {
        let ev = Event::Instances(self.infos());
        self.broadcast(&ev);
    }
}

/// Run the daemon in the foreground until `Shutdown` or SIGTERM.
pub fn run(cfg: &Config) -> Result<()> {
    let sock = Config::socket_path();
    if let Some(dir) = sock.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Refuse to start if another daemon is alive; clean a stale socket otherwise.
    if UnixStream::connect(&sock).is_ok() {
        anyhow::bail!("daemon already running on {}", sock.display());
    }
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).with_context(|| format!("bind {}", sock.display()))?;
    log(&format!("agentdeck daemon pid {} listening on {}", std::process::id(), sock.display()));

    let store = match Store::open_default() {
        Ok(s) => Some(s),
        Err(e) => {
            log(&format!("store unavailable: {e}"));
            None
        }
    };
    let state: Shared = Arc::new(Mutex::new(State {
        instances: HashMap::new(),
        clients: HashMap::new(),
        next_instance: 1,
        next_client: 1,
        store,
        scrollback: cfg.scrollback,
        shutting_down: false,
    }));

    for conn in listener.incoming() {
        let stream = match conn {
            Ok(s) => s,
            Err(e) => {
                log(&format!("accept: {e}"));
                continue;
            }
        };
        let st = state.clone();
        let cid = {
            let mut s = st.lock().unwrap();
            if s.shutting_down {
                break;
            }
            let cid = s.next_client;
            s.next_client += 1;
            let w = stream.try_clone()?;
            s.clients.insert(cid, Client { stream: w });
            cid
        };
        std::thread::Builder::new().name(format!("client-{cid}")).spawn(move || client_loop(st, cid, stream))?;
    }
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

fn client_loop(st: Shared, cid: ClientId, mut stream: UnixStream) {
    while let Ok(req) = read_frame::<_, Request>(&mut stream) {
        if handle(&st, cid, req) {
            break;
        }
    }
    let mut s = st.lock().unwrap();
    s.drop_client(cid);
}

/// Returns true if the daemon should stop serving this client.
fn handle(st: &Shared, cid: ClientId, req: Request) -> bool {
    match req {
        Request::Hello { .. } => {
            let mut s = st.lock().unwrap();
            let ev = Event::Hello { proto: PROTO_VERSION, pid: std::process::id(), version: BUILD_VERSION.to_string() };
            s.send(cid, &ev);
            let ev = Event::Instances(s.infos());
            s.send(cid, &ev);
        }
        Request::List => {
            let mut s = st.lock().unwrap();
            let ev = Event::Instances(s.infos());
            s.send(cid, &ev);
        }
        Request::Spawn { harness, command, args, cwd, session_hint, rows, cols, name } => {
            match spawn(st, harness, command, args, cwd, session_hint, rows, cols, name) {
                Ok(id) => {
                    let mut s = st.lock().unwrap();
                    s.send(cid, &Event::Spawned { id });
                    s.broadcast_instances();
                }
                Err(e) => {
                    let mut s = st.lock().unwrap();
                    s.send(cid, &Event::Error { msg: format!("spawn failed: {e:#}") });
                }
            }
        }
        Request::Attach { id, rows, cols } => {
            let mut s = st.lock().unwrap();
            let ev = match s.instances.get_mut(&id) {
                Some(inst) => {
                    resize_inst(inst, rows, cols);
                    if !inst.attached.contains(&cid) {
                        inst.attached.push(cid);
                    }
                    inst.info.attached_clients = inst.attached.len() as u32;
                    let scrollback = collect_scrollback(inst.parser.screen_mut(), 3000);
                    let screen = inst.parser.screen();
                    let mut data = screen.contents_formatted();
                    data.extend_from_slice(&screen.input_mode_formatted());
                    Some(Event::Snapshot { id, rows, cols, data, scrollback })
                }
                None => Some(Event::Error { msg: format!("no instance {id}") }),
            };
            if let Some(ev) = ev {
                s.send(cid, &ev);
            }
            s.broadcast_instances();
        }
        Request::Detach { id } => {
            let mut s = st.lock().unwrap();
            if let Some(inst) = s.instances.get_mut(&id) {
                inst.attached.retain(|c| *c != cid);
                inst.info.attached_clients = inst.attached.len() as u32;
            }
            s.broadcast_instances();
        }
        Request::Input { id, data } => {
            let mut s = st.lock().unwrap();
            if let Some(inst) = s.instances.get_mut(&id) {
                if inst.writer.write_all(&data).and_then(|_| inst.writer.flush()).is_err() {
                    log(&format!("write to instance {id} failed"));
                }
            }
        }
        Request::Resize { id, rows, cols } => {
            let mut s = st.lock().unwrap();
            if let Some(inst) = s.instances.get_mut(&id) {
                resize_inst(inst, rows, cols);
            }
        }
        Request::Kill { id, force } => {
            let mut s = st.lock().unwrap();
            if let Some(inst) = s.instances.get_mut(&id) {
                if force {
                    let _ = inst.killer.kill();
                } else if let Some(pid) = inst.info.pid {
                    // SIGHUP mimics closing the terminal; harnesses exit cleanly.
                    let _ = std::process::Command::new("kill").args(["-HUP", &pid.to_string()]).status();
                } else {
                    let _ = inst.killer.kill();
                }
            }
        }
        Request::Remove { id } => {
            let mut s = st.lock().unwrap();
            let removable = s.instances.get(&id).map(|i| !i.info.alive).unwrap_or(false);
            if removable {
                s.instances.remove(&id);
                s.broadcast_instances();
            }
        }
        Request::ScreenText { id, lines } => {
            let mut s = st.lock().unwrap();
            let ev = s.instances.get(&id).map(|inst| {
                let screen = inst.parser.screen();
                let (rows, _) = screen.size();
                let start = rows.saturating_sub(lines);
                let out: Vec<String> =
                    (start..rows).map(|r| screen.contents_between(r, 0, r, screen.size().1).trim_end().to_string()).collect();
                Event::ScreenText { id, lines: out, cursor: screen.cursor_position() }
            });
            if let Some(ev) = ev {
                s.send(cid, &ev);
            }
        }
        Request::Shutdown => {
            let mut s = st.lock().unwrap();
            s.shutting_down = true;
            let ids: Vec<u32> = s.instances.keys().copied().collect();
            for id in ids {
                if let Some(inst) = s.instances.get_mut(&id) {
                    if let Some(pid) = inst.info.pid {
                        let _ = std::process::Command::new("kill").args(["-HUP", &pid.to_string()]).status();
                    }
                }
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(300));
            let _ = std::fs::remove_file(Config::socket_path());
            log("shutdown requested");
            std::process::exit(0);
        }
    }
    false
}

/// Plain-text lines of the emulator's scrollback, oldest first, at most `max`.
fn collect_scrollback(screen: &mut vt100::Screen, max: usize) -> Vec<String> {
    screen.set_scrollback(usize::MAX);
    let total = screen.scrollback().min(max);
    let (rows, cols) = screen.size();
    let mut out: Vec<String> = Vec::with_capacity(total);
    let mut off = total;
    while off > 0 {
        screen.set_scrollback(off);
        let take = (rows as usize).min(off);
        for r in 0..take as u16 {
            out.push(screen.contents_between(r, 0, r, cols).trim_end().to_string());
        }
        off -= take;
    }
    screen.set_scrollback(0);
    out
}

fn resize_inst(inst: &mut Instance, rows: u16, cols: u16) {
    if rows == 0 || cols == 0 {
        return;
    }
    if inst.info.rows != rows || inst.info.cols != cols {
        let _ = inst.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        inst.parser.screen_mut().set_size(rows, cols);
        inst.info.rows = rows;
        inst.info.cols = cols;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn(
    st: &Shared,
    harness: HarnessKind,
    command: String,
    args: Vec<String>,
    cwd: String,
    session_hint: Option<String>,
    rows: u16,
    cols: u16,
    name: Option<String>,
) -> Result<u32> {
    let rows = if rows == 0 { 40 } else { rows };
    let cols = if cols == 0 { 120 } else { cols };
    let pty = portable_pty::native_pty_system();
    let pair = pty.openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
    let mut cmd = CommandBuilder::new(&command);
    cmd.args(&args);
    if !cwd.is_empty() {
        cmd.cwd(&cwd);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("AGENTDECK", "1");
    // When the daemon itself was started from inside a harness (e.g. a Claude Code session),
    // the child would inherit "nested session" markers and stop persisting transcripts.
    for (k, _) in std::env::vars() {
        if k.starts_with("CLAUDE_CODE_") || matches!(k.as_str(), "CLAUDECODE" | "CLAUDE_PID" | "AI_AGENT") {
            cmd.env_remove(&k);
        }
    }
    let mut child = pair.slave.spawn_command(cmd).with_context(|| format!("exec {command}"))?;
    drop(pair.slave);
    let pid = child.process_id();
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;

    let (id, scrollback) = {
        let mut s = st.lock().unwrap();
        let id = s.next_instance;
        s.next_instance += 1;
        let info = InstanceInfo {
            id,
            name,
            harness,
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone(),
            pid,
            spawned_at: now_secs(),
            alive: true,
            exit_code: None,
            session_hint: session_hint.clone(),
            title: String::new(),
            rows,
            cols,
            last_output_ms: now_ms(),
            attached_clients: 0,
        };
        let scrollback = s.scrollback;
        if let Some(store) = &s.store {
            let _ = store.record_instance_spawn(id, harness, &format!("{command} {}", args.join(" ")), &cwd, session_hint.as_deref());
        }
        s.instances.insert(
            id,
            Instance { info, master: pair.master, writer, killer, parser: vt100::Parser::new(rows, cols, scrollback), attached: vec![] },
        );
        (id, scrollback)
    };
    let _ = scrollback;
    log(&format!("spawned #{id} {command} {} (pid {:?}) in {cwd}", args.join(" "), pid));

    // Reader thread: pump PTY output into the parser and to attached clients.
    let st2 = st.clone();
    std::thread::Builder::new().name(format!("pty-{id}")).spawn(move || {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let data = &buf[..n];
                    let mut s = st2.lock().unwrap();
                    let targets: Vec<ClientId> = match s.instances.get_mut(&id) {
                        Some(inst) => {
                            inst.parser.process(data);
                            inst.info.last_output_ms = now_ms();
                            inst.attached.clone()
                        }
                        None => break,
                    };
                    if !targets.is_empty() {
                        let ev = Event::Output { id, data: data.to_vec() };
                        for cid in targets {
                            s.send(cid, &ev);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        // EOF: reap the child.
        let code = child.wait().ok().map(|st| st.exit_code() as i32);
        log(&format!("instance #{id} exited with {:?}", code));
        let mut s = st2.lock().unwrap();
        if let Some(inst) = s.instances.get_mut(&id) {
            inst.info.alive = false;
            inst.info.exit_code = code;
            inst.info.pid = None;
        }
        if let Some(store) = &s.store {
            let _ = store.record_instance_exit(id, code.map(|c| c as i64));
        }
        s.broadcast(&Event::Exited { id, code });
        s.broadcast_instances();
    })?;
    Ok(id)
}

/// Start a detached daemon process if none is reachable. Returns once the socket accepts.
pub fn ensure_running() -> Result<()> {
    let sock = Config::socket_path();
    if UnixStream::connect(&sock).is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let log_path = Config::daemon_log_path();
    let log_file = std::fs::OpenOptions::new().create(true).append(true).open(&log_path)?;
    let log_err = log_file.try_clone()?;
    use std::os::unix::process::CommandExt;
    std::process::Command::new(exe)
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(log_file)
        .stderr(log_err)
        .process_group(0)
        .spawn()
        .context("start daemon")?;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(50));
        if UnixStream::connect(&sock).is_ok() {
            return Ok(());
        }
    }
    anyhow::bail!("daemon did not come up; see {}", log_path.display())
}
