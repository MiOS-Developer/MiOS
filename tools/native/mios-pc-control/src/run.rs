// AI-hint: Subcommand dispatch for mios-pc-control: argument handling, output envelopes and exit codes of the old .ps1.
use crate::host::{Host, Rect};
use crate::json::{s, J};
use crate::sendkeys;
use crate::{dump, verify};

pub struct Outcome {
    pub out: String,
    pub err: String,
    pub code: i32,
}
type R = Result<String, String>;
const TAG: &str = "[mios-pc-control]";
pub const ACTIONS: &str = "screenshot, click, double-click, mouse-move, type, key, key-combo, window-list, window-focus, window-move, window-resize, window-center, window-close, screen-layout";

fn int(a: &[String], i: usize) -> Result<i32, String> {
    match a.get(i) {
        None => Ok(0),
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| format!("Cannot convert value \"{v}\" to type \"System.Int32\".")),
    }
}
fn num64(a: &[String], i: usize) -> Result<i64, String> {
    match a.get(i) {
        None => Ok(0),
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| format!("Cannot convert value \"{v}\" to type \"System.Int64\".")),
    }
}
fn numeric(v: &str) -> Option<i64> {
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .then(|| v.parse().ok())
        .flatten()
}

/// `$arg -match '^\d+$'` then PID-or-handle resolution shared by focus/center/close.
fn target(host: &mut dyn Host, arg: Option<&String>) -> Option<i64> {
    let v = numeric(arg?)?;
    Some(if v < 1_000_000 {
        host.resolve_hwnd(v)
    } else {
        v
    })
}

/// The key name -> SendKeys string table of the `key` action (names match case-insensitively).
pub fn key_to_sendkeys(name: &str) -> String {
    let l = name.to_ascii_lowercase();
    let m = match l.as_str() {
        "enter" | "return" => "{ENTER}",
        "tab" => "{TAB}",
        "esc" | "escape" => "{ESC}",
        "backspace" | "bs" => "{BACKSPACE}",
        "delete" | "del" => "{DELETE}",
        "up" => "{UP}",
        "down" => "{DOWN}",
        "left" => "{LEFT}",
        "right" => "{RIGHT}",
        "home" => "{HOME}",
        "end" => "{END}",
        f if f.len() > 1 && f.starts_with('f') && f[1..].bytes().all(|b| b.is_ascii_digit()) => {
            return format!("{{{name}}}")
        }
        _ => return name.to_string(),
    };
    m.to_string()
}

/// `Ctrl+C` -> `^C`; `win` maps to `#` exactly as the old script did.
pub fn combo_to_sendkeys(combo: &str) -> String {
    let parts: Vec<&str> = combo.split('+').collect();
    let mut mods = String::new();
    if parts.len() > 1 {
        for m in &parts[..parts.len() - 1] {
            match m.to_lowercase().as_str() {
                "ctrl" => mods.push('^'),
                "alt" => mods.push('%'),
                "shift" => mods.push('+'),
                "win" => mods.push('#'),
                _ => {}
            }
        }
    }
    format!("{mods}{}", parts[parts.len() - 1])
}

/// Banker's rounding of `d / 2` like PowerShell's `[int]`.
pub fn half_even(d: i32) -> i32 {
    let q = d.div_euclid(2);
    if d.rem_euclid(2) == 0 || q % 2 == 0 {
        q
    } else {
        q + 1
    }
}

fn rect_obj(r: Rect) -> J {
    J::Obj(vec![
        ("x", J::Int(r.x as i64)),
        ("y", J::Int(r.y as i64)),
        ("width", J::Int(r.w as i64)),
        ("height", J::Int(r.h as i64)),
    ])
}

pub fn run(host: &mut dyn Host, argv: &[String]) -> Outcome {
    let mut a: Vec<String> = argv.to_vec();
    if a.len() >= 2 && a[0].eq_ignore_ascii_case("-Action") {
        a.remove(0);
    }
    let fail = |m: String| Outcome {
        out: String::new(),
        err: format!("mios-pc-control: {m}\n"),
        code: 1,
    };
    if a.is_empty() {
        return fail(format!("missing action (try: {ACTIONS})"));
    }
    let action = a.remove(0);
    let mut json = false;
    while a
        .first()
        .is_some_and(|v| v.eq_ignore_ascii_case("-Json") || v.eq_ignore_ascii_case("--json"))
    {
        json = true;
        a.remove(0);
    }
    if action == "type" {
        return type_text(host, &a.join(" "));
    }
    match dispatch(host, &action, &a, json) {
        Ok(o) => Outcome {
            out: format!("{o}\n"),
            err: String::new(),
            code: 0,
        },
        Err(e) => fail(e),
    }
}

