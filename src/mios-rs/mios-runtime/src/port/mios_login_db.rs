// AI-hint: Makes the files of the shared login database from [shared_login] in mios.toml and this machine's own certificate; with three voting machines also patroni.yml, the vote's etcd settings and the firewall openings.
// AI-related: usr/share/mios/mios.toml [shared_login] [k3s] [ports.categories.login], usr/share/mios/postgres/login-db.sh, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs
//! Below three voters login-db.sh runs PostgreSQL itself. With three it starts Patroni on the same
//! data, because `server` then writes patroni.yml.
use crate::{
    shared::mios_db_login::{shared, SHARED},
    support::{at, quiet_pipe, Json, Outcome},
};
use mios_resolver::layers;
use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::{
        fs::{chown, DirBuilderExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::Command,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-login-db.py", main)];

const USAGE: &str = "\
Everything the shared login database is made of comes from [shared_login] in mios.toml.

    mios-login-db.py server [<folder>]              all of it; mios-login-db.service runs this at every start
    mios-login-db.py vote [<folder>]                the vote's settings; exits 1 (the service is skipped) on a machine
                                                    that does not vote; mios-login-vote.service runs this at every start
    mios-login-db.py first-account                  the SQL for the owner of a new database; reads a password hash
    mios-login-db.py files <folder>                 only tables.sql, pg_hba.conf and postgresql.conf
    mios-login-db.py certificate <folder> <name>    only a machine's own key and certificate, made once
";
/// The folder, as the container sees it.
const INSIDE: &str = "/login";
const WATCHDOG: &str = "/dev/watchdog";
/// Patroni settings that keep a server which is cut off from confirming a save. They are not choices.
const SAFE: [(&str, Value); 4] = [
    ("synchronous_mode", Value::Boolean(true)),
    ("synchronous_mode_strict", Value::Boolean(true)),
    ("synchronous_node_count", Value::Integer(1)),
    ("failsafe_mode", Value::Boolean(false)),
];

/// A TOML table in the order it is written here.
macro_rules! table {
    ($($key:literal: $value:expr),* $(,)?) => {
        Value::Table([$(($key.to_owned(), Value::from($value))),*].into_iter().collect())
    };
}

fn on<T>(path: &Path, done: io::Result<T>) -> Outcome<T> {
    done.map_err(|error| format!("{}: {error}", path.display()).into())
}

/// Writes in place: the containers mount some of these files one by one, and a new file would not reach them.
fn write(folder: &Path, name: &str, text: &str) -> Outcome<()> {
    let path = folder.join(name);
    on(&path, fs::write(&path, text))
}

fn remove(folder: &Path, name: &str) -> Outcome<()> {
    let path = folder.join(name);
    match fs::remove_file(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => on(&path, done),
    }
}

fn set_mode(path: &Path, mode: u32) -> Outcome<()> {
    on(
        path,
        fs::set_permissions(path, PermissionsExt::from_mode(mode)),
    )
}

fn is_root() -> bool {
    // SAFETY: geteuid has no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// The vendor and host layers alone: root takes nothing from a person's own file.
fn base_view() -> Outcome<Value> {
    let (vendor, vendor_d, host, host_d, ..) = layers::resolve_tier_dirs(None);
    let entries = [vendor_d, host_d]
        .into_iter()
        .filter_map(|d| fs::read_dir(d).ok());
    let dropins = entries.flatten().flatten().filter(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.ends_with(".toml") && !name.starts_with('.')
    });
    // The resolver passes over a broken link; here a layer that is lost must stop the program.
    for path in [vendor, host]
        .into_iter()
        .chain(dropins.map(|entry| entry.path()))
    {
        if path.symlink_metadata().is_ok() && !path.is_file() {
            return Err(format!("{}: not a regular file", path.display()).into());
        }
    }
    let view = layers::merge_layer_files(&layers::resolve_layer_paths_below_user(None))?;
    if view.as_table().is_none_or(toml::Table::is_empty) {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    Ok(view)
}

fn view_with_ports() -> Outcome<Value> {
    let mut view = base_view()?;
    mios_resolver::ports::derive_ports(&mut view);
    Ok(view)
}

fn need<'a>(view: &'a Value, key: &str) -> Outcome<&'a Value> {
    at(view, key).ok_or_else(|| format!("mios.toml has no {key}").into())
}

fn text<'a>(view: &'a Value, key: &str) -> Outcome<&'a str> {
    let value = need(view, key)?.as_str();
    value.ok_or_else(|| format!("{key} in mios.toml is not text").into())
}

fn number<T: TryFrom<i64>>(view: &Value, key: &str) -> Outcome<T> {
    let value = need(view, key)?
        .as_integer()
        .and_then(|n| n.try_into().ok());
    value.ok_or_else(|| format!("{key} in mios.toml is not a usable number").into())
}

/// The text at `key`, empty when mios.toml has none.
fn maybe<'a>(view: &'a Value, key: &str) -> &'a str {
    at(view, key).and_then(Value::as_str).unwrap_or_default()
}

