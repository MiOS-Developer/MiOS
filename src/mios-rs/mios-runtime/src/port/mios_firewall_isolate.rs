// AI-hint: mios-first-password: a person mios.toml declares types their own first password, once, at the owner's unlocked desktop; only its hash reaches the login database.
// AI-related: usr/libexec/mios/mios-first-password, usr/lib/mios/mios_people.py, usr/libexec/mios/mios-account-sync, usr/share/mios/mios.toml [accounts.people]
use crate::{
    shared::{mios_credentials, mios_people},
    support::{at, quiet_pipe, run, standard_flags, Json},
};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-first-password", main)];

const DOC: &str = r#"A person's first password, set by the person.

  sudo mios-first-password <name>

The owner runs it in a terminal of their own desktop on this machine, unlocked and not over the network: that is the
approval (a second factor on the owner's other screens replaces it once that is part of MiOS). Then the person types
their password twice. Nothing is shown on the screen, and the password is never written down, logged or put in an
argument: only its hash reaches the login database, where nobody can read it but root. MiOS keeps nothing else.

It works once per person: only for someone mios.toml declares ([users.<name>]), whom the login database has switched on
and who has no password yet. mios-account-sync then gives the person's Linux login that password, and the Portal takes
it once [accounts].apply names "portal". A later change of a password is the person's own, with the old one."#;

const SQL_STATE: &str = "SELECT coalesce(jsonb_agg(jsonb_build_object('enabled', enabled, 'first', password_hash IS NULL)), '[]') \
     FROM account WHERE name = $1::text AND kind = 'user' AND coalesce(uid, 0) <> 1000";
const SQL_SAVE: &str = "UPDATE account SET password_hash = $1::text WHERE name = $2::text AND kind = 'user' AND enabled \
     AND password_hash IS NULL AND coalesce(uid, 0) <> 1000 RETURNING name";

fn check(fits: bool, why: impl Into<String>) -> Result<(), String> {
    fits.then_some(()).ok_or_else(|| why.into())
}

/// Err when this is not the owner's own unlocked desktop on this machine. `loginuid` is the account that
/// logged in (sudo keeps it), `session` the KEY=value lines logind has about that login.
fn owner_session(loginuid: &str, session: &str) -> Result<(), String> {
    let owner = mios_people::OWNER_UID.to_string();
    check(
        loginuid == owner,
        "only the owner may open a first password, from their own login",
    )?;
    let is = |key: &str, wanted: &[&str]| {
        let mut rows = session.lines().filter_map(|line| line.split_once('='));
        rows.any(|row| row.0 == key && wanted.contains(&row.1))
    };
    let desktop = is("Uid", &[&owner])
        && is("Remote", &["no"])
        && is("Active", &["yes"])
        && is("LockedHint", &["no"])
        && is("Class", &["user"])
        && is("Type", &["wayland", "x11"]);
    check(
        desktop,
        "only from the owner's own desktop at this machine, unlocked and in front (not over the network)",
    )
}

/// Err when the password would not be typed: a pipe would do for reading, so it is refused here.
fn at_a_terminal(input: &impl IsTerminal, output: &impl IsTerminal) -> Result<(), String> {
    check(
        input.is_terminal() && output.is_terminal(),
        "only typed at a terminal: a password from a pipe or a file is one someone else wrote down",
    )
}

fn logind_session(id: &str) -> String {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    let wanted = "--property=Uid,Remote,Active,LockedHint,Type,Class";
    let ask = ["loginctl", "show-session", id, wanted];
    match run(&ask, None, Some(Duration::from_secs(10))) {
        Ok(done) if done.code == 0 => String::from_utf8_lossy(&done.stdout).into_owned(),
        _ => String::new(),
    }
}

/// Err when `name` cannot get a first password here. `state` asks the login database.
fn may_set(
    name: &str,
    data: &Value,
    machine: &str,
    state: impl FnOnce() -> Option<Json>,
) -> Result<(), String> {
    let (people, refused) = mios_people::declared(data, &mios_people::settings(data)?);
    if let Some(why) = refused.get(name) {
        return Err(format!("[users.{name}] is refused: {why}"));
    }
    let (here, _) = mios_people::for_machine(people.iter().filter(|p| p.enabled), machine);
    check(
        here.iter().any(|person| person.name == name),
        format!("{name} is no person of this machine in mios.toml ([users.{name}])"),
    )?;
    let Some(Json::List(rows)) = state() else {
        return Err("the login database does not answer".into());
    };
    let is = |key: &str| rows.first().and_then(|row| row.get(key)) == Some(&Json::Bool(true));
    check(
        is("enabled"),
        format!(
            "the login database has no switched-on {name} yet (mios-people adds them within a minute)"
        ),
    )?;
    check(
        is("first"),
        format!("{name} has a password already: only they can change it, with the old one"),
    )
}

/// Err when this password is refused; says nothing about the password itself.
fn acceptable(
    name: &str,
    first: &str,
    second: &str,
    min_length: i64,
    published: &BTreeSet<String>,
) -> Result<(), String> {
    check(first == second, "the two did not match")?;
    check(
        first.chars().count() as i64 >= min_length,
        format!("it must have at least {min_length} characters"),
    )?;
    check(
        !published.contains(first) && first.to_lowercase() != name.to_lowercase(),
        "it is a published password or the name itself",
    )
}

/// What mios-pg-query answers, None when it fails. The values travel on stdin, never in the process list.
fn query(sql: &str, params: &[&str]) -> Option<String> {
    let params = params.iter().map(|value| Json::Str((*value).into()));
    let input = Json::Dict(vec![
        ("sql".into(), Json::Str(sql.into())),
        ("params".into(), Json::List(params.collect())),
    ]);
    let done = mios_people::Database::own()
        .query(
            &["--exec-json"],
            Some(input.dumps(false, true).as_bytes()),
            Duration::from_secs(15),
        )
        .ok()?;
    (done.code == 0)
        .then(|| String::from_utf8(done.stdout).ok())
        .flatten()
}

/// Writes the hash once: false when the person has a password by now, or the database did not take it.
fn save(name: &str, hashed: &str, query: impl FnOnce(&str, &[&str]) -> Option<String>) -> bool {
    query(SQL_SAVE, &[hashed, name]).is_some_and(|saved| saved.trim() == name)
}

/// One line from `tty`; Err when `stop` has a signal waiting first.
fn read_line(mut tty: &File, stop: &OwnedFd) -> io::Result<String> {
    let (mut line, mut chunk) = (Vec::new(), [0; 4096]);
    while line.last() != Some(&b'\n') {
        let mut ready = [tty.as_raw_fd(), stop.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `ready` is a live array of two entries.
        if unsafe { libc::poll(ready.as_mut_ptr(), 2, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready[1].revents != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match tty.read(&mut chunk)? {
            0 if line.is_empty() => return Err(io::ErrorKind::UnexpectedEof.into()),
            0 => break,
            size => line.extend_from_slice(&chunk[..size]),
        }
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| io::Error::other("it is not UTF-8 text"))
}

/// One line typed at `tty` without showing it. A signal that ends the program waits until the terminal has
/// its echo back.
fn ask(mut tty: &File, prompt: &str) -> io::Result<String> {
    let fd = tty.as_raw_fd();
    let done = |code: libc::c_int| match code {
        -1 => Err(io::Error::last_os_error()),
        code => Ok(code),
    };
    // SAFETY: all-zero is a valid termios and signal set, every pointer is to a live local, and the new
    // descriptor is owned once.
    let (shown, before, stop) = unsafe {
        let mut shown: libc::termios = std::mem::zeroed();
        done(libc::tcgetattr(fd, &mut shown))?;
        let (mut held, mut before): (libc::sigset_t, libc::sigset_t) = std::mem::zeroed();
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGQUIT] {
            libc::sigaddset(&mut held, signal);
        }
        let stop = OwnedFd::from_raw_fd(done(libc::signalfd(-1, &held, libc::SFD_CLOEXEC))?);
        libc::pthread_sigmask(libc::SIG_BLOCK, &held, &mut before);
        (shown, before, stop)
    };
    // SAFETY: `fd` is open and `mode` was filled by tcgetattr.
    let set = |mode: &libc::termios| done(unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, mode) });
    let mut hidden = shown;
    hidden.c_lflag &= !libc::ECHO;
    let typed = set(&hidden)
        .and_then(|_| tty.write_all(prompt.as_bytes()))
        .and_then(|()| read_line(tty, &stop));
    let restored = set(&shown);
    // SAFETY: puts back the mask read above; a signal that waited is delivered here.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut()) };
    restored.and_then(|_| tty.write_all(b"\n")).and(typed)
}

fn min_length(data: &Value) -> Result<i64, String> {
    let key = "accounts.people.first_password_min_length";
    let length = match at(data, key) {
        None => Some(0),
        Some(Value::Integer(length)) => Some(*length),
        Some(Value::String(text)) if text.is_empty() => Some(0),
        Some(Value::String(text)) => text.trim().parse().ok(),
        Some(_) => None,
    }
    // Below one, an empty password would do.
    .filter(|length| *length >= 0);
    match length {
        None => Err(format!(
            "{key} in mios.toml must be a whole number, 0 or more"
        )),
        Some(0) => Ok(12),
        Some(length) => Ok(length),
    }
}

/// Err for a layer that is there but is no regular file. The resolver leaves such a one out, and what it was
/// meant to say (a person switched off) would be lost without a word.
fn every_layer_is_a_file(files: [&Path; 2], dropins: [&Path; 2]) -> Result<(), String> {
    let mut layers = files.map(Path::to_path_buf).to_vec();
    for dir in dropins {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) if !dir.is_dir() => continue,
            Err(e) => return Err(format!("{}: unreadable ({e})", dir.display())),
        };
        for entry in entries {
            let name = entry
                .map_err(|e| format!("{}: unreadable ({e})", dir.display()))?
                .file_name();
            let text = name.to_string_lossy();
            if text.ends_with(".toml") && !text.starts_with('.') {
                layers.push(dir.join(&name));
            }
        }
    }
    let wrong = |path: &&PathBuf| path.symlink_metadata().is_ok() && !path.is_file();
    match layers.iter().find(wrong) {
        Some(path) => Err(format!("{}: not a regular file", path.display())),
        None => Ok(()),
    }
}

