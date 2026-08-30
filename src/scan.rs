//! Background discovery of session transcripts. Polls file metadata once a
//! second (cheap: a few hundred stats) and re-parses only what changed.

use crate::config::Config;
use crate::harness;
use crate::model::*;
use crate::store::Store;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

pub enum ScanEvent {
    /// Cached summaries from the store, sent once at startup for an instant first paint.
    Summaries(Vec<SessionSummary>),
    /// A (re)parsed session. `root` is present when the tree is wanted.
    Session(Box<ParsedSession>),
    Removed(PathBuf),
    /// Wall time of one discovery+parse pass.
    Pass { files: usize, parsed: usize, ms: u128 },
}

pub enum ScanCmd {
    /// Load (and keep refreshing) the tree for this session.
    WantTree(PathBuf),
    /// Stop keeping a tree for this session.
    DropTree(PathBuf),
    Rescan,
}

pub fn start<E: Send + 'static>(cfg: Config, tx: Sender<E>, map: fn(ScanEvent) -> E) -> Sender<ScanCmd> {
    let (ctx, crx) = std::sync::mpsc::channel::<ScanCmd>();
    std::thread::Builder::new()
        .name("scan".into())
        .spawn(move || run(cfg, tx, map, crx))
        .expect("spawn scan thread");
    ctx
}

fn run<E: Send + 'static>(cfg: Config, tx: Sender<E>, map: fn(ScanEvent) -> E, crx: Receiver<ScanCmd>) {
    let store = Store::open_default().ok();
    let mut known: HashMap<PathBuf, (u64, i64)> = HashMap::new();
    let mut wanted: HashSet<PathBuf> = HashSet::new();

    if let Some(st) = &store {
        if let Ok(all) = st.all_sessions() {
            for s in &all {
                known.insert(s.path.clone(), (s.file_size, s.file_mtime));
            }
            let _ = tx.send(map(ScanEvent::Summaries(all)));
        }
    }

    let mut first = true;
    loop {
        // Drain commands.
        let mut force = first;
        let mut deadline = Instant::now() + Duration::from_millis(if first { 0 } else { 1000 });
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match crx.recv_timeout(deadline - now) {
                Ok(ScanCmd::WantTree(p)) => {
                    if wanted.insert(p.clone()) {
                        // Parse right away so the UI can expand it.
                        known.remove(&p);
                        deadline = Instant::now();
                    }
                }
                Ok(ScanCmd::DropTree(p)) => {
                    wanted.remove(&p);
                }
                Ok(ScanCmd::Rescan) => {
                    force = true;
                    known.clear();
                    deadline = Instant::now();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                Err(_) => return,
            }
        }

        let t0 = Instant::now();
        let mut found = harness::discover_all(&cfg);
        found.sort_by(|a, b| b.mtime.cmp(&a.mtime));
        let recent: HashSet<PathBuf> = found.iter().take(cfg.recent_limit).map(|d| d.path.clone()).collect();
        let mut seen: HashSet<PathBuf> = HashSet::with_capacity(found.len());
        let mut parsed = 0usize;
        for d in &found {
            seen.insert(d.path.clone());
            let changed = known.get(&d.path).map(|(s, m)| *s != d.size || *m != d.mtime).unwrap_or(true);
            if !changed && !force {
                continue;
            }
            let want_tree = wanted.contains(&d.path) || recent.contains(&d.path);
            // Unchanged-but-forced files with a cached summary need no reparse unless a tree is wanted.
            if !changed && !want_tree {
                continue;
            }
            match harness::parse(d.kind, &d.path) {
                Ok(mut p) => {
                    parsed += 1;
                    known.insert(d.path.clone(), (d.size, d.mtime));
                    // Store the signature we used for change detection, not the raw file's.
                    p.summary.file_size = d.size;
                    p.summary.file_mtime = d.mtime;
                    if let Some(st) = &store {
                        let _ = st.upsert_session(&p.summary);
                    }
                    if !want_tree {
                        p.root = None;
                    }
                    if tx.send(map(ScanEvent::Session(Box::new(p)))).is_err() {
                        return;
                    }
                }
                Err(_) => {
                    known.insert(d.path.clone(), (d.size, d.mtime));
                }
            }
        }
        // Removed files.
        let gone: Vec<PathBuf> = known.keys().filter(|p| !seen.contains(*p)).cloned().collect();
        for p in gone {
            known.remove(&p);
            if let Some(st) = &store {
                let _ = st.delete_session(&p);
            }
            let _ = tx.send(map(ScanEvent::Removed(p)));
        }
        let _ = tx.send(map(ScanEvent::Pass { files: found.len(), parsed, ms: t0.elapsed().as_millis() }));
        first = false;
    }
}
