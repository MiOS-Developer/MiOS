// AI-hint: The mios-credential command: prints account names, public settings and password hashes from the layered mios.toml, writes the Windows answer-file JSON, and reconciles every admin surface to the operator's credential.
// AI-related: usr/libexec/mios/mios-credential, src/mios-rs/mios-runtime/src/shared/mios_credentials.rs, usr/lib/systemd/system/mios-credential-apply.service, automation/11-user.sh, usr/libexec/mios/forge-firstboot.sh
use crate::{
    shared::mios_credentials::{self as mc, CredentialError, Res},
    support::{at, float_repr, standard_flags},
};
use mios_resolver::{atomic_write, emit, layers, merge, runtime};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use toml::{value::Datetime, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-credential", main)];

const DOC: &str = r#"mios-credential -- fail-closed credential reads from the layered mios.toml.

  mios-credential username            [identity].username
  mios-credential hash                sha512-crypt for /etc/shadow (env hash > [auth].password_hash > default_password)
  mios-credential bake-hash           sha512-crypt an IMAGE bakes (D0): the env hash or the operator tier's
                                      own [identity].default_password; a vendor/host default, the retired
                                      literal, or a hash of either refuses (exit 3)
  mios-credential sysrescue-user      [field.sysrescue].username -> [identity].username
  mios-credential identity KEY [--operator]
                                      a PUBLIC [identity] key (username|fullname|hostname|shell|email)
                                      from the merged layers, WITHOUT validating the credential plane
                                      (empty output when unset or when no layer exists; installers
                                      prompt). --operator reads the operator view (see below).
  mios-credential get TABLE.KEY       a NON-secret scalar from the operator view -- what root code
                                      such as forge-firstboot.sh reads, so it agrees with apply
                                      (secret paths are refused; empty when unset)
  mios-credential check               validate every credential key (no output on success)
  mios-credential win-json --out F    write the Windows projection JSON (mode 0600, atomic)
  mios-credential apply [--check] [--verify] [--wait] [--bootstrap] [--no-restart] (--all | SURFACE...)
                                      first merge the Portal's queued credential saves into the
                                      operator tier, then reconcile portal|forge|code_server|ttyd|
                                      owui|shadow to the operator credential, and ssh (the login's
                                      authorized_keys managed block) to the operator tier's
                                      [auth].existing_ssh_key; --all = [security.
                                      credential_apply].surfaces; --check reports drift (exit 1)
                                      and changes nothing;
                                      --verify re-proves forge against its live login; --wait waits
                                      [services.forge].ready_timeout_s; --bootstrap also creates
                                      [services.forge].initial_repo; --no-restart preserves active
                                      sessions and reports pending activation (also safe in ExecStartPre)
  mios-credential show code_server [--reveal]
                                      root only: the IDE's login name and where its secret comes
                                      from (the operator's mios.html login, or a login generated
                                      while that is still the published vendor default); --reveal
                                      also prints a GENERATED login. An operator login is never echoed.

Layers follow mios_toml (MIOS_TOML_ROOT, MIOS_VENDOR_TOML(_D), MIOS_HOST_TOML(_D),
MIOS_USER_TOML(_D)). apply, get and --operator read the OPERATOR view
(mios_toml.operator_view): a system caller (root, a service uid) resolves [identity].username
from the vendor/host tiers, reads that account's ~/.config/mios/mios.toml (the file
mios.html writes) and takes from it ONLY [security.operator_tier] -- the credential values
and enable toggles; everything else stays vendor/host. A layer that does not parse, an
operator that cannot be located, or an operator credential that must be refused (not a
string, control characters) fails closed (exit 3, nothing written). One apply runs at a
time (a flock in [paths].var_credential_apply_dir; a second waits). Passwords are never
printed except as a hash, never logged and never put on a command line. The web terminals
take none: they listen on a private socket behind the Portal login. The ttyd surface is the
OWN login of a hand-started ttyd ([ttyd].auth_pass / MIOS_TTYD_AUTH_PASS, else a secret
generated once and kept root-only), never a shared credential (one equal to any is refused).
apply never moves a surface whose last credential was operator-set back to a vendor/host
default (exit 3, nothing written)."#;

fn main(args: &[String]) -> i32 {
    if let Some(status) = standard_flags("mios-credential", DOC, args) {
        return status;
    }
    match command(args) {
        Ok(status) => status,
        Err(error) => {
            log(&format!("ERROR: {error}"));
            // 3: the credential is missing or refused; 1: the machine failed.
            if matches!(error, CredentialError::Refused(_)) {
                3
            } else {
                1
            }
        }
    }
}

