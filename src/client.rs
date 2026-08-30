//! Client side of the daemon protocol: a reader thread that forwards events
//! to the app, and a cloned stream for requests.

use crate::config::Config;
use crate::daemon::proto::*;
use anyhow::{Context, Result};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct DaemonClient {
    writer: Arc<Mutex<UnixStream>>,
}

/// What the daemon told us when we connected.
#[derive(Debug, Clone)]
pub struct DaemonInfo {
    pub pid: u32,
    pub proto: u32,
    pub version: String,
    pub instances: Vec<InstanceInfo>,
}

impl DaemonInfo {
    /// True when the daemon was built from a different binary than this client.
    pub fn is_stale(&self) -> bool {
        self.proto != PROTO_VERSION || self.version != BUILD_VERSION
    }
    pub fn has_live_instances(&self) -> bool {
        self.instances.iter().any(|i| i.alive)
    }
}

impl DaemonClient {
    /// Connect (auto-starting the daemon), complete the handshake, and forward later events to `tx`.
    pub fn connect<E: Send + 'static>(tx: Sender<E>, map: fn(Event) -> E, on_close: fn(String) -> E) -> Result<(DaemonClient, DaemonInfo)> {
        crate::daemon::ensure_running()?;
        let stream = UnixStream::connect(Config::socket_path()).context("connect daemon")?;
        let mut reader = stream.try_clone()?;
        let client = DaemonClient { writer: Arc::new(Mutex::new(stream)) };
        client.send(&Request::Hello { proto: PROTO_VERSION, version: BUILD_VERSION.to_string() })?;
        // Handshake: Hello then the current instance list, read synchronously so callers can
        // decide about stale daemons before the app starts.
        let hello: Event = read_frame(&mut reader).context("daemon handshake")?;
        let (pid, proto, version) = match hello {
            Event::Hello { proto, pid, version } => (pid, proto, version),
            other => anyhow::bail!("unexpected handshake reply: {other:?}"),
        };
        let instances = match read_frame::<_, Event>(&mut reader).context("daemon handshake")? {
            Event::Instances(list) => list,
            _ => vec![],
        };
        let info = DaemonInfo { pid, proto, version, instances };
        std::thread::Builder::new().name("daemon-rx".into()).spawn(move || loop {
            match read_frame::<_, Event>(&mut reader) {
                Ok(ev) => {
                    if tx.send(map(ev)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let why = if e.kind() == std::io::ErrorKind::InvalidData {
                        "daemon speaks a different protocol (older build) — press Q to restart it".to_string()
                    } else {
                        "daemon connection closed".to_string()
                    };
                    let _ = tx.send(on_close(why));
                    break;
                }
            }
        })?;
        Ok((client, info))
    }

    /// Ask the daemon to shut down and wait until its socket is gone (so a fresh one can start).
    pub fn shutdown_and_wait(&self) -> Result<()> {
        let _ = self.send(&Request::Shutdown);
        let sock = Config::socket_path();
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if UnixStream::connect(&sock).is_err() {
                return Ok(());
            }
        }
        anyhow::bail!("daemon did not stop")
    }

    /// Stop a daemon we could not even handshake with (a build older than the handshake).
    /// `Shutdown` has kept its wire encoding across versions, so send it raw and wait.
    pub fn force_shutdown() -> Result<()> {
        let sock = Config::socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            let _ = write_frame(&mut stream, &Request::Hello { proto: PROTO_VERSION, version: BUILD_VERSION.to_string() });
            let _ = write_frame(&mut stream, &Request::Shutdown);
        }
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if UnixStream::connect(&sock).is_err() {
                let _ = std::fs::remove_file(&sock);
                return Ok(());
            }
        }
        // Last resort: it is our own process name.
        let _ = std::process::Command::new("pkill").args(["-f", "agentdeck daemon"]).status();
        std::thread::sleep(std::time::Duration::from_millis(300));
        if UnixStream::connect(&sock).is_err() {
            let _ = std::fs::remove_file(&sock);
            return Ok(());
        }
        anyhow::bail!("old daemon did not stop")
    }

    /// One-shot connection for CLI commands: send a request, collect events until `done` says stop.
    pub fn oneshot(req: &Request, mut done: impl FnMut(&Event) -> bool) -> Result<Vec<Event>> {
        crate::daemon::ensure_running()?;
        let mut stream = UnixStream::connect(Config::socket_path()).context("connect daemon")?;
        write_frame(&mut stream, &Request::Hello { proto: PROTO_VERSION, version: BUILD_VERSION.to_string() })?;
        // Consume the hello + initial instance list.
        let _: Event = read_frame(&mut stream)?;
        let _: Event = read_frame(&mut stream)?;
        write_frame(&mut stream, req)?;
        let mut out = vec![];
        loop {
            let ev: Event = read_frame(&mut stream)?;
            let stop = done(&ev);
            out.push(ev);
            if stop {
                break;
            }
        }
        Ok(out)
    }

    pub fn send(&self, req: &Request) -> Result<()> {
        let mut w = self.writer.lock().unwrap();
        write_frame(&mut *w, req)?;
        Ok(())
    }
}
