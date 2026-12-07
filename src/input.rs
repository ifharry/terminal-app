//! Terminal stdin event parser:
//! - SGR pixel mouse (`?1003h` + `?1006h` + `?1016h`)
//! - Kitty Keyboard Protocol (`CSI key ; mods:event u` and functional keys)
//! - Standard xterm/VT escape sequences & UTF-8 text
//! - Focus reporting (`?1004h`), bracketed paste (`?2004h`)
//! - Session control keys: `Ctrl+Q` (close), `Ctrl+Esc` (toggle passthrough)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub super_key: bool,
}

impl Modifiers {
    pub fn from_kitty_param(val: u32) -> Self {
        let bits = val.saturating_sub(1);
        Self {
            shift: (bits & 1) != 0,
            alt: (bits & 2) != 0,
            ctrl: (bits & 4) != 0,
            super_key: (bits & 8) != 0,
        }
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        !self.shift && !self.alt && !self.ctrl && !self.super_key
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEventKind {
    Press,
    Repeat,
    Release,
    /// Legacy terminals don't report release; backend should synthesize press + release.
    Tap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Press(MouseButton),
    Release(MouseButton),
    Move,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    Quit,
    TogglePassthrough,
    Focus(bool),
    Mouse {
        x: i32,
        y: i32,
        kind: MouseKind,
        mods: Modifiers,
    },
    Key {
        code: KeyCode,
        mods: Modifiers,
        kind: KeyEventKind,
    },
    Paste(String),
}

pub struct InputParser {
    buf: Vec<u8>,
    in_paste: bool,
    paste_buf: Vec<u8>,
}

impl InputParser {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
            in_paste: false,
            paste_buf: Vec::new(),
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Vec<TermEvent> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        let mut i = 0;

        while i < self.buf.len() {
            if self.in_paste {
                if let Some(pos) = find_subslice(&self.buf[i..], b"\x1b[201~") {
                    self.paste_buf.extend_from_slice(&self.buf[i..i + pos]);
                    let s = String::from_utf8_lossy(&self.paste_buf).into_owned();
                    self.paste_buf.clear();
                    self.in_paste = false;
                    if !s.is_empty() {
                        out.push(TermEvent::Paste(s));
                    }
                    i += pos + 6;
                    continue;
                } else {
                    // Keep last 5 bytes in case end marker is split across reads
                    let safe = self.buf.len().saturating_sub(i + 5);
                    if safe > 0 {
                        self.paste_buf.extend_from_slice(&self.buf[i..i + safe]);
                        i += safe;
                    }
                    break;
                }
            }

            let b = self.buf[i];

            // Ctrl+Q -> Quit
            if b == 0x11 {
                out.push(TermEvent::Quit);
                i += 1;
                continue;
            }

            // ESC sequences
            if b == 0x1b {
                // Lone ESC at end of buffer: if buffer is literally just [0x1b], emit Escape
                if i + 1 >= self.buf.len() {
                    if self.buf.len() == 1 {
                        out.push(TermEvent::Key {
                            code: KeyCode::Escape,
                            mods: Modifiers::default(),
                            kind: KeyEventKind::Tap,
                        });
                        i += 1;
                    }
                    break;
                }

                let next = self.buf[i + 1];

                // APC (\x1b_ ... \x1b\\) — ignore Kitty graphics replies
                if next == b'_' {
                    if let Some(end) = find_subslice(&self.buf[i + 2..], b"\x1b\\") {
                        i += 2 + end + 2;
                        continue;
                    } else {
                        break;
                    }
                }

                // DCS (\x1bP ... \x1b\\) or OSC (\x1b] ... BEL/ST) — ignore
                if next == b'P' || next == b']' {
                    if let Some(end) = find_subslice(&self.buf[i + 2..], b"\x1b\\") {
                        i += 2 + end + 2;
                        continue;
                    } else if next == b']' {
                        if let Some(end) = self.buf[i + 2..].iter().position(|&c| c == 0x07) {
                            i += 2 + end + 1;
                            continue;
                        }
                        break;
                    } else {
                        break;
                    }
                }

                // CSI (\x1b[)
                if next == b'[' {
                    let mut j = i + 2;
                    while j < self.buf.len() && (0x20..=0x3f).contains(&self.buf[j]) {
                        j += 1;
                    }
                    if j >= self.buf.len() {
                        break; // incomplete CSI
                    }
                    let final_byte = self.buf[j];
                    let params = String::from_utf8_lossy(&self.buf[i + 2..j]).into_owned();
                    i = j + 1;

                    if params == "200" && final_byte == b'~' {
                        self.in_paste = true;
                        self.paste_buf.clear();
                        continue;
                    }

                    if let Some(ev) = parse_csi(&params, final_byte) {
                        out.push(ev);
                    }
                    continue;
                }

                // SS3 (\x1bO) — F1..F4 or application arrows
                if next == b'O' {
                    if i + 2 >= self.buf.len() {
                        break;
                    }
                    let c = self.buf[i + 2];
                    i += 3;
                    let code = match c {
                        b'P' => Some(KeyCode::F(1)),
                        b'Q' => Some(KeyCode::F(2)),
                        b'R' => Some(KeyCode::F(3)),
                        b'S' => Some(KeyCode::F(4)),
                        b'A' => Some(KeyCode::Up),
                        b'B' => Some(KeyCode::Down),
                        b'C' => Some(KeyCode::Right),
                        b'D' => Some(KeyCode::Left),
                        b'H' => Some(KeyCode::Home),
                        b'F' => Some(KeyCode::End),
                        _ => None,
                    };
                    if let Some(code) = code {
                        out.push(TermEvent::Key {
                            code,
                            mods: Modifiers::default(),
                            kind: KeyEventKind::Tap,
                        });
                    }
                    continue;
                }

                // Alt+key (ESC followed by printable or control char)
                if (0x20..0x7f).contains(&next) {
                    out.push(TermEvent::Key {
                        code: KeyCode::Char(next as char),
                        mods: Modifiers {
                            alt: true,
                            ..Default::default()
                        },
                        kind: KeyEventKind::Tap,
                    });
                    i += 2;
                    continue;
                }

                // Bare ESC followed by unknown byte
                out.push(TermEvent::Key {
                    code: KeyCode::Escape,
                    mods: Modifiers::default(),
                    kind: KeyEventKind::Tap,
                });
                i += 1;
                continue;
            }

            // Control characters
            match b {
                b'\r' | b'\n' => {
                    out.push(TermEvent::Key {
                        code: KeyCode::Enter,
                        mods: Modifiers::default(),
                        kind: KeyEventKind::Tap,
                    });
                    i += 1;
                }
                b'\t' => {
                    out.push(TermEvent::Key {
                        code: KeyCode::Tab,
                        mods: Modifiers::default(),
                        kind: KeyEventKind::Tap,
                    });
                    i += 1;
                }
                0x7f | 0x08 => {
                    out.push(TermEvent::Key {
                        code: KeyCode::Backspace,
                        mods: Modifiers::default(),
                        kind: KeyEventKind::Tap,
                    });
                    i += 1;
                }
                0x01..=0x1a => {
                    let ch = (b'a' + (b - 1)) as char;
                    out.push(TermEvent::Key {
                        code: KeyCode::Char(ch),
                        mods: Modifiers {
                            ctrl: true,
                            ..Default::default()
                        },
                        kind: KeyEventKind::Tap,
                    });
                    i += 1;
                }
                0x00 => {
                    out.push(TermEvent::Key {
                        code: KeyCode::Char(' '),
                        mods: Modifiers {
                            ctrl: true,
                            ..Default::default()
                        },
                        kind: KeyEventKind::Tap,
                    });
                    i += 1;
                }
                _ => {
                    // UTF-8 sequence
                    let needed = utf8_char_len(b);
                    if i + needed > self.buf.len() {
                        break; // wait for rest of UTF-8 char
                    }
                    if let Ok(s) = std::str::from_utf8(&self.buf[i..i + needed]) {
                        for ch in s.chars() {
                            out.push(TermEvent::Key {
                                code: KeyCode::Char(ch),
                                mods: Modifiers::default(),
                                kind: KeyEventKind::Tap,
                            });
                        }
                    }
                    i += needed;
                }
            }
        }

        if i > 0 {
            self.buf.drain(..i);
        }
        out
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn utf8_char_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first & 0xe0 == 0xc0 {
        2
    } else if first & 0xf0 == 0xe0 {
        3
    } else if first & 0xf8 == 0xf0 {
        4
    } else {
        1
    }
}

fn parse_csi(params: &str, final_byte: u8) -> Option<TermEvent> {
    // Focus in / out (?1004)
    if params.is_empty() && final_byte == b'I' {
        return Some(TermEvent::Focus(true));
    }
    if params.is_empty() && final_byte == b'O' {
        return Some(TermEvent::Focus(false));
    }

    // SGR pixel mouse: CSI < cb ; x ; y M/m
    if let Some(rest) = params.strip_prefix('<') {
        if final_byte == b'M' || final_byte == b'm' {
            let mut parts = rest.split(';');
            let cb: i32 = parts.next()?.parse().ok()?;
            let x: i32 = parts.next()?.parse().ok()?;
            let y: i32 = parts.next()?.parse().ok()?;
            let pressed = final_byte == b'M';

            let mods = Modifiers {
                shift: (cb & 4) != 0,
                alt: (cb & 8) != 0,
                ctrl: (cb & 16) != 0,
                super_key: false,
            };

            let px = (x - 1).max(0);
            let py = (y - 1).max(0);

            // Scroll wheel (bit 6 = 64)
            if (cb & 64) != 0 {
                let kind = match cb & 3 {
                    0 => MouseKind::ScrollUp,
                    1 => MouseKind::ScrollDown,
                    2 => MouseKind::ScrollLeft,
                    3 => MouseKind::ScrollRight,
                    _ => return None,
                };
                return Some(TermEvent::Mouse { x: px, y: py, kind, mods });
            }

            // Motion (bit 5 = 32)
            if (cb & 32) != 0 {
                return Some(TermEvent::Mouse {
                    x: px,
                    y: py,
                    kind: MouseKind::Move,
                    mods,
                });
            }

            // Extra buttons (bit 7 = 128 -> back/forward)
            let btn = if (cb & 128) != 0 {
                match cb & 3 {
                    0 => MouseButton::Back,
                    1 => MouseButton::Forward,
                    _ => return None,
                }
            } else {
                match cb & 3 {
                    0 => MouseButton::Left,
                    1 => MouseButton::Middle,
                    2 => MouseButton::Right,
                    _ => return None,
                }
            };

            let kind = if pressed {
                MouseKind::Press(btn)
            } else {
                MouseKind::Release(btn)
            };
            return Some(TermEvent::Mouse { x: px, y: py, kind, mods });
        }
        return None;
    }

    // Kitty keyboard protocol: CSI code[:shifted[:base]] [; mods[:event_type]] u
    if final_byte == b'u' {
        return parse_kitty_u(params);
    }

    // Shift+Tab
    if params.is_empty() && final_byte == b'Z' {
        return Some(TermEvent::Key {
            code: KeyCode::Tab,
            mods: Modifiers {
                shift: true,
                ..Default::default()
            },
            kind: KeyEventKind::Tap,
        });
    }

    // Functional keys: CSI [1;] [mods[:event]] A/B/C/D/H/F/P/Q/R/S or CSI num [; mods[:event]] ~
    let (first_str, second_str) = match params.split_once(';') {
        Some((a, b)) => (a, Some(b)),
        None => (params, None),
    };

    let (mods, kind) = if let Some(s) = second_str {
        parse_mods_and_event(s)
    } else {
        (Modifiers::default(), KeyEventKind::Tap)
    };

    let code = match final_byte {
        b'A' => Some(KeyCode::Up),
        b'B' => Some(KeyCode::Down),
        b'C' => Some(KeyCode::Right),
        b'D' => Some(KeyCode::Left),
        b'H' => Some(KeyCode::Home),
        b'F' => Some(KeyCode::End),
        b'P' => Some(KeyCode::F(1)),
        b'Q' => Some(KeyCode::F(2)),
        b'R' => Some(KeyCode::F(3)),
        b'S' => Some(KeyCode::F(4)),
        b'~' => {
            let num: u32 = first_str.split(':').next().unwrap_or("").parse().ok()?;
            match num {
                1 | 7 => Some(KeyCode::Home),
                2 => Some(KeyCode::Insert),
                3 => Some(KeyCode::Delete),
                4 | 8 => Some(KeyCode::End),
                5 => Some(KeyCode::PageUp),
                6 => Some(KeyCode::PageDown),
                11 => Some(KeyCode::F(1)),
                12 => Some(KeyCode::F(2)),
                13 => Some(KeyCode::F(3)),
                14 => Some(KeyCode::F(4)),
                15 => Some(KeyCode::F(5)),
                17 => Some(KeyCode::F(6)),
                18 => Some(KeyCode::F(7)),
                19 => Some(KeyCode::F(8)),
                20 => Some(KeyCode::F(9)),
                21 => Some(KeyCode::F(10)),
                23 => Some(KeyCode::F(11)),
                24 => Some(KeyCode::F(12)),
                _ => None,
            }
        }
        _ => None,
    }?;

    Some(TermEvent::Key { code, mods, kind })
}

fn parse_mods_and_event(s: &str) -> (Modifiers, KeyEventKind) {
    let mut parts = s.split(':');
    let mod_val: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1);
    let ev_val: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1);
    let mods = Modifiers::from_kitty_param(mod_val);
    let kind = match ev_val {
        1 => KeyEventKind::Press,
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };
    (mods, kind)
}