/// This machine's name, empty when mios.toml does not say.
fn own_name(view: &Value) -> &str {
    maybe(view, "shared_login.machine")
}

/// (name, address on the tailnet) of the machines that hold the login database, in their order.
fn machines(view: &Value) -> Outcome<Vec<(&str, &str)>> {
    let table = at(view, "shared_login.machines").and_then(Value::as_table);
    let rows = table.into_iter().flatten().map(|(name, address)| {
        let address = address.as_str();
        let address =
            address.ok_or_else(|| format!("[shared_login].machines.{name} is not an address"))?;
        Ok((name.as_str(), address))
    });
    rows.collect()
}

fn address_of<'a>(view: &'a Value, name: &str) -> Outcome<&'a str> {
    let found = machines(view)?.into_iter().find(|row| row.0 == name);
    found
        .map(|row| row.1)
        .ok_or_else(|| "[shared_login] does not say which of its machines this one is.".into())
}

/// The three machines that vote, or none while the login database stays in script mode. Only with
/// [shared_login].use_patroni = true; then the same rule as mios-k3s: the first three of
/// [k3s].machines. Patroni needs all three to hold the database.
fn voters(view: &Value) -> Vec<&str> {
    if at(view, "shared_login.use_patroni").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let cluster = at(view, "k3s.machines").and_then(Value::as_array);
    let three: Vec<_> = cluster
        .into_iter()
        .flatten()
        .take(3)
        .filter_map(Value::as_str)
        .collect();
    let holds =
        |name: &&str| at(view, "shared_login.machines").is_some_and(|m| m.get(*name).is_some());
    if three.len() == 3 && three.iter().all(holds) {
        three
    } else {
        Vec::new()
    }
}

/// tables.sql, pg_hba.conf, and postgresql.conf with `more` after the settings of mios.toml.
fn files(view: &Value, folder: &Path, more: &str) -> Outcome<()> {
    let lines = need(view, "shared_login.connections")?
        .as_array()
        .ok_or("connections is not a list")?;
    let lines: Option<Vec<_>> = lines.iter().map(Value::as_str).collect();
    let lines = lines.ok_or("[shared_login].connections holds something that is not text")?;
    let rows = need(view, "shared_login.settings")?
        .as_table()
        .ok_or("[shared_login.settings] is not a table")?;
    let line = |(name, value): (&String, &Value)| match value {
        Value::String(text) => format!("{name} = '{text}'\n"),
        other => format!("{name} = '{other}'\n"),
    };
    let conf: String = rows.iter().map(line).collect();
    write(folder, "tables.sql", text(view, "shared_login.tables")?)?;
    write(folder, "pg_hba.conf", &(lines.join("\n") + "\n"))?;
    write(folder, "postgresql.conf", &(conf + more))
}

/// Nobody signs it: the machines know each other's certificates. It cannot sign others.
fn certificate(folder: &Path, name: &str) -> Outcome<()> {
    let crt = folder.join("crt");
    if crt.exists() {
        return Ok(());
    }
    let days: u32 = number(&base_view()?, "shared_login.certificate_days")?;
    let mut openssl = Command::new("openssl");
    openssl
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
        ])
        .args(["-days", &days.to_string(), "-subj", &format!("/CN={name}")])
        .args(["-addext", &format!("subjectAltName=DNS:{name}")])
        .args(["-addext", "basicConstraints=critical,CA:FALSE", "-keyout"])
        .arg(folder.join("key"))
        .arg("-out")
        .arg(&crt);
    // SAFETY: umask is async-signal-safe and only changes the child.
    unsafe {
        openssl.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        })
    };
    let done = on(Path::new("openssl"), openssl.output())?;
    if !done.status.success() {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(format!(
            "openssl made no certificate ({}): {}",
            done.status,
            why.trim()
        )
        .into());
    }
    set_mode(&crt, 0o644)
}

/// JSON, which YAML reads too.
fn yaml(config: Value) -> Outcome<String> {
    Ok(config.try_into::<Json>()?.pretty(2, false, true) + "\n")
}

