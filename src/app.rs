//! Application state and event handling for the deck TUI.

use crate::client::{DaemonClient, DaemonInfo};
use crate::config::Config;
use crate::daemon::proto::{Event as DEvent, InstanceInfo, Request};
use crate::harness;
use crate::model::*;
use crate::scan::{ScanCmd, ScanEvent};
use crate::term;
use chrono::Utc;
use crossterm::event::{Event as CEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub enum AppEvent {
    Input(CEvent),
    Daemon(DEvent),
    DaemonClosed(String),
    Scan(ScanEvent),
    Tick,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    Instance(u32),
    Session(PathBuf),
    /// A group of headless (SDK / exec) runs launched by the same script.
    Batch(String),
    Agent {
        sess: PathBuf,
        path: Vec<(usize, usize)>,
    },
    Turn {
        sess: PathBuf,
        path: Vec<(usize, usize)>,
        turn: usize,
    },
    Tool {
        sess: PathBuf,
        path: Vec<(usize, usize)>,
        turn: usize,
        tool: usize,
    },
}

#[derive(Clone, Debug)]
pub struct Row {
    pub key: String,
    pub depth: u16,
    pub kind: RowKind,
    pub has_children: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AttachView {
    /// Popup box over the deck (75% of the terminal).
    Overlay,
    /// Whole terminal, one status line at the bottom.
    Full,
}

pub struct Attached {
    pub id: u32,
    pub parser: vt100::Parser,
    pub view: AttachView,
    /// Lines scrolled back into history (0 = live).
    pub scroll: usize,
}

/// Size of the overlay box for a terminal of `size` (cols, rows): 75% each way, clamped so
/// it stays usable in small or narrow terminals.
pub fn overlay_rect(size: (u16, u16)) -> Rect {
    let (w, h) = size;
    let bw = ((w as u32 * 3 / 4) as u16).max(w.min(60)).min(w);
    let bh = ((h as u32 * 3 / 4) as u16).max(h.min(16)).min(h);
    Rect { x: (w - bw) / 2, y: (h - bh) / 2, width: bw, height: bh }
}

/// Headless runs grouped by script (harness + entrypoint + prompt template, split at time gaps).
#[derive(Clone, Debug)]
pub struct Batch {
    pub key: String,
    pub harness: HarnessKind,
    pub entrypoint: String,
    pub members: Vec<PathBuf>,
    pub started: Option<chrono::DateTime<Utc>>,
    pub last_activity: Option<chrono::DateTime<Utc>>,
    pub usage: Usage,
    pub cost_usd: f64,
    pub working: usize,
    pub template: String,
    pub common_cwd: String,
}

pub const HARNESSES: [HarnessKind; 4] = [HarnessKind::Claude, HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Custom];

#[derive(Clone)]
pub struct SpawnForm {
    pub harness: usize,
    pub cwd: String,
    pub args: String,
    pub field: usize,
}

pub enum ConfirmAction {
    Kill(u32, bool),
    /// Stop the (stale) daemon and start one from this binary.
    RestartDaemon,
    /// Wipe transcripts from disk; optionally also forget an exited instance.
    DeleteSessions(Vec<PathBuf>, Option<u32>),
    Shutdown,
}

pub enum Mode {
    Deck,
    Attached,
    Spawn(SpawnForm),
    Confirm { msg: String, action: ConfirmAction },
    Help,
    Search,
}

#[derive(Default, Clone, Copy)]
pub struct Layout {
    pub tree: Rect,
    pub preview: Rect,
}

pub struct App {
    pub cfg: Config,
    pub daemon: Option<DaemonClient>,
    pub daemon_error: Option<String>,
    /// Version of a running daemon that was built from a different binary.
    pub daemon_stale: Option<String>,
    pub tx: Sender<AppEvent>,
    pub instances: Vec<InstanceInfo>,
    pub sessions: BTreeMap<PathBuf, SessionSummary>,
    pub trees: HashMap<PathBuf, AgentNode>,
    pub scan_tx: Sender<ScanCmd>,
    pub wanted: HashSet<PathBuf>,
    pub expanded: HashSet<String>,
    pub rows: Vec<Row>,
    pub rows_dirty: bool,
    pub selected: usize,
    pub tree_scroll: usize,
    pub preview_scroll: u16,
    pub mode: Mode,
    pub markdown: bool,
    pub attached: Option<Attached>,
    pub pending_attach: bool,
    pub attach_when_listed: Option<u32>,
    pub screen_previews: HashMap<u32, (Vec<String>, (u16, u16))>,
    pub status: Option<(String, Instant)>,
    pub filter_harness: Option<HarnessKind>,
    pub search: String,
    pub show_all: bool,
    pub should_quit: bool,
    pub size: (u16, u16),
    pub layout: Layout,
    pub last_click: Option<(usize, Instant)>,
    pub scan_info: (usize, usize, u128),
    pub links: HashMap<u32, PathBuf>,
    pub start_cwd: String,
    pub batches: HashMap<String, Batch>,
}

impl App {
    pub fn new(
        cfg: Config,
        scan_tx: Sender<ScanCmd>,
        tx: Sender<AppEvent>,
        daemon: Option<DaemonClient>,
        daemon_error: Option<String>,
        size: (u16, u16),
    ) -> App {
        let markdown = cfg.markdown;
        App {
            cfg,
            daemon,
            daemon_error,
            daemon_stale: None,
            tx,
            instances: vec![],
            sessions: BTreeMap::new(),
            trees: HashMap::new(),
            scan_tx,
            wanted: HashSet::new(),
            expanded: HashSet::new(),
            rows: vec![],
            rows_dirty: true,
            selected: 0,
            tree_scroll: 0,
            preview_scroll: 0,
            mode: Mode::Deck,
            markdown,
            attached: None,
            pending_attach: false,
            attach_when_listed: None,
            screen_previews: HashMap::new(),
            status: None,
            filter_harness: None,
            search: String::new(),
            show_all: false,
            should_quit: false,
            size,
            layout: Layout::default(),
            last_click: None,
            scan_info: (0, 0, 0),
            links: HashMap::new(),
            batches: HashMap::new(),
            start_cwd: std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        }
    }

    /// Take over the handshake result: instance list and staleness.
    pub fn apply_daemon_info(&mut self, info: Option<DaemonInfo>) {
        if let Some(info) = info {
            self.instances = info.instances.clone();
            self.daemon_stale = if info.is_stale() { Some(info.version.clone()) } else { None };
            self.rows_dirty = true;
        }
    }

    /// Stop the current daemon and connect to a fresh one built from this binary.
    pub fn restart_daemon(&mut self) {
        let res = match self.daemon.take() {
            Some(d) => d.shutdown_and_wait(),
            None => DaemonClient::force_shutdown(),
        };
        if let Err(e) = res {
            self.status(format!("daemon restart: {e:#}"));
        }
        self.instances.clear();
        self.screen_previews.clear();
        let (daemon, err, info) = connect_daemon(&self.tx);
        self.daemon = daemon;
        self.daemon_error = err;
        self.apply_daemon_info(info);
        if self.daemon.is_some() {
            self.status("daemon restarted");
        }
        self.rows_dirty = true;
    }

    pub fn status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    fn send(&mut self, req: Request) {
        let res = match &self.daemon {
            Some(d) => d.send(&req),
            None => Err(anyhow::anyhow!("daemon not connected")),
        };
        if let Err(e) = res {
            self.status(format!("daemon: {e}"));
        }
    }

    // ------------------------------------------------------------------
    // lookups
    // ------------------------------------------------------------------

    pub fn agent_at<'a>(&'a self, sess: &PathBuf, path: &[(usize, usize)]) -> Option<&'a AgentNode> {
        let mut a = self.trees.get(sess)?;
        for (t, c) in path {
            a = a.turns.get(*t)?.tool_calls.get(*c)?.child_agent.as_deref()?;
        }
        Some(a)
    }

    pub fn instance(&self, id: u32) -> Option<&InstanceInfo> {
        self.instances.iter().find(|i| i.id == id)
    }

    pub fn linked_session(&self, id: u32) -> Option<&SessionSummary> {
        self.links.get(&id).and_then(|p| self.sessions.get(p))
    }

    pub fn instance_for_session(&self, path: &PathBuf) -> Option<u32> {
        self.links.iter().find(|(_, p)| *p == path).map(|(id, _)| *id)
    }

    fn relink(&mut self) {
        let mut links = HashMap::new();
        for inst in &self.instances {
            let mut found: Option<PathBuf> = None;
            if let Some(hint) = &inst.session_hint {
                found = self.sessions.values().find(|s| &s.id == hint && s.harness == inst.harness).map(|s| s.path.clone());
            }
            if found.is_none() && inst.harness != HarnessKind::Custom {
                let spawn = chrono::DateTime::from_timestamp(inst.spawned_at - 20, 0).unwrap_or(Utc::now());
                let mut cands: Vec<&SessionSummary> = self
                    .sessions
                    .values()
                    .filter(|s| s.harness == inst.harness && s.cwd == inst.cwd && s.started.map(|t| t >= spawn).unwrap_or(false))
                    .filter(|s| !links.values().any(|p: &PathBuf| *p == s.path))
                    .collect();
                cands.sort_by_key(|s| s.started);
                found = cands.first().map(|s| s.path.clone());
            }
            if let Some(p) = found {
                links.insert(inst.id, p);
            }
        }
        self.links = links;
    }

    pub fn session_live(&self, s: &SessionSummary) -> bool {
        if let Some(id) = self.instance_for_session(&s.path) {
            if self.instance(id).map(|i| i.alive).unwrap_or(false) {
                return true;
            }
        }
        let now = Utc::now().timestamp();
        now - s.file_mtime <= self.cfg.live_window_secs && !matches!(s.state, SessionState::Unknown)
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected)
    }

    // ------------------------------------------------------------------
    // rows
    // ------------------------------------------------------------------

    fn session_visible(&self, s: &SessionSummary) -> bool {
        if let Some(f) = self.filter_harness {
            if s.harness != f {
                return false;
            }
        }
        if !self.search.is_empty() {
            let q = self.search.to_ascii_lowercase();
            let hay = format!("{} {} {} {}", s.display_title(), s.cwd, s.id, s.model.as_deref().unwrap_or("")).to_ascii_lowercase();
            if !hay.contains(&q) {
                return false;
            }
        }
        true
    }

    pub fn rebuild_rows(&mut self) {
        self.relink();
        let prev_key = self.rows.get(self.selected).map(|r| r.key.clone());
        let mut rows: Vec<Row> = Vec::with_capacity(256);

        let mut insts: Vec<InstanceInfo> = self.instances.clone();
        insts.sort_by(|a, b| b.alive.cmp(&a.alive).then(b.id.cmp(&a.id)));
        for inst in &insts {
            if let Some(f) = self.filter_harness {
                if inst.harness != f {
                    continue;
                }
            }
            let key = format!("inst:{}", inst.id);
            let linked = self.links.get(&inst.id).cloned();
            let has_tree = linked.as_ref().map(|p| self.trees.contains_key(p)).unwrap_or(false);
            let expanded = self.expanded.contains(&key);
            rows.push(Row { key: key.clone(), depth: 0, kind: RowKind::Instance(inst.id), has_children: has_tree, expanded });
            if expanded && has_tree {
                let sess = linked.unwrap();
                self.push_agent(&mut rows, &sess, vec![], 1);
            }
        }

        // Sessions not owned by an instance: interactive ones stand alone, headless runs
        // that share a script are folded into a batch row.
        let mut singles: Vec<&SessionSummary> = vec![];
        let mut by_key: HashMap<String, Vec<&SessionSummary>> = HashMap::new();
        for s in self.sessions.values().filter(|s| self.session_visible(s)) {
            if self.instance_for_session(&s.path).is_some() {
                continue;
            }
            match s.batch_key() {
                Some(k) => by_key.entry(k).or_default().push(s),
                None => singles.push(s),
            }
        }
        let mut batches: HashMap<String, Batch> = HashMap::new();
        for (key, mut members) in by_key {
            members.sort_by_key(|s| s.started);
            // Split into runs separated by more than an hour.
            let mut runs: Vec<Vec<&SessionSummary>> = vec![];
            for s in members {
                let gap_ok = runs
                    .last()
                    .and_then(|r| r.last())
                    .and_then(|p| p.started.zip(s.started))
                    .map(|(a, b)| (b - a) <= chrono::Duration::hours(1))
                    .unwrap_or(false);
                if gap_ok {
                    runs.last_mut().unwrap().push(s);
                } else {
                    runs.push(vec![s]);
                }
            }
            for run in runs {
                if run.len() == 1 {
                    singles.push(run[0]);
                    continue;
                }
                let first = run[0];
                let bkey = format!("{key}@{}", first.started.map(|t| t.timestamp()).unwrap_or(0));
                let mut usage = Usage::default();
                let mut cost = 0.0;
                let mut working = 0;
                let mut last: Option<chrono::DateTime<Utc>> = None;
                for s in &run {
                    usage.add(&s.usage);
                    cost += s.cost_usd;
                    if matches!(s.state, SessionState::Working { .. }) && self.session_live(s) {
                        working += 1;
                    }
                    last = last.max(s.last_activity);
                }
                batches.insert(
                    bkey.clone(),
                    Batch {
                        key: bkey,
                        harness: first.harness,
                        entrypoint: first.entrypoint.clone().unwrap_or_default(),
                        members: run.iter().map(|s| s.path.clone()).collect(),
                        started: first.started,
                        last_activity: last,
                        usage,
                        cost_usd: cost,
                        working,
                        template: first.first_prompt.clone().or(first.last_prompt.clone()).unwrap_or_default(),
                        common_cwd: common_prefix(run.iter().map(|s| s.cwd.as_str())),
                    },
                );
            }
        }
        enum Item<'a> {
            S(&'a SessionSummary),
            B(String),
        }
        let mut items: Vec<(Option<chrono::DateTime<Utc>>, Item)> = singles.into_iter().map(|s| (s.last_activity, Item::S(s))).collect();
        items.extend(batches.values().map(|b| (b.last_activity, Item::B(b.key.clone()))));
        items.sort_by_key(|a| std::cmp::Reverse(a.0));
        let limit = if self.show_all { usize::MAX } else { self.cfg.recent_limit };
        for (_, item) in items.into_iter().take(limit) {
            match item {
                Item::S(s) => {
                    let key = format!("sess:{}", s.path.display());
                    let has_tree = self.trees.contains_key(&s.path);
                    let expanded = self.expanded.contains(&key);
                    rows.push(Row { key, depth: 0, kind: RowKind::Session(s.path.clone()), has_children: true, expanded });
                    if expanded && has_tree {
                        let p = s.path.clone();
                        self.push_agent(&mut rows, &p, vec![], 1);
                    }
                }
                Item::B(bkey) => {
                    let b = &batches[&bkey];
                    let key = format!("batch:{bkey}");
                    let expanded = self.expanded.contains(&key);
                    rows.push(Row { key, depth: 0, kind: RowKind::Batch(bkey.clone()), has_children: true, expanded });
                    if expanded {
                        let mut members: Vec<&SessionSummary> = b.members.iter().filter_map(|p| self.sessions.get(p)).collect();
                        members.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
                        for s in members {
                            let key = format!("sess:{}", s.path.display());
                            let has_tree = self.trees.contains_key(&s.path);
                            let expanded = self.expanded.contains(&key);
                            rows.push(Row { key, depth: 1, kind: RowKind::Session(s.path.clone()), has_children: true, expanded });
                            if expanded && has_tree {
                                let p = s.path.clone();
                                self.push_agent(&mut rows, &p, vec![], 2);
                            }
                        }
                    }
                }
            }
        }
        self.batches = batches;

        self.rows = rows;
        self.rows_dirty = false;
        if let Some(k) = prev_key {
            if let Some(i) = self.rows.iter().position(|r| r.key == k) {
                self.selected = i;
            }
        }
        if self.selected >= self.rows.len() {
            self.selected = self.rows.len().saturating_sub(1);
        }
    }

    fn push_agent(&self, rows: &mut Vec<Row>, sess: &PathBuf, path: Vec<(usize, usize)>, depth: u16) {
        let Some(agent) = self.agent_at(sess, &path) else { return };
        let pkey = path_key(&path);
        let key = format!("agent:{}:{}", sess.display(), pkey);
        let expanded = self.expanded.contains(&key);
        rows.push(Row {
            key,
            depth,
            kind: RowKind::Agent { sess: sess.clone(), path: path.clone() },
            has_children: !agent.turns.is_empty(),
            expanded,
        });
        if !expanded {
            return;
        }
        for (ti, turn) in agent.turns.iter().enumerate() {
            let tkey = format!("turn:{}:{}:{}", sess.display(), pkey, ti);
            let texp = self.expanded.contains(&tkey);
            rows.push(Row {
                key: tkey,
                depth: depth + 1,
                kind: RowKind::Turn { sess: sess.clone(), path: path.clone(), turn: ti },
                has_children: !turn.tool_calls.is_empty(),
                expanded: texp,
            });
            if !texp {
                continue;
            }
            for (ci, tc) in turn.tool_calls.iter().enumerate() {
                let ckey = format!("tool:{}:{}:{}:{}", sess.display(), pkey, ti, ci);
                let cexp = self.expanded.contains(&ckey);
                let has_child = tc.child_agent.is_some();
                rows.push(Row {
                    key: ckey,
                    depth: depth + 2,
                    kind: RowKind::Tool { sess: sess.clone(), path: path.clone(), turn: ti, tool: ci },
                    has_children: has_child,
                    expanded: cexp,
                });
                if cexp && has_child {
                    let mut p2 = path.clone();
                    p2.push((ti, ci));
                    self.push_agent(rows, sess, p2, depth + 3);
                }
            }
        }
    }

    /// Path of the session that backs a row, if any.
    pub fn row_session(&self, row: &Row) -> Option<PathBuf> {
        match &row.kind {
            RowKind::Instance(id) => self.links.get(id).cloned(),
            RowKind::Session(p) => Some(p.clone()),
            RowKind::Batch(_) => None,
            RowKind::Agent { sess, .. } | RowKind::Turn { sess, .. } | RowKind::Tool { sess, .. } => Some(sess.clone()),
        }
    }

    fn want_tree(&mut self, p: PathBuf) {
        if self.wanted.insert(p.clone()) {
            let _ = self.scan_tx.send(ScanCmd::WantTree(p));
        }
    }

    fn ensure_tree_for_selected(&mut self) {
        if let Some(row) = self.selected_row().cloned() {
            if let Some(p) = self.row_session(&row) {
                if !self.trees.contains_key(&p) {
                    self.want_tree(p);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // expansion / navigation
    // ------------------------------------------------------------------

    fn set_expanded(&mut self, key: &str, on: bool) {
        if on {
            self.expanded.insert(key.to_string());
        } else {
            self.expanded.remove(key);
        }
        self.rows_dirty = true;
    }

    fn expand_root_default(&mut self, sess: &PathBuf) {
        // Expanding a root also opens the main agent and its latest turn.
        let akey = format!("agent:{}:", sess.display());
        self.expanded.insert(akey);
        if let Some(root) = self.trees.get(sess) {
            if !root.turns.is_empty() {
                self.expanded.insert(format!("turn:{}::{}", sess.display(), root.turns.len() - 1));
            }
        }
    }

    pub fn toggle_selected(&mut self) {
        let Some(row) = self.selected_row().cloned() else { return };
        let on = !row.expanded;
        if on {
            if let Some(p) = self.row_session(&row) {
                if !self.trees.contains_key(&p) {
                    self.want_tree(p.clone());
                    self.status("loading transcript…");
                }
                if matches!(row.kind, RowKind::Instance(_) | RowKind::Session(_)) {
                    self.expand_root_default(&p);
                }
            }
        }
        self.set_expanded(&row.key, on);
    }

    fn expand_all_under(&mut self) {
        let Some(row) = self.selected_row().cloned() else { return };
        let Some(sess) = self.row_session(&row) else { return };
        if !self.trees.contains_key(&sess) {
            self.want_tree(sess);
            return;
        }
        let prefix_path = match &row.kind {
            RowKind::Instance(_) | RowKind::Session(_) | RowKind::Batch(_) => vec![],
            RowKind::Agent { path, .. } | RowKind::Turn { path, .. } | RowKind::Tool { path, .. } => path.clone(),
        };
        self.expanded.insert(row.key.clone());
        let mut keys = vec![];
        if let Some(a) = self.agent_at(&sess, &prefix_path) {
            collect_keys(&sess, &prefix_path, a, &mut keys);
        }
        for k in keys {
            self.expanded.insert(k);
        }
        self.rows_dirty = true;
    }

    fn collapse_subtree(&mut self) {
        let Some(row) = self.selected_row().cloned() else { return };
        let keys: Vec<String> = self.rows[self.selected + 1..].iter().take_while(|r| r.depth > row.depth).map(|r| r.key.clone()).collect();
        for k in keys {
            self.expanded.remove(&k);
        }
        self.expanded.remove(&row.key);
        self.rows_dirty = true;
    }

    fn move_sel(&mut self, delta: i64) {
        if self.rows.is_empty() {
            return;
        }
        let n = self.rows.len() as i64;
        let cur = self.selected as i64;
        self.selected = (cur + delta).clamp(0, n - 1) as usize;
        self.preview_scroll = 0;
        self.ensure_tree_for_selected();
    }

    fn select_parent(&mut self) {
        let Some(row) = self.selected_row() else { return };
        let d = row.depth;
        if d == 0 {
            return;
        }
        let mut i = self.selected;
        while i > 0 {
            i -= 1;
            if self.rows[i].depth < d {
                self.selected = i;
                self.preview_scroll = 0;
                return;
            }
        }
    }

    // ------------------------------------------------------------------
    // instances
    // ------------------------------------------------------------------

    /// (rows, cols) the PTY gets for a given view.
    pub fn term_size_for(&self, view: AttachView) -> (u16, u16) {
        match view {
            AttachView::Full => (self.size.1.saturating_sub(1).max(2), self.size.0.max(10)),
            AttachView::Overlay => {
                let r = overlay_rect(self.size);
                (r.height.saturating_sub(2).max(2), r.width.saturating_sub(2).max(10))
            }
        }
    }

    pub fn term_size_for_attach(&self) -> (u16, u16) {
        self.term_size_for(self.default_view())
    }

    fn default_view(&self) -> AttachView {
        if self.cfg.attach_mode.eq_ignore_ascii_case("full") {
            AttachView::Full
        } else {
            AttachView::Overlay
        }
    }

    pub fn attach(&mut self, id: u32) {
        if self.daemon.is_none() {
            self.status("daemon not connected");
            return;
        }
        let Some(inst) = self.instance(id) else { return };
        if !inst.alive {
            self.status("instance has exited (d to remove)");
            return;
        }
        let view = self.default_view();
        let (rows, cols) = self.term_size_for(view);
        self.attached = Some(Attached { id, parser: vt100::Parser::new(rows, cols, 5000), view, scroll: 0 });
        self.mode = Mode::Attached;
        self.send(Request::Attach { id, rows, cols });
    }

    /// Switch between the overlay box and the full screen, resizing the PTY to match.
    pub fn set_attach_view(&mut self, view: AttachView) {
        let (rows, cols) = self.term_size_for(view);
        let Some(a) = &mut self.attached else { return };
        if a.view == view {
            return;
        }
        a.view = view;
        a.scroll = 0;
        a.parser.screen_mut().set_scrollback(0);
        a.parser.screen_mut().set_size(rows, cols);
        let id = a.id;
        self.send(Request::Resize { id, rows, cols });
    }

    fn scroll_attached(&mut self, delta: i64) {
        let Some(a) = &mut self.attached else { return };
        let want = (a.scroll as i64).saturating_add(delta).max(0) as usize;
        a.parser.screen_mut().set_scrollback(want);
        a.scroll = a.parser.screen().scrollback();
    }

    pub fn detach(&mut self) {
        if let Some(a) = self.attached.take() {
            self.send(Request::Detach { id: a.id });
            // Keep the instance selected in the deck.
            if let Some(i) = self.rows.iter().position(|r| r.kind == RowKind::Instance(a.id)) {
                self.selected = i;
            }
        }
        self.mode = Mode::Deck;
    }

    fn spawn_from_form(&mut self, form: SpawnForm) {
        let kind = HARNESSES[form.harness % HARNESSES.len()];
        let extra: Vec<String> = form.args.split_whitespace().map(str::to_string).collect();
        let (command, args, hint) = harness::launch_command(&self.cfg, kind, &extra);
        let cwd = expand_tilde(form.cwd.trim());
        let (rows, cols) = self.term_size_for_attach();
        self.pending_attach = true;
        self.send(Request::Spawn { harness: kind, command, args, cwd, session_hint: hint, rows, cols, name: None });
    }

    fn resume_selected(&mut self) {
        let Some(row) = self.selected_row().cloned() else { return };
        let Some(p) = self.row_session(&row) else {
            self.status("nothing to resume");
            return;
        };
        let Some(s) = self.sessions.get(&p).cloned() else { return };
        if let Some(id) = self.instance_for_session(&p) {
            if self.instance(id).map(|i| i.alive).unwrap_or(false) {
                self.attach(id);
                return;
            }
        }
        let Some(extra) = harness::resume_args(s.harness, &s) else {
            self.status("resume not supported for this harness");
            return;
        };
        let (command, args, _) = harness::launch_command(&self.cfg, s.harness, &extra);
        let (rows, cols) = self.term_size_for_attach();
        self.pending_attach = true;
        self.send(Request::Spawn {
            harness: s.harness,
            command,
            args,
            cwd: s.cwd.clone(),
            session_hint: Some(s.id.clone()),
            rows,
            cols,
            name: None,
        });
    }

    /// `x`: a live instance is terminated; anything dead is wiped from disk (after confirmation).
    fn kill_or_delete_selected(&mut self, force: bool) {
        let Some(row) = self.selected_row().cloned() else { return };
        // Live managed instance -> kill.
        if let Some(id) = self.selected_instance_id() {
            if let Some(inst) = self.instance(id).cloned() {
                if inst.alive {
                    self.mode = Mode::Confirm {
                        msg: format!("{} #{} {}? [y/N]", if force { "SIGKILL" } else { "Terminate" }, inst.id, inst.harness),
                        action: ConfirmAction::Kill(id, force),
                    };
                    return;
                }
                // Exited instance: wipe its transcript (if any) and forget it.
                let paths: Vec<PathBuf> = self.links.get(&id).cloned().into_iter().collect();
                let what = if paths.is_empty() { "exited instance".to_string() } else { "exited instance and its transcript".to_string() };
                self.mode =
                    Mode::Confirm { msg: format!("Delete {what} #{id}? [y/N]"), action: ConfirmAction::DeleteSessions(paths, Some(id)) };
                return;
            }
        }
        let (paths, label): (Vec<PathBuf>, String) = match &row.kind {
            RowKind::Batch(key) => {
                let Some(b) = self.batches.get(key) else { return };
                let mut live = 0;
                let paths: Vec<PathBuf> = b
                    .members
                    .iter()
                    .filter(|p| match self.sessions.get(*p) {
                        Some(s) if self.session_live(s) => {
                            live += 1;
                            false
                        }
                        Some(_) => true,
                        None => false,
                    })
                    .cloned()
                    .collect();
                if paths.is_empty() {
                    self.status("all runs in this batch are still live");
                    return;
                }
                let n = paths.len();
                (
                    paths,
                    format!("{n} transcripts in this batch{}", if live > 0 { format!(" ({live} live ones kept)") } else { String::new() }),
                )
            }
            _ => {
                let Some(p) = self.row_session(&row) else {
                    self.status("nothing to delete here");
                    return;
                };
                let Some(s) = self.sessions.get(&p).cloned() else { return };
                if self.session_live(&s) {
                    self.status("session is live outside agentdeck — stop it there first");
                    return;
                }
                (vec![p], format!("transcript \"{}\" ({} · {})", truncate(&s.display_title(), 40), s.harness, fmt_cost(s.cost_usd)))
            }
        };
        self.mode = Mode::Confirm { msg: format!("Delete {label} from disk? [y/N]"), action: ConfirmAction::DeleteSessions(paths, None) };
    }

    fn delete_sessions(&mut self, paths: Vec<PathBuf>, inst: Option<u32>) {
        let mut ok = 0;
        let mut failed = 0;
        for p in paths {
            let kind = self.sessions.get(&p).map(|s| s.harness).unwrap_or(HarnessKind::Claude);
            match harness::delete_session_files(kind, &p) {
                Ok(()) => {
                    ok += 1;
                    self.sessions.remove(&p);
                    self.trees.remove(&p);
                    self.wanted.remove(&p);
                }
                Err(e) => {
                    failed += 1;
                    self.status(format!("delete failed: {e:#}"));
                }
            }
        }
        if let Some(id) = inst {
            self.send(Request::Remove { id });
            self.screen_previews.remove(&id);
        }
        if failed == 0 {
            self.status(if inst.is_some() && ok == 0 {
                "instance removed".to_string()
            } else {
                format!("deleted {ok} transcript{}", if ok == 1 { "" } else { "s" })
            });
        }
        self.rows_dirty = true;
    }

    fn selected_instance_id(&self) -> Option<u32> {
        let row = self.selected_row()?;
        match &row.kind {
            RowKind::Instance(id) => Some(*id),
            RowKind::Session(p) => self.instance_for_session(p),
            RowKind::Batch(_) => None,
            RowKind::Agent { sess, .. } | RowKind::Turn { sess, .. } | RowKind::Tool { sess, .. } => self.instance_for_session(sess),
        }
    }

    fn open_spawn_form(&mut self) {
        let cwd = self
            .selected_row()
            .and_then(|r| match &r.kind {
                RowKind::Instance(id) => self.instance(*id).map(|i| i.cwd.clone()),
                _ => self.row_session(r).and_then(|p| self.sessions.get(&p)).map(|s| s.cwd.clone()),
            })
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| self.start_cwd.clone());
        let harness = self
            .selected_row()
            .and_then(|r| match &r.kind {
                RowKind::Instance(id) => self.instance(*id).map(|i| i.harness),
                _ => self.row_session(r).and_then(|p| self.sessions.get(&p)).map(|s| s.harness),
            })
            .and_then(|h| HARNESSES.iter().position(|k| *k == h))
            .unwrap_or(0);
        self.mode = Mode::Spawn(SpawnForm { harness, cwd, args: String::new(), field: 1 });
    }

    // ------------------------------------------------------------------
    // event dispatch
    // ------------------------------------------------------------------

    pub fn handle(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Tick => self.on_tick(),
            AppEvent::Scan(e) => self.on_scan(e),
            AppEvent::Daemon(e) => self.on_daemon(e),
            AppEvent::DaemonClosed(why) => {
                self.daemon = None;
                self.daemon_error = Some(why);
                self.instances.clear();
                if matches!(self.mode, Mode::Attached) {
                    self.detach();
                }
                self.rows_dirty = true;
            }
            AppEvent::Input(e) => self.on_input(e),
        }
        if self.rows_dirty {
            self.rebuild_rows();
        }
    }

    fn on_tick(&mut self) {
        if let Some((_, t)) = &self.status {
            if t.elapsed() > Duration::from_secs(4) {
                self.status = None;
            }
        }
        if matches!(self.mode, Mode::Deck) {
            if let Some(id) = self.selected_instance_id() {
                if self.instance(id).map(|i| i.alive).unwrap_or(false) {
                    let lines = self.layout.preview.height.max(8);
                    self.send(Request::ScreenText { id, lines });
                }
            }
        }
        // Live sessions change their "ago" labels; cheap to rebuild.
        self.rows_dirty = true;
    }

    fn on_scan(&mut self, e: ScanEvent) {
        match e {
            ScanEvent::Summaries(list) => {
                for s in list {
                    self.sessions.insert(s.path.clone(), s);
                }
                self.rows_dirty = true;
            }
            ScanEvent::Session(p) => {
                let ParsedSession { summary, root } = *p;
                let path = summary.path.clone();
                if let Some(r) = root {
                    self.trees.insert(path.clone(), r);
                }
                self.sessions.insert(path, summary);
                self.rows_dirty = true;
            }
            ScanEvent::Removed(p) => {
                self.sessions.remove(&p);
                self.trees.remove(&p);
                self.rows_dirty = true;
            }
            ScanEvent::Pass { files, parsed, ms } => {
                self.scan_info = (files, parsed, ms);
            }
        }
    }

    fn on_daemon(&mut self, e: DEvent) {
        match e {
            DEvent::Hello { .. } => {}
            DEvent::Instances(list) => {
                self.instances = list;
                self.rows_dirty = true;
            }
            DEvent::Spawned { id } => {
                self.status(format!("spawned instance #{id}"));
                if self.pending_attach {
                    self.pending_attach = false;
                    // Instances list may arrive after Spawned; attach on next Instances event if needed.
                    if self.instance(id).is_some() {
                        self.attach(id);
                    } else {
                        self.pending_attach = true;
                        self.attach_when_listed = Some(id);
                    }
                }
            }
            DEvent::Snapshot { id, rows, cols, data, scrollback } => {
                if let Some(a) = &mut self.attached {
                    if a.id == id {
                        a.parser = vt100::Parser::new(rows, cols, 5000);
                        a.scroll = 0;
                        // Seed history: feed the old lines, then scroll them all off the
                        // visible area so the snapshot below lands on a clean screen.
                        if !scrollback.is_empty() {
                            a.parser.process(scrollback.join("\r\n").as_bytes());
                            a.parser.process("\n".repeat(rows as usize).as_bytes());
                        }
                        a.parser.process(&data);
                    }
                }
            }
            DEvent::Output { id, data } => {
                if let Some(a) = &mut self.attached {
                    if a.id == id {
                        a.parser.process(&data);
                    }
                }
            }
            DEvent::ScreenText { id, lines, cursor } => {
                self.screen_previews.insert(id, (lines, cursor));
            }
            DEvent::Exited { id, code } => {
                if self.attached.as_ref().map(|a| a.id == id).unwrap_or(false) {
                    self.detach();
                }
                self.status(format!("instance #{id} exited ({})", code.map(|c| c.to_string()).unwrap_or("?".into())));
                self.screen_previews.remove(&id);
                self.rows_dirty = true;
            }
            DEvent::Error { msg } => {
                self.pending_attach = false;
                self.status(msg);
            }
        }
        if let Some(id) = self.attach_when_listed {
            if self.instance(id).is_some() {
                self.attach_when_listed = None;
                self.pending_attach = false;
                self.attach(id);
            }
        }
    }

    fn on_input(&mut self, e: CEvent) {
        match e {
            CEvent::Resize(w, h) => {
                self.size = (w, h);
                if let Some(view) = self.attached.as_ref().map(|a| a.view) {
                    let (rows, cols) = self.term_size_for(view);
                    if let Some(a) = &mut self.attached {
                        a.parser.screen_mut().set_size(rows, cols);
                        let id = a.id;
                        self.send(Request::Resize { id, rows, cols });
                    }
                }
            }
            CEvent::Key(k) => {
                if k.kind == KeyEventKind::Release {
                    return;
                }
                self.on_key(k);
            }
            CEvent::Mouse(m) => self.on_mouse(m),
            CEvent::Paste(text) => {
                if let Some(a) = &self.attached {
                    let id = a.id;
                    let data = term::encode_paste(&text, a.parser.screen().bracketed_paste());
                    self.send(Request::Input { id, data });
                } else if let Mode::Spawn(f) = &mut self.mode {
                    if f.field == 1 {
                        f.cwd.push_str(text.trim());
                    } else if f.field == 2 {
                        f.args.push_str(&text);
                    }
                } else if let Mode::Search = self.mode {
                    self.search.push_str(text.trim());
                    self.rows_dirty = true;
                }
            }
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        match &self.mode {
            Mode::Attached => self.on_key_attached(k),
            Mode::Spawn(_) => self.on_key_spawn(k),
            Mode::Confirm { .. } => self.on_key_confirm(k),
            Mode::Help => {
                self.mode = Mode::Deck;
            }
            Mode::Search => self.on_key_search(k),
            Mode::Deck => self.on_key_deck(k),
        }
    }

    fn on_key_attached(&mut self, k: KeyEvent) {
        let Some(a) = &self.attached else { return };
        let view = a.view;
        if term::key_matches(&self.cfg.detach_key, &k) {
            match view {
                AttachView::Overlay => self.set_attach_view(AttachView::Full),
                AttachView::Full => self.detach(),
            }
            return;
        }
        if view == AttachView::Overlay && k.code == KeyCode::Esc && k.modifiers.is_empty() {
            self.detach();
            return;
        }
        // Shift+PgUp/PgDn page through history; any other key snaps back to live.
        if k.modifiers.contains(KeyModifiers::SHIFT) && matches!(k.code, KeyCode::PageUp | KeyCode::PageDown) {
            let page = self.attached.as_ref().map(|a| a.parser.screen().size().0 as i64 - 2).unwrap_or(10).max(1);
            self.scroll_attached(if k.code == KeyCode::PageUp { page } else { -page });
            return;
        }
        if self.attached.as_ref().map(|a| a.scroll > 0).unwrap_or(false) {
            self.scroll_attached(i64::MIN / 2);
        }
        let Some(a) = &self.attached else { return };
        let id = a.id;
        if let Some(bytes) = term::encode_key(&k, a.parser.screen().application_cursor()) {
            self.send(Request::Input { id, data: bytes });
        }
    }

    fn on_key_confirm(&mut self, k: KeyEvent) {
        let yes = matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter);
        let mode = std::mem::replace(&mut self.mode, Mode::Deck);
        if let Mode::Confirm { action, .. } = mode {
            if yes {
                match action {
                    ConfirmAction::Kill(id, force) => {
                        self.send(Request::Kill { id, force });
                        self.status(format!("sent {} to #{id}", if force { "SIGKILL" } else { "SIGHUP" }));
                    }
                    ConfirmAction::RestartDaemon => self.restart_daemon(),
                    ConfirmAction::DeleteSessions(paths, inst) => self.delete_sessions(paths, inst),
                    ConfirmAction::Shutdown => {
                        self.send(Request::Shutdown);
                        self.should_quit = true;
                    }
                }
            }
        }
    }

    fn on_key_search(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Esc => {
                self.search.clear();
                self.mode = Mode::Deck;
            }
            KeyCode::Enter => self.mode = Mode::Deck,
            KeyCode::Backspace => {
                self.search.pop();
            }
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => self.search.clear(),
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => self.search.push(c),
            _ => {}
        }
        self.rows_dirty = true;
    }

    fn on_key_spawn(&mut self, k: KeyEvent) {
        let Mode::Spawn(form) = &mut self.mode else { return };
        match k.code {
            KeyCode::Esc => self.mode = Mode::Deck,
            KeyCode::Enter => {
                let f = form.clone();
                self.mode = Mode::Deck;
                self.spawn_from_form(f);
            }
            KeyCode::Tab | KeyCode::Down => form.field = (form.field + 1) % 3,
            KeyCode::BackTab | KeyCode::Up => form.field = (form.field + 2) % 3,
            KeyCode::Left if form.field == 0 => form.harness = (form.harness + HARNESSES.len() - 1) % HARNESSES.len(),
            KeyCode::Right if form.field == 0 => form.harness = (form.harness + 1) % HARNESSES.len(),
            KeyCode::Char(c) if form.field == 0 && c.is_ascii_digit() => {
                let n = c.to_digit(10).unwrap() as usize;
                if (1..=HARNESSES.len()).contains(&n) {
                    form.harness = n - 1;
                }
            }
            KeyCode::Backspace => {
                match form.field {
                    1 => {
                        form.cwd.pop();
                    }
                    2 => {
                        form.args.pop();
                    }
                    _ => {}
                };
            }
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => match form.field {
                1 => form.cwd.clear(),
                2 => form.args.clear(),
                _ => {}
            },
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => match form.field {
                1 => form.cwd.push(c),
                2 => form.args.push(c),
                _ => {}
            },
            _ => {}
        }
    }

    fn on_key_deck(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.layout.preview.height.saturating_sub(2).max(1);
        match k.code {
            KeyCode::Char('J') => self.preview_scroll = self.preview_scroll.saturating_add(3),
            KeyCode::Char('K') => self.preview_scroll = self.preview_scroll.saturating_sub(3),
            KeyCode::PageDown => self.preview_scroll = self.preview_scroll.saturating_add(page),
            KeyCode::PageUp => self.preview_scroll = self.preview_scroll.saturating_sub(page),
            KeyCode::Char('m') => {
                self.markdown = !self.markdown;
                self.status(if self.markdown { "preview: markdown" } else { "preview: plain text" });
            }
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('Q') => {
                let live = self.instances.iter().filter(|i| i.alive).count();
                if self.daemon.is_none() || self.daemon_stale.is_some() {
                    let msg = match &self.daemon_stale {
                        Some(v) => format!(
                            "Restart the daemon? It is build {v}, this deck is {}. {live} live instance{} will be terminated. [y/N]",
                            crate::daemon::proto::BUILD_VERSION,
                            if live == 1 { "" } else { "s" }
                        ),
                        None => "Reconnect / restart the daemon? [y/N]".to_string(),
                    };
                    self.mode = Mode::Confirm { msg, action: ConfirmAction::RestartDaemon };
                } else {
                    self.mode = Mode::Confirm {
                        msg: format!("Shut down the daemon and its {live} live instance{}? [y/N]", if live == 1 { "" } else { "s" }),
                        action: ConfirmAction::Shutdown,
                    };
                }
            }
            KeyCode::Char('c') if ctrl => self.should_quit = true,
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char('j') | KeyCode::Down => self.move_sel(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_sel(-1),
            KeyCode::Char('d') if ctrl => self.move_sel(self.layout.tree.height as i64 / 2),
            KeyCode::Char('u') if ctrl => self.move_sel(-(self.layout.tree.height as i64 / 2)),
            KeyCode::Char('g') | KeyCode::Home => self.move_sel(-(self.rows.len() as i64)),
            KeyCode::Char('G') | KeyCode::End => self.move_sel(self.rows.len() as i64),
            KeyCode::Char('h') | KeyCode::Left => {
                if self.selected_row().map(|r| r.expanded).unwrap_or(false) {
                    self.toggle_selected();
                } else {
                    self.select_parent();
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if self.selected_row().map(|r| !r.expanded).unwrap_or(false) {
                    self.toggle_selected();
                }
            }
            KeyCode::Char(' ') => self.toggle_selected(),
            KeyCode::Enter => self.enter_selected(),
            KeyCode::Char('E') => self.expand_all_under(),
            KeyCode::Char('C') => self.collapse_subtree(),
            KeyCode::Char('n') => self.open_spawn_form(),
            KeyCode::Char('r') => self.resume_selected(),
            KeyCode::Char('x') | KeyCode::Char('X') => self.kill_or_delete_selected(k.code == KeyCode::Char('X')),
            KeyCode::Char('d') => match self.selected_instance_id() {
                Some(id) if self.instance(id).map(|i| !i.alive).unwrap_or(false) => {
                    self.send(Request::Remove { id });
                    self.screen_previews.remove(&id);
                }
                _ => self.status("only exited instances can be removed"),
            },
            KeyCode::Char('f') => {
                self.filter_harness = match self.filter_harness {
                    None => Some(HarnessKind::Claude),
                    Some(HarnessKind::Claude) => Some(HarnessKind::Codex),
                    Some(HarnessKind::Codex) => Some(HarnessKind::Pi),
                    Some(HarnessKind::Pi) => Some(HarnessKind::Custom),
                    Some(HarnessKind::Custom) => None,
                };
                self.rows_dirty = true;
            }
            KeyCode::Char('a') => {
                self.show_all = !self.show_all;
                self.rows_dirty = true;
            }
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
            }
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.rows_dirty = true;
                } else if self.filter_harness.is_some() {
                    self.filter_harness = None;
                    self.rows_dirty = true;
                }
            }
            KeyCode::Char('R') => {
                let _ = self.scan_tx.send(ScanCmd::Rescan);
                self.status("rescanning…");
            }
            _ => {}
        }
    }

    /// Enter: attach to a live instance; resume an external session in a new instance;
    /// otherwise toggle the node.
    fn enter_selected(&mut self) {
        let Some(row) = self.selected_row().cloned() else { return };
        match &row.kind {
            RowKind::Instance(id) => {
                let id = *id;
                if self.instance(id).map(|i| i.alive).unwrap_or(false) {
                    self.attach(id);
                } else {
                    self.toggle_selected();
                }
            }
            RowKind::Session(p) => {
                let Some(s) = self.sessions.get(p).cloned() else { return };
                if let Some(id) = self.instance_for_session(p) {
                    if self.instance(id).map(|i| i.alive).unwrap_or(false) {
                        self.attach(id);
                        return;
                    }
                }
                if self.session_live(&s) {
                    // Running in some other terminal; a second process on the same session would fight it.
                    self.status("session is running outside agentdeck — space/l to browse, r to resume anyway");
                    self.toggle_selected();
                    return;
                }
                if harness::resume_args(s.harness, &s).is_some() {
                    self.status(format!("resuming {} in a new instance…", truncate(&s.display_title(), 40)));
                    self.resume_selected();
                } else {
                    self.toggle_selected();
                }
            }
            _ => self.toggle_selected(),
        }
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        if let Mode::Attached = self.mode {
            self.forward_mouse(m);
            return;
        }
        if !matches!(self.mode, Mode::Deck) {
            return;
        }
        let in_tree = rect_contains(self.layout.tree, m.column, m.row);
        let in_preview = rect_contains(self.layout.preview, m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollDown => {
                if in_preview {
                    self.preview_scroll = self.preview_scroll.saturating_add(3);
                } else if in_tree {
                    self.move_sel(3);
                }
            }
            MouseEventKind::ScrollUp => {
                if in_preview {
                    self.preview_scroll = self.preview_scroll.saturating_sub(3);
                } else if in_tree {
                    self.move_sel(-3);
                }
            }
            MouseEventKind::Down(MouseButton::Left) if in_tree => {
                let idx = self.tree_scroll + (m.row.saturating_sub(self.layout.tree.y)) as usize;
                if idx < self.rows.len() {
                    let double = self.last_click.map(|(i, t)| i == idx && t.elapsed() < Duration::from_millis(450)).unwrap_or(false);
                    self.selected = idx;
                    self.preview_scroll = 0;
                    self.ensure_tree_for_selected();
                    if double {
                        self.enter_selected();
                        self.last_click = None;
                    } else {
                        self.last_click = Some((idx, Instant::now()));
                    }
                }
            }
            _ => {}
        }
    }

    /// Screen area occupied by the attached terminal (absolute coordinates).
    pub fn attached_area(&self) -> Rect {
        match self.attached.as_ref().map(|a| a.view) {
            Some(AttachView::Overlay) => {
                let r = overlay_rect(self.size);
                Rect { x: r.x + 1, y: r.y + 1, width: r.width.saturating_sub(2), height: r.height.saturating_sub(2) }
            }
            _ => Rect { x: 0, y: 0, width: self.size.0, height: self.size.1.saturating_sub(1) },
        }
    }

    fn forward_mouse(&mut self, m: MouseEvent) {
        let Some(a) = &self.attached else { return };
        let area = self.attached_area();
        let inside = rect_contains(area, m.column, m.row);
        if a.view == AttachView::Overlay && !inside {
            if matches!(m.kind, MouseEventKind::Down(_)) {
                self.detach();
            }
            return;
        }
        let screen = a.parser.screen();
        if screen.mouse_protocol_mode() == vt100::MouseProtocolMode::None {
            match m.kind {
                MouseEventKind::ScrollUp => self.scroll_attached(3),
                MouseEventKind::ScrollDown => self.scroll_attached(-3),
                _ => {}
            }
            return;
        }
        if screen.mouse_protocol_encoding() != vt100::MouseProtocolEncoding::Sgr {
            return;
        }
        let id = a.id;
        let (col, row) = (m.column.saturating_sub(area.x), m.row.saturating_sub(area.y));
        let (btn, release) = match m.kind {
            MouseEventKind::Down(MouseButton::Left) => (0, false),
            MouseEventKind::Down(MouseButton::Middle) => (1, false),
            MouseEventKind::Down(MouseButton::Right) => (2, false),
            MouseEventKind::Up(MouseButton::Left) => (0, true),
            MouseEventKind::Up(MouseButton::Middle) => (1, true),
            MouseEventKind::Up(MouseButton::Right) => (2, true),
            MouseEventKind::Drag(MouseButton::Left) => (32, false),
            MouseEventKind::ScrollUp => (64, false),
            MouseEventKind::ScrollDown => (65, false),
            _ => return,
        };
        let mut b = btn;
        if m.modifiers.contains(KeyModifiers::SHIFT) {
            b += 4;
        }
        if m.modifiers.contains(KeyModifiers::ALT) {
            b += 8;
        }
        if m.modifiers.contains(KeyModifiers::CONTROL) {
            b += 16;
        }
        let seq = format!("\x1b[<{};{};{}{}", b, col + 1, row + 1, if release { 'm' } else { 'M' });
        self.send(Request::Input { id, data: seq.into_bytes() });
    }
}

