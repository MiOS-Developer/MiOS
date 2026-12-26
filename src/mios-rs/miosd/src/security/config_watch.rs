// AI-hint: Records every change to the MiOS settings files in the kernel audit log: which file, which program, which person. Fedora ships a `task,never` rule that silences all such records, so apply removes it from the running kernel first. Nothing is blocked.
// AI-related: usr/share/mios/mios.toml [security.config_watch], usr/lib/systemd/system/mios-config-watch.service

use super::{flag, strings, table, tool};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const AT: &str = "security.config_watch";
pub const KEY: &str = "mios-config";

#[derive(clap::Subcommand, Debug)]
pub enum Action {
    /// Load the watch, or remove it when it is off
    Apply,
    /// Remove the watch and put Fedora's `task,never` rule back
    Remove,
    /// Who changed what since a day (2026-12-22) or a time ausearch knows (today, recent, this-week, ...)
    Report {
        #[arg(long, default_value = "today")]
        since: String,
    },
}

fn rules(
    paths: &[String],
    is_dir: &dyn Fn(&str) -> Option<bool>,
) -> (Vec<Vec<String>>, Vec<String>) {
    let arches: &[&str] = if cfg!(target_arch = "x86_64") {
        &["b64", "b32"]
    } else {
        &["b64"]
    };
    let (mut out, mut missing) = (Vec::new(), Vec::new());
    for path in paths {
        let Some(dir) = is_dir(path) else {
            missing.push(path.clone());
            continue;
        };
        for arch in arches {
            let field = if dir { "dir" } else { "path" };
            let mut rule = vec!["-a".to_string(), "always,exit".to_string()];
            for f in [
                format!("arch={arch}"),
                format!("{field}={path}"),
                "perm=wa".to_string(),
                format!("key={KEY}"),
            ] {
                rule.extend(["-F".to_string(), f]);
            }
            out.push(rule);
        }
    }
    (out, missing)
}

fn auditctl(args: &[&str]) -> Result<String, String> {
    tool("auditctl", args, "")
}

fn never_rule(listing: &str) -> bool {
    listing.lines().any(|l| l.trim() == "-a never,task")
}

fn remove() -> Result<(), String> {
    auditctl(&["-D", "-k", KEY]).map(drop)
}

/// Rules of ours the kernel holds, and whether `task,never` silences them.
pub fn loaded() -> Result<(usize, bool), String> {
    let listing = auditctl(&["-l"])?;
    Ok((
        listing.matches(&format!("key={KEY}")).count(),
        never_rule(&listing),
    ))
}

/// One changed file: the program and the person behind the change.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone)]
pub struct Change {
    pub program: String,
    pub person: String,
    pub file: String,
}

fn csv_fields(line: &str) -> Vec<String> {
    let (mut out, mut field, mut quoted) = (Vec::new(), String::new(), false);
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut field)),
            _ => field.push(c),
        }
    }
    out.push(field);
    out
}

fn parse_changes(csv: &str) -> Result<BTreeMap<Change, usize>, String> {
    let mut lines = csv.lines();
    let Some(head) = lines.next().map(csv_fields) else {
        return Ok(BTreeMap::new());
    };
    let col = |name: &str| {
        head.iter()
            .position(|h| h == name)
            .ok_or_else(|| format!("ausearch printed no {name} column"))
    };
    let (person, file, how, kind, result) = (
        col("SUBJ_PRIME")?,
        col("OBJ_PRIME")?,
        col("HOW")?,
        col("EVENT_KIND")?,
        col("RESULT")?,
    );
    let mut out = BTreeMap::new();
    for line in lines {
        let f = csv_fields(line);
        let get = |i: usize| f.get(i).map_or("", String::as_str);
        // "configuration": loading the watch is itself recorded under our key.
        if get(kind) == "configuration" || get(result) == "failed" || get(file).is_empty() {
            continue;
        }
        let person = match get(person) {
            "" | "unset" | "system" => "a service",
            p => p,
        };
        let change = Change {
            program: get(how).into(),
            person: person.into(),
            file: get(file).into(),
        };
        *out.entry(change).or_insert(0) += 1;
    }
    Ok(out)
}

/// ausearch reads a day only as its locale writes it, and `tool` runs it with LC_ALL=C.
fn start(since: &str) -> String {
    chrono::NaiveDate::parse_from_str(since, "%Y-%m-%d")
        .map_or_else(|_| since.to_string(), |d| d.format("%m/%d/%y").to_string())
}

