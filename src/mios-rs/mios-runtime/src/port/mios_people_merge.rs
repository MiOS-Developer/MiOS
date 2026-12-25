// AI-hint: Compares the people of several machines and prints the SQL that puts them into one new, empty login database. Reads exported files only, so no live database can change.
// AI-related: src/mios-rs/mios-runtime/src/shared/mios_access.rs, usr/share/mios/postgres/schema-init.sql (account)
use crate::support::{Json, Outcome};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

pub const TOOLS: &[crate::Tool] = &[("mios-people-merge.py", main)];

const HELP: &str = "Puts the people of several MiOS machines into one login database.

    mios-people-merge.py b550=people-b550.json x570=people-x570.json [--take anna=x570 ...] > people.sql

Each file is the answer of one machine to:  SELECT jsonb_agg(to_jsonb(a)) FROM account a
People with the same name are one person. Where the machines disagree about someone, nothing is printed until --take
says whose version counts, or --take anna=nobody leaves that person out. Nothing is printed either when the owner could
not sign in afterwards. The names a machine keeps for its own programs and data stay on that machine.";
/// The owner's user number, as in mios_access.
const OWNER: Json = Json::Int(1000);
/// What is compared and stored. id and created_at differ on every machine and mean nothing.
const FIELDS: [&str; 12] = [
    "kind",
    "display",
    "uid",
    "gid",
    "groups",
    "is_admin",
    "os_targets",
    "password_hash",
    "enabled",
    "home_dir",
    "shell",
    "meta",
];

type Person = Vec<(String, Json)>;
type People = BTreeMap<String, Person>;

fn full(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => false,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(Json::Dict(rows)) => !rows.is_empty(),
        Some(_) => true,
    }
}

fn field<'a>(person: &'a Person, name: &str) -> &'a Json {
    let found = person.iter().find(|row| row.0 == name);
    found.map_or(&Json::Null, |row| &row.1)
}

/// The rows that let someone in: with a password, a service or a tailnet login, also when switched off. An empty
/// password is none, which is a locked login.
fn people(rows: &[Json]) -> Outcome<People> {
    let mut found = People::new();
    for row in rows {
        let get = |name: &str| row.get(name).cloned().unwrap_or(Json::Null);
        let meta = get("meta");
        let way_in = full(row.get("password_hash"))
            || full(meta.get("services"))
            || full(meta.get("tailscale"));
        if get("kind").as_str() != Some("user") || !way_in {
            continue;
        }
        let person = FIELDS.map(|name| {
            let value = match name {
                "os_targets" if !full(row.get(name)) => Json::Str("none".into()),
                "password_hash" if !full(row.get(name)) => Json::Null,
                "is_admin" | "enabled" => Json::Bool(get(name) == Json::Bool(true)),
                _ => get(name),
            };
            (name.to_owned(), value)
        });
        let name = get("name");
        let name = name.as_str().ok_or("a person without a name")?;
        found.insert(name.into(), person.into());
    }
    Ok(found)
}

