// AI-hint: Decide which tailnet peers count as the owner's MiOS machines, from policy files only root can write; never grants access or proves human ownership.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_mesh_lanes.rs, src/mios-rs/mios-runtime/src/port/mios_usbguard.rs, usr/share/mios/mios.toml
// AI-functions: load_policy, eligible_peer
//! Tagged peers qualify by a declared MiOS role, not by sharing a tag or a user ID.
//!
//! Only the vendor and host policy files count. The user's own settings, the database and the
//! environment are never read, so nobody but root can widen the set.
use crate::support::{Json, Outcome};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::{File, Metadata, OpenOptions},
    io::{self, ErrorKind, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[];

const MAX_POLICY_BYTES: u64 = 16 * 1024 * 1024;

/// The tags whose machines count as the owner's own. Any doubt about the policy is an error.
pub fn load_policy() -> Outcome<BTreeSet<String>> {
    load(Path::new("/"), 0)
}

/// Whether `peer` is a candidate for this machine; ACLs and credentials still decide its use.
pub fn eligible_peer(own: &Json, peer: &Json, trusted_tags: &BTreeSet<String>) -> bool {
    let (Some(own_tags), Some(peer_tags)) = (tags(own), tags(peer)) else {
        return false;
    };
    if !own_tags.is_empty() || !peer_tags.is_empty() {
        // Tagged machines of one owner can have different user IDs, so IDs prove nothing here.
        let trusted = |held: &[&str]| held.iter().any(|tag| trusted_tags.contains(*tag));
        return trusted(&own_tags) && trusted(&peer_tags);
    }
    let own_id = owner_id(own.get("UserID"));
    own_id.is_some() && own_id == owner_id(peer.get("UserID"))
}

fn tags(node: &Json) -> Option<Vec<&str>> {
    match (node, node.get("Tags")) {
        (Json::Dict(_), None | Some(Json::Null)) => Some(Vec::new()),
        (_, Some(Json::List(rows))) => rows.iter().map(Json::as_str).collect(),
        _ => None,
    }
}

fn owner_id(value: Option<&Json>) -> Option<u64> {
    match value? {
        Json::Int(id) => u64::try_from(*id).ok().filter(|id| *id > 0),
        Json::Str(id) if !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) => {
            id.parse().ok()
        }
        _ => None,
    }
}

#[derive(Default)]
struct Policy {
    owners: Option<Value>,
    hosted: Option<Value>,
    roles: Option<Value>,
}

impl Policy {
    fn overlay(&mut self, mut layer: toml::Table) -> Outcome<()> {
        let mut services = table(table(layer.remove("tailscale"))?.remove("services"))?;
        let mut sessions = table(table(layer.remove("remote"))?.remove("sessions"))?;
        for (kept, new) in [
            (&mut self.owners, services.remove("tag_owners")),
            (&mut self.hosted, services.remove("host_tags")),
            (&mut self.roles, sessions.remove("roles")),
        ] {
            if new.is_some() {
                *kept = new;
            }
        }
        Ok(())
    }

    fn approved_tags(&self) -> Outcome<BTreeSet<String>> {
        let invalid = "invalid trusted fleet policy";
        let owners = strings(self.owners.as_ref()).ok_or(invalid)?;
        let hosted = strings(self.hosted.as_ref()).ok_or(invalid)?;
        let roles = self.roles.as_ref().and_then(Value::as_array);
        let roles = roles.ok_or(invalid)?;
        // A broader owner declaration must not silently widen the set.
        if owners.is_empty() || owners.iter().any(|owner| *owner != "autogroup:owner") {
            return Ok(BTreeSet::new());
        }
        let mut declared = BTreeSet::new();
        for role in roles {
            let role = role.as_table().ok_or("invalid trusted fleet role")?;
            if !matches!(
                role.get("id").and_then(Value::as_str),
                Some("blade" | "dev")
            ) {
                continue;
            }
            let invalid = "invalid trusted fleet role tags";
            let mut held = match role.get("tailscale_tags") {
                None => Vec::new(),
                aliases => strings(aliases).ok_or(invalid)?,
            };
            if let Some(tag) = role.get("tailscale_tag").filter(|tag| !is_blank(tag)) {
                held.push(tag.as_str().ok_or(invalid)?);
            }
            if !held.iter().all(|tag| is_tag(tag)) {
                return Err(invalid.into());
            }
            declared.extend(held);
        }
        Ok(hosted
            .into_iter()
            .filter(|tag| declared.contains(tag))
            .map(str::to_owned)
            .collect())
    }
}

