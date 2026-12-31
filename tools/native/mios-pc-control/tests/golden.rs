// AI-hint: Golden-master tests: every subcommand's stdout/stderr/exit against tests/golden/<subcommand>.json via a fake Host.
use mios_pc_control::host::*;
use mios_pc_control::run::{half_even, run};
use mios_pc_control::sendkeys::{self, Key, Op};
use serde_json::{json, Value};
use std::path::PathBuf;

struct Node(
    &'static str,
    &'static str,
    &'static str,
    Option<Rect>,
    bool,
    Vec<Node>,
);
impl UiaNode for Node {
    fn name(&self) -> String {
        self.0.into()
    }
    fn control_type(&self) -> String {
        self.1.into()
    }
    fn automation_id(&self) -> String {
        self.2.into()
    }
    fn rect(&self) -> Option<Rect> {
        self.3
    }
    fn offscreen(&self) -> bool {
        self.4
    }
    fn children(&self) -> Vec<Box<dyn UiaNode>> {
        self.5
            .iter()
            .map(|n| Box::new(n.clone_node()) as Box<dyn UiaNode>)
            .collect()
    }
}
impl Node {
    fn clone_node(&self) -> Node {
        Node(
            self.0,
            self.1,
            self.2,
            self.3,
            self.4,
            self.5.iter().map(Node::clone_node).collect(),
        )
    }
}

#[derive(Default)]
struct Fake {
    log: Vec<String>,
    titles: Vec<String>,
    texts: Vec<Option<String>>,
}
impl Host for Fake {
    fn sleep_ms(&mut self, ms: u64) {
        self.log.push(format!("sleep {ms}"));
    }
    fn set_cursor(&mut self, x: i32, y: i32) {
        self.log.push(format!("cursor {x},{y}"));
    }
    fn mouse_click(&mut self, b: &str) {
        self.log.push(format!("click {b}"));
    }
    fn send(&mut self, ops: &[Op]) -> Result<(), String> {
        self.log.push(format!("send {} ops", ops.len()));
        Ok(())
    }
    fn fg_title(&mut self) -> String {
        self.titles.remove(0)
    }
    fn focused_text(&mut self) -> Option<String> {
        self.texts.remove(0)
    }
    fn screenshot(&mut self, out: &str) -> Result<(i32, i32), String> {
        self.log.push(format!("shot {out}"));
        Ok((1920, 1080))
    }
    fn windows(&mut self) -> Vec<WinRow> {
        vec![
            WinRow {
                hwnd: 65872,
                pid: 4120,
                title: "Untitled - Notepad".into(),
                x: 100,
                y: 80,
                w: 800,
                h: 600,
            },
            WinRow {
                hwnd: 131074,
                pid: 900,
                title: "Say \"hi\"\\there".into(),
                x: -8,
                y: -8,
                w: 1936,
                h: 1056,
            },
        ]
    }
    fn screens(&mut self) -> Vec<Screen> {
        vec![
            Screen {
                device: "\\\\.\\DISPLAY1".into(),
                primary: true,
                bounds: Rect {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080,
                },
                work: Rect {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1040,
                },
            },
            Screen {
                device: "\\\\.\\DISPLAY2".into(),
                primary: false,
                bounds: Rect {
                    x: -2160,
                    y: 0,
                    w: 2160,
                    h: 3840,
                },
                work: Rect {
                    x: -2160,
                    y: 0,
                    w: 2160,
                    h: 3800,
                },
            },
        ]
    }
    fn resolve_hwnd(&mut self, v: i64) -> i64 {
        if v == 4120 {
            65872
        } else {
            v
        }
    }
    fn focus(&mut self, h: i64) {
        self.log.push(format!("focus {h}"));
    }
    fn set_foreground(&mut self, h: i64) {
        self.log.push(format!("fg {h}"));
    }
    fn window_rect(&mut self, _: i64) -> Option<Rect> {
        Some(Rect {
            x: 100,
            y: 80,
            w: 801,
            h: 600,
        })
    }
    fn move_window(&mut self, h: i64, r: Rect) {
        self.log
            .push(format!("move {h} {},{} {}x{}", r.x, r.y, r.w, r.h));
    }
    fn work_area_for(&mut self, _: i64) -> Result<Rect, String> {
        Ok(Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        })
    }
    fn close_graceful(&mut self, h: i64) -> bool {
        h != 7
    }
    fn close_force(&mut self, h: i64) -> Result<u32, String> {
        if h == 0 {
            Err("window-close --force: no process owns hwnd=0".into())
        } else {
            Ok(4120)
        }
    }
    fn uia_root(&mut self, _: i64, _: bool) -> Result<Option<Box<dyn UiaNode>>, String> {
        let r = |x, y, w, h| Some(Rect { x, y, w, h });
        let tree = Node(
            "Untitled - Notepad",
            "Window",
            "",
            r(100, 80, 800, 600),
            false,
            vec![
                Node("", "Pane", "deco", None, false, vec![]),
                Node(
                    "Text editor",
                    "Edit",
                    "15",
                    r(110, 130, 780, 540),
                    false,
                    vec![],
                ),
                Node("Hidden", "Button", "", r(0, 0, 10, 10), true, vec![]),
                Node("File", "MenuItem", "", None, false, vec![]),
                Node(
                    "",
                    "Group",
                    "g",
                    r(1, 2, 3, 4),
                    false,
                    vec![Node("Deep", "Text", "", None, false, vec![])],
                ),
            ],
        );
        Ok(Some(Box::new(tree)))
    }
}

