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

impl DaemonClient {
    /// Connect (auto-starting the daemon) and forward events to `tx`.
    pub fn connect<E: Send + 'static>(tx: Sender<E>, map: fn(Event) -> E, on_close: fn() -> E) -> Result<DaemonClient> {
        crate::daemon::ensure_running()?;
        let stream = UnixStream::connect(Config::socket_path()).context("connect daemon")?;
        let mut reader = stream.try_clone()?;
        let client = DaemonClient { writer: Arc::new(Mutex::new(stream)) };
        client.send(&Request::Hello { proto: PROTO_VERSION })?;
        std::thread::Builder::new().name("daemon-rx".into()).spawn(move || loop {
            match read_frame::<_, Event>(&mut reader) {
                Ok(ev) => {
                    if tx.send(map(ev)).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = tx.send(on_close());
                    break;
                }
            }
        })?;
        Ok(client)
    }

    /// One-shot connection for CLI commands: send a request, collect events until `done` says stop.
    pub fn oneshot(req: &Request, mut done: impl FnMut(&Event) -> bool) -> Result<Vec<Event>> {
        crate::daemon::ensure_running()?;
        let mut stream = UnixStream::connect(Config::socket_path()).context("connect daemon")?;
        write_frame(&mut stream, &Request::Hello { proto: PROTO_VERSION })?;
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