fn table(value: Option<Value>) -> Outcome<toml::Table> {
    match value {
        None => Ok(toml::Table::new()),
        Some(Value::Table(table)) => Ok(table),
        Some(_) => Err("invalid trusted fleet policy tables".into()),
    }
}

fn strings(value: Option<&Value>) -> Option<Vec<&str>> {
    value?.as_array()?.iter().map(Value::as_str).collect()
}

/// What Python counts as false: such a `tailscale_tag` means the role has none.
fn is_blank(value: &Value) -> bool {
    match value {
        Value::String(text) => text.is_empty(),
        Value::Integer(number) => *number == 0,
        Value::Float(number) => *number == 0.0,
        Value::Boolean(on) => !on,
        Value::Array(rows) => rows.is_empty(),
        Value::Table(rows) => rows.is_empty(),
        Value::Datetime(_) => false,
    }
}

fn is_tag(text: &str) -> bool {
    text.strip_prefix("tag:").is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    })
}

fn load(root: &Path, owner: u32) -> Outcome<BTreeSet<String>> {
    let mut policy = Policy::default();
    let mut found = false;
    for (base, fragments) in [
        ("usr/share/mios", "usr/lib/mios/mios.d"),
        ("etc/mios", "etc/mios/mios.d"),
    ] {
        let mut files = Vec::new();
        if let Some(dir) = present(directory(root, base, owner))? {
            files.extend(present(read_layer(&dir, OsStr::new("mios.toml"), owner))?);
        }
        if let Some(dir) = present(directory(root, fragments, owner))? {
            let mut names = std::fs::read_dir(inside(&dir, ""))
                .map_err(|e| format!("cannot list {fragments}: {e}"))?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            names.retain(|name| name.as_bytes().ends_with(b".toml"));
            names.sort_unstable();
            for name in names {
                files.extend(present(read_layer(&dir, &name, owner))?);
            }
        }
        found |= !files.is_empty();
        for layer in files {
            policy.overlay(layer)?;
        }
    }
    if !found {
        return Err("trusted fleet policy is unavailable".into());
    }
    policy.approved_tags()
}

/// None for a missing file or directory, which is a normal state; any other failure stays one.
fn present<T>(result: Outcome<T>) -> Outcome<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Open `relative` one component at a time, refusing links and directories others can write.
fn directory(root: &Path, relative: &str, owner: u32) -> Outcome<File> {
    let mut dir = open(root, libc::O_DIRECTORY, owner)?.0;
    for part in relative.split('/') {
        dir = open(&inside(&dir, part), libc::O_DIRECTORY, owner)?.0;
    }
    Ok(dir)
}

/// `name` in the directory already checked, whatever its path leads to by now.
fn inside(dir: &File, name: impl AsRef<Path>) -> PathBuf {
    Path::new("/proc/self/fd")
        .join(dir.as_raw_fd().to_string())
        .join(name)
}

/// Open one file or directory that only root can change.
fn open(path: &Path, flags: i32, owner: u32) -> Outcome<(File, Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_NOFOLLOW)
        .open(path)?;
    let info = file.metadata()?;
    let right_kind = if flags & libc::O_DIRECTORY != 0 {
        info.is_dir()
    } else {
        info.is_file() && info.nlink() == 1
    };
    if !right_kind || ![0, owner].contains(&info.uid()) || others_can_write(info.mode(), info.gid())
    {
        return Err("fleet policy is not protected".into());
    }
    Ok((file, info))
}

/// Installed trees can be root:root 775: writable by the group root, which is root itself.
fn others_can_write(mode: u32, group: u32) -> bool {
    mode & if group == 0 { 0o002 } else { 0o022 } != 0
}

