//! Terminal plumbing for attached instances: render a vt100 screen into a
//! ratatui buffer, and turn crossterm key events back into bytes for the PTY.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

pub fn vt_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Draw `screen` into `area`. Returns the cursor position (absolute) if visible.
pub fn render_screen(screen: &vt100::Screen, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
    let (rows, cols) = screen.size();
    for r in 0..area.height.min(rows) {
        let mut c = 0u16;
        while c < area.width.min(cols) {
            let Some(cell) = screen.cell(r, c) else { break };
            let x = area.x + c;
            let y = area.y + r;
            let mut style = Style::default().fg(vt_color(cell.fgcolor())).bg(vt_color(cell.bgcolor()));
            let mut mods = Modifier::empty();
            if cell.bold() {
                mods |= Modifier::BOLD;
            }
            if cell.italic() {
                mods |= Modifier::ITALIC;
            }
            if cell.underline() {
                mods |= Modifier::UNDERLINED;
            }
            if cell.inverse() {
                mods |= Modifier::REVERSED;
            }
            if cell.dim() {
                mods |= Modifier::DIM;
            }
            style = style.add_modifier(mods);
            let contents = cell.contents();
            let bcell = &mut buf[(x, y)];
            if cell.is_wide_continuation() {
                // Covered by the previous wide cell.
                bcell.set_symbol("");
                c += 1;
                continue;
            }
            if contents.is_empty() {
                bcell.set_symbol(" ");
            } else {
                bcell.set_symbol(contents);
            }
            bcell.set_style(style);
            if cell.is_wide() {
                c += 2;
                if c <= area.width.min(cols) {
                    let nx = x + 1;
                    if nx < area.x + area.width {
                        buf[(nx, y)].set_symbol("");
                    }
                }
            } else {
                c += 1;
            }
        }
    }
    if screen.hide_cursor() {
        return None;
    }
    let (cr, cc) = screen.cursor_position();
    if cr < area.height && cc < area.width {
        Some((area.x + cc, area.y + cr))
    } else {
        None
    }
}

fn ctrl_byte(c: char) -> Option<u8> {
    let c = c.to_ascii_lowercase();
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' | '-' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

fn xterm_mod(m: KeyModifiers) -> u8 {
    let mut n = 1;
    if m.contains(KeyModifiers::SHIFT) {
        n += 1;
    }
    if m.contains(KeyModifiers::ALT) {
        n += 2;
    }
    if m.contains(KeyModifiers::CONTROL) {
        n += 4;
    }
    n
}

/// Encode a key press as the bytes a terminal would send.
pub fn encode_key(key: &KeyEvent, app_cursor: bool) -> Option<Vec<u8>> {
    let m = key.modifiers;
    let alt = m.contains(KeyModifiers::ALT);
    let ctrl = m.contains(KeyModifiers::CONTROL);
    let mut out = Vec::new();
    if alt
        && !matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Delete
                | KeyCode::Insert
                | KeyCode::F(_)
        )
    {
        out.push(0x1b);
    }
    let modded = xterm_mod(m);
    let csi_arrow = |out: &mut Vec<u8>, letter: u8| {
        if modded > 1 {
            out.extend_from_slice(format!("\x1b[1;{modded}{}", letter as char).as_bytes());
        } else if app_cursor {
            out.extend_from_slice(&[0x1b, b'O', letter]);
        } else {
            out.extend_from_slice(&[0x1b, b'[', letter]);
        }
    };
    let csi_tilde = |out: &mut Vec<u8>, n: u8| {
        if modded > 1 {
            out.extend_from_slice(format!("\x1b[{n};{modded}~").as_bytes());
        } else {
            out.extend_from_slice(format!("\x1b[{n}~").as_bytes());
        }
    };
    match key.code {
        KeyCode::Char(c) => {
            if ctrl {
                out.push(ctrl_byte(c)?);
            } else {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
        KeyCode::Enter => out.push(b'\r'),
        KeyCode::Tab => out.push(b'\t'),
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Backspace => out.push(if ctrl { 0x08 } else { 0x7f }),
        KeyCode::Esc => out.push(0x1b),
        KeyCode::Up => csi_arrow(&mut out, b'A'),
        KeyCode::Down => csi_arrow(&mut out, b'B'),
        KeyCode::Right => csi_arrow(&mut out, b'C'),
        KeyCode::Left => csi_arrow(&mut out, b'D'),
        KeyCode::Home => csi_arrow(&mut out, b'H'),
        KeyCode::End => csi_arrow(&mut out, b'F'),
        KeyCode::Insert => csi_tilde(&mut out, 2),
        KeyCode::Delete => csi_tilde(&mut out, 3),
        KeyCode::PageUp => csi_tilde(&mut out, 5),
        KeyCode::PageDown => csi_tilde(&mut out, 6),
        KeyCode::F(n) => match n {
            1..=4 => {
                if modded > 1 {
                    out.extend_from_slice(format!("\x1b[1;{modded}{}", (b'P' + n - 1) as char).as_bytes());
                } else {
                    out.extend_from_slice(&[0x1b, b'O', b'P' + n - 1]);
                }
            }
            5 => csi_tilde(&mut out, 15),
            6 => csi_tilde(&mut out, 17),
            7 => csi_tilde(&mut out, 18),
            8 => csi_tilde(&mut out, 19),
            9 => csi_tilde(&mut out, 20),
            10 => csi_tilde(&mut out, 21),
            11 => csi_tilde(&mut out, 23),
            12 => csi_tilde(&mut out, 24),
            _ => return None,
        },
        KeyCode::Null => out.push(0),
        _ => return None,
    }
    Some(out)
}

/// Encode pasted text, using bracketed paste if the program enabled it.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let body = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let mut v = b"\x1b[200~".to_vec();
        v.extend_from_slice(body.as_bytes());
        v.extend_from_slice(b"\x1b[201~");
        v
    } else {
        body.into_bytes()
    }
}

/// Parse a key spec like "ctrl-\\", "ctrl-]", "ctrl-q", "f12" and test a key event against it.
pub fn key_matches(spec: &str, key: &KeyEvent) -> bool {
    let spec = spec.trim().to_ascii_lowercase();
    if let Some(rest) = spec.strip_prefix("ctrl-").or(spec.strip_prefix("ctrl+")).or(spec.strip_prefix("c-")) {
        let want = rest.chars().next().unwrap_or('\\');
        if !key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        return match key.code {
            KeyCode::Char(c) => ctrl_byte(c).is_some() && ctrl_byte(c) == ctrl_byte(want),
            _ => false,
        };
    }
    if let Some(n) = spec.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return key.code == KeyCode::F(n);
    }
    false
}

pub fn key_spec_display(spec: &str) -> String {
    let s = spec.trim();
    if let Some(rest) = s.strip_prefix("ctrl-").or(s.strip_prefix("ctrl+")) {
        format!("^{}", rest.to_ascii_uppercase())
    } else {
        s.to_ascii_uppercase()
    }
}
