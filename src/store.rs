//! SQLite persistence of session summaries and managed-instance history.

use crate::config::Config;
use crate::model::*;
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub struct Store {
    conn: Connection,
}

/// Bump when parsers change what a summary contains; cached summaries are then re-parsed once.
const CACHE_VERSION: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    path            TEXT PRIMARY KEY,
    id              TEXT NOT NULL,
    harness         TEXT NOT NULL,
    cwd             TEXT NOT NULL,
    title           TEXT,
    model           TEXT,
    started         INTEGER,
    last_activity   INTEGER,
    input_tokens    INTEGER NOT NULL DEFAULT 0,
    cache_read      INTEGER NOT NULL DEFAULT 0,
    cache_write     INTEGER NOT NULL DEFAULT 0,
    cache_write_1h  INTEGER NOT NULL DEFAULT 0,
    output_tokens   INTEGER NOT NULL DEFAULT 0,
    cost_usd        REAL NOT NULL DEFAULT 0,
    unpriced        INTEGER NOT NULL DEFAULT 0,
    turns           INTEGER NOT NULL DEFAULT 0,
    messages        INTEGER NOT NULL DEFAULT 0,
    tool_calls      INTEGER NOT NULL DEFAULT 0,
    subagents       INTEGER NOT NULL DEFAULT 0,
    last_prompt     TEXT,
    last_assistant  TEXT,
    state           TEXT NOT NULL DEFAULT 'unknown',
    file_size       INTEGER NOT NULL DEFAULT 0,
    file_mtime      INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_last ON sessions(last_activity DESC);
CREATE INDEX IF NOT EXISTS sessions_id ON sessions(id);
CREATE TABLE IF NOT EXISTS instances (
    id          INTEGER PRIMARY KEY,
    harness     TEXT NOT NULL,
    command     TEXT NOT NULL,
    cwd         TEXT NOT NULL,
    session_id  TEXT,
    spawned_at  INTEGER NOT NULL,
    exited_at   INTEGER,
    exit_code   INTEGER
);
"#;

fn state_to_str(s: &SessionState) -> String {
    match s {
        SessionState::Working { tool: Some(t) } => format!("working:{t}"),
        SessionState::Working { tool: None } => "working".into(),
        SessionState::WaitingForUser => "waiting".into(),
        SessionState::Unknown => "unknown".into(),
    }
}

fn state_from_str(s: &str) -> SessionState {
    if let Some(t) = s.strip_prefix("working:") {
        SessionState::Working { tool: Some(t.to_string()) }
    } else {
        match s {
            "working" => SessionState::Working { tool: None },
            "waiting" => SessionState::WaitingForUser,
            _ => SessionState::Unknown,
        }
    }
}

fn ts(t: Option<DateTime<Utc>>) -> Option<i64> {
    t.map(|t| t.timestamp())
}

fn from_ts(t: Option<i64>) -> Option<DateTime<Utc>> {
    t.and_then(|t| DateTime::from_timestamp(t, 0))
}

impl Store {
    pub fn open_default() -> Result<Store> {
        Self::open(&Config::db_path())
    }