fn read_layer(dir: &File, name: &OsStr, owner: u32) -> Outcome<toml::Table> {
    // O_NONBLOCK: a FIFO here must be refused, not waited for.
    let (file, before) = open(&inside(dir, name), libc::O_NONBLOCK, owner)?;
    let mut data = Vec::new();
    (&file).take(MAX_POLICY_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_POLICY_BYTES {
        return Err("fleet policy exceeds its limit".into());
    }
    let state = |m: &Metadata| {
        (
            m.size(),
            (m.mtime(), m.mtime_nsec()),
            (m.ctime(), m.ctime_nsec()),
        )
    };
    if state(&before) != state(&file.metadata()?) {
        return Err("fleet policy changed during read".into());
    }
    let text = String::from_utf8(data).map_err(|_| "fleet policy is not UTF-8")?;
    // The parser's own message quotes the line, which can hold a credential.
    text.parse::<toml::Table>().map_err(|e| {
        let at = e.span().map_or(0, |span| span.start.min(text.len()));
        let line = 1 + text.as_bytes()[..at]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        format!("fleet policy is not valid TOML at line {line}").into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    const HOST: &str = "etc/mios/mios.toml";
    const VENDOR: &str = "usr/share/mios/mios.toml";
    const POLICY: &str = r#"
[tailscale.services]
host_tags = ["tag:mios-blade", "tag:mios-full", "tag:mios-dev", "tag:shared"]
tag_owners = ["autogroup:owner"]
[[remote.sessions.roles]]
id = "blade"
tailscale_tag = "tag:mios-blade"
tailscale_tags = ["tag:mios-full"]
[[remote.sessions.roles]]
id = "dev"
tailscale_tag = "tag:mios-dev"
[[remote.sessions.roles]]
id = "device"
tailscale_tag = "tag:shared"
"#;

    fn put(root: &Path, name: &str, text: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        for at in path.ancestors().take_while(|at| *at != root) {
            let mode = if at.is_dir() { 0o755 } else { 0o644 };
            fs::set_permissions(at, PermissionsExt::from_mode(mode)).unwrap();
        }
    }

    /// The approved tags, or the refusal's text.
    fn result(root: &Path) -> String {
        // SAFETY: geteuid has no preconditions.
        match load(root, unsafe { libc::geteuid() }) {
            Ok(tags) => tags.into_iter().collect::<Vec<_>>().join(" "),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn policy_comes_from_layered_files_only_root_can_change() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(result(dir.path()), "trusted fleet policy is unavailable");
        let all = "tag:mios-blade tag:mios-dev tag:mios-full";
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        put(dir.path(), VENDOR, &fs::read_to_string(shipped).unwrap());
        assert_eq!(result(dir.path()), all, "the shipped policy");
        let bad_tags = "invalid trusted fleet role tags";
        // Each file joins the ones already there, or replaces the one of its name.
        for (name, text, expected) in [
            (VENDOR, POLICY, all),
            (
                HOST,
                r#"remote.sessions.roles = [{ id = "dev", tailscale_tags = ["tag:mios-dev"] }]"#,
                "tag:mios-dev",
            ),
            (
                HOST,
                r#"remote.sessions.roles = [{ id = "dev", tailscale_tag = 0 }]"#,
                "",
            ),
            (
                HOST,
                r#"remote.sessions.roles = [{ id = "dev", tailscale_tag = 1 }]"#,
                bad_tags,
            ),
            (
                HOST,
                r#"remote.sessions.roles = [{ id = "dev", tailscale_tag = "tag:a b" }]"#,
                bad_tags,
            ),
            (
                HOST,
                "remote.sessions.roles = [1]",
                "invalid trusted fleet role",
            ),
            (HOST, "tailscale = 1", "invalid trusted fleet policy tables"),
            (HOST, "tailscale.services.tag_owners = []", ""),
            (
                HOST,
                r#"tailscale.services.tag_owners = ["autogroup:owner", "tag:x"]"#,
                "",
            ),
            (
                HOST,
                "a = 1\npassword = hunter2",
                "fleet policy is not valid TOML at line 2",
            ),
            (HOST, "", all),
            (
                "usr/lib/mios/mios.d/90.toml",
                r#"tailscale.services.host_tags = ["tag:mios-full"]"#,
                "tag:mios-full",
            ),
            (
                HOST,
                r#"tailscale.services.host_tags = ["tag:mios-dev"]"#,
                "tag:mios-dev",
            ),
            (
                "etc/mios/mios.d/90.toml",
                r#"tailscale.services.host_tags = ["tag:mios-full"]"#,
                "tag:mios-full",
            ),
            (
                "etc/mios/mios.d/10.toml",
                r#"tailscale.services.host_tags = ["tag:mios-blade"]"#,
                "tag:mios-full",
            ),
            ("etc/mios/mios.d/99.txt", "junk =", "tag:mios-full"),
            (
                "etc/mios/mios.d/91.toml",
                r#"tailscale.services.tag_owners = ["autogroup:member"]"#,
                "",
            ),
        ] {
            put(dir.path(), name, text);
            assert_eq!(result(dir.path()), expected, "{name}: {text}");
        }

        let unprotected = "fleet policy is not protected";
        for (tamper, expected) in [
            ("chmod 646 $V", unprotected),
            ("chmod 757 usr", unprotected),
            // Any group but root's: only root can give the file to group 1, others keep their own.
            ("chgrp 1 $V; chmod 664 $V", unprotected),
            // Only root can give a file away; another user has the group case above.
            ("chown 1 $V || chmod 666 $V", unprotected),
            ("mkfifo -m 644 x && mv -f x $V", unprotected),
            ("ln $V x", unprotected),
            ("mkdir -p etc/mios/mios.d/1.toml", unprotected),
            (
                "mv $V x && ln -s ../../../x $V",
                "Too many levels of symbolic links (os error 40)",
            ),
            ("mv usr x && ln -s x usr", "Not a directory (os error 20)"),
            (
                r"head -c $MAX /dev/zero | tr '\0' '#' >> $V",
                "fleet policy exceeds its limit",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), VENDOR, POLICY);
            let status = Command::new("sh")
                .args(["-c", tamper])
                .current_dir(dir.path())
                .env("V", VENDOR)
                .env("MAX", MAX_POLICY_BYTES.to_string())
                .status();
            assert!(status.unwrap().success(), "{tamper}");
            assert_eq!(result(dir.path()), expected, "{tamper}");
        }
        for (mode, group, expected) in [(0o775, 0, false), (0o775, 1000, true), (0o777, 0, true)] {
            assert_eq!(others_can_write(mode, group), expected, "{mode:o} {group}");
        }

        // The checks above must also hold while the environment names a wider policy.
        if std::env::var_os("MIOS_TEST_LAYERS").is_some() {
            return;
        }
        let wider = dir.path().join("wider.toml");
        fs::write(&wider, POLICY.replace("\"device\"", "\"dev\"")).unwrap();
        let test =
            "shared::mios_fleet_peers::tests::policy_comes_from_layered_files_only_root_can_change";
        let layers = ["MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML"];
        let done = Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact"])
            .env("MIOS_TEST_LAYERS", "1")
            .envs(layers.map(|name| (name, &wider)))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && text.contains("1 passed"), "{text}");
    }

    #[test]
    fn peers_need_a_trusted_tag_on_both_ends_or_one_owner() {
        let trusted = ["tag:a".to_owned(), "tag:b".to_owned()].into();
        for (own, peer, expected) in [
            (r#"{"UserID":7}"#, r#"{"UserID":"7","Tags":null}"#, true),
            (r#"{"UserID":7}"#, r#"{"UserID":8}"#, false),
            (r#"{"UserID":0}"#, r#"{"UserID":0}"#, false),
            (r#"{"UserID":"0"}"#, r#"{"UserID":"0"}"#, false),
            (r#"{"UserID":-1}"#, r#"{"UserID":-1}"#, false),
            (r#"{"UserID":""}"#, r#"{"UserID":""}"#, false),
            (
                r#"{"UserID":"999999999999999999999"}"#,
                r#"{"UserID":"999999999999999999999"}"#,
                false,
            ),
            (r#"{"UserID":true}"#, r#"{"UserID":true}"#, false),
            (r#"{"UserID":"+7"}"#, r#"{"UserID":7}"#, false),
            (r#"{"UserID":"07"}"#, r#"{"UserID":7}"#, false),
            ("{}", "{}", false),
            ("null", "null", false),
            (
                r#"{"UserID":7,"Tags":["tag:a"]}"#,
                r#"{"UserID":8,"Tags":["tag:z","tag:b"]}"#,
                true,
            ),
            (
                r#"{"UserID":0,"Tags":["tag:b"]}"#,
                r#"{"UserID":0,"Tags":["tag:b"]}"#,
                true,
            ),
            (r#"{"UserID":7,"Tags":["tag:a"]}"#, r#"{"UserID":7}"#, false),
            (r#"{"UserID":7}"#, r#"{"UserID":7,"Tags":["tag:a"]}"#, false),
            (
                r#"{"UserID":7,"Tags":["tag:z"]}"#,
                r#"{"UserID":7,"Tags":["tag:z"]}"#,
                false,
            ),
            (r#"{"Tags":["tag:a",1]}"#, r#"{"Tags":["tag:a"]}"#, false),
            (r#"{"UserID":7,"Tags":{}}"#, r#"{"UserID":7}"#, false),
            (r#"{"UserID":7,"Tags":""}"#, r#"{"UserID":7}"#, false),
        ] {
            let read = |text| Json::parse(text).unwrap();
            assert_eq!(
                eligible_peer(&read(own), &read(peer), &trusted),
                expected,
                "{own} {peer}"
            );
        }
    }
}
