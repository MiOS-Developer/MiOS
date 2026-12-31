// AI-hint: The one-shot views of mios-mon (--mini, --dash, --once), printed once without a full-screen terminal.
// AI-related: tools/native/mios-mon/src/chooser.rs, tools/native/mios-mon/src/theme.rs, tools/native/mios-mon/src/feed.rs
//! Static views: printed once, then the program ends.
use crate::{
    at,
    feed::{self, Collector, Service},
    sys::{self, Halt},
    theme::{self, Depth, GlyphMode, Role, Theme},
};
use ratatui::style::{Color, Modifier, Style};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    iter::repeat_n,
    net::UdpSocket,
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

/// Characters with the style of each.
type Row = Vec<(char, Style)>;
const BLANK: (char, Style) = (' ', Style::new());

fn text(text: &str, style: Style) -> Row {
    let shown = text.chars().map(|c| if c == '\t' { ' ' } else { c });
    shown
        .filter(|c| !c.is_control())
        .map(|c| (c, style))
        .collect()
}
fn columns(row: &[(char, Style)]) -> usize {
    row.iter()
        .map(|(c, _)| theme::width(c.encode_utf8(&mut [0; 4])))
        .sum()
}
/// ROW in exactly WIDTH columns; ALIGN is l, c or r.
fn fit(mut row: Row, width: usize, align: char) -> Row {
    let mut used = 0;
    let end = row.iter().position(|c| {
        used += columns(&[*c]);
        used > width
    });
    row.truncate(end.unwrap_or(row.len()));
    let spare = width - columns(&row);
    let left = match align {
        'r' => spare,
        'c' => spare / 2,
        _ => 0,
    };
    row.splice(0..0, repeat_n(BLANK, left));
    row.extend(repeat_n(BLANK, spare - left));
    row
}
/// ROWS as one block in the middle of WIDTH columns; with FOLD a longer row goes on in the next line.
fn center(rows: Vec<Row>, width: usize, fold: bool) -> Vec<Row> {
    let block = rows
        .iter()
        .map(|r| columns(r))
        .max()
        .unwrap_or(0)
        .min(width);
    let lines = rows.into_iter().flat_map(|row| match fold {
        true => wrap(&row, block, true),
        false => vec![row],
    });
    let lines = lines.map(|line| fit(line, block, 'l'));
    lines.map(|line| fit(line, width, 'c')).collect()
}
/// ROW broken at words into lines of at most WIDTH columns. A word wider than that ends in an ellipsis, or with
/// FOLD goes on in the next line.
fn wrap(row: &Row, width: usize, fold: bool) -> Vec<Row> {
    if width == 0 {
        return vec![Row::new()];
    }
    let skip = |from: usize, blank: bool| {
        let rest = row[from..].iter();
        from + rest.take_while(|c| c.0.is_whitespace() == blank).count()
    };
    let (mut cuts, mut used, mut at) = (vec![0], 0, 0);
    loop {
        let (start, solid) = (at, skip(at, true));
        let end = skip(solid, false);
        if solid == end {
            break;
        }
        at = skip(end, true);
        let (word, whole) = (columns(&row[start..end]), columns(&row[start..at]));
        if used + word <= width {
            used += whole;
            continue;
        }
        if used > 0 {
            cuts.push(start);
        }
        used = whole;
        if fold && word > width {
            used = 0;
            for (i, c) in row.iter().enumerate().take(at).skip(start) {
                let c = columns(&[*c]);
                if used > 0 && used + c > width {
                    cuts.push(i);
                    used = 0;
                }
                used += c;
            }
        }
    }
    cuts.push(row.len());
    let line = |cut: &[usize]| {
        let line = &row[cut[0]..cut[1]];
        let end = line.iter().rposition(|c| !c.0.is_whitespace());
        let line = line[..end.map_or(0, |e| e + 1)].to_vec();
        if columns(&line) <= width || fold {
            return line;
        }
        let mut short = fit(line.clone(), width.saturating_sub(1), 'l');
        short.push(('…', line[short.len().min(line.len() - 1)].1));
        short
    };
    cuts.windows(2).map(line).collect()
}

/// TOTAL shared out in the proportion of RATIOS, at least LEAST to each.
fn distribute(total: usize, ratios: &[usize], least: usize) -> Vec<usize> {
    let (mut left, mut total) = (ratios.iter().sum::<usize>(), total);
    let share = |ratio: &usize| {
        let share = (ratio * total).div_ceil(left).max(least);
        left -= ratio;
        total = total.saturating_sub(share);
        share
    };
    ratios.iter().map(share).collect()
}
/// Takes EXCESS from the widest columns first, down to the next widest, then from all of them alike.
fn collapse(widths: &mut [usize], budget: usize) {
    let excess = |w: &[usize]| w.iter().sum::<usize>().saturating_sub(budget);
    loop {
        let (top, mut total) = (widths.iter().copied().max().unwrap_or(0), excess(widths));
        if total == 0 || top == 0 {
            return;
        }
        let next = widths.iter().copied().filter(|w| *w < top).max();
        let most = total.min(top - next.unwrap_or(0));
        let mut left = widths.iter().filter(|w| **w == top).count();
        for width in widths.iter_mut().filter(|w| **w == top) {
            let share = (total as f64 / left as f64).round_ties_even() as usize;
            let share = share.min(most);
            (*width, total, left) = (*width - share, total - share, left - 1);
        }
        if next.is_none() {
            return;
        }
    }
}

