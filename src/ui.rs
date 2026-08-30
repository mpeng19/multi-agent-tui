//! Drawing: the deck (tree + preview), popups, and the attached terminal.

use crate::app::{overlay_rect, App, AttachView, Mode, Row, RowKind, HARNESSES};
use crate::daemon::proto::InstanceInfo;
use crate::md;
use crate::model::*;
use crate::term;
use chrono::Utc;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

const DIM: Color = Color::DarkGray;

pub fn harness_color(k: HarnessKind) -> Color {
    match k {
        HarnessKind::Claude => Color::Rgb(217, 119, 87),
        HarnessKind::Codex => Color::Rgb(120, 170, 255),
        HarnessKind::Pi => Color::Rgb(140, 210, 140),
        HarnessKind::Custom => Color::Yellow,
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    app.size = (area.width, area.height);
    if let Mode::Attached = app.mode {
        if app.attached.as_ref().map(|a| a.view == AttachView::Full).unwrap_or(true) {
            draw_attached(f, app, area);
            return;
        }
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    draw_header(f, app, chunks[0]);
    let tree_w = (area.width as f32 * 0.46).round() as u16;
    let tree_w = tree_w.clamp(30, area.width.saturating_sub(30).max(30));
    let body =
        Layout::default().direction(Direction::Horizontal).constraints([Constraint::Length(tree_w), Constraint::Min(20)]).split(chunks[1]);
    draw_tree(f, app, body[0]);
    draw_preview(f, app, body[1]);
    draw_footer(f, app, chunks[2]);
    match &app.mode {
        Mode::Attached => draw_overlay(f, app, area),
        Mode::Spawn(_) => draw_spawn(f, app, area),
        Mode::Confirm { msg, .. } => draw_confirm(f, msg, area),
        Mode::Help => draw_help(f, app, area),
        _ => {}
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let alive = app.instances.iter().filter(|i| i.alive).count();
    let live_sessions = app.sessions.values().filter(|s| app.session_live(s)).count();
    let day_ago = Utc::now() - chrono::Duration::hours(24);
    let cost_24h: f64 = app.sessions.values().filter(|s| s.last_activity.map(|t| t > day_ago).unwrap_or(false)).map(|s| s.cost_usd).sum();
    let mut spans = vec![
        Span::styled(" agentdeck ", Style::default().bold().fg(Color::Black).bg(Color::Rgb(217, 119, 87))),
        Span::raw(" "),
        Span::styled(format!("{alive} live instance{}", if alive == 1 { "" } else { "s" }), Style::default().fg(Color::Green)),
        Span::styled(" · ", Style::default().fg(DIM)),
        Span::raw(format!("{} sessions", app.sessions.len())),
        Span::styled(format!(" ({live_sessions} active)"), Style::default().fg(DIM)),
        Span::styled(" · ", Style::default().fg(DIM)),
        Span::raw(format!("{} last 24h", fmt_cost(cost_24h))),
    ];
    if let Some(fh) = app.filter_harness {
        spans.push(Span::styled(format!("  filter:{fh}"), Style::default().fg(harness_color(fh)).bold()));
    }
    if !app.search.is_empty() || matches!(app.mode, Mode::Search) {
        spans.push(Span::styled(format!("  /{}", app.search), Style::default().fg(Color::Yellow).bold()));
        if matches!(app.mode, Mode::Search) {
            spans.push(Span::styled("▏", Style::default().fg(Color::Yellow)));
        }
    }
    if app.show_all {
        spans.push(Span::styled("  all", Style::default().fg(DIM)));
    }
    let right = match (&app.daemon, &app.daemon_error) {
        (Some(_), _) if app.daemon_stale.is_some() => Span::styled(
            format!("daemon ● stale build {} — Q restarts it ", app.daemon_stale.as_deref().unwrap_or("")),
            Style::default().fg(Color::Yellow),
        ),
        (Some(_), _) => Span::styled("daemon ● ", Style::default().fg(Color::Green)),
        (None, Some(e)) => Span::styled(format!("daemon ✕ {} ", truncate(e, 70)), Style::default().fg(Color::Red)),
        (None, None) => Span::styled("daemon … ", Style::default().fg(DIM)),
    };
    let left = Line::from(spans);
    let lw = left.width() as u16;
    f.render_widget(Paragraph::new(left), area);
    let rw = right.width() as u16;
    if area.width > lw + rw + 1 {
        let r = Rect { x: area.x + area.width - rw, y: area.y, width: rw, height: 1 };
        f.render_widget(Paragraph::new(Line::from(right)), r);
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let line = if let Some((msg, _)) = &app.status {
        Line::from(Span::styled(format!(" {msg}"), Style::default().fg(Color::Yellow)))
    } else {
        let keys: &[(&str, &str)] = match app.mode {
            Mode::Search => &[("enter", "apply"), ("esc", "clear")],
            _ => &[
                ("enter", "attach/resume"),
                ("space", "toggle"),
                ("n", "new"),
                ("x", "kill/delete"),
                ("J/K", "scroll preview"),
                ("m", "markdown"),
                ("f", "filter"),
                ("/", "search"),
                ("?", "help"),
                ("q", "quit"),
            ],
        };
        let mut spans = vec![];
        for (k, d) in keys {
            spans.push(Span::styled(format!(" {k}"), Style::default().fg(Color::Cyan).bold()));
            spans.push(Span::styled(format!(" {d} "), Style::default().fg(DIM)));
        }
        Line::from(spans)
    };
    f.render_widget(Paragraph::new(line), area);
}

fn state_glyph(app: &App, s: Option<&SessionSummary>, inst: Option<&InstanceInfo>) -> Span<'static> {
    if let Some(i) = inst {
        if !i.alive {
            return Span::styled("✕", Style::default().fg(Color::Red));
        }
    }
    let live = s.map(|s| app.session_live(s)).unwrap_or(inst.map(|i| i.alive).unwrap_or(false));
    match s.map(|s| &s.state) {
        Some(SessionState::Working { .. }) if live => Span::styled("●", Style::default().fg(Color::Green)),
        Some(SessionState::WaitingForUser) if live => Span::styled("◐", Style::default().fg(Color::Yellow)),
        _ if inst.map(|i| i.alive).unwrap_or(false) => Span::styled("○", Style::default().fg(Color::Green)),
        _ => Span::styled("·", Style::default().fg(DIM)),
    }
}

fn row_line(app: &App, row: &Row, width: u16, selected: bool) -> Line<'static> {
    let indent = "  ".repeat(row.depth as usize);
    let expander = if row.has_children {
        if row.expanded {
            "▾ "
        } else {
            "▸ "
        }
    } else {
        "  "
    };
    let mut spans: Vec<Span> = vec![Span::raw(indent), Span::styled(expander, Style::default().fg(DIM))];
    let mut right = String::new();
    match &row.kind {
        RowKind::Instance(id) => {
            let inst = app.instance(*id);
            let sess = app.linked_session(*id);
            spans.push(state_glyph(app, sess, inst));
            spans.push(Span::raw(" "));
            if let Some(i) = inst {
                spans.push(Span::styled(format!("#{} ", i.id), Style::default().fg(DIM)));
                spans.push(Span::styled(i.harness.label().to_string(), Style::default().fg(harness_color(i.harness)).bold()));
                spans.push(Span::raw(" "));
                let title = sess.map(|s| s.display_title()).unwrap_or_else(|| {
                    if i.alive {
                        fmt_path(&i.cwd, 30)
                    } else {
                        format!("exited {}", i.exit_code.map(|c| c.to_string()).unwrap_or_default())
                    }
                });
                spans.push(Span::raw(title));
                if let Some(s) = sess {
                    right = format!("{} {}", fmt_cost(s.cost_usd), s.last_activity.map(fmt_ago).unwrap_or_default());
                } else {
                    right = fmt_ago(chrono::DateTime::from_timestamp(i.spawned_at, 0).unwrap_or(Utc::now()));
                }
            }
        }
        RowKind::Session(p) => {
            let sess = app.sessions.get(p);
            spans.push(state_glyph(app, sess, None));
            spans.push(Span::raw(" "));
            if let Some(s) = sess {
                spans.push(Span::styled(s.harness.label().to_string(), Style::default().fg(harness_color(s.harness))));
                if s.is_headless() {
                    spans.push(Span::styled(format!("·{}", s.entrypoint.as_deref().unwrap_or("sdk")), Style::default().fg(DIM)));
                }
                spans.push(Span::raw(" "));
                spans.push(Span::raw(s.display_title()));
                right = format!("{} {}", fmt_cost(s.cost_usd), s.last_activity.map(fmt_ago).unwrap_or_default());
            }
        }
        RowKind::Batch(key) => {
            if let Some(b) = app.batches.get(key) {
                let glyph = if b.working > 0 {
                    Span::styled("●", Style::default().fg(Color::Green))
                } else {
                    Span::styled("⚙", Style::default().fg(DIM))
                };
                spans.push(glyph);
                spans.push(Span::raw(" "));
                spans.push(Span::styled(b.harness.label().to_string(), Style::default().fg(harness_color(b.harness))));
                spans.push(Span::styled(format!("·{}", b.entrypoint), Style::default().fg(DIM)));
                spans.push(Span::styled(format!(" ×{} ", b.members.len()), Style::default().fg(Color::Yellow).bold()));
                spans.push(Span::raw(first_line(&b.template, 60)));
                right = format!("{} {}", fmt_cost(b.cost_usd), b.last_activity.map(fmt_ago).unwrap_or_default());
            }
        }
        RowKind::Agent { sess, path } => {
            if let Some(a) = app.agent_at(sess, path) {
                let glyph = match a.kind {
                    AgentKind::Main => "◆ ",
                    AgentKind::Sub => "↳ ",
                };
                let color = match a.state {
                    SessionState::Working { .. } if app.sessions.get(sess).map(|s| app.session_live(s)).unwrap_or(false) => Color::Green,
                    _ => Color::Magenta,
                };
                spans.push(Span::styled(glyph, Style::default().fg(color)));
                spans.push(Span::styled(truncate(&a.label, 50), Style::default().fg(Color::Magenta)));
                if let Some(t) = &a.agent_type {
                    spans.push(Span::styled(format!(" ({t})"), Style::default().fg(DIM)));
                }
                let (u, c) = a.usage_recursive();
                right = format!("{} tools · {} · {}", a.tool_call_count(), fmt_tokens(u.total()), fmt_cost(c));
            }
        }
        RowKind::Turn { sess, path, turn } => {
            if let Some(t) = app.agent_at(sess, path).and_then(|a| a.turns.get(*turn)) {
                spans.push(Span::styled("› ", Style::default().fg(Color::Cyan)));
                spans.push(Span::raw(first_line(&t.prompt, 70)));
                right = format!("{} tools", t.tool_calls.len());
                if let (Some(a), Some(b)) = (t.started, t.ended) {
                    right = format!("{} · {}", right, fmt_duration(b - a));
                }
            }
        }
        RowKind::Tool { sess, path, turn, tool } => {
            if let Some(tc) = app.agent_at(sess, path).and_then(|a| a.turns.get(*turn)).and_then(|t| t.tool_calls.get(*tool)) {
                let (glyph, color) = match (&tc.result, tc.is_error) {
                    (None, _) => ("⟳ ", Color::Yellow),
                    (Some(_), true) => ("✗ ", Color::Red),
                    (Some(_), false) => ("✓ ", Color::Green),
                };
                spans.push(Span::styled(glyph, Style::default().fg(color)));
                spans.push(Span::styled(tc.name.clone(), Style::default().fg(Color::Blue).bold()));
                spans.push(Span::styled(": ", Style::default().fg(DIM)));
                spans.push(Span::raw(truncate(&tc.summary, 60)));
                if let Some(s) = tc.started {
                    let end = tc.ended.unwrap_or_else(Utc::now);
                    right = fmt_duration(end - s);
                }
            }
        }
    }
    // Fit: truncate the left part to leave room for the right meta.
    let rw = right.width();
    let avail = (width as usize).saturating_sub(rw + 2);
    let mut used = 0usize;
    let mut fitted: Vec<Span> = Vec::with_capacity(spans.len() + 2);
    for s in spans {
        let w = s.content.width();
        if used + w <= avail {
            used += w;
            fitted.push(s);
        } else {
            let room = avail.saturating_sub(used);
            if room > 1 {
                let mut cut = String::new();
                let mut cw = 0;
                for ch in s.content.chars() {
                    let chw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                    if cw + chw >= room {
                        break;
                    }
                    cut.push(ch);
                    cw += chw;
                }
                cut.push('…');
                used += cw + 1;
                fitted.push(Span::styled(cut, s.style));
            }
            break;
        }
    }
    if rw > 0 && used + rw < width as usize {
        let pad = width as usize - used - rw;
        fitted.push(Span::raw(" ".repeat(pad)));
        fitted.push(Span::styled(right, Style::default().fg(DIM)));
    }
    let mut line = Line::from(fitted);
    if selected {
        line = line.style(Style::default().bg(Color::Rgb(50, 50, 60)).add_modifier(Modifier::BOLD));
    }
    line
}

fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Rgb(217, 119, 87)))
        .title(Span::styled(" agents ", Style::default().bold()));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.layout.tree = inner;
    let h = inner.height as usize;
    if h == 0 {
        return;
    }
    if app.selected < app.tree_scroll {
        app.tree_scroll = app.selected;
    } else if app.selected >= app.tree_scroll + h {
        app.tree_scroll = app.selected + 1 - h;
    }
    if app.rows.is_empty() {
        let msg = if app.sessions.is_empty() && app.instances.is_empty() {
            "no sessions found yet — press n to start a harness"
        } else {
            "nothing matches the current filter (esc to clear)"
        };
        f.render_widget(Paragraph::new(Span::styled(msg, Style::default().fg(DIM))).wrap(Wrap { trim: true }), inner);
        return;
    }
    let mut lines = Vec::with_capacity(h);
    for (i, row) in app.rows.iter().enumerate().skip(app.tree_scroll).take(h) {
        lines.push(row_line(app, row, inner.width, i == app.selected));
    }
    f.render_widget(Paragraph::new(lines), inner);
    // Scrollbar hint.
    if app.rows.len() > h {
        let pct = (app.selected as f32 / (app.rows.len() - 1).max(1) as f32 * (h - 1) as f32) as u16;
        let r = Rect { x: area.x + area.width - 1, y: inner.y + pct, width: 1, height: 1 };
        f.render_widget(Paragraph::new(Span::styled("┃", Style::default().fg(Color::Rgb(217, 119, 87)))), r);
    }
}

