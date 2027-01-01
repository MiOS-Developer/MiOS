// AI-hint: The live agent stream: what changed in the tmux slots and messages between two relay snapshots, as log lines.
// AI-related: tools/native/mios-mon/src/feed.rs, tools/native/mios-mon/src/workspace.rs, tools/native/mios-mon/src/logview.rs
//! Slots that start, change or end, and messages that move on.
use crate::{
    feed::{first, local_time, rows, truthy},
    logview::{Entry, LogView},
    theme::Role,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Slot {
    pid: String,
    command: String,
    active: bool,
}
pub struct Events {
    pub log: LogView,
    slots: BTreeMap<String, Slot>,
    /// Message ids with the status last seen; None before the first snapshot.
    seen: Option<HashSet<(String, String)>>,
}
/// NAME, its middle cut out when it is long.
fn peer(name: String) -> String {
    let letters: Vec<char> = name.chars().collect();
    if letters.len() <= 22 {
        return name;
    }
    let part = |letters: &[char]| letters.iter().collect::<String>();
    let end = part(&letters[letters.len() - 10..]);
    part(&letters[..10]) + ".." + &end
}
impl Events {
    pub fn new(log: LogView) -> Self {
        Events {
            log,
            slots: BTreeMap::new(),
            seen: None,
        }
    }
    /// Takes the inventory of a frame.
    pub fn update(&mut self, inventory: &Value) {
        if !inventory.is_object() {
            return;
        }
        let time = |at| format!("[{}] ", local_time(at, "%H:%M:%S"));
        let now = SystemTime::now();
        let mut lines = Vec::new();
        let line = |at, text: String, role| Entry::new(&time(at), &text, role);
        let unknown = || "?".to_owned();

        let mut slots = BTreeMap::new();
        for row in rows(&inventory["panes"]) {
            let part = |key| first(row, &[key]).unwrap_or_default();
            let command = first(row, &["agent_kind", "command"]).unwrap_or_default();
            let active = !truthy(&row["dead"]) && !matches!(&*command, "" | "sh" | "bash");
            let slot = Slot {
                pid: first(row, &["pid"]).unwrap_or_else(unknown),
                command,
                active,
            };
            slots.insert(format!("{}:{}", part("socket"), part("pane")), slot);
        }
        for (name, slot) in &slots {
            let (tag, role) = match self.slots.get(name) {
                None if slot.active => ("ACTIVE", Role::Success),
                None => ("READY", Role::Subtle),
                Some(old) if slot.active && !(old.active && old.command == slot.command) => {
                    ("EXEC", Role::Warning)
                }
                Some(old) if old.active && !slot.active => ("IDLE", Role::Subtle),
                Some(_) => continue,
            };
            let what = if tag == "IDLE" {
                "released"
            } else {
                &slot.command
            };
            let pid = &slot.pid;
            lines.push(line(
                now,
                format!("[SLOT {tag}] Slot {name} (PID {pid}): {what}"),
                role,
            ));
        }
        for (name, Slot { pid, .. }) in &self.slots {
            if !slots.contains_key(name) {
                let text = format!("[SLOT CLOSED] Slot {name} (PID {pid}): closed");
                lines.push(line(now, text, Role::Subtle));
            }
        }
        self.slots = slots;

        let key = |row: &Value| {
            let part = |key| first(row, &[key]).unwrap_or_default();
            (part("message_id"), part("status"))
        };
        let messages: Vec<&Value> = rows(&inventory["messages"]).collect();
        let old = messages.len().saturating_sub(10);
        for (i, row) in messages.iter().enumerate() {
            let id = key(row);
            if self
                .seen
                .as_ref()
                .map_or(i < old, |seen| seen.contains(&id))
            {
                continue;
            }
            let created = row["created"].as_f64();
            let created = created.and_then(|s| Duration::try_from_secs_f64(s).ok());
            let at = created.and_then(|since| UNIX_EPOCH.checked_add(since));
            let role = match &*id.1 {
                "received" => Role::Success,
                "queued" => Role::Warning,
                _ => Role::Accent,
            };
            let [from, to] =
                ["from", "to"].map(|end| peer(first(row, &[end]).unwrap_or_else(unknown)));
            let status = if id.1.is_empty() { "msg" } else { &id.1 };
            let text = format!("[{}] {from} → {to}", status.to_uppercase());
            lines.push(line(at.unwrap_or(now), text, role));
            lines.push(Entry::new("", &format!("  \"{}\"", id.0), Role::Subtle));
        }
        lines
            .into_iter()
            .for_each(|line| self.log.push(line, false));
        self.seen = Some(messages.into_iter().map(key).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, style::Color, Terminal};
    use serde_json::json;

    /// The lines STEP adds, without their times.
    fn added(events: &mut Events, step: &Value) -> Vec<String> {
        events.log.clear();
        events.update(step);
        let mut term = Terminal::new(TestBackend::new(90, 30)).unwrap();
        term.draw(|f| events.log.draw(f, f.area(), |_| Color::Reset))
            .unwrap();
        let cells = term.backend().buffer().content();
        let lines = cells.chunks(90).map(|row| {
            let line: String = row.iter().map(|c| c.symbol()).collect();
            let line = line.trim_end();
            line.split_once("] ")
                .map_or(line, |(_, rest)| rest)
                .to_owned()
        });
        lines.filter(|line| !line.is_empty()).collect()
    }

    #[test]
    fn only_changes_are_told() {
        let mut events = Events::new(LogView::new(100));
        let pane = |id: &str, command: &str| json!({"socket": "/s", "pane": id, "pid": 7, "command": command});
        let message = |i: usize, status: &str| json!({"message_id": format!("m{i}"), "status": status, "created": 5, "from": "a", "to": "a-very-long-participant-name"});
        let old: Vec<Value> = (0..12).map(|i| message(i, "received")).collect();
        assert_eq!(added(&mut events, &Value::Null), [""; 0]);
        let first = json!({"panes": [pane("%1", "[red]vi"), pane("%2", "bash")], "messages": old});
        let lines = added(&mut events, &first);
        assert_eq!(
            lines[..4],
            [
                "[SLOT ACTIVE] Slot /s:%1 (PID 7): [red]vi",
                "[SLOT READY] Slot /s:%2 (PID 7): bash",
                "[RECEIVED] a → a-very-lon..ipant-name",
                "  \"m2\"",
            ]
        );
        assert_eq!(lines.len(), 22);
        assert_eq!(added(&mut events, &first), [""; 0]);
        for (panes, messages, lines) in [
            (
                json!([pane("%1", "sh"), pane("%2", "make")]),
                json!([message(1, "queued")]),
                &[
                    "[SLOT IDLE] Slot /s:%1 (PID 7): released",
                    "[SLOT EXEC] Slot /s:%2 (PID 7): make",
                    "[QUEUED] a → a-very-lon..ipant-name",
                    "  \"m1\"",
                ][..],
            ),
            (
                json!([pane("%2", "cargo")]),
                json!([message(1, "queued")]),
                &[
                    "[SLOT EXEC] Slot /s:%2 (PID 7): cargo",
                    "[SLOT CLOSED] Slot /s:%1 (PID 7): closed",
                ],
            ),
            (
                json!([{"socket": "/s", "pane": "%2", "pid": 7, "command": "cargo", "dead": true}]),
                json!([{}]),
                &[
                    "[SLOT IDLE] Slot /s:%2 (PID 7): released",
                    "[MSG] ? → ?",
                    "  \"\"",
                ],
            ),
        ] {
            assert_eq!(
                added(&mut events, &json!({"panes": panes, "messages": messages})),
                lines
            );
        }
    }
}