fn command(args: &[String]) -> Res<i32> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        [] => say(DOC).map(|_| 2),
        ["-h" | "--help", ..] => say(DOC),
        ["identity", ref rest @ ..] => identity(rest),
        ["get", ref rest @ ..] => {
            let [name] = rest else {
                return misuse("usage: mios-credential get TABLE.KEY");
            };
            if !name.contains('.') {
                return misuse("usage: mios-credential get TABLE.KEY");
            }
            match setting(&mc::operator_load()?.data, name)? {
                Ok(value) => say(&value),
                Err(refusal) => misuse(&format!("mios-credential: {name} {refusal}")),
            }
        }
        ["apply", ref rest @ ..] => apply(rest),
        ["show", ref rest @ ..] => show(rest),
        // Resolved apart from the merged load: an image takes only the operator's own credential.
        ["bake-hash", ..] => say(&mc::bake_password_hash()?),
        // Without validating the rest: an unset password must not hide the name from a build.
        ["username", ..] => match whole_settings(true).and_then(|()| public_name("username"))? {
            user if user.is_empty() => Err(mc::missing("identity.username", "")),
            user => say(&user),
        },
        [name, ref rest @ ..] => {
            whole_settings(false)?;
            let data = mc::load()?;
            match (name, rest) {
                ("hash", _) => say(&mc::password_hash(&data)?),
                ("sysrescue-user", _) => say(&mc::sysrescue_user(&data)?),
                ("check", _) => mc::resolve(&data).map(|_| 0),
                ("win-json", ["--out", file]) => {
                    let text = mc::windows_projection(&data)?.pretty(1, true, true);
                    atomic_write::write_atomic(Path::new(file), text.as_bytes())?;
                    Ok(0)
                }
                ("win-json", _) => misuse("usage: mios-credential win-json --out FILE"),
                _ => misuse(&format!("mios-credential: unknown command '{name}'")),
            }
        }
    }
}

fn identity(args: &[&str]) -> Res<i32> {
    let (key, operator) = match args {
        [key] => (key, false),
        [key, "--operator"] => (key, true),
        _ => {
            return misuse(&format!(
                "usage: mios-credential identity {} [--operator]",
                mc::IDENTITY_PUBLIC_KEYS.join("|")
            ))
        }
    };
    if !mc::IDENTITY_PUBLIC_KEYS.contains(key) {
        return misuse(&format!(
            "mios-credential: identity.{key} is not a public identity key"
        ));
    }
    if operator {
        return say(&mc::identity_field(&mc::operator_load()?.data, key)?);
    }
    whole_settings(true)?;
    // No layer on this host yet: an empty answer makes the installer ask.
    say(&public_name(key).unwrap_or_default())
}

/// A broken settings file could be the one that names the account or replaces a password.
fn whole_settings(public: bool) -> Res<()> {
    mc::refuse_broken_layers(None, public)
        .map_err(|why| CredentialError::Refused(format!("MiOS SSOT: {why}")))
}

/// A public `[identity]` key. A layer that this account may not read hides no name the others give: only a
/// command that takes a password from the layers refuses then.
fn public_name(key: &str) -> Res<String> {
    mc::load()
        .or_else(|refusal| {
            let machine = layers::resolve_layer_paths_below_user(None);
            readable(&layers::resolve_layer_paths(None), &machine, key).ok_or(refusal)
        })
        .and_then(|data| mc::identity_field(&data, key))
}

/// What the readable files of `paths` say, lowest first, or only those of `machine` where the machine's own
/// files keep `[identity].key` to themselves. None when nothing is readable.
fn readable(paths: &[PathBuf], machine: &[PathBuf], key: &str) -> Option<Value> {
    let merge = |paths: &[PathBuf]| {
        let mut merged = Value::Table(Default::default());
        let texts = paths
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok());
        for layer in texts.filter_map(|text| text.parse::<toml::Table>().ok()) {
            merge::deep_merge(&mut merged, Value::Table(layer));
        }
        merged
    };
    let trusted = merge(machine);
    let own = format!("identity.{key}");
    let fixed = at(&trusted, "settings_page.fixed").and_then(Value::as_array);
    let fixed = fixed.is_some_and(|names| {
        let mut names = names.iter().filter_map(Value::as_str);
        names.any(|name| name == "identity" || name == own)
    });
    let merged = if fixed { trusted } else { merge(paths) };
    merged
        .as_table()
        .is_some_and(|table| !table.is_empty())
        .then_some(merged)
}

