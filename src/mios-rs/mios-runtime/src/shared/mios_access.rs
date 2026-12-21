// AI-hint: Reads the people in PostgreSQL and what each may reach, and keeps a signed copy for the network rules, image builds and while PostgreSQL is down.
// AI-related: usr/libexec/mios/mios-account-sync, usr/libexec/mios/mios-tailscale-sync, usr/libexec/mios/mios-ai-firstboot, account (pgvector table)
use crate::support::{at, run, Json, Outcome};
use regex::Regex;
use std::{
    collections::BTreeSet, fs, io::Write, os::unix::fs::PermissionsExt, path::Path, sync::LazyLock,
    time::Duration,
};

const DOC: &str = r#"The people in PostgreSQL and what each of them may reach. Nobody else has access.

A person is an enabled row of the `account` table with a password, a service or a Tailscale login, or one that
mios-people made from a [users.<name>] entry of mios.toml (meta.source "mios.toml"; a person without a password yet):
  os_targets  'both' or 'linux' gives a Linux login, 'none' gives none
  groups      extra Linux groups, only the ones [accounts].groups allows
  meta        {"services": ["open-webui"], "tailscale": "anna@example.com"}: the names under
              [tailscale.services] this person may reach, and the login they have on the tailnet

`mios_access.py image` prints the list for an image that is being built."#;

pub const TOOLS: &[crate::Tool] = &[("mios_access.py", main)];

/// The owner's login on every machine; smaller numbers are system accounts.
pub const OWNER_UID: i64 = 1000;
/// The list an image carries for the first start of a new machine.
pub const IMAGE_LIST: &str = "/usr/share/mios/access/people.json";
/// `meta.source` of a row mios-people made.
const DECLARED: &str = "mios.toml";
const FOLDER: &str = "/var/lib/mios/access";
const LIMIT: Duration = Duration::from_secs(15);
const SQL: &str =
    "SELECT coalesce(jsonb_agg(to_jsonb(a) - 'id' - 'created_at' ORDER BY a.name), '[]') \
                   FROM account a WHERE a.kind = 'user' AND a.enabled";

/// A pattern that did not compile matches nothing, so it gives no access.
type Pattern = LazyLock<Option<Regex>>;
static NAME: Pattern = LazyLock::new(|| Regex::new(r"^[a-z_][a-z0-9_-]{0,30}$").ok());
// A hash; a line break would change other logins too.
static PASSWORD: Pattern = LazyLock::new(|| Regex::new(r"^\$[0-9a-z]+\$[A-Za-z0-9./$=,+-]+$").ok());
static TAILSCALE: Pattern =
    LazyLock::new(|| Regex::new(r#"^[^\s\x1c-\x1f@"]+@[A-Za-z0-9.-]+$"#).ok());
static NOT_DISPLAY: Pattern = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_ .'-]").ok());

fn fits(pattern: &Pattern, text: &str) -> bool {
    pattern.as_ref().is_some_and(|p| p.is_match(text))
}

/// Whether `text` can be a login name.
pub fn is_name(text: &str) -> bool {
    fits(&NAME, text)
}

/// Whether `text` is a password hash that is safe to hand to chpasswd.
pub fn is_password(text: &str) -> bool {
    fits(&PASSWORD, text)
}

/// The program that asks PostgreSQL.
pub fn pg_query() -> String {
    std::env::var("MIOS_PG_QUERY_BIN").unwrap_or_else(|_| "/usr/libexec/mios/mios-pg-query".into())
}

/// What a person's row says, reduced to values that cannot do anything else.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Person {
    pub name: String,
    /// 0 while PostgreSQL has no user number for this person.
    pub uid: i64,
    pub display: String,
    pub linux: bool,
    pub admin: bool,
    pub groups: BTreeSet<String>,
    pub services: BTreeSet<String>,
    pub tailscale: String,
    pub password: String,
}

fn truthy(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null) => false,
        Some(Json::Bool(value)) => *value,
        Some(Json::Int(value)) => *value != 0,
        Some(Json::Float(value)) => *value != 0.0,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(Json::Dict(rows)) => !rows.is_empty(),
    }
}

fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

/// The column takes any JSON; anything but an object has no such key, so one wrong row stops nobody else's.
fn meta<'a>(row: &'a Json, key: &str) -> Option<&'a Json> {
    row.get("meta")?.get(key)
}

fn uid(row: &Json) -> i64 {
    match row.get("uid") {
        Some(Json::Int(uid)) => *uid,
        _ => 0,
    }
}

fn rows_of(bytes: &[u8]) -> Option<Vec<Json>> {
    match Json::parse(std::str::from_utf8(bytes).ok()?).ok()? {
        Json::List(rows) if rows.iter().all(|row| matches!(row, Json::Dict(_))) => Some(rows),
        _ => None,
    }
}