/// The vendor and host tiers: only root decides who is a person.
fn vendor_and_host() -> Result<Value, String> {
    let (vendor, vendor_d, host, host_d, ..) = mios_resolver::layers::resolve_tier_dirs(None);
    every_layer_is_a_file([&vendor, &host], [&vendor_d, &host_d])?;
    mios_resolver::resolve_below_user(None).map_err(|e| e.to_string())
}

/// Ok(false) when three tries gave no password MiOS takes.
fn first_password(name: &str) -> Result<bool, String> {
    // SAFETY: geteuid has no preconditions.
    check(
        unsafe { libc::geteuid() } == 0,
        "mios-first-password writes the login database: run it with sudo, from your own desktop",
    )?;
    at_a_terminal(&io::stdin(), &io::stdout())?;
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    let session = logind_session(read("/proc/self/sessionid").trim());
    owner_session(read("/proc/self/loginuid").trim(), &session)?;

    let data = vendor_and_host()?;
    may_set(name, &data, &mios_people::this_machine(), || {
        Json::parse(&query(SQL_STATE, &[name])?).ok()
    })?;
    let mut published = mios_credentials::published_defaults("portal");
    published.extend(mios_credentials::RETIRED_PASSWORDS.map(String::from));
    let min_length = min_length(&data)?;

    let mut out = io::stdout();
    let open = |path| File::options().read(true).write(true).open(path);
    // Without a controlling terminal, the one stdin was just seen to be.
    let tty = open("/dev/tty").or_else(|_| open("/proc/self/fd/0"));
    let tty = tty.map_err(|e| format!("The terminal does not open: {e}"))?;
    let _ = writeln!(
        out,
        "Hand the keyboard to {name}. Nothing they type is shown."
    );
    let chosen = choose(name, &tty, min_length, &published, |hashed| {
        save(name, hashed, query)
    })?;
    if chosen {
        let _ = writeln!(
            out,
            "{name} has their own password now. Their Linux login follows within a minute (mios-account-sync)."
        );
    }
    Ok(chosen)
}