/// patroni.yml of this machine. Refuses one that loosens a rule in SAFE.
fn patroni(view: &Value, inside: &str, watchdog: &str) -> Outcome<String> {
    let rule = |key: &str| need(view, &format!("shared_login.patroni.{key}")).cloned();
    let mut loosened: Vec<_> = SAFE
        .into_iter()
        .filter(|(key, value)| rule(key).ok().as_ref() != Some(value))
        .collect();
    if !loosened.is_empty() {
        loosened.sort_by_key(|row| row.0);
        let (keys, values): (Vec<_>, Vec<_>) = loosened
            .into_iter()
            .map(|(key, value)| (key, value.to_string()))
            .unzip();
        return Err(format!(
            "[shared_login.patroni] {} must stay {}: otherwise a server that is cut off could still confirm a save. \
             No patroni.yml was written.",
            keys.join(", "),
            values.join(", ")
        )
        .into());
    }
    let takeover = maybe(view, "shared_login.takeover");
    if !["command", "automatic"].contains(&takeover) {
        return Err(format!(
            "[shared_login].takeover is '{takeover}'; it is \"command\" or \"automatic\"."
        )
        .into());
    }
    let (me, address) = (own_name(view), address_of(view, own_name(view))?);
    let port = |key: &str| number::<u16>(view, &format!("ports.{key}"));
    let (db_port, api, vote_port) = (
        port("login_db")?,
        port("login_db_api")?,
        port("login_db_vote")?,
    );
    let (crt, key, trusted) = (
        format!("{inside}/crt"),
        format!("{inside}/key"),
        format!("{inside}/machines"),
    );
    let (crt, key, trusted) = (crt.as_str(), key.as_str(), trusted.as_str());
    let mut dcs = toml::Table::new();
    for name in ["ttl", "loop_wait", "retry_timeout"]
        .into_iter()
        .chain(SAFE.map(|row| row.0))
    {
        dcs.insert(name.into(), rule(name)?);
    }
    dcs.insert(
        "postgresql".into(),
        table! {"use_pg_rewind": rule("use_pg_rewind")?, "use_slots": true},
    );
    yaml(table! {
        "scope": rule("scope")?,
        "namespace": rule("namespace")?,
        "name": me,
        "restapi": table! {
            // Patroni has one listener: the tailnet address, where the other machines and patronictl ask it.
            "listen": format!("{address}:{api}"),
            "connect_address": format!("{me}:{api}"),
            "certfile": crt, "keyfile": key, "cafile": trusted, "verify_client": "required",
        },
        "ctl": table! {"certfile": crt, "keyfile": key, "cacert": trusted},
        "etcd3": table! {
            "hosts": voters(view).iter().map(|name| format!("{name}:{vote_port}")).collect::<Vec<_>>(),
            "protocol": "https", "cacert": trusted, "cert": crt, "key": key,
        },
        "bootstrap": table! {
            // Patroni never makes a new database: a machine that lost its disk must not start a second
            // one. login-db.sh makes the first one, and Patroni takes over what exists.
            "method": "mios_never", "mios_never": table! {"command": "false", "no_params": true},
            "dcs": dcs,
        },
        "postgresql": table! {
            "listen": format!("{}:{db_port}", text(view, "shared_login.settings.listen_addresses")?),
            "connect_address": format!("{me}:{db_port}"),
            "data_dir": format!("{inside}/server/data"),
            "custom_conf": format!("{inside}/postgresql.conf"),
            "pgpass": format!("{inside}/server/pgpass"),
            "use_unix_socket": true,
            // Its own server's name is not on the certificate.
            "use_unix_socket_repl": true,
            "parameters": table! {"unix_socket_directories": format!("{inside}/server")},
            "authentication": table! {
                "superuser": table! {"username": "postgres"},
                "replication": table! {
                    "username": me, "sslmode": "verify-full", "sslcert": crt, "sslkey": key, "sslrootcert": trusted,
                },
            },
        },
        "watchdog": table! {"mode": if Path::new(watchdog).exists() { "automatic" } else { "off" }, "device": watchdog},
        // login-db.sh takes the mark off on the machine whose data is the one in charge, and for a takeover.
        "tags": table! {"nofailover": takeover != "automatic"},
    })
}

/// vote.yml: the settings of this machine's etcd member, or None where this machine does not vote.
fn vote_settings(view: &Value, inside: &str) -> Outcome<Option<String>> {
    let (me, three) = (own_name(view), voters(view));
    if !three.contains(&me) {
        return Ok(None);
    }
    let (address, loopback) = (address_of(view, me)?, text(view, "network.loopback")?);
    let (peer, client): (u16, u16) = (
        number(view, "ports.login_db_vote_peer")?,
        number(view, "ports.login_db_vote")?,
    );
    let listen = |port: u16| match address == loopback {
        true => format!("https://{address}:{port}"),
        false => format!("https://{address}:{port},https://{loopback}:{port}"),
    };
    let tls = table! {
        "cert-file": format!("{inside}/crt"), "key-file": format!("{inside}/key"),
        "trusted-ca-file": format!("{inside}/machines"), "client-cert-auth": true,
    };
    let members: Vec<_> = three
        .iter()
        .map(|name| format!("{name}=https://{name}:{peer}"))
        .collect();
    yaml(table! {
        "name": me,
        "data-dir": format!("{inside}/vote"),
        "initial-cluster": members.join(","),
        // Only read for an empty folder: the members never change.
        "initial-cluster-state": "new",
        "initial-cluster-token": need(view, "shared_login.vote.token")?.clone(),
        "initial-advertise-peer-urls": format!("https://{me}:{peer}"),
        "advertise-client-urls": format!("https://{me}:{client}"),
        "listen-peer-urls": listen(peer),
        "listen-client-urls": listen(client),
        "heartbeat-interval": need(view, "shared_login.vote.heartbeat_ms")?.clone(),
        "election-timeout": need(view, "shared_login.vote.election_ms")?.clone(),
        "client-transport-security": tls.clone(),
        "peer-transport-security": tls,
    })
    .map(Some)
}