/// Corners, line and divider of the top edge, the side, and the same of the bottom edge.
struct Frame([char; 4], char, [char; 4]);
const ROUND: Frame = Frame(['╭', '─', '┬', '╮'], '│', ['╰', '─', '┴', '╯']);
const ASCII: Frame = Frame(['+', '-', '-', '+'], '|', ['+', '-', '-', '+']);
const NONE: Frame = Frame([' '; 4], ' ', [' '; 4]);
type Border<'a> = (&'a Frame, Style);

/// The width each column needs, with a space on both sides.
fn natural(rows: &[Vec<Row>]) -> Vec<usize> {
    let count = rows.first().map_or(0, Vec::len);
    let widest = |i: usize| rows.iter().map(|r| columns(&r[i][..])).max();
    (0..count).map(|i| widest(i).unwrap_or(0) + 2).collect()
}
/// ROWS in a table of WIDTH columns, each column as wide as its content or in the proportion of RATIOS. With HEAD
/// the first row is a heading with a line below it in that style. ALIGN has a letter for each column.
fn table(
    width: usize,
    rows: &[Vec<Row>],
    align: &str,
    head: Option<Style>,
    border: Border,
    ratios: &[usize],
) -> Vec<Row> {
    let mut widths = natural(rows);
    let budget = width.saturating_sub(1 + widths.len());
    if !ratios.is_empty() {
        widths = distribute(budget, ratios, 3);
    }
    let sum: usize = widths.iter().sum();
    if sum > budget {
        collapse(&mut widths, budget);
    } else {
        let more = distribute(budget - sum, &widths, 0);
        widths.iter_mut().zip(more).for_each(|(w, more)| *w += more);
    }
    let (Frame(top, side, bottom), style) = border;
    let edge = |[start, line, divider, end]: &[char; 4]| {
        let mut row = vec![(*start, style)];
        for (i, width) in widths.iter().enumerate() {
            row.extend((i > 0).then_some((*divider, style)));
            row.extend(repeat_n((*line, style), *width));
        }
        row.push((*end, style));
        row
    };
    let mut out = vec![edge(top)];
    for (i, row) in rows.iter().enumerate() {
        let head = head.filter(|_| i == 0);
        let cells = row.iter().zip(&widths);
        let cells: Vec<_> = cells
            .map(|(cell, w)| wrap(cell, w.saturating_sub(2), false))
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(0);
        for line in 0..height {
            let mut shown = vec![(*side, style)];
            for ((cell, width), align) in cells.iter().zip(&widths).zip(align.chars()) {
                // Headings stand on the last line of their row.
                let from = head.map_or(0, |_| height - cell.len());
                let part = line.checked_sub(from).and_then(|at| cell.get(at));
                let part = part.cloned().unwrap_or_default();
                let part = fit(part, width.saturating_sub(2), align);
                shown.extend(fit([vec![BLANK], part].concat(), *width, 'l'));
                shown.push((*side, style));
            }
            out.push(shown);
        }
        if let Some(head) = head {
            let mut rule = vec![('─', head); widths.iter().sum::<usize>() + widths.len() + 1];
            rule[0] = BLANK;
            *rule.last_mut().unwrap_or(&mut (' ', head)) = BLANK;
            out.push(rule);
        }
    }
    out.push(edge(bottom));
    out
}
/// ROWS in a frame of WIDTH columns, with TITLE in its top edge and FOOT in its bottom one.
fn panel(rows: Vec<Row>, width: usize, border: Border, title: Row, foot: Row) -> Vec<Row> {
    let (Frame(top, side, bottom), style) = border;
    let inner = width.saturating_sub(4);
    let edge = |[start, line, _, end]: &[char; 4], title: Row| {
        let mut row = vec![(*start, style), (*line, style)];
        let title = match title[..] {
            [] => title,
            _ => [vec![BLANK], title, vec![BLANK]].concat(),
        };
        let spare = inner.saturating_sub(columns(&title));
        let title = fit(title, inner - spare, 'l');
        row.extend(repeat_n((*line, style), spare / 2));
        row.extend(title);
        row.extend(repeat_n((*line, style), spare - spare / 2));
        row.extend([(*line, style), (*end, style)]);
        row
    };
    let mut out = vec![edge(top, title)];
    let side = [(*side, style)];
    out.extend(rows.into_iter().map(|row| {
        let row = fit(row, inner, 'l');
        [&side[..], &[BLANK], &row, &[BLANK], &side].concat()
    }));
    out.push(edge(bottom, foot));
    out
}