fn kv(k: &str, v: impl Into<String>) -> Line<'static> {
    Line::from(vec![Span::styled(format!("{k:<11}"), Style::default().fg(DIM)), Span::raw(v.into())])
}

fn usage_lines(u: &Usage, cost: f64, unpriced: bool) -> Vec<Line<'static>> {
    vec![
        Line::from(vec![
            Span::styled(format!("{:<11}", "tokens"), Style::default().fg(DIM)),
            Span::raw(format!("in {}  ", fmt_tokens(u.input))),
            Span::styled(
                format!("cache r {}  w {}  ", fmt_tokens(u.cache_read), fmt_tokens(u.cache_write)),
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(format!("out {}", fmt_tokens(u.output))),
        ]),
        Line::from(vec![
            Span::styled(format!("{:<11}", "cost"), Style::default().fg(DIM)),
            Span::styled(fmt_cost(cost), Style::default().fg(Color::Green).bold()),
            Span::styled(if unpriced { "  (model not in pricing table)" } else { "" }, Style::default().fg(DIM)),
        ]),
    ]
}

fn state_line(s: &SessionState, live: bool) -> Line<'static> {
    let (txt, color) = match s {
        SessionState::Working { tool: Some(t) } if live => (format!("working · running {t}"), Color::Green),
        SessionState::Working { tool: None } if live => ("working · thinking".to_string(), Color::Green),
        SessionState::WaitingForUser if live => ("waiting for your input".to_string(), Color::Yellow),
        SessionState::Working { tool: Some(t) } => (format!("stopped mid-turn (tool {t} has no result)"), DIM),
        SessionState::Working { tool: None } => ("stopped mid-turn".to_string(), DIM),
        SessionState::WaitingForUser => ("idle · last turn complete".to_string(), DIM),
        SessionState::Unknown => ("unknown".to_string(), DIM),
    };
    Line::from(vec![Span::styled(format!("{:<11}", "state"), Style::default().fg(DIM)), Span::styled(txt, Style::default().fg(color))])
}

