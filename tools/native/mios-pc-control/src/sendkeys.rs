// AI-hint: SendKeys-syntax parser (^ % + ~ () {NAME n}) producing key operations; the escape step used by `type`.
//! The old executor drove `System.Windows.Forms.SendKeys.SendWait`. This keeps
//! that grammar so `key`, `key-combo` and `type` mean the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Vk(u16),
    Ch(u16),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Down(u16),
    Up(u16),
    /// A key tap; the flag says a modifier is held (so Ch must use a real virtual key).
    Press(Key, bool),
}
pub const SHIFT: u16 = 0x10;
pub const CTRL: u16 = 0x11;
pub const ALT: u16 = 0x12;
pub const ENTER: u16 = 0x0D;

/// `([+^%~(){}\[\]])` -> `{$1}`: every SendKeys metacharacter becomes a literal.
pub fn escape(text: &str) -> String {
    let mut o = String::new();
    for c in text.chars() {
        if "+^%~(){}[]".contains(c) {
            o.push('{');
            o.push(c);
            o.push('}');
        } else {
            o.push(c);
        }
    }
    o
}

fn named(n: &str) -> Option<u16> {
    let up = n.to_ascii_uppercase();
    Some(match up.as_str() {
        "BACKSPACE" | "BS" | "BKSP" => 0x08,
        "BREAK" => 0x03,
        "CAPSLOCK" => 0x14,
        "DELETE" | "DEL" => 0x2E,
        "DOWN" => 0x28,
        "END" => 0x23,
        "ENTER" => ENTER,
        "ESC" => 0x1B,
        "HELP" => 0x2F,
        "HOME" => 0x24,
        "INSERT" | "INS" => 0x2D,
        "LEFT" => 0x25,
        "NUMLOCK" => 0x90,
        "PGDN" => 0x22,
        "PGUP" => 0x21,
        "PRTSC" => 0x2C,
        "RIGHT" => 0x27,
        "SCROLLLOCK" => 0x91,
        "TAB" => 0x09,
        "UP" => 0x26,
        "ADD" => 0x6B,
        "SUBTRACT" => 0x6D,
        "MULTIPLY" => 0x6A,
        "DIVIDE" => 0x6F,
        f if f.starts_with('F') && f.len() > 1 && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            let n: u16 = f[1..].parse().ok()?;
            if !(1..=16).contains(&n) {
                return None;
            }
            0x6F + n
        }
        _ => return None,
    })
}

pub fn parse(src: &str) -> Result<Vec<Op>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut ops = Vec::new();
    let mut i = 0;
    group(&c, &mut i, &mut ops, false)?;
    Ok(ops)
}

fn group(c: &[char], i: &mut usize, ops: &mut Vec<Op>, nested: bool) -> Result<(), String> {
    let mut held: Vec<u16> = Vec::new();
    // Modifiers armed for the next key (or group).
    while *i < c.len() {
        let ch = c[*i];
        match ch {
            '+' | '^' | '%' => {
                held.push(match ch {
                    '+' => SHIFT,
                    '^' => CTRL,
                    _ => ALT,
                });
                *i += 1;
                continue;
            }
            ')' => {
                if !nested {
                    return Err("Group delimiter ')' without '('".into());
                }
                *i += 1;
                return Ok(());
            }
            _ => {}
        }
        for m in &held {
            ops.push(Op::Down(*m));
        }
        let modified = !held.is_empty();
        match ch {
            '(' => {
                *i += 1;
                group(c, i, ops, true)?;
            }
            '{' => {
                let end = c[*i..].iter().position(|&x| x == '}');
                // "{}}" is a literal '}'.
                let (body, next) = if c.get(*i + 1) == Some(&'}') && c.get(*i + 2) == Some(&'}') {
                    ("}".to_string(), *i + 3)
                } else {
                    let e = end.ok_or("Keyword '{' without '}'")? + *i;
                    (c[*i + 1..e].iter().collect::<String>(), e + 1)
                };
                *i = next;
                let mut it = body.splitn(2, ' ');
                let name = it.next().unwrap_or("");
                let rep: usize = match it.next() {
                    Some(n) => n
                        .trim()
                        .parse()
                        .map_err(|_| format!("Invalid repeat count in '{{{body}}}'"))?,
                    None => 1,
                };
                let key = if name.chars().count() == 1 {
                    Key::Ch(name.encode_utf16().next().unwrap_or(0))
                } else {
                    Key::Vk(named(name).ok_or_else(|| format!("Keyword '{name}' is not valid"))?)
                };
                for _ in 0..rep {
                    ops.push(Op::Press(key, modified));
                }
            }
            '~' => {
                *i += 1;
                ops.push(Op::Press(Key::Vk(ENTER), modified));
            }
            '\n' => {
                *i += 1;
                ops.push(Op::Press(Key::Vk(ENTER), modified));
            }
            _ => {
                *i += 1;
                let mut b = [0u16; 2];
                for u in ch.encode_utf16(&mut b).iter() {
                    ops.push(Op::Press(Key::Ch(*u), modified));
                }
            }
        }
        for m in held.drain(..).rev() {
            ops.push(Op::Up(m));
        }
    }
    if nested {
        return Err("Group delimiter '(' without ')'".into());
    }
    Ok(())
}