struct Pen {
    theme: Theme,
    depth: Depth,
}
impl Pen {
    fn ink(&self, role: Role) -> Style {
        Style::new().fg(self.theme.color(role, self.depth))
    }
    fn bold(&self, role: Role) -> Style {
        self.ink(role).add_modifier(Modifier::BOLD)
    }
    fn mark(up: Option<bool>) -> (&'static str, Role) {
        match up {
            Some(true) => ("*", Role::Success),
            Some(false) => ("x", Role::Error),
            None => ("?", Role::Warning),
        }
    }
    /// ROWS as the terminal takes them.
    fn print(&self, rows: &[Row]) -> String {
        let mut out = String::new();
        for row in rows {
            for run in row.chunk_by(|a, b| a.1 == b.1) {
                let text: String = run.iter().map(|c| c.0).collect();
                let codes = if self.depth == Depth::Plain {
                    String::new()
                } else {
                    codes(run[0].1)
                };
                out += &if codes.is_empty() {
                    text
                } else {
                    format!("\x1b[{codes}m{text}\x1b[0m")
                };
            }
            out.push('\n');
        }
        out
    }
}
/// The SGR parameters of STYLE.
fn codes(style: Style) -> String {
    let set = |modifier, code: &str| style.add_modifier.contains(modifier).then(|| code.into());
    let color = match style.fg.unwrap_or_default() {
        Color::Rgb(r, g, b) => Some(format!("38;2;{r};{g};{b}")),
        Color::Indexed(n) => Some(format!("38;5;{n}")),
        Color::Red => Some("31".into()),
        Color::Green => Some("32".into()),
        Color::Yellow => Some("33".into()),
        Color::Blue => Some("34".into()),
        Color::Cyan => Some("36".into()),
        Color::Gray => Some("37".into()),
        Color::DarkGray => Some("90".into()),
        _ => None,
    };
    let codes = [set(Modifier::BOLD, "1"), set(Modifier::DIM, "2"), color];
    codes.into_iter().flatten().collect::<Vec<_>>().join(";")
}

/// ITEMS in reading order as table rows of one or, with TWO, of two, the last filled up with empty cells.
fn paired(items: Vec<Vec<Row>>, two: bool) -> Vec<Vec<Row>> {
    let size = items.first().map_or(0, Vec::len);
    let pairs = items.chunks(1 + usize::from(two));
    pairs
        .map(|pair| {
            let mut row = pair.concat();
            row.resize(size * (1 + usize::from(two)), Row::new());
            row
        })
        .collect()
}
/// The services alone, for a small screen.
fn mini(pen: &Pen, services: &[Service], host: &str, (cols, rows): (usize, usize)) -> Vec<Row> {
    let subtle = pen.ink(Role::Subtle);
    let cells = services.iter().map(|s| {
        let (mark, role) = Pen::mark(s.up);
        let name = text(&format!(" {}", s.name), Style::new());
        vec![[text(mark, pen.ink(role)), name].concat()]
    });
    let cells = paired(cells.collect(), cols >= 60 && rows <= cols);
    let title = [
        text("MiOS Mini", pen.bold(Role::Subtle)),
        text(" - ", subtle),
        text(host, subtle.add_modifier(Modifier::DIM)),
    ]
    .concat();
    let mut foot = Row::new();
    for (up, label) in [(Some(true), "UP"), (Some(false), "DOWN"), (None, "UNKNOWN")] {
        let count = services.iter().filter(|s| s.up == up).count();
        if count == 0 && up.is_none() {
            continue;
        }
        if !foot.is_empty() {
            foot.extend(text(" | ", subtle));
        }
        foot.extend(text(&format!("{count} {label}"), pen.ink(Pen::mark(up).1)));
    }
    let widths = natural(&cells);
    let needed = widths.iter().sum::<usize>() + widths.len() + 1;
    let inner = needed.max(columns(&title) + 2).min(cols.saturating_sub(4));
    let body = table(inner, &cells, "ll", None, (&NONE, Style::new()), &[]);
    center(
        panel(body, inner + 4, (&ROUND, subtle), title, foot),
        cols,
        false,
    )
}