/// Plain text block (tool input/output): verbatim lines, indented.
fn text_block(title: &str, text: &str, max_lines: usize) -> Vec<Line<'static>> {
    let mut out = vec![Line::from(Span::styled(title.to_string(), Style::default().fg(DIM).italic()))];
    for l in text.lines().take(max_lines) {
        out.push(Line::from(Span::raw(format!("  {l}"))));
    }
    if text.lines().count() > max_lines {
        out.push(Line::from(Span::styled("  …", Style::default().fg(DIM))));
    }
    out
}

/// Prose block (prompts, replies): rendered as Markdown when enabled.
fn prose_block(app: &App, title: &str, text: &str, max_lines: usize) -> Vec<Line<'static>> {
    if !app.markdown {
        return text_block(title, text, max_lines);
    }
    let mut out = vec![Line::from(Span::styled(title.to_string(), Style::default().fg(DIM).italic()))];
    let rendered = md::render(text);
    let n = rendered.len();
    for mut l in rendered.into_iter().take(max_lines) {
        l.spans.insert(0, Span::raw("  "));
        out.push(l);
    }
    if n > max_lines {
        out.push(Line::from(Span::styled("  …", Style::default().fg(DIM))));
    }
    out
}

fn session_lines(app: &App, s: &SessionSummary) -> Vec<Line<'static>> {
    let mut v = vec![];
    v.push(Line::from(Span::styled(s.display_title(), Style::default().bold())));
    v.push(kv(
        "harness",
        format!(
            "{}  ·  {}{}",
            s.harness,
            s.model.as_deref().unwrap_or("?"),
            match s.entrypoint.as_deref() {
                Some(e) => format!("  ·  via {e}"),
                None => String::new(),
            }
        ),
    ));
    v.push(state_line(&s.state, app.session_live(s)));
    v.push(kv("cwd", fmt_path(&s.cwd, 70)));
    v.push(kv("session", s.id.clone()));
    let started = s.started.map(|t| t.with_timezone(&chrono::Local).format("%b %d %H:%M").to_string()).unwrap_or("?".into());
    let last = s.last_activity.map(fmt_ago).unwrap_or("?".into());
    let dur = s.duration().map(fmt_duration).unwrap_or("?".into());
    v.push(kv("time", format!("{started} · last {last} · {dur}")));
    v.push(kv(
        "activity",
        format!("{} turns · {} messages · {} tool calls · {} subagents", s.turns, s.messages, s.tool_calls, s.subagents),
    ));
    v.extend(usage_lines(&s.usage, s.cost_usd, s.unpriced));
    v.push(Line::raw(""));
    if let Some(p) = &s.last_prompt {
        v.extend(prose_block(app, "last prompt", p, 8));
        v.push(Line::raw(""));
    }
    if let Some(a) = &s.last_assistant {
        v.extend(prose_block(app, "last reply", a, 40));
    }
    v
}