fn collect_keys(sess: &PathBuf, path: &[(usize, usize)], a: &AgentNode, out: &mut Vec<String>) {
    let pkey = path_key(path);
    out.push(format!("agent:{}:{}", sess.display(), pkey));
    for (ti, t) in a.turns.iter().enumerate() {
        out.push(format!("turn:{}:{}:{}", sess.display(), pkey, ti));
        for (ci, tc) in t.tool_calls.iter().enumerate() {
            if let Some(c) = &tc.child_agent {
                out.push(format!("tool:{}:{}:{}:{}", sess.display(), pkey, ti, ci));
                let mut p2 = path.to_vec();
                p2.push((ti, ci));
                collect_keys(sess, &p2, c, out);
            }
        }
    }
}

pub fn path_key(path: &[(usize, usize)]) -> String {
    path.iter().map(|(t, c)| format!("{t}.{c}")).collect::<Vec<_>>().join("/")
}

/// Connect to the daemon; a stale daemon with no live instances is restarted transparently.
pub fn connect_daemon(tx: &Sender<AppEvent>) -> (Option<DaemonClient>, Option<String>, Option<DaemonInfo>) {
    for attempt in 0..2 {
        match DaemonClient::connect(tx.clone(), AppEvent::Daemon, AppEvent::DaemonClosed) {
            Ok((client, info)) => {
                if attempt == 0 && info.is_stale() && !info.has_live_instances() {
                    // Nothing running there: swap it for one built from this binary.
                    let _ = client.shutdown_and_wait();
                    continue;
                }
                return (Some(client), None, Some(info));
            }
            Err(e) => {
                let msg = format!("{e:#}");
                let msg = if msg.contains("handshake") { "daemon is an older build — press Q to restart it".to_string() } else { msg };
                return (None, Some(msg), None);
            }
        }
    }
    (None, Some("daemon restart failed".into()), None)
}

/// Longest common directory prefix of a set of paths.
fn common_prefix<'a>(paths: impl Iterator<Item = &'a str>) -> String {
    let mut acc: Option<Vec<&str>> = None;
    for p in paths {
        let parts: Vec<&str> = p.split('/').collect();
        acc = Some(match acc {
            None => parts,
            Some(a) => a.iter().zip(parts.iter()).take_while(|(x, y)| x == y).map(|(x, _)| *x).collect(),
        });
    }
    let v = acc.unwrap_or_default();
    let s = v.join("/");
    if s.is_empty() {
        "/".into()
    } else {
        s
    }
}

fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

pub fn expand_tilde(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~") {
        format!("{}{}", Config::home().display(), rest)
    } else {
        p.to_string()
    }
}
