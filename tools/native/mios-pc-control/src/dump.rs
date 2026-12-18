// AI-hint: UIA control-view tree dump (was mios-uia-dump.ps1): depth cap, offscreen skip, uninteresting-leaf pruning, compact JSON.
use crate::host::{Host, UiaNode};
use crate::json::{s, J};

const INTERACTIVE: [&str; 11] = [
    "Button",
    "Edit",
    "Document",
    "MenuItem",
    "ListItem",
    "TabItem",
    "Hyperlink",
    "CheckBox",
    "RadioButton",
    "ComboBox",
    "TreeItem",
];

pub fn build(el: &dyn UiaNode, depth: i64, max_depth: i64) -> Option<J> {
    if depth > max_depth {
        return None;
    }
    let (name, ctype, aid) = (el.name(), el.control_type(), el.automation_id());
    let rect = el.rect();
    if el.offscreen() && depth > 0 {
        return None;
    }
    let kids: Vec<J> = el
        .children()
        .iter()
        .filter_map(|c| build(c.as_ref(), depth + 1, max_depth))
        .collect();
    if kids.is_empty() && !INTERACTIVE.contains(&ctype.as_str()) && name.is_empty() {
        return None;
    }
    let mut o = vec![
        ("Name", s(name)),
        ("ControlType", s(ctype)),
        ("AutomationId", s(aid)),
        (
            "Rect",
            match rect {
                Some(r) => J::Obj(vec![
                    ("X", J::Int(r.x as i64)),
                    ("Y", J::Int(r.y as i64)),
                    ("W", J::Int(r.w as i64)),
                    ("H", J::Int(r.h as i64)),
                ]),
                None => J::Null,
            },
        ),
    ];
    if !kids.is_empty() {
        o.push(("Children", J::Arr(kids)));
    }
    Some(J::Obj(o))
}

/// Parses `-ProcessId N` / `-MaxDepth N` / `-ForegroundWindow:$false` (also `--kebab` forms).
pub fn run(host: &mut dyn Host, args: &[String]) -> Result<String, String> {
    let (mut pid, mut depth, mut fg) = (0i64, 15i64, true);
    let mut i = 0;
    while i < args.len() {
        let a = args[i]
            .trim_start_matches('-')
            .to_ascii_lowercase()
            .replace('-', "");
        let num = |i: usize| -> Result<i64, String> {
            args.get(i + 1)
                .and_then(|v| v.trim().parse().ok())
                .ok_or_else(|| format!("dump: {} needs a number", args[i]))
        };
        match a.as_str() {
            "processid" | "pid" => {
                pid = num(i)?;
                i += 1
            }
            "maxdepth" => {
                depth = num(i)?;
                i += 1
            }
            "foregroundwindow:$false" | "foregroundwindow:false" | "desktop" => fg = false,
            _ => {}
        }
        i += 1;
    }
    let root = host
        .uia_root(pid, fg)?
        .ok_or("Failed to acquire root AutomationElement.")?;
    Ok(build(root.as_ref(), 0, depth)
        .map(|j| j.render())
        .unwrap_or_default())
}