fn preview_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let Some(row) = app.selected_row() else {
        return vec![Line::from(Span::styled("select an item", Style::default().fg(DIM)))];
    };
    match &row.kind {
        RowKind::Instance(id) => {
            let mut v = vec![];
            if let Some(i) = app.instance(*id) {
                v.push(Line::from(vec![
                    Span::styled(format!("instance #{} ", i.id), Style::default().bold()),
                    Span::styled(i.harness.label().to_string(), Style::default().fg(harness_color(i.harness)).bold()),
                    Span::styled(
                        if i.alive { "  live" } else { "  exited" },
                        Style::default().fg(if i.alive { Color::Green } else { Color::Red }),
                    ),
                ]));
                let mut cmd = i.command.clone();
                if !i.args.is_empty() {
                    cmd.push(' ');
                    cmd.push_str(&i.args.join(" "));
                }
                v.push(kv("command", truncate(&cmd, 90)));
                v.push(kv("cwd", fmt_path(&i.cwd, 70)));
                v.push(kv(
                    "process",
                    format!(
                        "pid {}  ·  {}x{}  ·  {} viewer{}  ·  started {}",
                        i.pid.map(|p| p.to_string()).unwrap_or("-".into()),
                        i.cols,
                        i.rows,
                        i.attached_clients,
                        if i.attached_clients == 1 { "" } else { "s" },
                        fmt_ago(chrono::DateTime::from_timestamp(i.spawned_at, 0).unwrap_or(Utc::now()))
                    ),
                ));
                if let Some(c) = i.exit_code {
                    v.push(kv("exit", c.to_string()));
                }
            }
            v.push(Line::raw(""));
            match app.linked_session(*id) {
                Some(s) => v.extend(session_lines(app, s)),
                None => {
                    v.push(Line::from(Span::styled("no transcript linked yet (appears after the first prompt)", Style::default().fg(DIM))))
                }
            }
            if let Some((lines, _)) = app.screen_previews.get(id) {
                v.push(Line::raw(""));
                v.push(Line::from(Span::styled(
                    "── screen ".to_string() + &"─".repeat((width as usize).saturating_sub(10)),
                    Style::default().fg(DIM),
                )));
                let mut shown: Vec<&String> = lines.iter().collect();
                while shown.first().map(|l| l.trim().is_empty()).unwrap_or(false) {
                    shown.remove(0);
                }
                for l in shown {
                    v.push(Line::from(Span::styled(truncate(l, width as usize), Style::default().fg(Color::Gray))));
                }
            }
            v
        }
        RowKind::Batch(key) => {
            let Some(b) = app.batches.get(key) else { return vec![] };
            let mut v = vec![Line::from(vec![
                Span::styled(format!("batch of {} headless runs", b.members.len()), Style::default().bold()),
                Span::styled(format!("  {}·{}", b.harness, b.entrypoint), Style::default().fg(harness_color(b.harness))),
            ])];
            v.push(Line::from(Span::styled(
                "separate sessions launched by one script (Agent SDK / exec); not subagents of an interactive session",
                Style::default().fg(DIM),
            )));
            v.push(kv("cwd", fmt_path(&b.common_cwd, 70)));
            let started = b.started.map(|t| t.with_timezone(&chrono::Local).format("%b %d %H:%M").to_string()).unwrap_or("?".into());
            let span = b.started.zip(b.last_activity).map(|(s, e)| fmt_duration(e - s)).unwrap_or("?".into());
            v.push(kv("time", format!("{started} · last {} · spanned {span}", b.last_activity.map(fmt_ago).unwrap_or("?".into()))));
            let mut waiting = 0;
            let mut tools = 0;
            let mut models: Vec<String> = vec![];
            for p in &b.members {
                if let Some(s) = app.sessions.get(p) {
                    if matches!(s.state, SessionState::WaitingForUser) {
                        waiting += 1;
                    }
                    tools += s.tool_calls;
                    if let Some(m) = &s.model {
                        if !models.contains(m) {
                            models.push(m.clone());
                        }
                    }
                }
            }
            v.push(kv("runs", format!("{} working · {} finished · {} tool calls total", b.working, waiting, tools)));
            v.push(kv("model", models.join(", ")));
            v.extend(usage_lines(&b.usage, b.cost_usd, false));
            v.push(kv(
                "per run",
                format!(
                    "{} tokens · {}",
                    fmt_tokens(b.usage.total() / b.members.len().max(1) as u64),
                    fmt_cost(b.cost_usd / b.members.len().max(1) as f64)
                ),
            ));
            v.push(Line::raw(""));
            v.extend(prose_block(app, "prompt template", &b.template, 20));
            v
        }
        RowKind::Session(p) => match app.sessions.get(p) {
            Some(s) => {
                let mut v = session_lines(app, s);
                if !app.trees.contains_key(p) {
                    v.push(Line::raw(""));
                    v.push(Line::from(Span::styled("transcript loading…", Style::default().fg(DIM))));
                }
                v.push(Line::raw(""));
                v.push(Line::from(Span::styled("press r to resume this session in a new instance", Style::default().fg(DIM))));
                v
            }
            None => vec![],
        },
        RowKind::Agent { sess, path } => {
            let Some(a) = app.agent_at(sess, path) else { return vec![] };
            let live = app.sessions.get(sess).map(|s| app.session_live(s)).unwrap_or(false);
            let mut v = vec![];
            v.push(Line::from(vec![
                Span::styled(
                    if a.kind == AgentKind::Main { "main agent " } else { "subagent " },
                    Style::default().fg(Color::Magenta).bold(),
                ),
                Span::styled(a.label.clone(), Style::default().bold()),
            ]));
            if let Some(t) = &a.agent_type {
                v.push(kv("type", t.clone()));
            }
            v.push(kv("model", a.model.clone().unwrap_or("?".into())));
            v.push(state_line(&a.state, live));
            let dur = a.started.zip(a.last_activity).map(|(s, e)| fmt_duration(e - s)).unwrap_or("?".into());
            v.push(kv("time", format!("{} · {}", a.last_activity.map(fmt_ago).unwrap_or("?".into()), dur)));
            v.push(kv(
                "activity",
                format!("{} turns · {} tool calls · {} subagents", a.turns.len(), a.tool_call_count(), a.subagent_count()),
            ));
            v.extend(usage_lines(&a.usage, a.cost_usd, false));
            let (ru, rc) = a.usage_recursive();
            if a.subagent_count() > 0 {
                v.push(kv("with subs", format!("{} tokens · {}", fmt_tokens(ru.total()), fmt_cost(rc))));
            }
            if a.kind == AgentKind::Sub {
                if let Some(t) = a.turns.first() {
                    v.push(Line::raw(""));
                    v.extend(prose_block(app, "task", &t.prompt, 20));
                }
            }
            if let Some(t) = a.turns.iter().rev().find(|t| !t.assistant_text.is_empty()) {
                v.push(Line::raw(""));
                v.extend(prose_block(app, "last reply", &t.assistant_text, 40));
            }
            v
        }
        RowKind::Turn { sess, path, turn } => {
            let Some(t) = app.agent_at(sess, path).and_then(|a| a.turns.get(*turn)) else { return vec![] };
            let mut v = vec![Line::from(Span::styled(format!("turn {}", turn + 1), Style::default().bold()))];
            let dur = t.started.zip(t.ended).map(|(s, e)| fmt_duration(e - s)).unwrap_or("?".into());
            v.push(kv("time", format!("{} · {}", t.started.map(fmt_ago).unwrap_or("?".into()), dur)));
            v.push(kv("tools", t.tool_calls.len().to_string()));
            v.extend(usage_lines(&t.usage, t.cost_usd, false));
            v.push(Line::raw(""));
            v.extend(prose_block(app, "prompt", &t.prompt, 40));
            if !t.assistant_text.is_empty() {
                v.push(Line::raw(""));
                v.extend(prose_block(app, "reply", &t.assistant_text, 60));
            }
            v
        }
        RowKind::Tool { sess, path, turn, tool } => {
            let Some(tc) = app.agent_at(sess, path).and_then(|a| a.turns.get(*turn)).and_then(|t| t.tool_calls.get(*tool)) else {
                return vec![];
            };
            let (status, color) = match (&tc.result, tc.is_error) {
                (None, _) => ("running / no result yet", Color::Yellow),
                (Some(_), true) => ("error", Color::Red),
                (Some(_), false) => ("ok", Color::Green),
            };
            let mut v = vec![Line::from(vec![
                Span::styled(tc.name.clone(), Style::default().fg(Color::Blue).bold()),
                Span::raw("  "),
                Span::styled(status, Style::default().fg(color)),
            ])];
            v.push(kv("summary", tc.summary.clone()));
            let dur = tc.started.map(|s| fmt_duration(tc.ended.unwrap_or_else(Utc::now) - s)).unwrap_or("?".into());
            v.push(kv("time", format!("{} · {}", tc.started.map(fmt_ago).unwrap_or("?".into()), dur)));
            if let Some(c) = &tc.child_agent {
                let (u, cost) = c.usage_recursive();
                v.push(kv(
                    "subagent",
                    format!("{} · {} tools · {} tokens · {}", c.label, c.tool_call_count(), fmt_tokens(u.total()), fmt_cost(cost)),
                ));
            }
            v.push(Line::raw(""));
            v.extend(text_block("input", &tc.input, 40));
            if let Some(r) = &tc.result {
                v.push(Line::raw(""));
                v.extend(text_block("result", r, 40));
            }
            v
        }
    }
}