/// /etc/hosts of both containers: the certificates name the machines, and each name is its tailnet address.
fn hosts(view: &Value) -> Outcome<String> {
    let mut text = format!(
        "{} localhost\n::1 localhost\n",
        text(view, "network.loopback")?
    );
    for (name, address) in machines(view)? {
        text += &format!("{address} {name}\n");
    }
    Ok(text)
}

/// Whether firewall-cmd succeeded, and what it printed.
fn firewall_cmd(args: &[&str]) -> io::Result<(bool, String)> {
    let done = Command::new("firewall-cmd").args(args).output()?;
    Ok((
        done.status.success(),
        String::from_utf8_lossy(&done.stdout).into_owned(),
    ))
}

/// Opens the ports this machine serves to the other machines on [shared_login].interface: from
/// [k3s].ipset when it holds all of them, or else from their addresses. Every other rule of these
/// ports goes, runtime and permanent alike. Returns what to tell the operator.
fn firewall(view: &Value, ask: impl Fn(&[&str]) -> io::Result<(bool, String)>) -> Outcome<String> {
    let port = |key: &str| number::<u16>(view, &format!("ports.{key}"));
    let (db_port, api) = (port("login_db")?, port("login_db_api")?);
    let vote = [port("login_db_vote")?, port("login_db_vote_peer")?];
    let (machines, three) = (machines(view)?, voters(view));
    let mut wanted = Vec::new();
    if !machines.is_empty() {
        wanted.push(db_port);
    }
    if !three.is_empty() {
        wanted.push(api);
    }
    if three.contains(&own_name(view)) {
        wanted.extend(vote);
    }
    if !ask(&["--state"]).is_ok_and(|answer| answer.0) {
        return Ok(
            "firewalld does not run here: the ports of the login database were not opened.".into(),
        );
    }
    let interface = text(view, "shared_login.interface")?;
    let (found, zone) = ask(&[&format!("--get-zone-of-interface={interface}")])?;
    let zone = zone.trim();
    if !found || zone.is_empty() {
        return Ok(format!(
            "{interface} is in no firewalld zone: the ports of the login database were not opened."
        ));
    }
    // mios-k3s fills the ipset from [k3s].machines alone. While a machine of the login database is
    // missing there, the ipset would shut it out.
    let ipset = maybe(view, "k3s.ipset");
    let cluster = at(view, "k3s.machines").and_then(Value::as_array);
    let listed =
        |name: &str| cluster.is_some_and(|all| all.iter().any(|one| one.as_str() == Some(name)));
    let covered =
        !ipset.is_empty() && !machines.is_empty() && machines.iter().all(|row| listed(row.0));
    let sources: BTreeSet<_> = if covered && ask(&[&format!("--info-ipset={ipset}")])?.0 {
        [("ipv4", format!("ipset=\"{ipset}\""))].into()
    } else {
        let family = |address: &str| {
            if address.contains(':') {
                "ipv6"
            } else {
                "ipv4"
            }
        };
        machines
            .iter()
            .map(|row| (family(row.1), format!("address=\"{}\"", row.1)))
            .collect()
    };
    let rule = |(family, source): &(&str, String), port: &u16| {
        format!(
            "rule family=\"{family}\" source {source} port port=\"{port}\" protocol=\"tcp\" accept"
        )
    };
    let want: BTreeSet<_> = sources
        .iter()
        .flat_map(|source| wanted.iter().map(move |port| rule(source, port)))
        .collect();
    let ours = [db_port, api, vote[0], vote[1]]
        .map(|port| port.to_string())
        .join("|");
    let ours = regex::Regex::new(&format!(
        r#"^rule family="ipv[46]" source (?:ipset|address)="[^"]+" port port="(?:{ours})" protocol="tcp" accept$"#
    ))?;
    let zone_arg = format!("--zone={zone}");
    for scope in [&[][..], &["--permanent"]] {
        let ask = |last: &str| ask(&[scope, &[&zone_arg, last]].concat());
        let rules = ask("--list-rich-rules")?.1;
        let have = rules
            .lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| ours.is_match(line))
            .collect();
        for old in BTreeSet::difference(&have, &want) {
            ask(&format!("--remove-rich-rule={old}"))?;
        }
        for new in want.difference(&have) {
            ask(&format!("--add-rich-rule={new}"))?;
        }
    }
    let list = |words: Vec<String>, none: &str| {
        if words.is_empty() {
            none.into()
        } else {
            words.join(", ")
        }
    };
    Ok(format!(
        "The login database's ports {} are open in zone {zone} to {}.",
        list(wanted.iter().map(u16::to_string).collect(), "(none)"),
        list(
            sources.into_iter().map(|source| source.1).collect(),
            "nobody"
        )
    ))
}