fn case(args: &[&str], titles: &[&str], texts: &[Option<&str>]) -> Value {
    let mut f = Fake {
        titles: titles.iter().map(|s| s.to_string()).collect(),
        texts: texts.iter().map(|s| s.map(String::from)).collect(),
        ..Default::default()
    };
    let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let o = run(&mut f, &argv);
    json!({"args": args, "stdout": o.out, "stderr": o.err, "code": o.code, "host": f.log})
}

fn cases() -> Vec<(&'static str, Vec<Value>)> {
    let t = |text: &str, tb: &str, ta: &str, va: Option<&str>| {
        case(&["type", text], &[tb, ta], &[None, va])
    };
    vec![
        (
            "screenshot",
            vec![
                case(&["screenshot", "C:\\s\\a.png"], &[], &[]),
                case(&["screenshot"], &[], &[]),
            ],
        ),
        (
            "mouse-move",
            vec![
                case(&["mouse-move", "10", "20"], &[], &[]),
                case(&["mouse-move", "x", "1"], &[], &[]),
            ],
        ),
        (
            "click",
            vec![
                case(&["click", "5", "6"], &[], &[]),
                case(&["click", "5", "6", "right"], &[], &[]),
                case(&["click", "5", "6", "wheel"], &[], &[]),
            ],
        ),
        (
            "double-click",
            vec![case(&["double-click", "7", "8"], &[], &[])],
        ),
        (
            "type",
            vec![
                t("hello", "Notepad", "*hello - Notepad", Some("hello")),
                t("hello", "Notepad", "*hello - Notepad", None),
                t("DEHARD-5566", "Notepad", "Notepad", Some("RD-5566")),
                t("abc", "Notepad", "Notepad", None),
                t("a\"b\\c", "T", "T", Some("a\"b\\c")),
                case(
                    &["type", "two", "words"],
                    &["T", "T"],
                    &[None, Some("two words")],
                ),
            ],
        ),
        (
            "key",
            vec![
                case(&["key", "Enter"], &[], &[]),
                case(&["key", "f5"], &[], &[]),
                case(&["key", "a"], &[], &[]),
                case(&["key", "Esc"], &[], &[]),
                case(&["key", "{NOPE}"], &[], &[]),
            ],
        ),
        (
            "key-combo",
            vec![
                case(&["key-combo", "Ctrl+C"], &[], &[]),
                case(&["key-combo", "Ctrl+Shift+T"], &[], &[]),
                case(&["key-combo", "Win+R"], &[], &[]),
                case(&["key-combo", "Tab"], &[], &[]),
            ],
        ),
        (
            "window-list",
            vec![
                case(&["window-list", "-Json"], &[], &[]),
                case(&["window-list"], &[], &[]),
            ],
        ),
        (
            "window-focus",
            vec![
                case(&["window-focus", "4120"], &[], &[]),
                case(&["window-focus", "abc"], &[], &[]),
            ],
        ),
        (
            "window-move",
            vec![case(&["window-move", "65872", "10", "20"], &[], &[])],
        ),
        (
            "window-resize",
            vec![case(&["window-resize", "65872", "640", "480"], &[], &[])],
        ),
        (
            "window-center",
            vec![
                case(&["window-center", "65872"], &[], &[]),
                case(&["window-center", "nope"], &[], &[]),
            ],
        ),
        (
            "window-close",
            vec![
                case(&["window-close", "65872"], &[], &[]),
                case(&["window-close", "7"], &[], &[]),
                case(&["window-close", "65872", "--force"], &[], &[]),
                case(&["window-close", "x"], &[], &[]),
            ],
        ),
        ("screen-layout", vec![case(&["screen-layout"], &[], &[])]),
        (
            "dump",
            vec![
                case(&["dump"], &[], &[]),
                case(&["dump", "-MaxDepth", "0"], &[], &[]),
            ],
        ),
    ]
}