/// Asks at `tty` until a password is taken and `save` has its hash; Ok(false) after three tries.
fn choose(
    name: &str,
    tty: &File,
    min_length: i64,
    published: &BTreeSet<String>,
    save: impl Fn(&str) -> bool,
) -> Result<bool, String> {
    let typed = |prompt: &str| ask(tty, prompt).map_err(|e| format!("No password was read: {e}"));
    for _ in 0..3 {
        let first = typed(&format!("{name}, your new password: "))?;
        let second = typed("Once more: ")?;
        if let Err(why) = acceptable(name, &first, &second, min_length, published) {
            let _ = writeln!(io::stdout(), "Not taken: {why}.");
            continue;
        }
        let hashed = mios_credentials::sha512_crypt(&first).map_err(|e| e.to_string())?;
        check(
            save(&hashed),
            format!("The login database did not take it (did {name} get a password meanwhile?)"),
        )?;
        return Ok(true);
    }
    Ok(false)
}

fn main(args: &[String]) -> i32 {
    let name = match args {
        [name] if !name.starts_with('-') => name,
        _ => {
            quiet_pipe();
            return standard_flags("mios-first-password", DOC, args).unwrap_or_else(|| {
                println!("{DOC}");
                if args == ["-h"] {
                    0
                } else {
                    2
                }
            });
        }
    };
    match first_password(name) {
        Ok(saved) => i32::from(!saved),
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_password_is_for_a_declared_person_at_the_owners_desktop() {
        const DESK: &str =
            "Uid=1000\nRemote=no\nActive=yes\nLockedHint=no\nType=wayland\nClass=user\n";
        for (from, to, fits) in [
            ("", "", true),
            ("wayland", "x11", true),
            ("Remote=no", "Remote=yes", false),
            ("wayland", "tty", false),
            ("LockedHint=no", "LockedHint=yes", false),
            ("Active=yes", "Active=no", false),
            ("Uid=1000", "Uid=2000", false),
            ("Class=user", "Class=greeter", false),
            ("Type=wayland\n", "", false),
            (DESK, "", false),
        ] {
            let answer = owner_session("1000", &DESK.replace(from, to));
            assert_eq!(answer.is_ok(), fits, "{from:?} -> {to:?}");
        }
        let other = DESK.replace("Uid=1000", "Uid=2000");
        for (loginuid, session) in [("4294967295", DESK), ("2000", other.as_str())] {
            let why = owner_session(loginuid, session).unwrap_err();
            assert!(why.starts_with("only the owner"), "{loginuid}: {why}");
        }
        assert_eq!(logind_session("1; true"), "");

        let data: Value = toml::from_str(
            r#"
            [identity]
            username = "user"
            [accounts.people]
            uids = [2000, 29999]
            targets = ["linux"]
            admin_groups = []
            admin_services = []
            reserved_prefixes = []
            [users.gaboo]
            uid = 2000
            [users.off]
            uid = 2001
            enabled = false
            [users.away]
            uid = 2002
            machines = ["other"]
            [users.wrong]
            uid = 5
            "#,
        )
        .unwrap();
        let ready = Some(r#"[{"first": true, "enabled": true}]"#);
        let absent = "the login database has no switched-on gaboo yet (mios-people adds them within a minute)";
        #[rustfmt::skip]
        let rows = [
            ("gaboo", ready, Ok(())),
            ("gaboo", None, Err("the login database does not answer")),
            ("gaboo", Some("[]"), Err(absent)),
            ("gaboo", Some(r#"[{"first": true, "enabled": false}]"#), Err(absent)),
            ("gaboo", Some(r#"[{"first": false, "enabled": true}]"#),
             Err("gaboo has a password already: only they can change it, with the old one")),
            ("user", ready, Err("user is no person of this machine in mios.toml ([users.user])")),
            ("anna", ready, Err("anna is no person of this machine in mios.toml ([users.anna])")),
            ("off", ready, Err("off is no person of this machine in mios.toml ([users.off])")),
            ("away", ready, Err("away is no person of this machine in mios.toml ([users.away])")),
            ("wrong", ready, Err("[users.wrong] is refused: uid 5 is outside [accounts.people].uids 2000..29999")),
        ];
        for (name, state, answer) in rows {
            let asked = may_set(name, &data, "here", || Json::parse(state?).ok());
            assert_eq!(asked, answer.map_err(String::from), "{name} {state:?}");
        }

        let published = BTreeSet::from(["published-default".to_owned()]);
        let refused = Err("it is a published password or the name itself");
        #[rustfmt::skip]
        let rows = [
            ("fake-a-long-one", "fake-a-long-one", 12, Ok(())),
            ("fake-a-long-one", "fake-b-long-one", 12, Err("the two did not match")),
            // Characters, not bytes.
            ("ééééééé", "ééééééé", 12, Err("it must have at least 12 characters")),
            ("published-default", "published-default", 1, refused),
            ("GABOO", "GABOO", 1, refused),
        ];
        for (first, second, least, answer) in rows {
            let taken = acceptable("gaboo", first, second, least, &published);
            assert_eq!(taken, answer.map_err(String::from), "{first} {second}");
        }

        for (values, length) in [
            (&["16", "'16'"][..], Some(16)),
            (&["0", "''"], Some(12)),
            (&["'long'", "-1", "'-1'", "8.5", "true"], None),
        ] {
            for value in values {
                let text = format!("[accounts.people]\nfirst_password_min_length = {value}");
                let read = min_length(&toml::from_str(&text).unwrap());
                assert_eq!(read.ok(), length, "{value}");
            }
        }

        let hash = "$6$fake$fake";
        for (answer, saved) in [(Some("gaboo\n"), true), (Some(""), false), (None, false)] {
            let done = save("gaboo", hash, |sql, params| {
                assert_eq!(params, [hash, "gaboo"]);
                assert!(!sql.contains("$6$"), "{sql}");
                assert!(sql.contains("password_hash IS NULL"), "{sql}");
                assert!(sql.contains("coalesce(uid, 0) <> 1000"), "{sql}");
                answer.map(String::from)
            });
            assert_eq!(done, saved, "{answer:?}");
        }
    }

    #[test]
    fn unreadable_layers_are_named_and_typing_stays_hidden() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let (file, dropins) = (dir.join("mios.toml"), dir.join("mios.d"));
        std::fs::create_dir(&dropins).unwrap();
        let ask_layers =
            || every_layer_is_a_file([&file, &dir.join("absent")], [&dropins, &dir.join("none")]);
        let broken = |path: &Path| std::os::unix::fs::symlink("/nonexistent", path).unwrap();
        assert_eq!(ask_layers(), Ok(()));
        std::fs::write(dropins.join("10.toml"), "").unwrap();
        broken(&dropins.join(".20.toml"));
        broken(&dropins.join("20.txt"));
        assert_eq!(ask_layers(), Ok(()));
        // The file of a tier is named before a drop-in.
        for path in [&dropins.join("30.toml"), &file] {
            broken(path);
            let why = format!("{}: not a regular file", path.display());
            assert_eq!(ask_layers(), Err(why));
        }

        let (mut person, mut tty) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: openpty fills both descriptors, which the Files then own.
        let (mut person, tty) = unsafe {
            assert_eq!(
                libc::openpty(&mut person, &mut tty, none, none.cast(), none.cast()),
                0
            );
            (File::from_raw_fd(person), File::from_raw_fd(tty))
        };
        let (from, to) = io::pipe().unwrap();
        let (from, to) = (OwnedFd::from(from), OwnedFd::from(to));
        assert_eq!(at_a_terminal(&tty, &tty), Ok(()));
        for (label, answer) in [
            ("neither", at_a_terminal(&from, &to)),
            ("only the output", at_a_terminal(&from, &tty)),
            ("only the input", at_a_terminal(&tty, &to)),
        ] {
            let why = answer.unwrap_err();
            assert!(why.contains("only typed at a terminal"), "{label}: {why}");
        }

        let echoes = |tty: &File| unsafe {
            let mut mode: libc::termios = std::mem::zeroed();
            libc::tcgetattr(tty.as_raw_fd(), &mut mode);
            mode.c_lflag & libc::ECHO != 0
        };
        let asked = std::thread::spawn({
            let tty = tty.try_clone().unwrap();
            move || [ask(&tty, "New: "), ask(&tty, "End: ")]
        });
        let mut seen = Vec::new();
        let mut chunk = [0; 64];
        for (prompt, typed) in [("New: ", "a sécret\n"), ("End: ", "\x04")] {
            while !seen.ends_with(prompt.as_bytes()) {
                let size = person.read(&mut chunk).unwrap();
                seen.extend_from_slice(&chunk[..size]);
            }
            assert!(!echoes(&tty), "{prompt}");
            person.write_all(typed.as_bytes()).unwrap();
        }
        let [typed, ended] = asked.join().unwrap();
        assert_eq!(typed.unwrap(), "a sécret");
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert!(echoes(&tty));
        assert_eq!(String::from_utf8(seen).unwrap(), "New: \r\nEnd: ");
    }

    fn terminal() -> (File, File) {
        let (mut person, mut tty) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: openpty fills both descriptors, which the Files then own.
        unsafe {
            assert_eq!(
                libc::openpty(&mut person, &mut tty, none, none.cast(), none.cast()),
                0
            );
            (File::from_raw_fd(person), File::from_raw_fd(tty))
        }
    }

    #[test]
    fn from_test_mios_people() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        // The people test of mios-tests runs both statements of this file in a real PostgreSQL.
        let sent = std::fs::read(root.join("tests/fixtures/first-password.json")).unwrap();
        let sent: serde_json::Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent["state"], SQL_STATE);
        assert_eq!(sent["save"], SQL_SAVE);

        let good = "fake-a-long-one";
        for (typed, taken, want) in [
            (
                vec![good, "fake-b-long-one", "fake", "fake", good, good],
                true,
                Ok(true),
            ),
            (vec!["fake"; 6], true, Ok(false)),
            (vec![good; 2], false, Err("did not take it")),
        ] {
            let (mut person, tty) = terminal();
            let asked = std::thread::spawn(move || {
                let hashes = std::cell::RefCell::new(Vec::new());
                let done = choose("gaboo", &tty, 12, &BTreeSet::new(), |hash| {
                    hashes.borrow_mut().push(hash.to_owned());
                    taken
                });
                (done, hashes.into_inner())
            });
            let (mut seen, mut chunk) = (Vec::new(), [0; 256]);
            for line in typed {
                loop {
                    let size = person.read(&mut chunk).unwrap();
                    seen.extend_from_slice(&chunk[..size]);
                    if seen.ends_with(b"password: ") || seen.ends_with(b"Once more: ") {
                        break;
                    }
                }
                person.write_all(format!("{line}\n").as_bytes()).unwrap();
            }
            let (done, hashes) = asked.join().unwrap();
            match want {
                Ok(want) => assert_eq!(done, Ok(want)),
                Err(why) => assert!(done.unwrap_err().contains(why)),
            }
            assert_eq!(hashes.len(), usize::from(want != Ok(false)));
            for hash in hashes {
                assert!(hash.starts_with("$6$") && hash.len() == 106, "{hash}");
            }
            assert!(
                !String::from_utf8(seen).unwrap().contains("fake"),
                "typing is not shown"
            );
        }
    }
}