/// What the whole dashboard shows.
struct Page {
    services: Vec<Service>,
    logo: Vec<String>,
    fetched: Vec<String>,
    facts: [[String; 4]; 4],
    /// Agents, messages and panes; None without an answer from the relay.
    relay: Option<Value>,
    login: String,
    git: String,
}
fn dash(pen: &Pen, page: &Page, mode: GlyphMode, (cols, rows): (usize, usize)) -> Vec<Row> {
    let (fg, quiet) = (pen.ink(Role::Fg), pen.ink(pen.theme.quiet()));
    let (heading, subtle) = (pen.bold(Role::Fg), pen.ink(Role::Subtle));
    let frame = if mode == GlyphMode::Ascii {
        &ASCII
    } else {
        &ROUND
    };
    let (width, inner) = (cols.saturating_sub(4), cols.saturating_sub(8));
    let plain = (&NONE, Style::new());
    let title = |name: &str| text(&format!("{} {name}", mode.glyphs().sep_right), heading);
    let line = |s: &str, style| wrap(&text(s, style), inner, true);
    let listed = |head: &[&str], rows: Vec<Vec<Row>>, align: &str| {
        let head = head.iter().map(|h| text(h, heading)).collect();
        let rows = [vec![head], rows].concat();
        table(inner, &rows, align, Some(fg), plain, &[])
    };

    let logo = page.logo.iter().map(|l| text(l, pen.bold(Role::Subtle)));
    let mut top = center(logo.collect(), inner, false);
    top.push(Row::new());
    top.extend(if page.fetched.is_empty() {
        let style = |i| if i % 2 == 0 { quiet } else { fg };
        let row = |row: &[String; 4]| -> Vec<Row> {
            let cells = row.iter().enumerate();
            cells.map(|(i, cell)| text(cell, style(i))).collect()
        };
        let facts: Vec<_> = page.facts.iter().map(row).collect();
        table(inner, &facts, "llll", None, (frame, subtle), &[1, 3, 1, 3])
    } else {
        let lines = page.fetched.iter().map(|l| text(l, fg));
        center(lines.collect(), inner, true)
    });
    let mut out = vec![Row::new()];
    out.extend(panel(top, width, plain, Row::new(), Row::new()));

    let two = cols >= 75 && rows <= cols;
    let services = page.services.iter().map(|s| {
        let (mark, role) = Pen::mark(s.up);
        let port = Some(s.port).filter(|p| *p != 0);
        let port = port.map_or("-".into(), |p| p.to_string());
        vec![
            text(&s.name, fg),
            text(&port, quiet),
            text(mark, pen.bold(role)),
        ]
    });
    let services = listed(
        &["Service", "Port", "Status"].repeat(1 + usize::from(two)),
        paired(services.collect(), two),
        "lrclrc",
    );
    let name = title("UNIFIED SYSTEM STACK & SERVICES");
    out.extend(panel(services, width, (frame, subtle), name, Row::new()));

    if let Some(relay) = &page.relay {
        let [agents, messages, panes] =
            [0, 1, 2].map(|i| feed::rows(&relay[i]).collect::<Vec<_>>());
        // Another program's text: without characters that hide or reorder.
        let field = |row: &Value, key: &str, missing: &str| match &row[key] {
            Value::Null => missing.to_owned(),
            value => feed::clean(&feed::text(value), usize::MAX),
        };
        let online = |a: &Value| feed::truthy(&a["online"]);
        let mut body = line(
            &format!(
                "Relay Participants: {} registered ({} online)",
                agents.len(),
                agents.iter().filter(|a| online(a)).count()
            ),
            heading,
        );
        let row = |a: &&Value| {
            let (state, style) = if online(a) {
                ("ONLINE", pen.bold(Role::Success))
            } else {
                ("OFFLINE", pen.ink(Role::Error))
            };
            let pending = if feed::truthy(&a["pending"]) {
                text(&field(a, "pending", ""), pen.ink(Role::Warning))
            } else {
                text("0", quiet)
            };
            vec![
                text(&shorten(field(a, "id", "agent"), 30, 15, 12), fg),
                text(&field(a, "kind", "-"), quiet),
                text(state, style),
                pending,
            ]
        };
        body.extend(listed(
            &["Agent / Session", "Kind", "Status", "Pending"],
            agents.iter().take(6).map(row).collect(),
            "llcr",
        ));
        let count = format!("Tmux Automation Slots: {} detected", panes.len());
        body.extend(line(&count, heading));
        if panes.is_empty() {
            body.extend(line("  No active tmux panes detected", quiet));
            body.push(Row::new());
        } else {
            let keys = [("pane", fg), ("pid", quiet), ("cmd", fg)];
            let row = |p: &&Value| {
                keys.map(|(k, style)| text(&field(p, k, ""), style))
                    .to_vec()
            };
            body.extend(listed(
                &["Slot / Pane", "PID", "Command"],
                panes.iter().take(4).map(row).collect(),
                "lrl",
            ));
        }
        if !messages.is_empty() {
            let count = format!("Message Receipts: {} total", messages.len());
            body.extend(line(&count, heading));
            let row = |m: &&Value| {
                let status = field(m, "status", "msg");
                let style = match &*status {
                    "received" => pen.ink(Role::Success),
                    "queued" => pen.ink(Role::Warning),
                    _ => quiet,
                };
                let [from, to] = ["from", "to"].map(|k| shorten(field(m, k, "?"), 14, 6, 6));
                vec![
                    text(&status, style),
                    text(&shorten(field(m, "message_id", ""), 24, 11, 10), fg),
                    text(&format!("{from} ➔ {to}"), quiet),
                ]
            };
            let last = &messages[messages.len().saturating_sub(4)..];
            body.extend(listed(
                &["Status", "Message ID", "Route"],
                last.iter().map(row).collect(),
                "cll",
            ));
        }
        let name = title("AGENT RELAY & AUTOMATION (MCP)");
        out.extend(panel(body, width, (frame, subtle), name, Row::new()));
    }

    let login = [text("login ", quiet), text(&page.login, fg)].concat();
    let mut tree = text("Tree: ", heading);
    let mut style = fg;
    // The git line marks its parts with [green], [yellow] and [dim], each up to [/].
    let mut rest = &*page.git;
    while !rest.is_empty() {
        let tags = [
            ("[/]", fg),
            ("[green]", pen.ink(Role::Success)),
            ("[yellow]", pen.ink(Role::Warning)),
            ("[dim]", quiet),
        ];
        let found = tags
            .iter()
            .filter_map(|(t, s)| Some((rest.find(t)?, t.len(), *s)));
        let next = found.min_by_key(|f| f.0);
        let (end, skip, after) = next.unwrap_or((rest.len(), 0, fg));
        tree.extend(text(&rest[..end], style));
        (rest, style) = (&rest[end + skip..], after);
    }
    let foot = center(vec![login, Row::new(), tree], inner, true);
    out.extend(panel(foot, width, plain, Row::new(), Row::new()));
    out.push(Row::new());
    let border = (frame, pen.ink(Role::Accent));
    panel(out, cols, border, title("MiOS Dashboard"), Row::new())
}
/// TEXT of more than MAX characters as its first HEAD and last TAIL ones.
fn shorten(text: String, max: usize, head: usize, tail: usize) -> String {
    let all: Vec<char> = text.chars().collect();
    if all.len() <= max {
        return text;
    }
    let part = |part: &[char]| part.iter().collect::<String>();
    format!("{}..{}", part(&all[..head]), part(&all[all.len() - tail..]))
}