/// The rows of the people, or None while PostgreSQL does not answer or does not know the owner
/// yet: a database that is being set up must not take anyone's access away.
pub fn from_database() -> Option<Vec<Json>> {
    ask(&pg_query())
}

fn ask(program: &str) -> Option<Vec<Json>> {
    let done = run(&[program, SQL], None, Some(LIMIT)).ok()?;
    if done.timed_out || done.code != 0 {
        return None;
    }
    let mut rows = rows_of(&done.stdout)?;
    if !rows.iter().any(|row| uid(row) == OWNER_UID) {
        return None;
    }
    rows.retain(|row| {
        truthy(row.get("password_hash"))
            || truthy(meta(row, "services"))
            || truthy(meta(row, "tailscale"))
            || meta(row, "source").and_then(Json::as_str) == Some(DECLARED)
    });
    Some(rows)
}

/// What `ssh-keygen` printed; its own complaint is the error.
fn ssh_keygen(args: &[&str], input: Option<&[u8]>) -> Outcome<Vec<u8>> {
    let done = run(&[&["ssh-keygen"], args].concat(), input, Some(LIMIT))
        .map_err(|e| format!("ssh-keygen: {e}"))?;
    if done.timed_out {
        return Err(format!("ssh-keygen: no end after {} seconds", LIMIT.as_secs()).into());
    }
    if done.code != 0 {
        let said = String::from_utf8_lossy(&done.stderr);
        return Err(format!("ssh-keygen: exit status {}: {}", done.code, said.trim()).into());
    }
    Ok(done.stdout)
}

fn path(folder: &Path, name: &str) -> String {
    folder.join(name).to_string_lossy().into_owned()
}

/// The rows of the signed copy, or None when there is none or its signature does not fit.
pub fn load() -> Option<Vec<Json>> {
    load_from(Path::new(FOLDER))
}

fn load_from(folder: &Path) -> Option<Vec<Json>> {
    let bytes = fs::read(folder.join("people.json")).ok()?;
    let (signers, signature) = (path(folder, "signers"), path(folder, "people.json.sig"));
    #[rustfmt::skip]
    let verify = ["-Y", "verify", "-f", &signers, "-I", "mios", "-s", &signature, "-n", "mios-access"];
    ssh_keygen(&verify, Some(&bytes)).ok()?;
    rows_of(&bytes)
}

/// Keeps a signed copy of the rows, without the passwords.
pub fn save(rows: &[Json]) -> Outcome<()> {
    save_to(Path::new(FOLDER), rows)
}

fn save_to(folder: &Path, rows: &[Json]) -> Outcome<()> {
    let mut rows = rows.to_vec();
    for row in &mut rows {
        if let Json::Dict(fields) = row {
            fields.retain(|field| field.0 != "password_hash");
        }
    }
    let text = |rows| Json::List(rows).pretty(1, true, true) + "\n";
    let wanted = text(rows);
    if load_from(folder).map(text).as_ref() == Some(&wanted) {
        return Ok(());
    }
    fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let (key, public) = (path(folder, "key"), path(folder, "key.pub"));
    if !Path::new(&key).exists() {
        let create = ["-q", "-t", "ed25519", "-N", "", "-C", "", "-f", &key];
        ssh_keygen(&create, None)?;
    }
    let public = fs::read_to_string(&public).map_err(|e| format!("{public}: {e}"))?;
    replace(folder, "signers", format!("mios {public}").as_bytes())?;
    let sign = ["-Y", "sign", "-f", &key, "-n", "mios-access"];
    let signature = ssh_keygen(&sign, Some(wanted.as_bytes()))?;
    replace(folder, "people.json.sig", &signature)?;
    replace(folder, "people.json", wanted.as_bytes())
}

/// Replaces a file of the copy in one step, durable before it has its name.
fn replace(folder: &Path, name: &str, bytes: &[u8]) -> Outcome<()> {
    let write = || -> std::io::Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(".mios-write.")
            .suffix(".tmp")
            .tempfile_in(folder)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
        file.persist(folder.join(name))?;
        fs::File::open(folder)?.sync_all()
    };
    write().map_err(|e| format!("{}: {e}", path(folder, name)).into())
}