fn draw_preview(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(Span::styled(if app.markdown { " preview · md " } else { " preview " }, Style::default().bold()));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.layout.preview = inner;
    let lines = preview_lines(app, inner.width);
    let p = Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((app.preview_scroll, 0));
    f.render_widget(p, inner);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn draw_spawn(f: &mut Frame, app: &App, area: Rect) {
    let Mode::Spawn(form) = &app.mode else { return };
    let r = centered(area, 70, 11);
    f.render_widget(Clear, r);
    let block = Block::default().borders(Borders::ALL).title(" new instance ").border_style(Style::default().fg(Color::Rgb(217, 119, 87)));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let sel = |i: usize| if form.field == i { Style::default().fg(Color::Yellow).bold() } else { Style::default().fg(DIM) };
    let mut hs: Vec<Span> = vec![Span::styled(format!("{:<9}", "harness"), sel(0))];
    for (i, h) in HARNESSES.iter().enumerate() {
        let on = i == form.harness;
        let mut st = Style::default().fg(harness_color(*h));
        if on {
            st = st.bold().add_modifier(Modifier::REVERSED);
        }
        hs.push(Span::styled(format!(" {} {} ", i + 1, h.label()), st));
        hs.push(Span::raw(" "));
    }
    let cmd = app.cfg.harness(HARNESSES[form.harness]).command.clone();
    let lines = vec![
        Line::from(hs),
        Line::from(vec![
            Span::styled(format!("{:<9}", "cwd"), sel(1)),
            Span::raw(form.cwd.clone()),
            Span::styled(if form.field == 1 { "▏" } else { "" }, Style::default().fg(Color::Yellow)),
        ]),
        Line::from(vec![
            Span::styled(format!("{:<9}", "args"), sel(2)),
            Span::raw(form.args.clone()),
            Span::styled(if form.field == 2 { "▏" } else { "" }, Style::default().fg(Color::Yellow)),
        ]),
        Line::raw(""),
        Line::from(Span::styled(format!("runs: {cmd} {}", form.args), Style::default().fg(DIM))),
        Line::raw(""),
        Line::from(Span::styled("tab/↑↓ fields · ←→ or 1-4 harness · enter launch · esc cancel", Style::default().fg(DIM))),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_confirm(f: &mut Frame, msg: &str, area: Rect) {
    let r = centered(area, (msg.width() as u16 + 6).max(30), 5);
    f.render_widget(Clear, r);
    let block = Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::Red));
    let inner = block.inner(r);
    f.render_widget(block, r);
    f.render_widget(
        Paragraph::new(vec![Line::raw(""), Line::from(msg.to_string()).alignment(Alignment::Center)]).wrap(Wrap { trim: true }),
        inner,
    );
}

fn draw_help(f: &mut Frame, app: &App, area: Rect) {
    let detach = term::key_spec_display(&app.cfg.detach_key);
    let rows = [
        ("j/k ↑/↓", "move"),
        ("h/l ←/→", "collapse / expand (h on a leaf goes to parent)"),
        ("space", "toggle node"),
        ("enter", "attach to a live instance · resume an external session · open node"),
        ("E / C", "expand / collapse whole subtree"),
        ("J/K PgUp/Dn", "scroll the preview"),
        ("m", "toggle markdown rendering in the preview"),
        ("n", "launch a new harness instance"),
        ("r", "resume selected session in a new instance"),
        ("x / X", "live instance: terminate (SIGHUP) / SIGKILL · dead session or batch: delete transcript(s) from disk"),
        ("d", "forget an exited instance without deleting its transcript"),
        ("f", "cycle harness filter"),
        ("a", "show all sessions (not only recent)"),
        ("/", "search title / cwd / model"),
        ("R", "rescan transcripts"),
        ("g / G", "top / bottom"),
        ("esc", "close the overlay (click outside it also works)"),
        (&*detach.to_string(), "overlay → full screen; full screen → back to the deck"),
        ("wheel, S-pgup/dn", "scroll the attached terminal's history"),
        ("q", "quit deck (instances keep running)"),
        ("Q", "quit and shut the daemon down"),
    ];
    let h = rows.len() as u16 + 4;
    let r = centered(area, 72, h);
    f.render_widget(Clear, r);
    let block = Block::default().borders(Borders::ALL).title(" keys ").border_style(Style::default().fg(Color::Rgb(217, 119, 87)));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let mut lines = vec![];
    for (k, d) in rows.iter() {
        lines.push(Line::from(vec![Span::styled(format!("  {k:<11}"), Style::default().fg(Color::Cyan).bold()), Span::raw(d.to_string())]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        format!("  config: {}", crate::config::Config::config_dir().join("config.toml").display()),
        Style::default().fg(DIM),
    )));
    f.render_widget(Paragraph::new(lines), inner);
}

fn attached_title(app: &App, id: u32, max: usize) -> Vec<Span<'static>> {
    let mut spans = vec![];
    if let Some(i) = app.instance(id) {
        spans.push(Span::styled(format!(" #{} {} ", i.id, i.harness), Style::default().fg(harness_color(i.harness)).bold()));
        spans.push(Span::styled(fmt_path(&i.cwd, 30), Style::default().fg(DIM)));
    }
    if let Some(s) = app.linked_session(id) {
        spans.push(Span::styled(" │ ", Style::default().fg(DIM)));
        spans.push(Span::raw(format!(
            "{} · {} tools · {} · {}",
            truncate(&s.display_title(), max),
            s.tool_calls,
            fmt_tokens(s.usage.total()),
            fmt_cost(s.cost_usd)
        )));
        let st = match &s.state {
            SessionState::Working { tool: Some(t) } => format!(" ⟳ {t}"),
            SessionState::Working { tool: None } => " ⟳ thinking".into(),
            SessionState::WaitingForUser => " ◐ waiting".into(),
            SessionState::Unknown => String::new(),
        };
        spans.push(Span::styled(st, Style::default().fg(Color::Yellow)));
    }
    spans.push(Span::raw(" "));
    spans
}