/// This machine's certificate, then those of the machines it knows.
fn trusted(folder: &Path) -> Outcome<String> {
    let known = folder.join("known");
    let mut paths = Vec::new();
    for entry in on(&known, fs::read_dir(&known))? {
        paths.push(entry?.path());
    }
    paths.retain(|path| path.to_string_lossy().ends_with(".crt"));
    paths.sort();
    let mut all = String::new();
    for path in [folder.join("crt")].iter().chain(&paths) {
        let pem = on(path, fs::read_to_string(path))?;
        all += &pem.replace("\r\n", "\n").replace('\r', "\n");
    }
    Ok(all)
}

/// The folder of the server on this machine. Only root and the server read the key; the server writes in server/ alone.
fn server(folder: &Path, inside: &str) -> Outcome<()> {
    let view = view_with_ports()?;
    let me = own_name(&view);
    address_of(&view, me)?;
    let (own, key) = (folder.join("server"), folder.join("key"));
    for path in [&folder.join("known"), &own] {
        on(path, fs::create_dir_all(path))?;
    }
    certificate(folder, me)?;
    set_mode(&own, 0o700)?;
    if is_root() {
        let gid = Some(number(&view, "services.pgvector.gid")?);
        set_mode(&key, 0o640)?;
        on(
            &own,
            chown(&own, Some(number(&view, "services.pgvector.uid")?), gid),
        )?;
        on(&key, chown(&key, Some(0), gid))?;
    }
    let more = format!(
        "port = '{}'\nunix_socket_directories = '{inside}/server'\nhba_file = '{inside}/pg_hba.conf'\n\
         ssl_cert_file = '{inside}/crt'\nssl_key_file = '{inside}/key'\nssl_ca_file = '{inside}/machines'\n",
        number::<u16>(&view, "ports.login_db")?
    );
    files(&view, folder, &more)?;
    write(folder, "machines", &trusted(folder)?)?;
    let others = shared(&view, inside)?.into_iter().filter(|row| row.0 != me);
    let others: String = others
        .map(|row| format!("{} sslkey={inside}/key\n", row.1))
        .collect();
    write(folder, "others", &others)?;
    write(folder, "hosts", &hosts(&view)?)?;
    // A copy cannot run it, and has the roles from the server in charge.
    let mut sql = String::from("SELECT NOT pg_is_in_recovery() AS writes \\gset\n\\if :writes\n");
    for (name, _) in machines(&view)? {
        sql += &format!(
            "SELECT 'CREATE ROLE \"{name}\" LOGIN REPLICATION IN ROLE portal' WHERE to_regrole('\"{name}\"') IS NULL \\gexec\n"
        );
    }
    write(
        folder,
        "machines.sql",
        &(sql + text(&view, "shared_login.additions")? + "\\endif\n"),
    )?;
    if voters(&view).is_empty() {
        remove(folder, "patroni.yml")?;
    } else {
        write(folder, "patroni.yml", &patroni(&view, inside, WATCHDOG)?)?;
    }
    if is_root() {
        println!("{}", firewall(&view, firewall_cmd)?);
    }
    Ok(())
}

/// Writes vote.yml where this machine votes. An error elsewhere, which skips mios-login-vote.
fn vote(folder: &Path, inside: &str) -> Outcome<()> {
    let view = view_with_ports()?;
    let Some(settings) = vote_settings(&view, inside)? else {
        remove(folder, "vote.yml")?;
        let me = match own_name(&view) {
            "" => "unnamed",
            name => name,
        };
        return Err(format!(
            "This machine ({me}) does not vote for the login database. The first three of [k3s].machines do, once all \
             three are in [shared_login].machines."
        )
        .into());
    };
    if !folder.join("crt").exists() {
        return Err("This machine has no certificate yet; mios-login-db.service makes it.".into());
    }
    let own = folder.join("vote");
    on(
        &own,
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&own),
    )?;
    // etcd refuses a folder others can read.
    set_mode(&own, 0o700)?;
    if is_root() {
        let id = |key: &str| number(&view, &format!("services.pgvector.{key}")).map(Some);
        on(&own, chown(&own, id("uid")?, id("gid")?))?;
    }
    write(folder, "hosts", &hosts(&view)?)?;
    write(folder, "vote.yml", &settings)?;
    if is_root() {
        println!("{}", firewall(&view, firewall_cmd)?);
    }
    Ok(())
}