/// A date or time as Python prints it: a space for the T, +00:00 for Z, no or six decimals.
fn moment(when: &Datetime) -> String {
    let mut whole = *when;
    let nanos = whole.time.as_mut().map_or(0, |time| {
        let part = time.nanosecond;
        time.nanosecond = 0;
        part
    });
    let offset = whole.offset.take().map_or(String::new(), |offset| {
        offset.to_string().replace(['Z', 'z'], "+00:00")
    });
    let decimals = match nanos / 1000 {
        0 => String::new(),
        micros => format!(".{micros:06}"),
    };
    whole.to_string().replace('T', " ") + &decimals + &offset
}

/// A setting as text with its references expanded ("" when unset), or why it is not printed.
fn setting(data: &Value, name: &str) -> Res<Result<String, &'static str>> {
    let secret = [
        "security.secret_keys.paths",
        "security.operator_tier.values",
    ]
    .iter()
    .filter_map(|list| at(data, list)?.as_array())
    .flatten()
    .any(|path| path.as_str() == Some(name));
    if secret {
        return Ok(Err("is a secret path"));
    }
    let raw = match at(data, name) {
        None => return Ok(Ok(String::new())),
        Some(Value::Array(_) | Value::Table(_)) => return Ok(Err("is not a scalar")),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Float(number)) if number.is_finite() => float_repr(*number),
        Some(Value::Float(number)) => number.to_string().to_lowercase(),
        Some(Value::Datetime(when)) => moment(when),
        Some(other) => other.to_string(),
    };
    if !raw.contains("${") {
        return Ok(Ok(raw));
    }
    let mut exports = emit::build_exports_map(data, mios_resolver::stack_offset_of(data));
    emit::resolve_cross_references(&mut exports);
    match runtime::expand_refs_with(&raw, |name| exports.get(name).cloned()) {
        Ok(text) if !text.contains("${") => Ok(Ok(text)),
        _ => Err(CredentialError::Refused(format!(
            "unresolved reference in '{raw}'"
        ))),
    }
}

fn apply(args: &[&str]) -> Res<i32> {
    let (flags, names): (Vec<&str>, Vec<&str>) = args.iter().partition(|a| a.starts_with("--"));
    let on = |flag: &str| flags.contains(&flag);
    let known = [
        "--check",
        "--verify",
        "--wait",
        "--bootstrap",
        "--no-restart",
        "--all",
    ];
    let surfaces = [&mc::SURFACES[..], &mc::KEY_SURFACES].concat();
    if names.is_empty() != on("--all")
        || flags.iter().any(|flag| !known.contains(flag))
        || names.iter().any(|name| !surfaces.contains(name))
    {
        return misuse(&format!(
            "usage: mios-credential apply [--check] [--verify] [--wait] [--bootstrap] [--no-restart] \
             (--all | {}...)",
            surfaces.join("|")
        ));
    }
    let check = on("--check");
    let mut operator = mc::operator_load()?;
    let _lock = if check {
        None
    } else {
        let lock = mc::apply_lock(&operator.data).map_err(|error| match error {
            CredentialError::Os(error) => {
                CredentialError::Refused(format!("apply: no lock ({error}); nothing was changed"))
            }
            refused => refused,
        })?;
        operator = mc::operator_load()?; // The run this one waited for may have changed it.
        Some(lock)
    };
    log(&format!("apply: {}", operator.reason));
    mc::scrub_leftovers(&operator.data, &log, check)?;
    if mc::ingest_inbox(&operator.data, &log, check)? > 0 {
        operator = mc::operator_load()?;
    }
    if !check {
        mc::publish_operator_toggles(&operator.data, &log);
    }
    let surfaces = if on("--all") {
        mc::enabled_surfaces(&operator.data)?
    } else {
        names.into_iter().map(String::from).collect()
    };
    let options = mc::Apply {
        check,
        verify: on("--verify"),
        wait: on("--wait"),
        bootstrap: on("--bootstrap"),
        no_restart: on("--no-restart"),
    };
    mc::apply(&surfaces, &operator, options, &log)
}

