//! Minimal Markdown → styled ratatui lines, for previews. Wrapping is left to
//! the `Paragraph` widget; this only handles block structure and inline styles.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

const CODE_BG: Color = Color::Rgb(38, 38, 46);
const CODE_FG: Color = Color::Rgb(220, 220, 225);
const QUOTE: Color = Color::DarkGray;

#[derive(Default)]
struct State {
    lines: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    bold: u8,
    italic: u8,
    strike: u8,
    link: u8,
    code_block: bool,
    quote: u8,
    lists: Vec<Option<u64>>,
    pending_prefix: Option<String>,
    heading: Option<HeadingLevel>,
    in_table_row: bool,
    cell_index: usize,
}

impl State {
    fn style(&self) -> Style {
        let mut s = Style::default();
        if self.code_block {
            return s.fg(CODE_FG).bg(CODE_BG);
        }
        if self.bold > 0 {
            s = s.add_modifier(Modifier::BOLD);
        }
        if self.italic > 0 {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if self.strike > 0 {
            s = s.add_modifier(Modifier::CROSSED_OUT);
        }
        if self.link > 0 {
            s = s.fg(Color::Blue).add_modifier(Modifier::UNDERLINED);
        }
        if let Some(h) = self.heading {
            s = s.add_modifier(Modifier::BOLD);
            s = match h {
                HeadingLevel::H1 | HeadingLevel::H2 => s.fg(Color::Yellow),
                _ => s.fg(Color::Cyan),
            };
        }
        if self.quote > 0 {
            s = s.fg(QUOTE).add_modifier(Modifier::ITALIC);
        }
        s
    }

    fn prefix(&self) -> String {
        let mut p = String::new();
        for _ in 0..self.quote {
            p.push_str("│ ");
        }
        if self.code_block {
            p.push_str("  ");
        }
        p
    }

    fn ensure_line_started(&mut self) {
        if self.cur.is_empty() {
            let mut p = self.prefix();
            if let Some(extra) = self.pending_prefix.take() {
                p.push_str(&extra);
            } else if !self.lists.is_empty() && !self.code_block {
                // continuation inside a list item
                p.push_str(&"  ".repeat(self.lists.len()));
            }
            if !p.is_empty() {
                self.cur.push(Span::styled(p, Style::default().fg(QUOTE)));
            }
        }
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.ensure_line_started();
        let style = self.style();
        self.cur.push(Span::styled(text.to_string(), style));
    }

    fn flush(&mut self) {
        if !self.cur.is_empty() {
            let spans = std::mem::take(&mut self.cur);
            self.lines.push(Line::from(spans));
        }
    }

    fn blank(&mut self) {
        self.flush();
        if self.lines.last().map(|l| !l.spans.is_empty()).unwrap_or(false) {
            self.lines.push(Line::raw(""));
        }
    }
}

/// Render markdown into lines. Falls back to plain lines for anything odd.
pub fn render(text: &str) -> Vec<Line<'static>> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(text, opts);
    let mut st = State::default();
    for ev in parser {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => st.ensure_line_started(),
                Tag::Heading { level, .. } => {
                    st.blank();
                    st.heading = Some(level);
                }
                Tag::BlockQuote(_) => {
                    st.flush();
                    st.quote += 1;
                }
                Tag::CodeBlock(kind) => {
                    st.flush();
                    st.code_block = true;
                    if let CodeBlockKind::Fenced(lang) = kind {
                        if !lang.is_empty() {
                            st.lines.push(Line::from(Span::styled(format!("{}┈ {lang}", st.prefix()), Style::default().fg(QUOTE))));
                        }
                    }
                }
                Tag::List(start) => {
                    st.flush();
                    st.lists.push(start);
                }
                Tag::Item => {
                    st.flush();
                    let depth = st.lists.len().saturating_sub(1);
                    let marker = match st.lists.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{n}. ");
                            *n += 1;
                            m
                        }
                        _ => "• ".to_string(),
                    };
                    st.pending_prefix = Some(format!("{}{}", "  ".repeat(depth), marker));
                }
                Tag::Emphasis => st.italic += 1,
                Tag::Strong => st.bold += 1,
                Tag::Strikethrough => st.strike += 1,
                Tag::Link { .. } => st.link += 1,
                Tag::Image { dest_url, .. } => st.push_text(&format!("[image {dest_url}]")),
                Tag::Table(_) => st.flush(),
                Tag::TableHead => {
                    st.bold += 1;
                    st.in_table_row = true;
                    st.cell_index = 0;
                }
                Tag::TableRow => {
                    st.in_table_row = true;
                    st.cell_index = 0;
                }
                Tag::TableCell => {
                    if st.cell_index > 0 {
                        st.push_text(" │ ");
                    }
                    st.cell_index += 1;
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => st.blank(),
                TagEnd::Heading(_) => {
                    st.heading = None;
                    st.blank();
                }
                TagEnd::BlockQuote(_) => {
                    st.flush();
                    st.quote = st.quote.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    st.flush();
                    st.code_block = false;
                    st.blank();
                }
                TagEnd::List(_) => {
                    st.flush();
                    st.lists.pop();
                    if st.lists.is_empty() {
                        st.blank();
                    }
                }
                TagEnd::Item => st.flush(),
                TagEnd::Emphasis => st.italic = st.italic.saturating_sub(1),
                TagEnd::Strong => st.bold = st.bold.saturating_sub(1),
                TagEnd::Strikethrough => st.strike = st.strike.saturating_sub(1),
                TagEnd::Link => st.link = st.link.saturating_sub(1),
                TagEnd::TableHead => {
                    st.bold = st.bold.saturating_sub(1);
                    st.flush();
                    st.in_table_row = false;
                }
                TagEnd::TableRow => {
                    st.flush();
                    st.in_table_row = false;
                }
                TagEnd::Table => st.blank(),
                _ => {}
            },
            Event::Text(t) => {
                if st.code_block {
                    // Preserve code lines exactly.
                    let mut first = true;
                    for line in t.split('\n') {
                        if !first {
                            st.flush();
                        }
                        first = false;
                        if !line.is_empty() {
                            st.push_text(line);
                        } else if !first {
                            st.ensure_line_started();
                        }
                    }
                } else {
                    st.push_text(&t);
                }
            }
            Event::Code(c) => {
                st.ensure_line_started();
                st.cur.push(Span::styled(format!(" {c} "), Style::default().fg(Color::Rgb(230, 190, 120)).bg(CODE_BG)));
            }
            Event::SoftBreak => st.push_text(" "),
            Event::HardBreak => st.flush(),
            Event::Rule => {
                st.blank();
                st.lines.push(Line::from(Span::styled("─".repeat(30), Style::default().fg(QUOTE))));
                st.lines.push(Line::raw(""));
            }
            Event::TaskListMarker(done) => st.push_text(if done { "☑ " } else { "☐ " }),
            Event::Html(h) | Event::InlineHtml(h) => st.push_text(&h),
            _ => {}
        }
    }
    st.flush();
    // Trim trailing blank lines.
    while st.lines.last().map(|l| l.spans.is_empty() || l.width() == 0).unwrap_or(false) {
        st.lines.pop();
    }
    st.lines
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renders_blocks() {
        let lines = render("# Title\n\nSome **bold** and `code`.\n\n- a\n- b\n\n```rust\nfn x() {}\n```\n");
        let text: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect::<String>()).collect();
        assert_eq!(text[0], "Title");
        assert!(text.iter().any(|l| l.contains("• a")));
        assert!(text.iter().any(|l| l.contains("fn x() {}")));
        assert!(text.iter().any(|l| l.contains("bold")));
    }
}