/// The SQL that makes the owner's account, with the password hash given on stdin.
fn first_account(view: &Value, hash: &str) -> Outcome<String> {
    let name = text(view, "identity.username")?;
    let display = match maybe(view, "identity.fullname") {
        "" => name,
        full => full,
    };
    let [name, display, hash] = [name, display, hash.trim()].map(|value| value.replace('\'', "''"));
    Ok(format!(
        "INSERT INTO account (name, display, uid, is_admin, os_targets, password_hash) VALUES \
         ('{name}', '{display}', 1000, true, 'both', '{hash}');"
    ))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        ["server"] => server(Path::new(SHARED), INSIDE),
        ["server", folder] => server(Path::new(folder), INSIDE),
        ["server", folder, inside] => server(Path::new(folder), inside),
        ["vote"] => vote(Path::new(SHARED), INSIDE),
        ["vote", folder] => vote(Path::new(folder), INSIDE),
        ["vote", folder, inside] => vote(Path::new(folder), inside),
        ["files", folder] => base_view().and_then(|view| files(&view, Path::new(folder), "")),
        ["certificate", folder, name] => certificate(Path::new(folder), name),
        ["first-account"] => base_view().and_then(|view| {
            println!(
                "{}",
                first_account(&view, &io::read_to_string(io::stdin())?)?
            );
            Ok(())
        }),
        _ => Err(USAGE.into()),
    };
    match done {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const VIEW: &str = r#"
network.loopback = "127.0.0.1"
[k3s]
machines = ["a", "b", "c", "d"]
ipset = "cluster"
[ports]
login_db = 8610
login_db_api = 8660
login_db_vote = 8670
login_db_vote_peer = 8680
[shared_login]
machine = "a"
machines = { a = "100.64.0.1", c = "fd7a::3", b = "100.64.0.2" }
use_patroni = true
takeover = "command"
interface = "tailscale0"
settings = { listen_addresses = "127.0.0.1" }
vote = { token = "vote", heartbeat_ms = 500, election_ms = 5000 }
[shared_login.patroni]
scope = "login"
namespace = "/mios/"
ttl = 30
loop_wait = 10
retry_timeout = 10
synchronous_mode = true
synchronous_mode_strict = true
synchronous_node_count = 1
failsafe_mode = false
use_pg_rewind = false
[identity]
username = "o'neil"
fullname = ""
"#;
    // Captured from the Python program with this view.
    const PATRONI: &str = r#"{"scope":"login","namespace":"/mios/","name":"a","restapi":{"listen":"100.64.0.1:8660","connect_address":"a:8660","certfile":"/login/crt","keyfile":"/login/key","cafile":"/login/machines","verify_client":"required"},"ctl":{"certfile":"/login/crt","keyfile":"/login/key","cacert":"/login/machines"},"etcd3":{"hosts":["a:8670","b:8670","c:8670"],"protocol":"https","cacert":"/login/machines","cert":"/login/crt","key":"/login/key"},"bootstrap":{"method":"mios_never","mios_never":{"command":"false","no_params":true},"dcs":{"ttl":30,"loop_wait":10,"retry_timeout":10,"synchronous_mode":true,"synchronous_mode_strict":true,"synchronous_node_count":1,"failsafe_mode":false,"postgresql":{"use_pg_rewind":false,"use_slots":true}}},"postgresql":{"listen":"127.0.0.1:8610","connect_address":"a:8610","data_dir":"/login/server/data","custom_conf":"/login/postgresql.conf","pgpass":"/login/server/pgpass","use_unix_socket":true,"use_unix_socket_repl":true,"parameters":{"unix_socket_directories":"/login/server"},"authentication":{"superuser":{"username":"postgres"},"replication":{"username":"a","sslmode":"verify-full","sslcert":"/login/crt","sslkey":"/login/key","sslrootcert":"/login/machines"}}},"watchdog":{"mode":"off","device":"/dev/null/none"},"tags":{"nofailover":true}}"#;
    const VOTE: &str = r#"{"name":"a","data-dir":"/login/vote","initial-cluster":"a=https://a:8680,b=https://b:8680,c=https://c:8680","initial-cluster-state":"new","initial-cluster-token":"vote","initial-advertise-peer-urls":"https://a:8680","advertise-client-urls":"https://a:8670","listen-peer-urls":"https://100.64.0.1:8680,https://127.0.0.1:8680","listen-client-urls":"https://100.64.0.1:8670,https://127.0.0.1:8670","heartbeat-interval":500,"election-timeout":5000,"client-transport-security":{"cert-file":"/login/crt","key-file":"/login/key","trusted-ca-file":"/login/machines","client-cert-auth":true},"peer-transport-security":{"cert-file":"/login/crt","key-file":"/login/key","trusted-ca-file":"/login/machines","client-cert-auth":true}}"#;
    const OLD: &str =
        r#"rule family="ipv4" source address="100.64.0.9" port port="8610" protocol="tcp" accept"#;
    const OTHER: &str =
        r#"rule family="ipv4" source address="10.0.0.1" port port="22" protocol="tcp" accept"#;

    fn view(old: &str, new: &str) -> Value {
        assert!(VIEW.contains(old));
        VIEW.replace(old, new)
            .parse::<toml::Table>()
            .unwrap()
            .into()
    }

    fn compact(text: &str) -> String {
        Json::parse(text).unwrap().compact(false, true)
    }

    /// What `firewall` said, and the rules it changed in the running firewall and for good. firewalld
    /// knows the `ipset`, or not.
    fn opened(view: &Value, ipset: bool) -> (String, [Vec<String>; 2]) {
        let changed = RefCell::new([Vec::new(), Vec::new()]);
        let said = firewall(view, |args| {
            let last = args[args.len() - 1];
            if last.contains("-rich-rule=") {
                let scope = usize::from(args[0] == "--permanent");
                changed.borrow_mut()[scope].push(last.to_owned());
            }
            let printed = match last {
                "--list-rich-rules" => format!("{OLD}\n{OTHER}\n"),
                _ => "tailnet\n".to_owned(),
            };
            Ok((ipset || !last.starts_with("--info-ipset="), printed))
        });
        (said.unwrap(), changed.into_inner())
    }

    #[test]
    fn settings_votes_and_firewall_rules_follow_mios_toml() {
        let three = view("", "");
        let yml = |view: &Value, watchdog: &str| patroni(view, INSIDE, watchdog);
        for (what, made, expected) in [
            ("patroni.yml", compact(&yml(&three, "/dev/null/none").unwrap()), PATRONI),
            ("vote.yml", compact(&vote_settings(&three, INSIDE).unwrap().unwrap()), VOTE),
            (
                "hosts",
                hosts(&three).unwrap(),
                "127.0.0.1 localhost\n::1 localhost\n100.64.0.1 a\nfd7a::3 c\n100.64.0.2 b\n",
            ),
            (
                "the owner's account",
                first_account(&three, "$2b$'x' \n").unwrap(),
                "INSERT INTO account (name, display, uid, is_admin, os_targets, password_hash) VALUES \
                 ('o''neil', 'o''neil', 1000, true, 'both', '$2b$''x''');",
            ),
        ] {
            assert_eq!(made, expected, "{what}");
        }
        let automatic = yml(&view("\"command\"", "\"automatic\""), "/dev/null").unwrap();
        for line in ["\"nofailover\": false", "\"mode\": \"automatic\""] {
            assert!(automatic.contains(line), "{line}: {automatic}");
        }
        // Each of these could lose a save, or is no takeover.
        for (old, new, named) in [
            (
                "failsafe_mode = false",
                "failsafe_mode = true",
                "failsafe_mode",
            ),
            ("synchronous_node_count = 1", "", "synchronous_node_count"),
            ("\"command\"", "\"never\"", "takeover"),
        ] {
            let error = yml(&view(old, new), WATCHDOG).unwrap_err().to_string();
            assert!(error.contains(named), "{named}: {error}");
        }

        let all = "\"a\", \"b\", \"c\", \"d\"";
        for (old, new) in [
            ("use_patroni = true", "use_patroni = false"),
            (all, "\"a\", \"b\""),
            (all, "\"a\", \"b\", \"d\", \"c\""),
        ] {
            assert!(voters(&view(old, new)).is_empty(), "{new}");
        }
        let fourth = view("machine = \"a\"", "machine = \"d\"");
        assert_eq!(vote_settings(&fourth, INSIDE).unwrap(), None);
        let fourth = view(
            "\"a\"\nmachines = {",
            "\"d\"\nmachines = { d = \"100.64.0.4\",",
        );
        let asks = compact(&yml(&fourth, WATCHDOG).unwrap());
        assert!(
            asks.contains(r#""hosts":["a:8670","b:8670","c:8670"]"#),
            "{asks}"
        );
        let other = view("127.0.0.1\"\n[k3s]", "127.0.0.9\"\n[k3s]");
        assert!(hosts(&other).unwrap().starts_with("127.0.0.9 localhost\n"));

        let ports = [8610, 8660, 8670, 8680];
        let ipset = [("ipv4", "ipset=\"cluster\"")];
        let machines = [
            ("ipv4", "address=\"100.64.0.1\""),
            ("ipv4", "address=\"100.64.0.2\""),
            ("ipv6", "address=\"fd7a::3\""),
        ];
        for (case, cluster, known, ports, sources) in [
            (
                "the ipset holds every machine",
                all,
                true,
                &ports[..],
                &ipset[..],
            ),
            (
                "c is not in the cluster",
                "\"a\", \"b\"",
                true,
                &ports[..1],
                &machines,
            ),
            ("nobody is in the cluster", "", true, &ports[..1], &machines),
            ("firewalld has no such ipset", all, false, &ports, &machines),
        ] {
            let mut expected = vec![format!("--remove-rich-rule={OLD}")];
            for (family, source) in sources {
                expected.extend(ports.iter().map(|port| {
                    format!("--add-rich-rule=rule family=\"{family}\" source {source} port port=\"{port}\" protocol=\"tcp\" accept")
                }));
            }
            let (_, changed) = opened(&view(all, cluster), known);
            assert_eq!(changed, [expected.clone(), expected], "{case}");
        }
        assert_eq!(
            opened(&three, true).0,
            "The login database's ports 8610, 8660, 8670, 8680 are open in zone tailnet to ipset=\"cluster\"."
        );
        // Without firewalld nothing else is asked.
        let said = firewall(&three, |args| {
            assert_eq!(args, ["--state"]);
            Err(io::ErrorKind::NotFound.into())
        });
        assert!(said.unwrap().starts_with("firewalld does not run here"));
    }

    /// Starts itself again as the program, which takes its paths from the environment.
    #[test]
    fn commands_fill_the_folder_the_containers_read() {
        if let Ok(line) = std::env::var("MIOS_TEST_ARGS") {
            let args: Vec<String> = line.split('\t').map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let root = tempfile::tempdir().unwrap();
        let (root, login) = (root.path(), root.path().join("login"));
        let config = root.join("usr/share/mios");
        for folder in [&config, &login.join("known")] {
            fs::create_dir_all(folder).unwrap();
        }
        // SAFETY: neither has arguments or can fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let toml = VIEW.replace(
            "takeover",
            "connections = [\"one\", \"two\"]\ntables = \"tables\"\nadditions = \"more\\n\"\n\
             certificate_days = 7\ntakeover",
        ) + &format!("[services.pgvector]\nuid = {uid}\ngid = {gid}\n");
        let configure = |text: &str| fs::write(config.join("mios.toml"), text).unwrap();
        for (name, text) in [
            // Writes its arguments to the key and the certificate beside it.
            (
                "openssl",
                "#!/bin/sh\necho \"$*\" > \"${0%/*}/key\"\necho \"$*\" > \"${0%/*}/crt\"\n",
            ),
            ("login/crt", "own\r\n"),
            ("login/key", "secret"),
            ("login/known/c.crt", "c\n"),
            ("login/known/b.crt", "b\n"),
            ("login/known/b.pem", "no\n"),
        ] {
            fs::write(root.join(name), text).unwrap();
        }
        set_mode(&root.join("openssl"), 0o755).unwrap();
        // The exit status of the program with this mios.toml, and `root` as its only PATH.
        let run = |command: &str, folder: &Path, last: &str| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::mios_login_db::tests::commands_fill_the_folder_the_containers_read")
                .env_clear()
                .envs([("PATH", root), ("HOME", root), ("MIOS_TOML_ROOT", root)])
                .env(
                    "MIOS_TEST_ARGS",
                    format!("{command}\t{}\t{last}", folder.display()),
                )
                .output()
                .unwrap()
                .status
                .code()
        };
        let read = |name: &str| fs::read_to_string(login.join(name)).unwrap();

        configure(&toml);
        // The second certificate is not made: the folder has one.
        for (command, folder, last) in [
            ("server", login.as_path(), "/x"),
            ("vote", &login, "/x"),
            ("certificate", root, "a"),
            ("certificate", root, "b"),
        ] {
            assert_eq!(run(command, folder, last), Some(0), "{command} {last}");
        }
        let modes = [
            ("login/server", 0o700),
            ("login/vote", 0o700),
            ("key", 0o600),
            ("crt", 0o644),
        ];
        for (name, mode) in modes
            .into_iter()
            .chain(is_root().then_some(("login/key", 0o640)))
        {
            let found = root.join(name).metadata().unwrap().permissions().mode() & 0o7777;
            assert_eq!(found, mode, "{name}: {found:o}");
        }
        let asked = fs::read_to_string(root.join("crt")).unwrap();
        for part in [
            "-days 7 ",
            "-subj /CN=a ",
            "subjectAltName=DNS:a ",
            "critical,CA:FALSE ",
        ] {
            assert!(asked.contains(part), "{part}: {asked}");
        }
        for (name, text) in [
            ("machines", "own\nb\nc\n"),
            ("tables.sql", "tables"),
            ("pg_hba.conf", "one\ntwo\n"),
            (
                "postgresql.conf",
                "listen_addresses = '127.0.0.1'\nport = '8610'\nunix_socket_directories = '/x/server'\n\
                 hba_file = '/x/pg_hba.conf'\nssl_cert_file = '/x/crt'\nssl_key_file = '/x/key'\nssl_ca_file = '/x/machines'\n",
            ),
        ] {
            assert_eq!(read(name), text, "{name}");
        }
        for (name, part) in [
            (
                "machines.sql",
                "SELECT 'CREATE ROLE \"c\" LOGIN REPLICATION IN ROLE portal' WHERE to_regrole('\"c\"') IS NULL \\gexec\n",
            ),
            ("patroni.yml", "\"nofailover\": true"),
            ("vote.yml", "\"data-dir\": \"/x/vote\""),
        ] {
            assert!(read(name).contains(part), "{name}: {part}");
        }
        let sql = read("machines.sql");
        assert!(sql.starts_with("SELECT NOT pg_is_in_recovery() AS writes \\gset\n\\if :writes\n"));
        assert!(sql.ends_with("\\gexec\nmore\n\\endif\n"));
        let others = read("others");
        assert!(others.starts_with("host=c ") && others.lines().count() == 2);
        assert!(others.lines().all(|line| line.ends_with(" sslkey=/x/key")));

        // Without a vote, both files go.
        configure(&toml.replace("use_patroni = true", "use_patroni = false"));
        assert_eq!(run("server", &login, "/x"), Some(0));
        assert_eq!(run("vote", &login, "/x"), Some(1));
        assert!(!login.join("patroni.yml").exists() && !login.join("vote.yml").exists());
    }
}
