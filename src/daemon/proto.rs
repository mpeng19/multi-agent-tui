//! Wire protocol between the deck (client) and the daemon that hosts PTYs.
//! Frames: u32 little-endian length prefix + bincode payload.

use crate::model::HarnessKind;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// Bump whenever any message shape changes; the deck restarts daemons that don't match.
pub const PROTO_VERSION: u32 = 2;
/// Build identity (version + git describe); a daemon from another build is restarted when idle.
pub const BUILD_VERSION: &str = env!("AGENTDECK_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Hello {
        proto: u32,
        version: String,
    },
    List,
    Spawn {
        harness: HarnessKind,
        command: String,
        args: Vec<String>,
        cwd: String,
        session_hint: Option<String>,
        rows: u16,
        cols: u16,
        /// Optional user-given name
        name: Option<String>,
    },
    Attach {
        id: u32,
        rows: u16,
        cols: u16,
    },
    Detach {
        id: u32,
    },
    Input {
        id: u32,
        data: Vec<u8>,
    },
    Resize {
        id: u32,
        rows: u16,
        cols: u16,
    },
    /// Terminate (SIGHUP then SIGTERM); `force` sends SIGKILL.
    Kill {
        id: u32,
        force: bool,
    },
    /// Forget an exited instance.
    Remove {
        id: u32,
    },
    /// Plain-text snapshot of the last `lines` rows of the screen (for previews).
    ScreenText {
        id: u32,
        lines: u16,
    },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceInfo {
    pub id: u32,
    pub name: Option<String>,
    pub harness: HarnessKind,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub pid: Option<u32>,
    /// unix seconds
    pub spawned_at: i64,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub session_hint: Option<String>,
    /// Terminal title reported by the program, if any.
    pub title: String,
    pub rows: u16,
    pub cols: u16,
    /// unix millis of the last PTY output
    pub last_output_ms: i64,
    pub attached_clients: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    Hello {
        proto: u32,
        pid: u32,
        version: String,
    },
    Instances(Vec<InstanceInfo>),
    Spawned {
        id: u32,
    },
    /// Raw PTY output for an attached client.
    Output {
        id: u32,
        data: Vec<u8>,
    },
    /// Escape-sequence snapshot that reproduces the screen; sent on attach, together with
    /// the plain-text scrollback that precedes it (oldest first).
    Snapshot {
        id: u32,
        rows: u16,
        cols: u16,
        data: Vec<u8>,
        scrollback: Vec<String>,
    },
    ScreenText {
        id: u32,
        lines: Vec<String>,
        cursor: (u16, u16),
    },
    Exited {
        id: u32,
        code: Option<i32>,
    },
    Error {
        msg: String,
    },
}

pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()> {
    let payload = bincode::serialize(msg).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let len = payload.len() as u32;
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(&payload);
    w.write_all(&buf)?;
    w.flush()
}

pub fn read_frame<R: Read, T: serde::de::DeserializeOwned>(r: &mut R) -> std::io::Result<T> {
    let mut lenb = [0u8; 4];
    r.read_exact(&mut lenb)?;
    let len = u32::from_le_bytes(lenb) as usize;
    if len > 64 * 1024 * 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    bincode::deserialize(&buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
