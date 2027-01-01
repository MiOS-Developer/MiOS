// AI-hint: The one-line summary above the agent inventory: host load, services, relay and agent counts.
// AI-related: tools/native/mios-mon/src/inventory.rs, tools/native/mios-mon/src/theme.rs, tools/native/mios-mon/src/feed.rs
//! The top bar of the agents view. Whatever is old, missing or odd reads as unknown, never as healthy.
use crate::{
    feed::{is_stale, rows, truthy},
    theme::{clip, width, GlyphMode},
};
use ratatui::prelude::*;
use serde_json::Value;

/// Seconds after which a sample says nothing about now.
const STALE_AFTER: f64 = 10.0;

/// The colour a monitor frame gives ROLE.
pub fn ink(frame: &Value, role: &str) -> Color {
    let color = frame["colors"][role].as_str();
    color.and_then(|c| c.parse().ok()).unwrap_or(Color::Reset)
}

struct Marks {
    gap: &'static str,
    tight: &'static str,
    head: &'static str,
    tail: &'static str,
    failed: &'static str,
    running: &'static str,
    waiting: &'static str,
    stale: &'static str,
    review: &'static str,
    net: &'static str,
    dash: &'static str,
}
const UNICODE: Marks = Marks {
    gap: " │ ",
    tight: "│",
    head: "╭ ",
    tail: " ╮",
    failed: "×",
    running: "▶",
    waiting: "Ⅱ",
    stale: "◌",
    review: "●",
    net: "⇅",
    dash: "—",
};
const ASCII: Marks = Marks {
    gap: " | ",
    tight: "|",
    head: "( ",
    tail: " )",
    failed: "x",
    running: ">",
    waiting: "=",
    stale: ".",
    review: "*",
    net: "net",
    dash: "-",
};

/// Turns by what is verified: a turn runs only when a live registration itself says so and nothing speaks against it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub running: usize,
    waiting: usize,
    blocked: usize,
    stale: usize,
    review: usize,
}
pub fn tally(inventory: &Value, stale: bool) -> Tally {
    let mut sum = Tally::default();
    for row in rows(&inventory["agents"]) {
        let label = row["agent_id"]
            .as_str()
            .map(|id| &inventory["labels"][id]["state"]);
        let own = row.get("turn");
        let turn = own.or(label).and_then(Value::as_str).unwrap_or("");
        let mut turn = turn.trim().to_lowercase();
        // Workspace receipts never tell the turn of a head, so there is nothing to miss.
        if turn == "unknown" && row["workspace_role"] == "head" {
            turn.clear();
        }
        let old = stale || is_stale(row);
        if old || row["online"] != true {
            sum.stale += usize::from(old || !turn.is_empty());
            continue;
        }
        let checked = |key| row.get(key).is_none_or(|v| *v == true);
        let proven = own.is_some() && checked("verified") && checked("turn_verified");
        let finished = matches!(&*turn, "completed" | "review" | "ready_for_review");
        match &*turn {
            "running" if proven => sum.running += 1,
            "waiting" | "paused" => sum.waiting += 1,
            "blocked" | "failed" => sum.blocked += 1,
            "running" | "stale" | "unknown" => sum.stale += 1,
            _ => (),
        }
        sum.review += usize::from(finished || row["review"] == true);
    }
    sum
}