/// Everyone the machines agree about or `take` decides, and what is still open.
fn compare(
    machines: &[(String, People)],
    take: &BTreeMap<String, String>,
) -> (Vec<(String, Person)>, Vec<String>) {
    let (mut chosen, mut questions) = (Vec::new(), Vec::new());
    let names: BTreeSet<_> = machines.iter().flat_map(|(_, who)| who.keys()).collect();
    for name in names {
        let versions: Vec<(&str, &Person)> = machines
            .iter()
            .filter_map(|(machine, who)| Some((machine.as_str(), who.get(name)?)))
            .collect();
        let on: Vec<_> = versions.iter().map(|version| version.0).collect();
        let on = on.join(", ");
        match take.get(name).map(String::as_str) {
            Some("nobody") => continue,
            Some(machine) => {
                match versions.iter().find(|version| version.0 == machine) {
                    Some((_, person)) => chosen.push((name.clone(), (*person).clone())),
                    None => questions.push(format!("{name}: not on {machine}, only on {on}")),
                }
                continue;
            }
            None => {}
        }
        let differ = FIELDS.iter().filter(|wanted| {
            let mut texts = versions
                .iter()
                .map(|(_, person)| field(person, wanted).dumps(true, true));
            let first = texts.next();
            texts.any(|text| Some(text) != first)
        });
        let shown: Vec<String> = differ
            .map(|wanted| {
                let each = versions.iter().map(|(machine, person)| {
                    let value = field(person, wanted);
                    // Never the password itself, not even its stored form.
                    let value = match (*wanted, value) {
                        ("password_hash", Json::Null) => "none".into(),
                        ("password_hash", _) => "set".into(),
                        (_, Json::Str(text)) => text.clone(),
                        _ => value.dumps(false, false),
                    };
                    format!("{machine}: {value}")
                });
                format!("{wanted} ({})", each.collect::<Vec<_>>().join(", "))
            })
            .collect();
        if !shown.is_empty() {
            questions.push(format!("{name}: different on {on}: {}", shown.join("; ")));
        } else if versions.len() < machines.len() {
            questions.push(format!(
                "{name}: only on {on}, and would get access on the other machines too"
            ));
        } else {
            chosen.push((name.clone(), versions[0].1.clone()));
        }
    }
    let mut numbers: Vec<(&Json, Vec<&str>)> = Vec::new();
    for (name, person) in &chosen {
        let uid = field(person, "uid");
        match numbers.iter_mut().find(|row| row.0 == uid) {
            _ if *uid == Json::Null => {}
            Some(row) => row.1.push(name),
            None => numbers.push((uid, vec![name])),
        }
    }
    for (uid, names) in numbers.iter().filter(|row| row.1.len() > 1) {
        questions.push(format!(
            "{} have the same user number {}, so each could open the other's files",
            names.join(" and "),
            uid.dumps(false, false)
        ));
    }
    let owner = |person: &Person| {
        let yes = |name| *field(person, name) == Json::Bool(true);
        *field(person, "uid") == OWNER
            && yes("enabled")
            && yes("is_admin")
            && *field(person, "password_hash") != Json::Null
    };
    if !chosen.iter().any(|(_, person)| owner(person)) {
        questions.push(format!(
            "the owner (user number {}) would not be an administrator with a password any more",
            OWNER.dumps(false, false)
        ));
    }
    (chosen, questions)
}

/// One transaction that only adds. A name that is already there stops it, and nothing is changed.
fn sql(chosen: Vec<(String, Person)>) -> String {
    let rows = chosen.into_iter().map(|(name, person)| {
        let mut row = vec![("name".to_owned(), Json::Str(name))];
        row.extend(person);
        Json::Dict(row)
    });
    let rows = Json::List(rows.collect())
        .dumps(false, true)
        .replace('\'', "''");
    let columns = format!("name, {}", FIELDS.join(", "));
    format!("BEGIN;\nSET LOCAL standard_conforming_strings = on;\nINSERT INTO account ({columns})\nSELECT {columns} FROM jsonb_populate_recordset(NULL::account, '{rows}');\nCOMMIT;\n")
}

fn merge(args: &[String]) -> Outcome<Option<String>> {
    let (mut machines, mut take) = (Vec::new(), BTreeMap::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let taken = match arg.strip_prefix("--take") {
            Some("") => Some(args.next().ok_or("--take needs person=machine")?.as_str()),
            Some(rest) => rest.strip_prefix('='),
            None => None,
        };
        if let Some(taken) = taken {
            let (person, machine) = taken.split_once('=').ok_or("--take needs person=machine")?;
            take.insert(person.to_owned(), machine.to_owned());
            continue;
        }
        let (machine, path) = match arg.split_once('=') {
            Some(found) if !arg.starts_with('-') => found,
            _ => return Err(format!("{arg}: not machine=file").into()),
        };
        let text = fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
        let rows = match Json::parse_exact(&text)? {
            Json::Null => Vec::new(),
            Json::List(rows) => rows,
            _ => return Err(format!("{path}: not a list of accounts").into()),
        };
        let who = people(&rows)?;
        let (count, other) = (who.len(), rows.len() - who.len());
        eprintln!("{machine}: {count} people, {other} names of programs and data");
        machines.push((machine.to_owned(), who));
    }
    if machines.is_empty() {
        return Err("name at least one machine=file".into());
    }
    let (chosen, questions) = compare(&machines, &take);
    for question in &questions {
        eprintln!("DECIDE  {question}");
    }
    if !questions.is_empty() {
        return Ok(None);
    }
    let names: Vec<_> = chosen.iter().map(|row| row.0.as_str()).collect();
    eprintln!("In the new login database: {}", names.join(", "));
    Ok(Some(sql(chosen)))
}