fn type_text(host: &mut dyn Host, text: &str) -> Outcome {
    let title_before = host.fg_title();
    let _before = host.focused_text();
    let ops = match sendkeys::parse(&sendkeys::escape(text)) {
        Ok(o) => o,
        Err(e) => {
            return Outcome {
                out: String::new(),
                err: format!("mios-pc-control: {e}\n"),
                code: 1,
            }
        }
    };
    host.sleep_ms(250);
    if let Err(e) = host.send(&ops) {
        return Outcome {
            out: String::new(),
            err: format!("mios-pc-control: {e}\n"),
            code: 1,
        };
    }
    host.sleep_ms(400);
    let title_after = host.fg_title();
    let val_after = host.focused_text();
    let v = verify::judge(text, &title_before, &title_after, val_after.as_deref());
    if v.verified {
        Outcome {
            out: format!("{TAG} type verified: {}\n", v.json),
            err: String::new(),
            code: 0,
        }
    } else {
        Outcome {
            out: String::new(),
            err: format!("{TAG} type NOT verified ({}): {}\n", v.reason, v.json),
            code: 1,
        }
    }
}

fn click_ops(host: &mut dyn Host, x: i32, y: i32, btn: &str) -> Result<(), String> {
    host.set_cursor(x, y);
    host.sleep_ms(50);
    match btn {
        "left" | "right" | "middle" => {
            host.mouse_click(btn);
            Ok(())
        }
        _ => Err(format!("click: unknown button '{btn}'")),
    }
}