/// What a monitor frame tells about this host and its agents, in at most COLUMNS. NOW is in seconds since 1970.
pub fn line(frame: &Value, columns: usize, now: f64, mode: GlyphMode) -> Line<'static> {
    if columns == 0 {
        return Line::default();
    }
    let (marks, g) = (
        if mode == GlyphMode::Ascii {
            ASCII
        } else {
            UNICODE
        },
        mode.glyphs(),
    );
    let inventory = &frame["inventory"];
    let age = frame["at"].as_f64().map(|at| now - at);
    let age = age.filter(|a| *a >= -2.0).map(|a| a.max(0.0));
    let host_fresh = age.is_some_and(|a| a <= STALE_AFTER);
    let sampled = inventory["at"].as_f64().map(|at| now - at);
    let relay_stale = inventory.is_null()
        || truthy(&frame["stale"])
        || is_stale(inventory)
        || sampled.is_some_and(|a| !(-2.0..=STALE_AFTER).contains(&a));
    let fresh = host_fresh && !relay_stale;
    let (uhd, portrait) = (columns >= 160, (56..96).contains(&columns));
    let more = |text: &str| {
        if uhd {
            format!(" {text}")
        } else {
            String::new()
        }
    };

    type Segment = Vec<(String, &'static str)>;
    let mut segments: Vec<Segment> = Vec::new();
    // In portrait related parts share one segment.
    let group = |all: &mut Vec<Segment>, parts: Segment| {
        if portrait {
            let mut joined = Vec::new();
            for part in parts {
                if !joined.is_empty() {
                    joined.push((" ".into(), "muted"));
                }
                joined.push(part);
            }
            all.push(joined);
        } else {
            all.extend(parts.into_iter().map(|part| vec![part]));
        }
    };

    let total = rows(&inventory["agents"]).count();
    let live = |r: &&Value| r["online"] == true && !is_stale(r);
    let online = rows(&inventory["agents"]).filter(live).count();
    let relay = match (relay_stale, portrait, columns >= 40) {
        (true, true, _) => format!("relay ?/{total}"),
        (true, _, true) => format!("relay unknown / {total}"),
        (true, ..) => format!("R ?/{total}"),
        (_, true, _) => format!("relay {online}/{total}"),
        (_, _, true) => format!("relay {online} online / {total}"),
        _ => format!("R {online}/{total}"),
    };
    segments.push(vec![(relay, if relay_stale { "warning" } else { "fg" })]);

    let turns = tally(inventory, relay_stale);
    let mut shown: Segment = [
        (marks.running, turns.running, "success", "run"),
        (marks.waiting, turns.waiting, "warning", "wait"),
        ("!", turns.blocked, "error", "block"),
        (marks.stale, turns.stale, "muted", "stale"),
    ]
    .into_iter()
    .filter(|t| t.1 > 0)
    .map(|(mark, n, role, word)| (format!("{mark}{n}{}", more(word)), role))
    .collect();
    if shown.is_empty() {
        shown.push((format!("{}0", g.dot_off), "muted"));
    }
    group(&mut segments, shown);

    let services = ["miosd", "AI"].map(|name| {
        let state = frame["units"][name].as_str().filter(|_| fresh);
        let (mark, role, word) = match state.unwrap_or("") {
            "active" => (g.dot_on, "success", "active"),
            "failed" => (marks.failed, "error", "failed"),
            "activating" => (g.dot_warn, "warning", "starting"),
            "deactivating" => (g.dot_warn, "warning", "stopping"),
            "reloading" => (g.dot_warn, "warning", "reloading"),
            "inactive" => (g.dot_off, "muted", "off"),
            "disabled" => (g.dot_off, "muted", "disabled"),
            "disabled by preset" => (g.dot_off, "muted", "preset"),
            _ => ("?", "warning", "unknown"),
        };
        (format!("{mark}{name}{}", more(word)), role)
    });
    group(&mut segments, services.into());

    let age = match age {
        None => format!("age {}", marks.dash),
        Some(a) if a >= 100.0 => "age 99s+".into(),
        Some(a) => format!("age {}s", a as u64),
    };
    segments.push(vec![(age, if fresh { "success" } else { "warning" })]);
    if turns.review > 0 && !relay_stale {
        let plus = if turns.review > 4 { "+" } else { "" };
        let count = more(&format!("review {}", turns.review));
        let dots = marks.review.repeat(turns.review.min(4));
        segments.push(vec![(format!("{dots}{plus}{count}"), "accent")]);
    }
    for (name, value, limit, high) in [
        ("cpu", &frame["psi"], f64::INFINITY, 25.0),
        ("mem", &frame["ram"], 100.0, 90.0),
    ] {
        let value = value.as_f64().filter(|v| host_fresh && *v >= 0.0);
        segments.push(vec![match value.filter(|v| *v <= limit) {
            None => (format!("{name} {}", marks.dash), "warning"),
            Some(v) => (
                format!("{name} {v:.0}%"),
                if v >= high { "warning" } else { "muted" },
            ),
        }]);
    }
    let net = frame["net"].as_bool().filter(|_| host_fresh);
    let word = match net {
        None => marks.dash,
        Some(true) => "up",
        Some(false) if portrait => "dn",
        Some(false) => "down",
    };
    let net_text = match (marks.net, portrait) {
        ("net", _) => format!("net {word}"),
        (mark, true) => format!("{mark}{word}"),
        (mark, _) => format!("{mark}{} {word}", more("net")),
    };
    let role = if net == Some(true) {
        "muted"
    } else {
        "warning"
    };
    segments.push(vec![(net_text, role)]);

    // Each segment that still fits, so a short late one may follow a skipped long one.
    let gap = if columns >= 48 {
        marks.gap
    } else {
        marks.tight
    };
    let size = |segment: &Segment| segment.iter().map(|s| width(&s.0)).sum::<usize>();
    let fit = |mut used: usize| {
        let mut kept: Vec<&Segment> = Vec::new();
        for segment in &segments {
            let need = size(segment) + if kept.is_empty() { 0 } else { width(gap) };
            if used + need <= columns {
                used += need;
                kept.push(segment);
            }
        }
        kept
    };
    let mut capped = columns >= 48;
    let mut kept = fit(if capped {
        width(marks.head) + width(marks.tail)
    } else {
        0
    });
    if kept.is_empty() && capped {
        (capped, kept) = (false, fit(0));
    }
    let span = |text: &str, role: &str| Span::styled(text.to_owned(), ink(frame, role));
    if kept.is_empty() {
        let (relay, role) = &segments[0][0];
        return span(&clip(relay, columns, g.ellipsis), role).into();
    }
    let mut spans = Vec::new();
    if capped {
        spans.push(span(marks.head, "muted"));
    }
    for (i, segment) in kept.iter().enumerate() {
        if i > 0 {
            spans.push(span(gap, "muted"));
        }
        spans.extend(segment.iter().map(|(text, role)| span(text, role)));
    }
    if capped {
        spans.push(span(marks.tail, "muted"));
    }
    spans.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: f64 = 1_750_000_100.0;
    fn agents(turns: &[&str]) -> Vec<Value> {
        let row = |(i, turn): (usize, &&str)| json!({"agent_id": i.to_string(), "online": true, "turn": turn});
        turns.iter().enumerate().map(row).collect()
    }
    fn frame(at: f64, agents: Vec<Value>) -> Value {
        json!({"at": at, "psi": 12.4, "ram": 48, "net": true, "units": {"miosd": "active", "AI": "active"},
            "inventory": {"agents": agents, "errors": 1, "messages": [{"status": "PRIVATE_BODY"}]}})
    }
    fn plain(frame: &Value, columns: usize, mode: GlyphMode) -> String {
        line(frame, columns, NOW, mode).to_string()
    }
    /// SHOWN and GONE are lists parted by two spaces.
    fn check(frame: &Value, columns: usize, mode: GlyphMode, shown: &str, gone: &str) {
        let line = plain(frame, columns, mode);
        for (list, there) in [(shown, true), (gone, false)] {
            for part in list.split("  ").filter(|p| !p.is_empty()) {
                assert_eq!(line.contains(part), there, "{part:?} at {columns}: {line}");
            }
        }
    }

    #[test]
    fn every_width_shows_what_fits() {
        use GlyphMode::{Ascii, Unicode};
        let mut six = agents(&[
            "running",
            "waiting",
            "blocked",
            "running",
            "completed",
            "review",
        ]);
        six[3]["stale"] = true.into();
        let data = frame(NOW - 2.0, six.clone());
        for (columns, shown, gone) in [
            (34, "R 5/6", "╭"),
            (
                61,
                "relay 5/6  ▶1 Ⅱ1 !1 ◌1  ●miosd ●AI  age 2s  ●●",
                "online",
            ),
            (
                120,
                "relay 5 online / 6  ▶1  Ⅱ1  !1  ◌1  ●miosd  ●AI  age 2s  ●●  cpu 12%  mem 48%  ⇅ up",
                "run  review",
            ),
            (
                240,
                "▶1 run  Ⅱ1 wait  !1 block  ◌1 stale  ●miosd active  ●AI active  ●● review 2  cpu 12%  ⇅ net up",
                "PRIVATE",
            ),
        ] {
            check(&data, columns, Unicode, shown, gone);
            let line = plain(&data, columns, Unicode);
            let capped = line.starts_with("╭ ") && line.ends_with(" ╮");
            assert_eq!(capped, columns >= 48, "{line}");
        }
        assert_eq!(plain(&data, 0, Unicode), "");
        for columns in [
            1, 5, 10, 15, 20, 27, 28, 36, 40, 47, 48, 55, 56, 61, 80, 95, 96, 120, 159, 160, 240,
            320,
        ] {
            for mode in [Unicode, Ascii] {
                let line = plain(&data, columns, mode);
                assert!((1..=columns).contains(&width(&line)), "{columns}: {line}");
                assert!(mode != Ascii || line.is_ascii(), "{line}");
            }
        }
        six.extend(agents(&["completed"; 4]));
        check(&frame(NOW, six), 140, Unicode, "●●●●+", "");
        check(
            &frame(NOW, vec![]),
            120,
            Unicode,
            "relay 0 online / 0  ○0",
            "◌",
        );

        let mut data = frame(
            NOW - 1.0,
            agents(&["running", "waiting", "blocked", "completed"]),
        );
        data["units"]["AI"] = "activating".into();
        (data["psi"], data["ram"]) = (json!(18.0), json!(52));
        let shown = ">1  =1  !1  *miosd  ~AI  | * |  cpu 18%  mem 52%  net up";
        check(&data, 120, Ascii, shown, "");
    }

    #[test]
    fn nothing_old_missing_or_odd_looks_healthy() {
        let mut four = agents(&["running", "running", "running", "completed"]);
        four[1]["verified"] = false.into();
        four[2]["online"] = false.into();
        let counts = tally(&json!({ "agents": four }), false);
        assert_eq!((counts.running, counts.stale, counts.review), (1, 2, 1));
        let labels = json!({"agents": [{"agent_id": "w", "online": true}], "labels": {"w": {"state": "Waiting"}}});
        assert_eq!(tally(&labels, false).waiting, 1);
        for (row, label, running, stale) in [
            (json!({"turn": "running"}), "waiting", 1, 0),
            (
                json!({"turn": "running", "stale": false, "verified": true, "turn_verified": true}),
                "",
                1,
                0,
            ),
            (json!({}), "running", 0, 1),
            (json!({"turn": null}), "running", 0, 0),
            (json!({"turn": "running", "verified": null}), "", 0, 1),
            (json!({"turn": "running", "turn_verified": "yes"}), "", 0, 1),
            (json!({"turn": "running", "stale": null}), "", 0, 1),
            (json!({"turn": "running", "stale": 0}), "", 0, 1),
        ] {
            let mut agent = row.clone();
            (agent["agent_id"], agent["online"]) = ("w".into(), true.into());
            let sum = tally(
                &json!({"agents": [agent], "labels": {"w": {"state": label}}}),
                false,
            );
            assert_eq!((sum.running, sum.stale), (running, stale), "{row} {label}");
        }
        for (role, stale) in [("head", 0), ("worker", 1)] {
            let row =
                json!({"agent_id": "h", "online": true, "turn": "unknown", "workspace_role": role});
            assert_eq!(
                tally(&json!({ "agents": [row] }), false).stale,
                stale,
                "{role}"
            );
        }

        let unknown = "?miosd  ?AI  cpu —  mem —  ⇅ —";
        let healthy = "●miosd  ●AI  cpu 12%  mem 48%  ⇅ up";
        for (at, age) in [
            (json!(NOW - 25.0), "age 25s"),
            (json!(NOW - 900.0), "age 99s+"),
            (Value::Null, "age —"),
            (json!(NOW + 3600.0), "age —"),
        ] {
            let mut data = frame(0.0, four.clone());
            data["at"] = at;
            check(&data, 140, GlyphMode::Unicode, unknown, healthy);
            check(&data, 140, GlyphMode::Unicode, age, "PRIVATE");
        }
        let mut odd = frame(NOW - 1.0, four.clone());
        (odd["psi"], odd["ram"], odd["net"]) = (Value::Null, json!(999), json!("up"));
        odd["units"] = json!({"miosd": "active\u{1b}[31mPRIVATE_TOKEN=xyz"});
        check(&odd, 140, GlyphMode::Unicode, unknown, "PRIVATE  ○  ●miosd");

        for mark in ["frame", "inventory", "time"] {
            let mut data = frame(NOW - 1.0, four.clone());
            match mark {
                "frame" => data["stale"] = true.into(),
                "inventory" => data["inventory"]["stale"] = true.into(),
                _ => data["inventory"]["at"] = (NOW - 11.0).into(),
            }
            let shown = "relay unknown / 4  ◌4  ?miosd  cpu 12%";
            check(&data, 160, GlyphMode::Unicode, shown, "▶  review  ●");
        }
        let empty = json!({"stale": true});
        check(&empty, 61, GlyphMode::Unicode, "relay ?/0  age —", "●");
    }
}