/// Shown where the branding file is missing.
const LOGO: &str = r"  __  __ _  ___  ____
 |  \/  (_)/ _ \/ ___|
 | |\/| | | | | \___ \
 | |  | | | |_| |___) |
 |_|  |_|_|\___/|____/";
/// The lines of the branding file without its comments and the blank lines around it.
fn logo(file: Option<String>) -> Vec<String> {
    let file = file.unwrap_or_else(|| LOGO.into());
    let lines: Vec<_> = file
        .lines()
        .filter(|l| !l.trim().starts_with('#'))
        .collect();
    let drawn = |l: &&str| !l.trim().is_empty();
    let start = lines.iter().position(drawn).unwrap_or(0);
    let end = lines.iter().rposition(drawn).map_or(0, |e| e + 1);
    let lines = lines[start..end].iter();
    lines.map(|l| (*l).to_owned()).collect()
}
/// What fastfetch prints, without colours; its shell is the one that called us, so this puts SHELL in place of it
/// and the lines about the terminal that follow.
fn fetched(out: &str, shell: &str) -> Vec<String> {
    let mut parts = out.split('\x1b');
    let mut text = parts.next().unwrap_or("").to_owned();
    for part in parts {
        let sequence = part.strip_prefix('[');
        let rest = sequence.and_then(|s| s.split_once(|c| ('@'..='~').contains(&c)));
        text += rest.map_or(part, |r| r.1);
    }
    let starts = |line: &str, keys: &[&str]| keys.iter().any(|k| line.trim().starts_with(k));
    let (mut lines, mut skipping) = (Vec::new(), false);
    for line in text.lines() {
        let after = [
            "CPU", "GPU", "Memory", "Swap", "Disk", "Local IP", "Locale", "Battery", "Power",
        ];
        skipping &= !starts(line, &after);
        if skipping {
            continue;
        }
        let other = ["CPU", "GPU", "OS", "Kernel", "Memory"];
        skipping = line.contains("Shell") && !starts(line, &other);
        lines.push(if skipping {
            format!("Shell  {shell}")
        } else {
            line.to_owned()
        });
    }
    lines
}
/// `[agents, messages, panes]` as the native observer sees them; null when it does not answer.
fn observe(halt: &Halt) -> Value {
    let Ok(mut observer) = sys::in_guest(halt, sys::AGENTS) else {
        return Value::Null;
    };
    observer.args(["agents", "--observe"]);
    let answer = halt.output(&mut observer, "", Duration::from_secs(12));
    let answer = answer.filter(|a| a.0 == 0);
    let seen = answer.and_then(|a| serde_json::from_str::<Value>(&a.1).ok());
    seen.filter(Value::is_object)
        .map_or(Value::Null, |s| listed(&s))
}
fn listed(seen: &Value) -> Value {
    let agents = feed::rows(&seen["agents"]).map(|a| {
        let mut agent = a.clone();
        agent["id"] = a["agent_id"].clone();
        agent
    });
    let panes = feed::rows(&seen["panes"]).map(|p| {
        let place = ["session", "window", "pane"].map(|k| match &p[k] {
            Value::Null => String::new(),
            value => feed::text(value),
        });
        let cmd = feed::first(p, &["agent_kind", "command"]).unwrap_or_default();
        json!({"pane": place.join(":"), "pid": p["pid"], "cmd": cmd})
    });
    let messages: Vec<_> = feed::rows(&seen["messages"]).collect();
    json!([
        agents.collect::<Vec<_>>(),
        messages,
        panes.collect::<Vec<_>>()
    ])
}
fn facts() -> [[String; 4]; 4] {
    let up = sys::uptime().unwrap_or_default().as_secs();
    let used = sys::memory().filter(|m| m.1 > 0.0);
    let load = sys::load_average();
    // Connecting a datagram socket sends nothing; it picks the address this host would use.
    let address = UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| socket.connect(("10.255.255.255", 1)).map(|()| socket))
        .and_then(|socket| socket.local_addr());
    let address = address.map_or("127.0.0.1".into(), |a| a.ip().to_string());
    [
        (
            "OS",
            os(),
            "CPU",
            sys::cpu_model().unwrap_or("Unknown CPU".into()),
        ),
        (
            "Kernel",
            sys::kernel_release(),
            "Memory",
            used.map_or("0%".into(), |m| format!("{:.1}%", m.0 / m.1 * 100.0)),
        ),
        (
            "Uptime",
            format!("{}h {}m", up / 3600, up % 3600 / 60),
            "Load",
            load.map_or("-".into(), |l| format!("{:.2}", l[0])),
        ),
        ("Shell", shell(), "Host", format!("{} ({address})", host())),
    ]
    .map(|(a, b, c, d)| [a.into(), b, c.into(), d])
}
fn shell() -> String {
    let shell = std::env::var("SHELL").unwrap_or_default();
    let name = Path::new(&shell).file_name();
    name.map_or("bash".into(), |n| n.to_string_lossy().into_owned())
}
fn host() -> String {
    Some(sys::hostname())
        .filter(|h| !h.is_empty())
        .unwrap_or("localhost".into())
}
fn os() -> String {
    sys::os_name().unwrap_or("Linux".into())
}