    pub fn open(path: &Path) -> Result<Store> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=2000;")?;
        conn.execute_batch(SCHEMA)?;
        // Additive migrations; ignore "duplicate column" on databases that already have them.
        for col in ["entrypoint TEXT", "first_prompt TEXT"] {
            let _ = conn.execute(&format!("ALTER TABLE sessions ADD COLUMN {col}"), []);
        }
        let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap_or(0);
        if ver != CACHE_VERSION {
            // Invalidate the summary cache (records are rebuilt from the transcripts on the next scan).
            conn.execute("DELETE FROM sessions", [])?;
            conn.execute_batch(&format!("PRAGMA user_version = {CACHE_VERSION}"))?;
        }
        Ok(Store { conn })
    }

    pub fn upsert_session(&self, s: &SessionSummary) -> Result<()> {
        self.conn.execute(
            r#"INSERT INTO sessions (path,id,harness,cwd,title,model,started,last_activity,input_tokens,cache_read,cache_write,cache_write_1h,output_tokens,cost_usd,unpriced,turns,messages,tool_calls,subagents,last_prompt,last_assistant,state,file_size,file_mtime,updated_at,entrypoint,first_prompt)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)
               ON CONFLICT(path) DO UPDATE SET id=excluded.id, harness=excluded.harness, cwd=excluded.cwd, title=excluded.title, model=excluded.model,
                 started=excluded.started, last_activity=excluded.last_activity, input_tokens=excluded.input_tokens, cache_read=excluded.cache_read,
                 cache_write=excluded.cache_write, cache_write_1h=excluded.cache_write_1h, output_tokens=excluded.output_tokens, cost_usd=excluded.cost_usd,
                 unpriced=excluded.unpriced, turns=excluded.turns, messages=excluded.messages, tool_calls=excluded.tool_calls, subagents=excluded.subagents,
                 last_prompt=excluded.last_prompt, last_assistant=excluded.last_assistant, state=excluded.state, file_size=excluded.file_size,
                 file_mtime=excluded.file_mtime, updated_at=excluded.updated_at, entrypoint=excluded.entrypoint, first_prompt=excluded.first_prompt"#,
            params![
                s.path.to_string_lossy(),
                s.id,
                s.harness.label(),
                s.cwd,
                s.title,
                s.model,
                ts(s.started),
                ts(s.last_activity),
                s.usage.input as i64,
                s.usage.cache_read as i64,
                s.usage.cache_write as i64,
                s.usage.cache_write_1h as i64,
                s.usage.output as i64,
                s.cost_usd,
                s.unpriced as i64,
                s.turns as i64,
                s.messages as i64,
                s.tool_calls as i64,
                s.subagents as i64,
                s.last_prompt.as_deref().map(|p| clamp(p, 500)),
                s.last_assistant.as_deref().map(|p| clamp(p, 500)),
                state_to_str(&s.state),
                s.file_size as i64,
                s.file_mtime,
                Utc::now().timestamp(),
                s.entrypoint,
                s.first_prompt.as_deref().map(|p| clamp(p, 500)),
            ],
        )?;
        Ok(())
    }

    fn row_to_summary(row: &rusqlite::Row) -> rusqlite::Result<SessionSummary> {
        Ok(SessionSummary {
            path: std::path::PathBuf::from(row.get::<_, String>(0)?),
            id: row.get(1)?,
            harness: HarnessKind::parse(&row.get::<_, String>(2)?).unwrap_or(HarnessKind::Custom),
            cwd: row.get(3)?,
            title: row.get(4)?,
            model: row.get(5)?,
            started: from_ts(row.get(6)?),
            last_activity: from_ts(row.get(7)?),
            usage: Usage {
                input: row.get::<_, i64>(8)? as u64,
                cache_read: row.get::<_, i64>(9)? as u64,
                cache_write: row.get::<_, i64>(10)? as u64,
                cache_write_1h: row.get::<_, i64>(11)? as u64,
                output: row.get::<_, i64>(12)? as u64,
            },
            cost_usd: row.get(13)?,
            unpriced: row.get::<_, i64>(14)? != 0,
            turns: row.get::<_, i64>(15)? as u32,
            messages: row.get::<_, i64>(16)? as u32,
            tool_calls: row.get::<_, i64>(17)? as u32,
            subagents: row.get::<_, i64>(18)? as u32,
            last_prompt: row.get(19)?,
            last_assistant: row.get(20)?,
            state: state_from_str(&row.get::<_, String>(21)?),
            file_size: row.get::<_, i64>(22)? as u64,
            file_mtime: row.get(23)?,
            entrypoint: row.get(24)?,
            first_prompt: row.get(25)?,
        })
    }

    const COLS: &'static str = "path,id,harness,cwd,title,model,started,last_activity,input_tokens,cache_read,cache_write,cache_write_1h,output_tokens,cost_usd,unpriced,turns,messages,tool_calls,subagents,last_prompt,last_assistant,state,file_size,file_mtime,entrypoint,first_prompt";

    pub fn all_sessions(&self) -> Result<Vec<SessionSummary>> {
        let mut st = self.conn.prepare(&format!("SELECT {} FROM sessions ORDER BY last_activity DESC", Self::COLS))?;
        let rows = st.query_map([], Self::row_to_summary)?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn session_by_path(&self, path: &Path) -> Result<Option<SessionSummary>> {
        let mut st = self.conn.prepare(&format!("SELECT {} FROM sessions WHERE path=?1", Self::COLS))?;
        Ok(st.query_row(params![path.to_string_lossy()], Self::row_to_summary).optional()?)
    }

    pub fn delete_session(&self, path: &Path) -> Result<()> {
        self.conn.execute("DELETE FROM sessions WHERE path=?1", params![path.to_string_lossy()])?;
        Ok(())
    }

    pub fn record_instance_spawn(&self, id: u32, harness: HarnessKind, command: &str, cwd: &str, session_id: Option<&str>) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO instances (id,harness,command,cwd,session_id,spawned_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![id, harness.label(), command, cwd, session_id, Utc::now().timestamp()],
        )?;
        Ok(())
    }

    pub fn record_instance_exit(&self, id: u32, code: Option<i64>) -> Result<()> {
        self.conn.execute("UPDATE instances SET exited_at=?2, exit_code=?3 WHERE id=?1", params![id, Utc::now().timestamp(), code])?;
        Ok(())
    }

    pub fn record_instance_session(&self, id: u32, session_id: &str) -> Result<()> {
        self.conn.execute("UPDATE instances SET session_id=?2 WHERE id=?1", params![id, session_id])?;
        Ok(())
    }

    /// Aggregate stats over sessions with activity since `since` (unix secs).
    pub fn totals_since(&self, since: i64) -> Result<Vec<(String, u64, Usage, f64)>> {
        let mut st = self.conn.prepare(
            "SELECT harness, COUNT(*), SUM(input_tokens), SUM(cache_read), SUM(cache_write), SUM(output_tokens), SUM(cost_usd)
             FROM sessions WHERE COALESCE(last_activity,0) >= ?1 GROUP BY harness ORDER BY harness",
        )?;
        let rows = st.query_map(params![since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                Usage {
                    input: r.get::<_, i64>(2)? as u64,
                    cache_read: r.get::<_, i64>(3)? as u64,
                    cache_write: r.get::<_, i64>(4)? as u64,
                    output: r.get::<_, i64>(5)? as u64,
                    cache_write_1h: 0,
                },
                r.get::<_, f64>(6)?,
            ))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }
}