fn parse_kitty_u(params: &str) -> Option<TermEvent> {
    let mut fields = params.split(';');
    let key_field = fields.next()?;
    let mut key_subs = key_field.split(':');
    let key_cp: u32 = key_subs.next()?.parse().ok()?;
    let shifted_cp: Option<u32> = key_subs.next().and_then(|s| if s.is_empty() { None } else { s.parse().ok() });

    let (mods, kind) = if let Some(m) = fields.next() {
        parse_mods_and_event(m)
    } else {
        (Modifiers::default(), KeyEventKind::Press)
    };

    // Ignore pure modifier key presses (Kitty private use 57441..=57454)
    if (57441..=57454).contains(&key_cp) {
        return None;
    }

    // Control shortcuts: Ctrl+Q quits, Ctrl+Esc toggles passthrough
    if kind != KeyEventKind::Release {
        if mods.ctrl && !mods.alt && !mods.super_key && (key_cp == b'q' as u32 || key_cp == b'Q' as u32) {
            return Some(TermEvent::Quit);
        }
        if mods.ctrl && !mods.alt && !mods.super_key && key_cp == 27 {
            return Some(TermEvent::TogglePassthrough);
        }
    }

    let code = match key_cp {
        9 => KeyCode::Tab,
        13 => KeyCode::Enter,
        27 => KeyCode::Escape,
        127 => KeyCode::Backspace,
        57358 => return None, // CapsLock
        57359 => return None, // ScrollLock
        57360 => return None, // NumLock
        57361 => return None, // PrintScreen
        57362 => return None, // Pause
        57363 => return None, // Menu
        57376..=57387 => KeyCode::F((key_cp - 57376 + 1) as u8),
        // Keypad digits/operators
        57399..=57408 => KeyCode::Char((b'0' + (key_cp - 57399) as u8) as char),
        57409 => KeyCode::Char('.'),
        57410 => KeyCode::Char('/'),
        57411 => KeyCode::Char('*'),
        57412 => KeyCode::Char('-'),
        57413 => KeyCode::Char('+'),
        57414 => KeyCode::Enter,
        57415 => KeyCode::Char('='),
        57417 => KeyCode::Left,
        57418 => KeyCode::Right,
        57419 => KeyCode::Up,
        57420 => KeyCode::Down,
        57421 => KeyCode::PageUp,
        57422 => KeyCode::PageDown,
        57423 => KeyCode::Home,
        57424 => KeyCode::End,
        57425 => KeyCode::Insert,
        57426 => KeyCode::Delete,
        _ => {
            // If shifted char is provided and Shift is held with no Ctrl/Alt/Super, prefer it
            let effective_cp = if mods.shift && !mods.ctrl && !mods.alt && !mods.super_key {
                shifted_cp.unwrap_or(key_cp)
            } else {
                key_cp
            };
            let ch = char::from_u32(effective_cp)?;
            KeyCode::Char(ch)
        }
    };

    Some(TermEvent::Key { code, mods, kind })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sgr_pixel_mouse() {
        let mut p = InputParser::new();
        let evs = p.feed(b"\x1b[<0;120;240M\x1b[<0;120;240m\x1b[<35;125;245M\x1b[<64;125;245M");
        assert_eq!(evs.len(), 4);
        assert_eq!(
            evs[0],
            TermEvent::Mouse {
                x: 119,
                y: 239,
                kind: MouseKind::Press(MouseButton::Left),
                mods: Modifiers::default(),
            }
        );
        assert_eq!(
            evs[1],
            TermEvent::Mouse {
                x: 119,
                y: 239,
                kind: MouseKind::Release(MouseButton::Left),
                mods: Modifiers::default(),
            }
        );
        assert_eq!(
            evs[2],
            TermEvent::Mouse {
                x: 124,
                y: 244,
                kind: MouseKind::Move,
                mods: Modifiers::default(),
            }
        );
        assert_eq!(
            evs[3],
            TermEvent::Mouse {
                x: 124,
                y: 244,
                kind: MouseKind::ScrollUp,
                mods: Modifiers::default(),
            }
        );
    }

    #[test]
    fn parses_kitty_keys_and_quit() {
        let mut p = InputParser::new();
        let evs = p.feed(b"\x1b[97;5:1u\x1b[113;5:1u\x1b[27;5:1u");
        assert_eq!(evs.len(), 3);
        assert_eq!(
            evs[0],
            TermEvent::Key {
                code: KeyCode::Char('a'),
                mods: Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                kind: KeyEventKind::Press,
            }
        );
        assert_eq!(evs[1], TermEvent::Quit);
        assert_eq!(evs[2], TermEvent::TogglePassthrough);
    }
}