/// Columns and rows: the environment's, else those of the terminal on stdout, else 80 by 24.
fn size() -> (usize, usize) {
    let stdout = io::stdout().is_terminal();
    let real = stdout.then(crossterm::terminal::size).and_then(Result::ok);
    let real = real.unwrap_or_default();
    let pick = |name: &str, real: u16, default| {
        let set = std::env::var(name).ok().and_then(|v| v.parse().ok());
        let mut found = [set.unwrap_or(0), usize::from(real)].into_iter();
        found.find(|n| *n > 0).unwrap_or(default)
    };
    (pick("COLUMNS", real.0, 80), pick("LINES", real.1, 24))
}
/// Prints the compact view, or the WHOLE dashboard. Its probes run at the same time, each with its own limit.
pub fn show(whole: bool) -> io::Result<()> {
    let (_stop, halt) = sys::stop_signal()?;
    let mut collector = Collector::new(halt.try_clone()?, Default::default(), &Value::Null, false);
    let config = collector.config.clone();
    let depth = Depth::detect(io::stdout().is_terminal());
    // A console that takes escape sequences takes every colour, and says neither in the environment.
    #[cfg(windows)]
    let depth = match depth {
        _ if !crossterm::ansi_support::supports_ansi() => Depth::Plain,
        Depth::Ansi if std::env::var_os("TERM").is_none() => Depth::Full,
        depth => depth,
    };
    let pen = Pen {
        theme: Theme::resolve(&config, false),
        depth,
    };
    let rows = if whole {
        let page = page(&halt, &config, collector);
        dash(&pen, &page, GlyphMode::detect(), size())
    } else {
        let host = format!("{} ({})", host(), os());
        mini(&pen, &collector.services_up(), &host, size())
    };
    // A reader such as head may close the pipe early.
    let _ = io::stdout().write_all(pen.print(&rows).as_bytes());
    Ok(())
}
fn page(halt: &Halt, config: &toml::Value, mut collector: Collector) -> Page {
    let vendor = mios_resolver::layers::resolve_tier_dirs(sys::root().as_deref()).0;
    let share = vendor.parent().unwrap_or(Path::new("")).to_owned();
    let fetch = || {
        let mut fetch = Command::new("fastfetch");
        let settings = share.join("fastfetch/config.jsonc");
        if settings.exists() {
            fetch.arg("-c").arg(settings);
        }
        fetch.args(["--logo", "none"]);
        let out = halt.output(&mut fetch, "", Duration::from_secs(2));
        out.filter(|o| o.0 == 0)
            .map(|o| fetched(&o.1, &shell()))
            .unwrap_or_default()
    };
    let relay = || {
        let every = feed::interval(config, "agent_poll_s", 5.0)?;
        let directory = feed::probe_directory();
        let seen = feed::shared_probe(halt, directory, "agents-observe", every, || observe(halt));
        // While another dashboard asks for the first time there is nothing to list yet.
        Some(seen.unwrap_or(json!([]))).filter(|s| !s.is_null())
    };
    let git = || {
        let every = feed::interval(config, "git_poll_s", 30.0);
        let state = every.and_then(|every| feed::git_state(halt, every));
        state.unwrap_or(feed::GIT_LOADING.into())
    };
    let login = at(config, "identity.username").and_then(toml::Value::as_str);
    thread::scope(|scope| {
        let services = scope.spawn(move || collector.services_up());
        let (fetched, relay, git) = (scope.spawn(fetch), scope.spawn(relay), scope.spawn(git));
        Page {
            logo: logo(fs::read_to_string(share.join("branding/mios.txt")).ok()),
            facts: facts(),
            login: login
                .filter(|l| !l.is_empty())
                .unwrap_or("unavailable")
                .into(),
            services: services.join().unwrap_or_default(),
            fetched: fetched.join().unwrap_or_default(),
            relay: relay.join().unwrap_or_default(),
            git: git.join().unwrap_or_default(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Both pages are what the previous program drew for the same data.
    const DASH: &str = r"
+---------------------------- > MiOS Dashboard ----------------------------+
|                                                                          |
|                                                                          |
|                                   MiOS                                   |
|                                   --                                     |
|                                                                          |
|   +------------------------------------------------------------------+   |
|   | OS     | Linux 1                | CPU    | Some CPU with a long  |   |
|   |        |                        |        | name                  |   |
|   | Kernel | 6.1                    | Memory | 5.2%                  |   |
|   | Uptime | 3h 4m                  | Load   | 1.04                  |   |
|   | Shell  | bash                   | Host   | vm (192.0.2.2)        |   |
|   +------------------------------------------------------------------+   |
|                                                                          |
| +----------------- > UNIFIED SYSTEM STACK & SERVICES ------------------+ |
| |                                                                      | |
| |   Service      Port   Status   Service               Port   Status   | |
| |  ──────────────────────────────────────────────────────────────────  | |
| |   web          8200     *      a_long_service_name     53     x      | |
| |   wsl-engine      -     x                                            | |
| |                                                                      | |
| +----------------------------------------------------------------------+ |
| +------------------ > AGENT RELAY & AUTOMATION (MCP) ------------------+ |
| | Relay Participants: 2 registered (1 online)                          | |
| |                                                                      | |
| |   Agent / Session                      Kind     Status     Pending   | |
| |  ──────────────────────────────────────────────────────────────────  | |
| |   a-very-long-par..y-0123456789        x        ONLINE           3   | |
| |   w1                                   -       OFFLINE           0   | |
| |                                                                      | |
| | Tmux Automation Slots: 0 detected                                    | |
| |   No active tmux panes detected                                      | |
| |                                                                      | |
| | Message Receipts: 1 total                                            | |
| |                                                                      | |
| |     Status      Message ID           Route                           | |
| |  ──────────────────────────────────────────────────────────────────  | |
| |     queued      m1                   a-long..r-name ➔ ?              | |
| |                                                                      | |
| +----------------------------------------------------------------------+ |
|                                                                          |
|           login mios                                                     |
|                                                                          |
|           Tree: Branch: main | 1 staged | 2 mod | 3 untracked            |
|                                                                          |
|                                                                          |
+--------------------------------------------------------------------------+
";
    const MINI: &str = r"
╭─ MiOS Mini - vm (Linux 1) ─╮
│                            │
│   * web                    │
│   x a_long_service_name    │
│   x wsl-engine             │
│                            │
╰────── 1 UP | 2 DOWN ───────╯
";

    fn pen(depth: Depth) -> Pen {
        Pen {
            theme: Theme::resolve(&toml::Value::Table(Default::default()), false),
            depth,
        }
    }
    fn page() -> Page {
        let rows = [("web", 8200, true), ("a_long_service_name", 53, false)];
        let services = rows.into_iter().chain([("wsl-engine", 0, false)]);
        let facts = [
            ["OS", "Linux 1", "CPU", "Some CPU with a long name"],
            ["Kernel", "6.1", "Memory", "5.2%"],
            ["Uptime", "3h 4m", "Load", "1.04"],
            ["Shell", "bash", "Host", "vm (192.0.2.2)"],
        ];
        Page {
            services: services
                .map(|(name, port, up)| Service {
                    name: name.into(),
                    port,
                    up: Some(up),
                })
                .collect(),
            logo: logo(Some("# note\n\n MiOS\n --\n\n".into())),
            fetched: Vec::new(),
            facts: facts.map(|row| row.map(str::to_owned)),
            relay: Some(json!([
                [{"id": "a-very-long-participant-identity-0123456789", "kind": "x", "online": true, "pending": 3}, {"id": "w\u{202e}1"}],
                [{"status": "queued", "message_id": "m1", "from": "a-long-sender-name"}],
                []
            ])),
            login: "mios".into(),
            git: "Branch: main | [green]1 staged[/] | [yellow]2 mod[/] | [dim]3 untracked[/]"
                .into(),
        }
    }

    #[test]
    fn views_are_drawn_as_before() {
        let (plain, mut page) = (pen(Depth::Plain), page());
        let drawn = dash(&plain, &page, GlyphMode::Ascii, (76, 20));
        assert_eq!(plain.print(&drawn), DASH[1..]);
        let drawn = mini(&plain, &page.services, "vm (Linux 1)", (30, 20));
        assert_eq!(plain.print(&drawn), MINI[1..]);

        // Up and down differ without the colours of the settings, and stay bold without any colour.
        for (depth, up, down) in [
            (Depth::Ansi, "\x1b[1;32m*\x1b[0m", "\x1b[1;31mx\x1b[0m"),
            (Depth::Mono, "\x1b[1m*\x1b[0m", "\x1b[1mx\x1b[0m"),
        ] {
            let pen = pen(depth);
            let shown = pen.print(&dash(&pen, &page, GlyphMode::Unicode, (76, 20)));
            assert!(shown.contains(up) && shown.contains(down), "{shown}");
        }

        // What the system does not tell is neither up nor down; a missing relay leaves its panel out.
        page.services[1].up = None;
        page.git = "Branch: main...origin/main [ahead 1] | [dim]0 untracked[/]".into();
        page.fetched = vec!["CPU\tone".into()];
        let relay = page.relay.take();
        let shown = plain.print(&dash(&plain, &page, GlyphMode::Unicode, (76, 20)));
        for (part, there) in [
            (" ?   ", true),
            ("[ahead 1] | 0 untracked", true),
            ("CPU one", true),
            ("Kernel", false),
            ("RELAY", false),
        ] {
            assert_eq!(shown.contains(part), there, "{part}");
        }
        page.relay = relay;
        for cols in 0..64 {
            let mini = mini(&plain, &page.services, "vm", (cols, 9));
            let dash = dash(&plain, &page, GlyphMode::Unicode, (cols, 9));
            assert!(mini.iter().all(|row| columns(row) == cols), "{cols}");
            assert!(dash.iter().all(|row| columns(row) == cols.max(4)), "{cols}");
        }
        let foot = mini(&plain, &page.services, "vm", (60, 9));
        assert!(plain.print(&foot).contains(" 1 UP | 1 DOWN | 1 UNKNOWN "));

        // The first agents and panes, the last messages, and the narrow headings at the bottom of their row.
        let numbered = |key: &str, name: &str| {
            let rows = (1..9).map(|i| json!({ key: format!("{name}{i}") }));
            rows.collect::<Value>()
        };
        page.relay = Some(json!([
            numbered("id", "agent"),
            numbered("message_id", "message"),
            numbered("pane", "pane"),
        ]));
        let shown = plain.print(&dash(&plain, &page, GlyphMode::Unicode, (90, 20)));
        for (part, there) in [
            ("agent6", true),
            ("agent7", false),
            ("pane4", true),
            ("pane5", false),
            ("message4", false),
            ("message5", true),
        ] {
            assert_eq!(shown.contains(part), there, "{part}: {shown}");
        }
        let shown = plain.print(&dash(&plain, &page, GlyphMode::Unicode, (30, 20)));
        let line = |part: &str| shown.lines().position(|l| l.contains(part)).unwrap();
        assert_eq!(line(" PID "), line(" Slot ") + 2, "{shown}");

        // Two columns need the width, and a screen that is not taller than wide.
        for (cols, rows, small, whole) in [
            (59, 20, 1, 1),
            (60, 60, 2, 1),
            (60, 61, 1, 1),
            (74, 20, 2, 1),
            (75, 75, 2, 2),
            (75, 76, 1, 1),
        ] {
            let mini = mini(&plain, &page.services, "vm", (cols, rows));
            let dash = dash(&plain, &page, GlyphMode::Unicode, (cols, rows));
            for (view, count) in [(mini, small), (dash, whole)] {
                let text = plain.print(&view);
                let first = text.lines().find(|l| l.contains(" web ")).unwrap();
                let shown = 1 + usize::from(first.contains("a_long"));
                assert_eq!(shown, count, "{cols}x{rows}: {first}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "run by the test below as its own process"]
    fn printed() {
        show(true).unwrap();
    }
    /// The dashboard of a prepared host: settings in their own order, a server that listens, podman and git.
    #[cfg(unix)]
    #[test]
    fn a_host_is_shown_as_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = server.local_addr().unwrap().port();
        let settings = format!("[ports]\nstack_id = 1\nzeta = {}\ndns = 53\nalpha = 40000\n[identity]\nusername = 'op'\n[colors]\nsuccess = '#010203'\n", i64::from(open) - 10000);
        fs::write(at("mios.toml"), settings).unwrap();
        fs::create_dir_all(at("cwd/.git")).unwrap();
        for (name, body) in [
            ("podman", "echo '{\"host\": {\"arch\": \"x\"}}'"),
            ("git", "sleep 0.2; echo '## main'; echo ' M a'"),
            ("fastfetch", "echo half; exit 1"),
        ] {
            fs::write(at(name), format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(at(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let shown = |colour: &str| {
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "snapshot::tests::printed",
                    "--ignored",
                    "--nocapture",
                ])
                .current_dir(at("cwd"))
                .env_clear()
                .envs(
                    [
                        "HOME",
                        "XDG_RUNTIME_DIR",
                        "MIOS_HOST_TOML",
                        "MIOS_VENDOR_TOML_D",
                    ]
                    .map(|k| (k, at("none"))),
                )
                .env("MIOS_VENDOR_TOML", at("mios.toml"))
                .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
                .envs([
                    ("COLUMNS", "70"),
                    ("COLORTERM", "truecolor"),
                    ("FORCE_COLOR", colour),
                ])
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let plain = shown("");
        assert!(!plain.contains('\x1b'), "{plain}");
        let mut lines = plain.lines().map(|l| l.replace(['│', ' '], ""));
        for wanted in [
            "Kernel".into(),
            "ServicePortStatus".into(),
            format!("zeta{open}*"),
            "dns53".into(),
            "alpha50000x".into(),
            "wsl-engine-".into(),
            "podman-machine-*".into(),
            "loginop".into(),
            "Tree:Branch:main|0staged|1mod|0untracked".into(),
        ] {
            assert!(lines.any(|l| l.starts_with(&wanted)), "{wanted}: {plain}");
        }
        let colour = shown("1");
        assert!(colour.contains("\x1b[1;38;2;1;2;3m*\x1b[0m"), "{colour}");
    }

    #[test]
    fn programs_and_files_give_the_expected_lines() {
        let out =
            "OS  A\r\n\x1b[36mShell\x1b[0m  zsh\nTerminal  t\nTheme  s\nCPU  Shell\nLocale  C";
        assert_eq!(
            fetched(out, "bash"),
            ["OS  A", "Shell  bash", "CPU  Shell", "Locale  C"]
        );
        for (file, lines) in [(None, 5), (Some("#a\n \n b\n\n c\n"), 3), (Some("#a\n"), 0)] {
            assert_eq!(logo(file.map(str::to_owned)).len(), lines);
        }
        let seen = json!({"agents": [{"agent_id": "a"}, 1], "panes": [{"session": "s", "window": 0, "pid": 7, "command": "sh"}]});
        assert_eq!(
            listed(&seen),
            json!([[{"agent_id": "a", "id": "a"}], [], [{"pane": "s:0:", "pid": 7, "cmd": "sh"}]])
        );
        for (text, cut) in [("12345678", "12345678"), ("123456789", "12..89")] {
            assert_eq!(shorten(text.into(), 8, 2, 2), cut);
        }
    }
}