#[test]
fn golden_masters_match() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let bless = std::env::var_os("MIOS_PC_CONTROL_BLESS").is_some();
    for (name, v) in cases() {
        let path = dir.join(format!("{name}.json"));
        let got = Value::Array(v);
        if bless {
            std::fs::write(&path, serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
        }
        // Compared as values: the key order of a map depends on which crates share the build.
        let want: Value = serde_json::from_str(
            &std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing golden {name}")),
        )
        .unwrap();
        assert_eq!(got, want, "golden drift in {name}");
    }
}

#[test]
fn unknown_action_and_missing_action_fail() {
    let mut f = Fake::default();
    assert_eq!(run(&mut f, &["bogus".into()]).code, 1);
    assert_eq!(run(&mut f, &[]).code, 1);
}

#[test]
fn type_reasons_and_exit_codes() {
    let v = |a: &Value| {
        (
            a["code"].as_i64().unwrap(),
            a["stdout"].as_str().unwrap().to_string() + a["stderr"].as_str().unwrap(),
        )
    };
    let (c, o) = v(&case(&["type", "x"], &["a", "a"], &[None, Some("x")]));
    assert!(c == 0 && o.contains("uia_value_contains_text"));
    let (c, o) = v(&case(&["type", "x"], &["a", "b x"], &[None, None]));
    assert!(c == 0 && o.contains("title_contains_text"));
    let (c, o) = v(&case(&["type", "xyz"], &["a", "a"], &[None, None]));
    assert!(c == 1 && o.contains("no_verifiable_target"));
    let (c, o) = v(&case(&["type", "xyz"], &["a", "a"], &[None, Some("xy")]));
    assert!(c == 1 && o.contains("text_mismatch_partial_or_dropped") && o.contains("NOT verified"));
}

#[test]
fn sendkeys_grammar() {
    use sendkeys::{CTRL, ENTER};
    assert_eq!(
        sendkeys::parse("^c").unwrap(),
        vec![
            Op::Down(CTRL),
            Op::Press(Key::Ch('c' as u16), true),
            Op::Up(CTRL)
        ]
    );
    assert_eq!(
        sendkeys::parse("{ENTER}").unwrap(),
        vec![Op::Press(Key::Vk(ENTER), false)]
    );
    assert_eq!(
        sendkeys::parse(&sendkeys::escape("a+(b)")).unwrap().len(),
        5
    );
    assert_eq!(sendkeys::parse("{TAB 3}").unwrap().len(), 3);
    assert!(sendkeys::parse("{NOPE}").is_err());
    assert!(sendkeys::parse("(a").is_err());
    assert!(sendkeys::parse("a)").is_err());
    assert!(sendkeys::parse("{TAB").is_err());
}

#[test]
fn centering_rounds_half_to_even_like_powershell() {
    assert_eq!(
        (half_even(1), half_even(3), half_even(2), half_even(-1)),
        (0, 2, 1, 0)
    );
}