fn main(args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{HELP}");
        return 0;
    }
    match merge(args) {
        Ok(Some(sql)) => {
            print!("{sql}");
            0
        }
        Ok(None) => 1,
        Err(error) => {
            eprintln!("mios-people-merge.py: error: {error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(rows: &str) -> People {
        let Json::List(rows) = Json::parse(rows).unwrap() else {
            panic!("a list")
        };
        people(&rows).unwrap()
    }

    #[test]
    fn people_are_joined_only_when_nothing_is_open() {
        let owner = r#"{"id":1,"name":"mios","kind":"user","uid":1000,"is_admin":true,"enabled":true,"password_hash":"$6$own'er"}"#;
        let anna = |shell: &str, uid: i64| {
            format!(
                r#"{{"id":{uid},"name":"anna","kind":"user","uid":{uid},"enabled":true,"password_hash":"$6$an","shell":"{shell}"}}"#
            )
        };
        let list = |rows: &[&str]| machine(&format!("[{}]", rows.join(",")));
        let bot = r#"{"name":"bot","kind":"service","password_hash":"x"},{"name":"locked","kind":"user","password_hash":""}"#;
        let two = |one: People, two: People| vec![("b550".to_owned(), one), ("x570".into(), two)];
        let ask = |machines: &[(String, People)], take: &[(&str, &str)]| {
            let take = take.iter().map(|(p, m)| (p.to_string(), m.to_string()));
            compare(machines, &take.collect())
        };

        let same = two(
            list(&[owner, &anna("/bin/sh", 1001), bot]),
            list(&[&anna("/bin/sh", 1001), owner]),
        );
        let (chosen, questions) = ask(&same, &[]);
        assert_eq!(questions, [""; 0]);
        let text = sql(chosen);
        assert!(
            text.starts_with(
                "BEGIN;\nSET LOCAL standard_conforming_strings = on;\nINSERT INTO account (name, kind,"
            ),
            "{text}"
        );
        assert!(text.contains(r#""password_hash": "$6$own''er""#), "{text}");
        assert!(!text.contains("bot") && !text.contains("locked") && !text.contains("\"id\""));

        let apart = two(
            list(&[owner, &anna("/bin/sh", 1001)]),
            list(&[owner, &anna("/bin/zsh", 1001)]),
        );
        let (_, questions) = ask(&apart, &[]);
        assert_eq!(
            questions,
            ["anna: different on b550, x570: shell (b550: /bin/sh, x570: /bin/zsh)"]
        );
        let (chosen, questions) = ask(&apart, &[("anna", "x570")]);
        assert_eq!((chosen.len(), questions.len()), (2, 0));
        assert_eq!(field(&chosen[0].1, "shell"), &Json::Str("/bin/zsh".into()));
        assert_eq!(ask(&apart, &[("anna", "nobody")]).0.len(), 1);
        assert_eq!(
            ask(&apart, &[("anna", "ps5")]).1,
            ["anna: not on ps5, only on b550, x570"]
        );

        let one = two(list(&[owner, &anna("/bin/sh", 1000)]), list(&[owner]));
        assert_eq!(
            ask(&one, &[]).1,
            ["anna: only on b550, and would get access on the other machines too"]
        );
        assert_eq!(
            ask(&one, &[("anna", "b550")]).1,
            ["anna and mios have the same user number 1000, so each could open the other's files"]
        );
        let (_, questions) = ask(&one, &[("anna", "b550"), ("mios", "nobody")]);
        assert_eq!(questions, ["the owner (user number 1000) would not be an administrator with a password any more"]);

        let secret = two(
            list(&[owner]),
            list(&[&owner
                .replace("own'er", "other")
                .replace("true,\"p", "false,\"p")]),
        );
        let question = ask(&secret, &[]).1.join("\n");
        assert!(
            question.contains(
                "password_hash (b550: set, x570: set); enabled (b550: true, x570: false)"
            ),
            "{question}"
        );
        assert!(!question.contains("$6$"), "{question}");
    }
}
