// AI-hint: Creates, checks and deletes one user's CephFS home subvolume and the CephX key that reaches only it.
// AI-related: usr/lib/pam.d/system-auth, usr/libexec/mios/mios-pg-query, usr/share/mios/mios.toml [storage.cephfs]
use crate::support::{at, run, standard_flags, Json, Outcome};
use std::{
    fs,
    io::Write,
    os::unix::fs::{chown, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const TOOLS: &[crate::Tool] = &[(NAME, main)];
const NAME: &str = "mios-cephfs-provision";
const DOC: &str = "mios-cephfs-provision -- CephFS user subvolume + keyring provisioning utility.";

// A login runs this, so a closed stdout or stderr must not stop a half-made home: write errors are ignored.
macro_rules! say {
    ($($arg:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($arg)*); }};
}
macro_rules! warn {
    ($($arg:tt)*) => {{ let _ = writeln!(std::io::stderr(), $($arg)*); }};
}

/// [storage.cephfs] of the layers, lowest first. A missing or broken layer sets nothing.
fn settings(layers: &[PathBuf]) -> toml::Table {
    let mut merged = toml::Table::new();
    for path in layers {
        let layer = fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
        let table = layer.as_ref().and_then(|v| at(v, "storage.cephfs"));
        for (key, value) in table.and_then(toml::Value::as_table).into_iter().flatten() {
            if value.as_str() != Some("") || !merged.contains_key(key) {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    merged
}

fn enabled(cfg: &toml::Table) -> bool {
    match cfg.get("enable") {
        Some(toml::Value::Boolean(on)) => *on,
        Some(toml::Value::Integer(on)) => *on != 0,
        Some(toml::Value::String(on)) => {
            ["true", "1", "yes", "on"].contains(&on.to_lowercase().as_str())
        }
        _ => false,
    }
}

struct Home {
    user: String,
    uid: u32,
    gid: u32,
    fs_name: String,
    tenant: String,
    group: String,
    subvolume: String,
    client: String,
    keyring_dir: PathBuf,
    keyring: PathBuf,
}

fn setting(cfg: &toml::Table, key: &str, default: &str) -> String {
    match cfg.get(key) {
        Some(toml::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => default.into(),
    }
}

/// A setting that is an argument or a path. `0o700` as a number would print as 448, another mode, so only text will do.
fn text_setting(cfg: &toml::Table, key: &str, default: &str) -> Outcome<String> {
    match cfg.get(key) {
        Some(toml::Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("[storage.cephfs].{key} must be a string").into()),
        None => Ok(default.into()),
    }
}

/// Name, uid and gid of a uid or user name. An unknown user gets the first login user's ids.
fn account(who: &str) -> Outcome<(String, u32, u32)> {
    let who = who.trim();
    // getent reads +0 as uid 0 and cuts 4294967296 down to it, so neither may reach it.
    let number: Option<u32> = digits(who).then(|| who.parse()).transpose()?;
    if who.starts_with(['+', '-']) {
        return Ok(unknown(who, None));
    }
    // getent, because the static binary's own libc reads /etc/passwd alone and would miss directory users.
    let found = run(&["getent", "passwd", "--", who], None, None)
        .map_err(|error| format!("getent: {error}"))?;
    if found.code == 0 {
        let line = String::from_utf8_lossy(&found.stdout);
        let fields: Vec<_> = line.trim_end().split(':').collect();
        if let [name, _, uid, gid, ..] = fields[..] {
            return Ok((name.into(), uid.parse()?, gid.parse()?));
        }
    }
    if found.code != 2 {
        return Err(format!("getent could not look up {who} (rc={})", found.code).into());
    }
    Ok(unknown(who, number))
}

fn unknown(who: &str, number: Option<u32>) -> (String, u32, u32) {
    warn!("Failed to lookup UID/user {who}: not found");
    number.map_or((who.into(), 1000, 1000), |uid| {
        (format!("user_{who}"), uid, uid)
    })
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// A command's failure as an error that names the command and what it said.
fn check(argv: &[&str]) -> Outcome<()> {
    let done = run(argv, None, None).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("Command not found: {}", argv[0]),
        _ => format!("{}: {error}", argv[0]),
    })?;
    if done.code == 0 {
        return Ok(());
    }
    let (out, err) = (
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr),
    );
    let said = Some(err.trim()).filter(|text| !text.is_empty());
    Err(format!(
        "Command '{}' failed (rc={}): {}",
        argv.join(" "),
        done.code,
        said.unwrap_or(out.trim())
    )
    .into())
}

fn is_mount(path: &Path) -> bool {
    let (Ok(own), Ok(parent)) = (fs::symlink_metadata(path), fs::metadata(path.join(".."))) else {
        return false;
    };
    !own.is_symlink() && (own.dev() != parent.dev() || own.ino() == parent.ino())
}

impl Home {
    fn new(who: &str, cfg: &toml::Table) -> Outcome<Home> {
        let (user, uid, gid) = account(who)?;
        let tenant = setting(cfg, "tenant_id", "mios");
        let keyring_dir = PathBuf::from(text_setting(cfg, "keyring_dir", "/etc/ceph/keyring.d")?);
        if keyring_dir.as_os_str().is_empty() {
            return Err("[storage.cephfs].keyring_dir is empty".into());
        }
        let client = format!("client.{uid}");
        Ok(Home {
            user,
            uid,
            gid,
            fs_name: text_setting(cfg, "fs_name", "cephfs")?,
            group: format!("{tenant}-users"),
            tenant,
            subvolume: format!("{uid}-home"),
            keyring: keyring_dir.join(&client),
            keyring_dir,
            client,
        })
    }

    fn subvolume(&self, verb: &str, more: &[&str]) -> Outcome<()> {
        let mut argv = vec!["ceph", "fs", "subvolume", verb, &self.fs_name];
        argv.extend([&self.subvolume, "--group_name", &self.group]);
        argv.extend(more);
        check(&argv)
    }

    fn validate(&self, cfg: &toml::Table) -> Outcome<()> {
        let Home { user, uid, gid, .. } = self;
        say!("Validating storage for user {user} (UID={uid}, GID={gid})");
        let subvolume = self.subvolume("info", &[]);
        match &subvolume {
            Ok(()) => say!("CephFS subvolume {}/{} exists", self.group, self.subvolume),
            Err(error) => warn!("CephFS subvolume info check returned: {error}"),
        }
        let keyring = self.keyring.exists();
        if keyring {
            say!("CephX keyring {} exists", self.keyring.display());
        }
        if subvolume.is_ok() && keyring {
            return Ok(());
        }
        say!("Provisioning missing storage components for user {user}...");
        self.create(cfg)
    }

    fn create(&self, cfg: &toml::Table) -> Outcome<()> {
        let Home { user, uid, gid, .. } = self;
        let (group, keyring) = (&self.group, self.keyring.to_string_lossy());
        say!(
            "Creating storage subvolume {group}/{} for {user}...",
            self.subvolume
        );
        // An existing group is no failure, and any other one shows in the next command.
        let _ = check(&[
            "ceph",
            "fs",
            "subvolumegroup",
            "create",
            &self.fs_name,
            group,
        ]);
        let mode = text_setting(cfg, "subvolume_mode", "0700")?;
        let (owner, owner_group) = (uid.to_string(), gid.to_string());
        self.subvolume(
            "create",
            &["--uid", &owner, "--gid", &owner_group, "--mode", &mode],
        )?;

        fs::create_dir_all(&self.keyring_dir)
            .map_err(|error| format!("{}: {error}", self.keyring_dir.display()))?;
        let mds = format!(
            "allow r, allow rw path=/tenants/{}/users/{uid}",
            self.tenant
        );
        let osd = [
            ("data_pool_hot", "cephfs_data_hot"),
            ("data_pool_bulk", "cephfs_data_bulk"),
        ]
        .map(|(key, default)| {
            let pool = setting(cfg, key, default);
            format!("allow rw pool={pool} tag cephfs data=cephfs")
        })
        .join(", ");
        check(&[
            "ceph",
            "auth",
            "get-or-create",
            &self.client,
            "mds",
            &mds,
            "osd",
            &osd,
            "mon",
            "allow r",
            "-o",
            &keyring,
        ])?;
        fs::set_permissions(&self.keyring, fs::Permissions::from_mode(0o400))
            .and_then(|()| chown(&self.keyring, Some(*uid), Some(*gid)))
            .map_err(|error| format!("{keyring}: {error}"))?;
        say!("Storage provisioned successfully. Keyring written to {keyring}");
        self.log("create", "provisioned");
        Ok(())
    }

    fn delete(&self) -> Outcome<()> {
        let Home { user, uid, .. } = self;
        say!("Deleting storage for user {user} (UID={uid})...");
        let home = format!("/home/{user}");
        if is_mount(Path::new(&home)) {
            say!("Unmounting {home}...");
            if let Err(error) = check(&["umount", &home]) {
                warn!("Failed to unmount {home}: {error}");
            }
        }
        if let Err(error) = check(&["ceph", "auth", "del", &self.client]) {
            warn!("Warning: Failed to delete CephX auth: {error}");
        }
        if self.keyring.exists() {
            if let Err(error) = fs::remove_file(&self.keyring) {
                let path = self.keyring.display();
                warn!("Failed to remove keyring {path}: {error}");
            }
        }
        self.subvolume("rm", &[])?;
        say!("Storage deleted successfully for user {user}");
        self.log("delete", "deleted/revoked");
        Ok(())
    }

    /// The parameterized insert that mios-pg-query reads.
    fn event(&self, action: &str, done: &str) -> String {
        let text = |value: &str| Json::Str(value.into());
        let payload = Json::Dict(vec![
            ("uid".into(), Json::Int(self.uid.into())),
            ("gid".into(), Json::Int(self.gid.into())),
            ("action".into(), text(action)),
            ("tenant_id".into(), text(&self.tenant)),
        ]);
        let summary = format!(
            "CephFS subvolume and keyring {done} for user {} (UID={})",
            self.user, self.uid
        );
        let params = [
            "cephfs",
            "storage_provision",
            "info",
            &summary,
            &payload.dumps(false, true),
        ];
        Json::Dict(vec![
            ("sql".into(), text("INSERT INTO event (source, kind, severity, summary, payload) VALUES ($1, $2, $3, $4, $5::jsonb)")),
            ("params".into(), Json::List(params.map(text).into())),
        ])
        .dumps(false, true)
    }

    fn log(&self, action: &str, done: &str) {
        let query = ["/usr/libexec/mios/mios-pg-query", "--exec-json"];
        if let Err(error) = run(&query, Some(self.event(action, done).as_bytes()), None) {
            warn!(
                "Failed to log storage event to pgvector: {}: {error}",
                query[0]
            );
        }
    }
}

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags(NAME, DOC, args) {
        return code;
    }
    let vendor = std::env::var_os("MIOS_TOML").unwrap_or("/usr/share/mios/mios.toml".into());
    let mut layers = vec![vendor.into(), "/etc/mios/mios.toml".into()];
    layers.extend(std::env::home_dir().map(|home| home.join(".config/mios/mios.toml")));
    act(args, &settings(&layers))
}

fn act(args: &[String], cfg: &toml::Table) -> i32 {
    if !enabled(cfg) {
        say!("CephFS storage integration is disabled in mios.toml -- exiting as no-op.");
        return 0;
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        [] => {
            warn!("Usage: {NAME} [validate <uid> | create <uid> <gid> | delete <uid>]");
            return 1;
        }
        ["validate", who, ..] => Home::new(who, cfg).and_then(|home| home.validate(cfg)),
        ["create", who, gid, ..] => Home::new(who, cfg).and_then(|mut home| {
            if digits(gid.trim()) {
                home.gid = gid.trim().parse()?;
            }
            home.create(cfg)
        }),
        ["delete", who, ..] => Home::new(who, cfg).and_then(|home| home.delete()),
        ["create", ..] => {
            warn!("Error: 'create' subcommand requires <uid> and <gid>");
            return 1;
        }
        [verb @ ("validate" | "delete"), ..] => {
            warn!("Error: '{verb}' subcommand requires a <uid>");
            return 1;
        }
        [verb, ..] => {
            warn!("Unknown subcommand: {verb}");
            return 1;
        }
    };
    // Storage trouble must not keep anyone from logging in.
    if let Err(error) = done {
        warn!("{NAME}: error (degrading open): {error}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_override_but_empty_and_broken_ones_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let layers: Vec<_> = [
            "[storage.cephfs]\nenable = false\ntenant_id = \"a\"\nfs_name = \"one\"",
            "[storage.cephfs]\nenable = \"Yes\"\ntenant_id = \"\"\nfs_name = \"two\"",
            "[storage.cephfs]\nenable = false\nbroken",
        ]
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let path = dir.path().join(index.to_string());
            fs::write(&path, text).unwrap();
            path
        })
        .chain([dir.path().join("missing")])
        .collect();
        assert!(!enabled(&settings(&layers[..1])));
        let cfg = settings(&layers);
        assert!(enabled(&cfg));
        assert_eq!(setting(&cfg, "tenant_id", "mios"), "a");
        assert_eq!(setting(&cfg, "fs_name", "cephfs"), "two");
        assert_eq!(setting(&cfg, "subvolume_mode", "0700"), "0700");
    }

    #[test]
    fn unknown_users_and_out_of_range_ids() {
        assert_eq!(account("0").unwrap(), ("root".into(), 0, 0));
        assert_eq!(
            account("3999999999").unwrap(),
            ("user_3999999999".into(), 3999999999, 3999999999)
        );
        assert_eq!(
            account("no-such-user").unwrap(),
            ("no-such-user".into(), 1000, 1000)
        );
        for number in ["4294967296", "99999999999"] {
            assert!(account(number).is_err(), "{number}");
        }
        for signed in ["+0", "-0", "-4294967296"] {
            assert_eq!(account(signed).unwrap(), (signed.into(), 1000, 1000));
        }
    }

    #[test]
    fn paths_and_modes_must_be_text() {
        let new = |cfg| Home::new("0", &cfg).map(|_| ());
        assert!(new(toml::toml! { keyring_dir = "" }).is_err());
        assert!(new(toml::toml! { fs_name = 3 }).is_err());
        assert!(text_setting(
            &toml::toml! { subvolume_mode = 0o777 },
            "subvolume_mode",
            ""
        )
        .is_err());
    }

    #[test]
    fn failed_commands_say_why() {
        let text = |argv: &[&str]| check(argv).unwrap_err().to_string();
        assert_eq!(
            text(&["sh", "-c", "echo out; exit 3"]),
            "Command 'sh -c echo out; exit 3' failed (rc=3): out"
        );
        assert_eq!(
            text(&["no-such-command"]),
            "Command not found: no-such-command"
        );
    }

    #[test]
    fn the_event_is_the_envelope_the_datastore_client_reads() {
        let mut home = Home::new("0", &toml::toml! { tenant_id = "tén" }).unwrap();
        assert_eq!(home.keyring, Path::new("/etc/ceph/keyring.d/client.0"));
        (home.user, home.uid, home.gid) = ("ubuntu".into(), 1000, 1000);
        assert_eq!(
            home.event("create", "provisioned"),
            r#"{"sql": "INSERT INTO event (source, kind, severity, summary, payload) VALUES ($1, $2, $3, $4, $5::jsonb)", "params": ["cephfs", "storage_provision", "info", "CephFS subvolume and keyring provisioned for user ubuntu (UID=1000)", "{\"uid\": 1000, \"gid\": 1000, \"action\": \"create\", \"tenant_id\": \"t\\u00e9n\"}"]}"#
        );
    }

    #[test]
    fn from_test_storage_ceph() {
        // The test program runs itself as the tool, because the tool reads its settings and commands from the environment.
        if let Ok(args) = std::env::var("CEPHFS_TEST_ARGS") {
            let args: Vec<_> = args.split(' ').map(String::from).collect();
            std::process::exit(main(&args));
        }
        let create = [
            "fs subvolumegroup create cephfs mios-users",
            "fs subvolume create cephfs 1000-home --group_name mios-users --uid 1000 --gid 1000 --mode 0700",
            "auth get-or-create client.1000 mds allow r, allow rw path=/tenants/mios/users/1000 osd allow rw pool=cephfs_data_hot tag cephfs data=cephfs, allow rw pool=cephfs_data_bulk tag cephfs data=cephfs mon allow r -o DIR/keyring.d/client.1000",
        ];
        let info = |uid| format!("fs subvolume info cephfs {uid}-home --group_name mios-users");
        // (case, accounts, arguments, existing keyring, stdout has, every ceph call)
        let known =
            "ubuntu:x:1000:1000::/home/ubuntu:/bin/sh\nmios:x:1001:1002::/home/mios:/bin/sh";
        let cases = [
            (
                "config defaults",
                known,
                "create 1000 1000",
                None,
                "",
                create.join("\n"),
            ),
            (
                "known uid",
                known,
                "validate 1000",
                Some("client.1000"),
                "Validating storage for user ubuntu (UID=1000, GID=1000)\n",
                info(1000),
            ),
            (
                "unknown uid",
                "",
                "validate 1000",
                Some("client.1000"),
                "Validating storage for user user_1000 (UID=1000, GID=1000)\n",
                info(1000),
            ),
            (
                "known name",
                known,
                "validate mios",
                Some("client.1001"),
                "Validating storage for user mios (UID=1001, GID=1002)\n",
                info(1001),
            ),
            (
                "unknown name",
                "",
                "validate mios",
                Some("client.1000"),
                "Validating storage for user mios (UID=1000, GID=1000)\n",
                info(1000),
            ),
        ];
        for (case, accounts, args, keyring, said, calls) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().to_str().unwrap();
            let write = |name: &str, text: &str| {
                let path = tmp.path().join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, text).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            };
            // The key is refused, so a run ends before it owns a file or logs an event.
            write(
                "bin/ceph",
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$DIR/calls\"\n[ \"$1\" != auth ]\n",
            );
            write(
                "bin/getent",
                "#!/bin/sh\ngrep -E \"^$3:|^[^:]*:x:$3:\" \"$DIR/accounts\" || exit 2\n",
            );
            write("accounts", accounts);
            // The user's layer wins, so only these settings differ from the built-in defaults.
            write(
                ".config/mios/mios.toml",
                &format!("[storage.cephfs]\nenable = true\nkeyring_dir = \"{dir}/keyring.d\"\n"),
            );
            if let Some(name) = keyring {
                write(&format!("keyring.d/{name}"), "");
            }
            let path = std::env::var("PATH").unwrap();
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "port::mios_cephfs_provision::tests::from_test_storage_ceph",
                    "--nocapture",
                ])
                .env("CEPHFS_TEST_ARGS", args)
                .env("DIR", dir)
                .env("HOME", dir)
                .env("MIOS_TOML", tmp.path().join("no-vendor.toml"))
                .env("PATH", format!("{dir}/bin:{path}"))
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&done.stderr);
            assert_eq!(done.status.code(), Some(0), "{case}: {stderr}");
            let stdout = String::from_utf8_lossy(&done.stdout);
            assert!(stdout.contains(said), "{case}: {stdout}");
            let called = fs::read_to_string(tmp.path().join("calls")).unwrap();
            assert_eq!(called.replace(dir, "DIR").trim_end(), calls, "{case}");
        }

        let pam = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/lib/pam.d/mios-cephfs-auth"
        );
        let pam = fs::read_to_string(pam).unwrap();
        for part in ["pam_exec.so", NAME, "validate %u %g"] {
            assert!(pam.contains(part), "PAM file has {part}: {pam}");
        }
    }

    #[test]
    fn from_test_sec() {
        for (user, uid) in [
            ("1000", 1000),
            ("0", 0),
            ("  65534  ", 65534),
            ("root", 0),
            ("", 1000),
            ("!@#$%^", 1000),
        ] {
            assert_eq!(account(user).unwrap().1, uid, "{user:?}");
        }
        assert_eq!(account("root").unwrap().0, "root");
        assert!(!account("1000").unwrap().0.is_empty());
    }
}