fn dispatch(host: &mut dyn Host, action: &str, a: &[String], json: bool) -> R {
    match action {
        "screenshot" => {
            let out = a.first().ok_or("screenshot: missing <out-path>")?;
            let (w, h) = host.screenshot(out)?;
            Ok(format!("{TAG} screenshot saved to {out} ({w}x{h})"))
        }
        "mouse-move" => {
            let (x, y) = (int(a, 0)?, int(a, 1)?);
            host.set_cursor(x, y);
            Ok(format!("{TAG} mouse-move {x} {y}"))
        }
        "click" => {
            let (x, y) = (int(a, 0)?, int(a, 1)?);
            let btn = a.get(2).map(String::as_str).unwrap_or("left");
            click_ops(host, x, y, btn)?;
            Ok(format!("{TAG} click {btn} at ({x},{y})"))
        }
        "double-click" => {
            let (x, y) = (int(a, 0)?, int(a, 1)?);
            host.set_cursor(x, y);
            host.sleep_ms(50);
            host.mouse_click("left");
            host.sleep_ms(50);
            host.mouse_click("left");
            Ok(format!("{TAG} double-click at ({x},{y})"))
        }
        "key" => {
            let name = a.first().ok_or("key: missing name")?;
            let sk = key_to_sendkeys(name);
            host.send(&sendkeys::parse(&sk)?)?;
            Ok(format!("{TAG} key {name} -> {sk}"))
        }
        "key-combo" => {
            let combo = a.join(" ");
            let sk = combo_to_sendkeys(&combo);
            host.send(&sendkeys::parse(&sk)?)?;
            Ok(format!("{TAG} key-combo {combo}"))
        }
        "window-list" => {
            let rows = host.windows();
            if json {
                let ws = rows
                    .iter()
                    .map(|r| {
                        J::Obj(vec![
                            ("hwnd", J::Int(r.hwnd)),
                            ("pid", J::Int(r.pid)),
                            ("title", s(&r.title)),
                            ("x", J::Int(r.x as i64)),
                            ("y", J::Int(r.y as i64)),
                            ("w", J::Int(r.w as i64)),
                            ("h", J::Int(r.h as i64)),
                        ])
                    })
                    .collect::<Vec<_>>();
                Ok(J::Obj(vec![
                    ("ok", J::Bool(true)),
                    ("verb", s("window_list")),
                    ("count", J::Int(ws.len() as i64)),
                    ("windows", J::Arr(ws)),
                ])
                .render())
            } else {
                let mut o = String::from("hwnd pid x y w h title");
                for r in &rows {
                    o.push_str(&format!(
                        "\n{} {} {} {} {} {} {}",
                        r.hwnd, r.pid, r.x, r.y, r.w, r.h, r.title
                    ));
                }
                Ok(o)
            }
        }
        "window-focus" => {
            let v = a
                .first()
                .and_then(|v| numeric(v))
                .ok_or("window-focus: <hwnd-or-pid> must be numeric")?;
            let hwnd = if v < 1_000_000 {
                host.resolve_hwnd(v)
            } else {
                v
            };
            host.focus(hwnd);
            Ok(format!("{TAG} window-focus hwnd={hwnd}"))
        }
        "window-move" => {
            let hwnd = num64(a, 0)?;
            let (x, y) = (int(a, 1)?, int(a, 2)?);
            let r = host.window_rect(hwnd).unwrap_or_default();
            host.move_window(
                hwnd,
                Rect {
                    x,
                    y,
                    w: r.w,
                    h: r.h,
                },
            );
            Ok(format!("{TAG} window-move hwnd={hwnd} to ({x},{y})"))
        }
        "window-resize" => {
            let hwnd = num64(a, 0)?;
            let (w, h) = (int(a, 1)?, int(a, 2)?);
            let r = host.window_rect(hwnd).unwrap_or_default();
            host.move_window(
                hwnd,
                Rect {
                    x: r.x,
                    y: r.y,
                    w,
                    h,
                },
            );
            Ok(format!("{TAG} window-resize hwnd={hwnd} to {w}x{h}"))
        }
        "window-center" => {
            let hwnd = match target(host, a.first()) {
                Some(h) if h != 0 => h,
                _ => {
                    return Err(format!(
                        "window-center: could not resolve '{}' to a window handle",
                        a.first().map(String::as_str).unwrap_or("")
                    ))
                }
            };
            let work = host.work_area_for(hwnd)?;
            let r = host
                .window_rect(hwnd)
                .ok_or("window-center: could not read window rectangle")?;
            let (w, h) = (r.w.min(work.w), r.h.min(work.h));
            let (x, y) = (
                work.x + half_even(work.w - w),
                work.y + half_even(work.h - h),
            );
            host.move_window(hwnd, Rect { x, y, w, h });
            host.set_foreground(hwnd);
            Ok(format!(
                "{TAG} window-center hwnd={hwnd} to ({x},{y}) {w}x{h}"
            ))
        }
        "window-close" => {
            let v = a
                .first()
                .and_then(|v| numeric(v))
                .ok_or("window-close: <hwnd-or-pid> must be numeric")?;
            let hwnd = if v < 1_000_000 {
                host.resolve_hwnd(v)
            } else {
                v
            };
            let force = a.iter().skip(1).any(|x| x.eq_ignore_ascii_case("--force"));
            if force {
                let pid = host.close_force(hwnd)?;
                return Ok(format!(
                    "{TAG} window-close hwnd={hwnd} (force: process {pid} ended)"
                ));
            }
            if host.close_graceful(hwnd) {
                Ok(format!("{TAG} window-close hwnd={hwnd} (graceful)"))
            } else {
                Ok(format!("{TAG} window-close (PostMessage) hwnd={hwnd}"))
            }
        }
        "screen-layout" => {
            let sc = host.screens();
            let rows = sc
                .iter()
                .map(|d| {
                    J::Obj(vec![
                        ("device", s(&d.device)),
                        ("primary", J::Bool(d.primary)),
                        ("bounds", rect_obj(d.bounds)),
                        ("work", rect_obj(d.work)),
                    ])
                })
                .collect::<Vec<_>>();
            Ok(J::Obj(vec![
                ("ok", J::Bool(true)),
                ("verb", s("screen_layout")),
                ("count", J::Int(rows.len() as i64)),
                ("screens", J::Arr(rows)),
            ])
            .render())
        }
        "dump" => dump::run(host, a),
        other => Err(format!("unknown action '{other}' (try: {ACTIONS})")),
    }
}