fn show(args: &[&str]) -> Res<i32> {
    let (surface, reveal) = match args {
        [surface] => (surface, false),
        [surface, "--reveal"] => (surface, true),
        _ => (&"", false),
    };
    if !mc::GENERATED_FOR_DEFAULT.contains(surface) {
        return misuse(&format!(
            "usage: mios-credential show {} [--reveal]",
            mc::GENERATED_FOR_DEFAULT.join("|")
        ));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        misuse("mios-credential: show reads the root-only login store; run it as root (sudo)")?;
        return Ok(3);
    }
    say(&mc::login_report(surface, &mc::operator_load()?.data, reveal)?.join("\n"))
}

/// A failed write is an error: a caller must never take a cut-off name or hash for the answer.
fn say(text: &str) -> Res<i32> {
    writeln!(std::io::stdout(), "{text}")?;
    Ok(0)
}

fn misuse(text: &str) -> Res<i32> {
    let _ = writeln!(std::io::stderr(), "{text}");
    Ok(2)
}

/// A closed stderr must not stop a run between two surfaces.
fn log(text: &str) {
    let _ = writeln!(std::io::stderr(), "[mios-credential] {text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(line: &str) -> i32 {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        main(&args)
    }

    #[test]
    fn a_wrong_command_line_exits_2_before_anything_is_read() {
        for line in [
            "identity",
            "identity password",
            "identity username --x",
            "get",
            "get foo",
            "apply",
            "apply --all shadow",
            "apply --bad shadow",
            "apply nope",
            "show",
            "show forge",
            "show code_server --x",
        ] {
            assert_eq!(status(line), 2, "{line}");
        }
    }

    #[test]
    fn a_host_without_layers_refuses_but_lets_an_installer_ask() {
        for line in ["username", "hash", "bogus", "get a.b", "apply --all"] {
            assert_eq!(status(line), 3, "{line}");
        }
        assert_eq!(status("identity username"), 0);
        assert_eq!(status("identity username --operator"), 3);
    }

    #[test]
    fn a_broken_file_hides_no_name_and_the_machine_keeps_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let vendor = file(
            "v",
            "[identity]\nusername = 'v'\nhostname = 'v'\n[settings_page]\nfixed = ['identity.hostname']",
        );
        let broken = file("b", "[identity\nusername = 'b'");
        let user = file("u", "[identity]\nusername = 'u'\nhostname = 'u'");
        let absent = dir.path().join("absent");
        let machine = [vendor.clone(), broken.clone()];
        let every = [vendor, broken.clone(), absent.clone(), user];
        let name = |key: &str| {
            let data = readable(&every, &machine, key).unwrap();
            mc::identity_field(&data, key).unwrap()
        };
        assert_eq!(name("username"), "u");
        assert_eq!(name("hostname"), "v");
        assert!(readable(&[broken, absent], &[], "username").is_none());
    }

    /// What the Python printed for the same settings.
    #[test]
    fn a_setting_is_plain_text_and_a_secret_never_is() {
        let data: Value = r#"
            [identity]
            username = "alice"
            default_password = "x"
            [portal]
            password = "y"
            [t]
            n = 81
            f = 1.5
            b = true
            inf = -inf
            nan = nan
            day = 2024-01-02
            hour = 03:04:05.5
            utc = 2024-01-02T03:04:05Z
            zone = 2024-01-02T03:04:05.123456789-07:30
            l = [1]
            r = "${MIOS_IDENTITY_USERNAME}-x"
            bad = "${MIOS_NOPE_X}"
            [security.secret_keys]
            paths = ["identity.default_password"]
            [security.operator_tier]
            values = ["portal.password"]
        "#
        .parse()
        .unwrap();
        for (name, want) in [
            ("t.n", Ok("81")),
            ("t.f", Ok("1.5")),
            ("t.b", Ok("true")),
            ("t.inf", Ok("-inf")),
            ("t.nan", Ok("nan")),
            ("t.day", Ok("2024-01-02")),
            ("t.hour", Ok("03:04:05.500000")),
            ("t.utc", Ok("2024-01-02 03:04:05+00:00")),
            ("t.zone", Ok("2024-01-02 03:04:05.123456-07:30")),
            ("t.r", Ok("alice-x")),
            ("no.such", Ok("")),
            ("t.l", Err("is not a scalar")),
            ("security.operator_tier", Err("is not a scalar")),
            ("identity.default_password", Err("is a secret path")),
            ("portal.password", Err("is a secret path")),
        ] {
            assert_eq!(
                setting(&data, name).unwrap(),
                want.map(String::from),
                "{name}"
            );
        }
        let error = setting(&data, "t.bad").unwrap_err().to_string();
        assert_eq!(error, "unresolved reference in '${MIOS_NOPE_X}'");
    }
}