/// What the rows say; a row whose name cannot be a login is left out.
pub fn people(rows: &[Json]) -> Vec<Person> {
    let fitting = |pattern: &Pattern, value: Option<&Json>| {
        value
            .and_then(Json::as_str)
            .filter(|text| fits(pattern, text))
            .unwrap_or_default()
            .to_owned()
    };
    rows.iter()
        .filter(|row| is_name(text(row, "name")))
        .map(|row| Person {
            name: text(row, "name").to_owned(),
            uid: uid(row),
            display: NOT_DISPLAY.as_ref().map_or_else(String::new, |other| {
                other.replace_all(text(row, "display"), "").into_owned()
            }),
            linux: matches!(text(row, "os_targets"), "both" | "linux"),
            admin: row.get("is_admin") == Some(&Json::Bool(true)),
            groups: text(row, "groups")
                .split(',')
                .map(str::trim)
                .chain(truthy(row.get("is_admin")).then_some("wheel"))
                .filter(|group| is_name(group))
                .map(str::to_owned)
                .collect(),
            services: match meta(row, "services") {
                Some(Json::List(names)) => names
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_owned)
                    .collect(),
                _ => BTreeSet::new(),
            },
            tailscale: fitting(&TAILSCALE, meta(row, "tailscale")),
            password: fitting(&PASSWORD, row.get("password_hash")),
        })
        .collect()
}

/// The list an image carries for the first start of a new machine. An image can be published, so
/// it stays empty until the owner adds "image" to [accounts].apply in the vendor or host tier.
pub fn image_list() -> Outcome<String> {
    image_list_of(load(), || Ok(mios_resolver::resolve_below_user(None)?))
}

fn image_list_of(
    rows: Option<Vec<Json>>,
    config: impl FnOnce() -> Outcome<toml::Value>,
) -> Outcome<String> {
    let mut others = rows.unwrap_or_default();
    others.retain(|row| uid(row) > OWNER_UID);
    if others.is_empty() {
        return Ok(String::new());
    }
    let config = config()?;
    let accounts = at(&config, "accounts").ok_or("mios.toml has no [accounts]")?;
    let apply = accounts.get("apply").and_then(toml::Value::as_array);
    if apply.is_some_and(|names| names.iter().any(|name| name.as_str() == Some("image"))) {
        return Ok(Json::List(others).dumps(false, true));
    }
    let names: Vec<_> = others.iter().map(|row| text(row, "name")).collect();
    let _ = writeln!(
        std::io::stderr(),
        "[accounts].apply does not name \"image\": the image would also carry {}",
        names.join(", ")
    );
    Ok(String::new())
}