pub fn changes(since: &str) -> Result<BTreeMap<Change, usize>, String> {
    // --input-logs: without a terminal ausearch would read standard input.
    match tool(
        "ausearch",
        &[
            "--input-logs",
            "-k",
            KEY,
            "-ts",
            &start(since),
            "--format",
            "csv",
        ],
        "",
    ) {
        Ok(csv) => parse_changes(&csv),
        Err(e) if e.contains("<no matches>") => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

pub fn run(doc: &toml::Value, action: &Action) -> Result<i32, String> {
    let t = table(doc, AT)?;
    let enable = flag(t, AT, "enable")?;
    match action {
        Action::Report { since } => {
            let found = changes(since)?;
            for (c, n) in &found {
                println!("{} ({}) changed {} x{n}", c.program, c.person, c.file);
            }
            if found.is_empty() {
                println!("no recorded change since {since}");
            }
        }
        Action::Apply if enable => {
            let (rules, missing) = rules(&strings(t, AT, "paths")?, &|p| {
                Path::new(p).metadata().ok().map(|m| m.is_dir())
            });
            remove()?;
            if never_rule(&auditctl(&["-l"])?) {
                auditctl(&["-d", "task,never"])?;
            }
            for r in &rules {
                auditctl(&r.iter().map(String::as_str).collect::<Vec<_>>())?;
            }
            let (held, silenced) = loaded()?;
            if held != rules.len() || silenced {
                return Err(format!(
                    "the kernel holds {held} of {} rules (silenced: {silenced})",
                    rules.len()
                ));
            }
            let absent: BTreeSet<_> = missing.iter().collect();
            println!("[config-watch] {held} rules loaded; not on this machine: {absent:?}");
        }
        Action::Apply | Action::Remove => {
            let (held, silenced) = loaded()?;
            if held > 0 {
                remove()?;
                if !silenced {
                    auditctl(&["-a", "task,never"])?;
                }
            }
            println!("[config-watch] off");
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_path_is_named_not_dropped() {
        let paths = [
            "/etc/mios".to_string(),
            "/etc/p.json".to_string(),
            "/gone".to_string(),
        ];
        let (r, missing) = rules(&paths, &|p| (p != "/gone").then_some(p == "/etc/mios"));
        assert_eq!(missing, ["/gone"]);
        let text: Vec<String> = r.iter().map(|r| r.join(" ")).collect();
        assert!(text.contains(&format!(
            "-a always,exit -F arch=b64 -F dir=/etc/mios -F perm=wa -F key={KEY}"
        )));
        assert!(text.iter().any(|r| r.contains("-F path=/etc/p.json")));
    }

    #[test]
    fn a_day_is_given_the_way_ausearch_reads_it() {
        for (given, passed) in [
            ("2026-12-22", "12/22/26"),
            ("today", "today"),
            ("2026-13-01", "2026-13-01"),
        ] {
            assert_eq!(start(given), passed);
        }
    }

    #[test]
    fn changes_group_by_program_and_person() {
        let csv = "NODE,EVENT,DATE,TIME,SERIAL_NUM,EVENT_KIND,SESSION,SUBJ_PRIME,SUBJ_SEC,SUBJ_KIND,ACTION,RESULT,OBJ_PRIME,OBJ_SEC,OBJ_KIND,HOW\n\
            ,CONFIG_CHANGE,12/22/26,00:13:25,77,configuration,unset,system,root,privileged-acct,add_rule,success,mios-config,,audit-config,/usr/bin/auditctl\n\
            ,SYSCALL,d,t,2,audit-rule,3,kabu,root,privileged-acct,opened-file,success,\"/etc/mios/a,b\",,file,/usr/bin/vim\n\
            ,SYSCALL,d,t,3,audit-rule,3,kabu,root,privileged-acct,opened-file,success,\"/etc/mios/a,b\",,file,/usr/bin/vim\n\
            ,SYSCALL,d,t,4,audit-rule,unset,system,root,privileged-acct,renamed,success,/etc/mios/x,,file,/usr/bin/miosd\n\
            ,SYSCALL,d,t,5,audit-rule,3,kabu,kabu,user-acct,opened-file,failed,/etc/mios/x,,file,/usr/bin/vim\n";
        let got: Vec<(String, String, String, usize)> = parse_changes(csv)
            .expect("csv")
            .into_iter()
            .map(|(c, n)| (c.program, c.person, c.file, n))
            .collect();
        let row =
            |n: usize, a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string(), n);
        assert_eq!(
            got,
            [
                row(1, "/usr/bin/miosd", "a service", "/etc/mios/x"),
                row(2, "/usr/bin/vim", "kabu", "/etc/mios/a,b")
            ]
        );
        assert!(parse_changes("A,B\n1,2\n").is_err());
    }
}