fn draw_overlay(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(a) = &app.attached else { return };
    let r = overlay_rect((area.width, area.height));
    f.render_widget(Clear, r);
    let detach = term::key_spec_display(&app.cfg.detach_key);
    let scrolled = a.scroll;
    let hint = if scrolled > 0 {
        format!(" ↑{scrolled} lines · any key returns to live ")
    } else {
        format!(" esc close · {detach} full screen · wheel/shift-pgup history ")
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if scrolled > 0 { Color::Yellow } else { Color::Rgb(217, 119, 87) }))
        .title(Line::from(attached_title(app, a.id, 24)))
        .title_bottom(Line::from(Span::styled(hint, Style::default().fg(DIM))).alignment(Alignment::Right));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let cursor = term::render_screen(a.parser.screen(), inner, f.buffer_mut());
    if let (Some((x, y)), 0) = (cursor, scrolled) {
        f.set_cursor_position((x, y));
    }
}

fn draw_attached(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(a) = &app.attached else { return };
    let rows = area.height.saturating_sub(1);
    let term_area = Rect { x: area.x, y: area.y, width: area.width, height: rows };
    let cursor = term::render_screen(a.parser.screen(), term_area, f.buffer_mut());
    let scrolled = a.scroll;
    if let (Some((x, y)), 0) = (cursor, scrolled) {
        f.set_cursor_position((x, y));
    }
    let id = a.id;
    let detach = term::key_spec_display(&app.cfg.detach_key);
    let mut spans = vec![Span::styled(" agentdeck ", Style::default().fg(Color::Black).bg(Color::Rgb(217, 119, 87)).bold())];
    spans.extend(attached_title(app, id, 30));
    let right = if scrolled > 0 { format!(" ↑{scrolled} lines · any key returns to live ") } else { format!(" {detach} back to deck ") };
    let line = Line::from(spans);
    let bar = Rect { x: area.x, y: area.y + rows, width: area.width, height: 1 };
    f.render_widget(Paragraph::new(line).style(Style::default().bg(Color::Rgb(30, 30, 36))), bar);
    let rw = right.width() as u16;
    if area.width > rw {
        let r = Rect { x: area.x + area.width - rw, y: bar.y, width: rw, height: 1 };
        f.render_widget(
            Paragraph::new(Span::styled(right, Style::default().fg(Color::Cyan).bold())).style(Style::default().bg(Color::Rgb(30, 30, 36))),
            r,
        );
    }
}