fn main(args: &[String]) -> i32 {
    if args != ["image"] {
        let _ = writeln!(std::io::stderr(), "{DOC}");
        return 1;
    }
    let mut out = std::io::stdout();
    // Flushed here: the list has no line end, and an error at exit would go unseen.
    let done = image_list().and_then(|list| {
        out.write_all(list.as_bytes())?;
        Ok(out.flush()?)
    });
    match done {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "mios_access: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROWS: &str = r#"[
      {"name":"user","uid":1000,"os_targets":"both","groups":"","password_hash":"$6$db$x","enabled":true,"meta":["x"]},
      {"name":"mios-cli-1","uid":1002,"os_targets":"both","meta":{}},
      {"uid":2001,"name":"anna","meta":{"tailscale":"anna@example.com","services":["open-webui","portal"]},
       "display":"Ann\u00e1 \u0928\u093f \u00b2 <x>:O'N-1._\n","groups":" video ,docker,-bad,","is_admin":true,
       "os_targets":"linux","password_hash":"$y$j9T$ab/c.$d=,+-"},
      {"uid":null,"name":"bob","meta":{"source":"mios.toml"},"os_targets":"none","password_hash":null},
      {"uid":2003,"name":"eve","meta":{"services":"x","tailscale":"a@b\", \"*"},
       "password_hash":"$6$salt$x\nuser:$6$s$evil"},
      {"uid":2004,"name":"a:b","password_hash":"$6$a$b"}]"#;

    // What json.dumps gave for the signed copy's people above the owner.
    const IMAGE: &str = r#"[{"display": "Ann\u00e1 \u0928\u093f \u00b2 <x>:O'N-1._\n", "groups": " video ,docker,-bad,", "is_admin": true, "meta": {"services": ["open-webui", "portal"], "tailscale": "anna@example.com"}, "name": "anna", "os_targets": "linux", "uid": 2001}, {"meta": {"services": "x", "tailscale": "a@b\", \"*"}, "name": "eve", "uid": 2003}, {"name": "a:b", "uid": 2004}]"#;

    /// The rows a stand-in for the PostgreSQL client gives: it prints `answer` and exits with `code`.
    fn database(answer: &[u8], code: i32) -> Option<Vec<Json>> {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("answer"), answer).unwrap();
        let (source, program) = (folder.path().join("source"), folder.path().join("query"));
        let script = format!("#!/bin/sh\ncat \"${{0%/*}}/answer\"\nexit {code}\n");
        fs::write(&source, script).unwrap();
        // Another process writes the program: a file this one holds open for writing, even through a
        // test forking next to it, cannot be executed.
        let (source, program) = (source.to_str().unwrap(), program.to_str().unwrap());
        run(&["install", "-m", "755", source, program], None, None).unwrap();
        ask(program)
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn rows_become_harmless_people() {
        let rows = rows_of(ROWS.as_bytes()).unwrap();
        let found = people(&rows);
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["user", "mios-cli-1", "anna", "bob", "eve"]);
        assert_eq!(
            found[2],
            Person {
                name: "anna".into(),
                uid: 2001,
                display: "Anná न ² xO'N-1._".into(),
                linux: true,
                admin: true,
                groups: set(&["docker", "video", "wheel"]),
                services: set(&["open-webui", "portal"]),
                tailscale: "anna@example.com".into(),
                password: "$y$j9T$ab/c.$d=,+-".into(),
            }
        );
        assert_eq!((found[3].uid, found[3].linux), (0, false));
        let eve = Person {
            name: "eve".into(),
            uid: 2003,
            ..Person::default()
        };
        assert_eq!(found[4], eve);
    }

    #[test]
    fn the_database_has_to_answer_and_know_the_owner() {
        let rows = database(ROWS.as_bytes(), 0).unwrap();
        let names: Vec<_> = rows.iter().map(|row| text(row, "name")).collect();
        assert_eq!(names, ["user", "anna", "bob", "eve", "a:b"]);
        assert_eq!(database(ROWS.as_bytes(), 1), None);
        for answer in [
            &b"[]"[..],
            b"nope",
            b"\xff",
            br#"[{"uid":2001,"password_hash":"x"}]"#,
        ] {
            assert_eq!(database(answer, 0), None);
        }
        assert_eq!(ask("/nonexistent"), None);
    }

    #[test]
    fn a_signed_copy_holds_no_password_and_no_change() {
        let folder = tempfile::tempdir().unwrap();
        let folder = &folder.path().join("access");
        assert_eq!(load_from(folder), None);
        let rows = database(ROWS.as_bytes(), 0).unwrap();
        save_to(folder, &rows).unwrap();
        let mode = |name| {
            fs::metadata(folder.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(
            ["key", "people.json", "people.json.sig", "signers"].map(mode),
            [0o600, 0o644, 0o644, 0o644]
        );
        let kept = fs::read_to_string(folder.join("people.json")).unwrap();
        assert!(kept.starts_with(
            "[\n {\n  \"enabled\": true,\n  \"groups\": \"\",\n  \"meta\": [\n   \"x\"\n  ],"
        ));
        assert!(kept.ends_with(" {\n  \"name\": \"a:b\",\n  \"uid\": 2004\n }\n]\n"));
        assert!(!kept.contains("$6$") && !kept.contains("password_hash"));

        let written = fs::metadata(folder.join("people.json")).unwrap().modified();
        save_to(folder, &rows).unwrap();
        let again = fs::metadata(folder.join("people.json")).unwrap().modified();
        assert_eq!(written.unwrap(), again.unwrap());

        fs::write(folder.join("people.json"), kept.replace("anna", "mona")).unwrap();
        assert_eq!(load_from(folder), None);
        save_to(folder, &rows).unwrap();
        assert_eq!(load_from(folder).map(|rows| rows.len()), Some(5));

        fs::write(folder.join("people.json"), "[]").unwrap();
        fs::write(folder.join("key"), "junk").unwrap();
        let refused = save_to(folder, &rows).unwrap_err().to_string();
        assert!(refused.starts_with("ssh-keygen: exit status 255: "));
        assert_eq!(
            fs::read_to_string(folder.join("people.json")).unwrap(),
            "[]",
            "a list that could not be signed was written"
        );
    }

    #[test]
    fn an_image_carries_people_only_when_the_owner_says_so() {
        let folder = tempfile::tempdir().unwrap();
        let with =
            |text: &str| image_list_of(load_from(folder.path()), || Ok(toml::from_str(text)?));
        assert_eq!(with("bad = = ").unwrap(), "", "nobody to carry");
        save_to(folder.path(), &database(ROWS.as_bytes(), 0).unwrap()).unwrap();
        assert_eq!(with("[accounts]\napply = []").unwrap(), "");
        let others = "[accounts]\napply = [\"logins\", \"userdb\"]";
        assert_eq!(with(others).unwrap(), "");
        assert_eq!(with("[accounts]").unwrap(), "");
        assert_eq!(with("[accounts]\napply = [\"image\"]").unwrap(), IMAGE);
        assert!(with("[x]\na = 1").is_err());
        assert!(with("bad = = ").is_err());
    }
}
