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
    use std::{
        fs,
        os::unix::fs::{chown, symlink, PermissionsExt},
        process::Command,
    };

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
        chmod(root, name, 0o644);
        for dir in path.ancestors().skip(1).take_while(|d| *d != root) {
            fs::set_permissions(dir, PermissionsExt::from_mode(0o755)).unwrap();
        }
    }

    fn chmod(root: &Path, name: &str, mode: u32) {
        fs::set_permissions(root.join(name), PermissionsExt::from_mode(mode)).unwrap();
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
    fn later_layers_replace_earlier_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(result(root), "trusted fleet policy is unavailable");
        put(root, VENDOR, POLICY);
        assert_eq!(result(root), "tag:mios-blade tag:mios-dev tag:mios-full");
        let hosts = |tag: &str| format!("[tailscale.services]\nhost_tags = [\"{tag}\"]\n");
        put(root, "usr/lib/mios/mios.d/90.toml", &hosts("tag:mios-full"));
        put(root, HOST, &hosts("tag:mios-dev"));
        assert_eq!(result(root), "tag:mios-dev");
        put(root, "etc/mios/mios.d/90.toml", &hosts("tag:mios-full"));
        put(root, "etc/mios/mios.d/10.toml", &hosts("tag:mios-blade"));
        put(root, "etc/mios/mios.d/99.txt", "junk =");
        assert_eq!(result(root), "tag:mios-full");
        let wider = "[tailscale.services]\ntag_owners = [\"autogroup:member\"]\n";
        put(root, "etc/mios/mios.d/91.toml", wider);
        assert_eq!(result(root), "");
    }

    #[test]
    fn the_shipped_policy_trusts_the_mios_roles() {
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), VENDOR, &fs::read_to_string(shipped).unwrap());
        let tags = "tag:mios-blade tag:mios-dev tag:mios-full";
        assert_eq!(result(dir.path()), tags);
    }

    #[test]
    fn the_environment_cannot_replace_a_layer() {
        let dir = tempfile::tempdir().unwrap();
        put(
            dir.path(),
            "wider.toml",
            &POLICY.replace("\"device\"", "\"dev\""),
        );
        let mut layers = Command::new(std::env::current_exe().unwrap());
        for name in ["MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML"] {
            layers.env(name, dir.path().join("wider.toml"));
        }
        let test = "shared::mios_fleet_peers::tests::later_layers_replace_earlier_ones";
        let done = layers.args([test, "--exact"]).output().unwrap();
        let text = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && text.contains("1 passed"), "{text}");
    }

    #[test]
    fn a_directory_of_the_group_root_is_protected() {
        assert!(!others_can_write(0o775, 0));
        assert!(others_can_write(0o775, 1000));
        assert!(others_can_write(0o777, 0));
    }

    #[test]
    fn malformed_policy_is_refused_without_quoting_it() {
        let role = "[[remote.sessions.roles]]\nid = \"dev\"\n";
        for (host, expected) in [
            (
                format!("{role}tailscale_tags = [\"tag:mios-dev\"]"),
                "tag:mios-dev",
            ),
            (format!("{role}tailscale_tag = 0"), ""),
            (
                format!("{role}tailscale_tag = 1"),
                "invalid trusted fleet role tags",
            ),
            (
                format!("{role}tailscale_tag = \"tag:a b\""),
                "invalid trusted fleet role tags",
            ),
            (
                "[remote.sessions]\nroles = [1]".into(),
                "invalid trusted fleet role",
            ),
            (
                "tailscale = 1".into(),
                "invalid trusted fleet policy tables",
            ),
            ("[tailscale.services]\ntag_owners = []".into(), ""),
            (
                "[tailscale.services]\ntag_owners = [\"autogroup:owner\", \"tag:x\"]".into(),
                "",
            ),
            (
                "a = 1\npassword = hunter2".into(),
                "fleet policy is not valid TOML at line 2",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), VENDOR, POLICY);
            put(dir.path(), HOST, &host);
            assert_eq!(result(dir.path()), expected, "{host}");
        }
    }

    #[test]
    fn files_others_could_change_are_refused() {
        type Tamper = fn(&Path);
        let unprotected = "fleet policy is not protected";
        let cases: [(Tamper, &str); 10] = [
            (|root| chmod(root, VENDOR, 0o646), unprotected),
            (|root| chmod(root, "usr", 0o757), unprotected),
            (
                |root| {
                    // Any group but root's: group 1 when the test runs as root, else its own.
                    let gid = fs::metadata(root.join(VENDOR)).unwrap().gid().max(1);
                    chown(root.join(VENDOR), None, Some(gid)).unwrap();
                    chmod(root, VENDOR, 0o664);
                },
                unprotected,
            ),
            (
                |root| {
                    // Only root can give a file away; another user has the group case above.
                    if chown(root.join(VENDOR), Some(1), None).is_err() {
                        chmod(root, VENDOR, 0o666);
                    }
                },
                unprotected,
            ),
            (
                |root| {
                    let fifo = root.join("usr/share/mios/pipe");
                    assert!(Command::new("mkfifo")
                        .arg(&fifo)
                        .status()
                        .unwrap()
                        .success());
                    chmod(root, "usr/share/mios/pipe", 0o644);
                    fs::rename(fifo, root.join(VENDOR)).unwrap();
                },
                unprotected,
            ),
            (
                |root| fs::hard_link(root.join(VENDOR), root.join("x")).unwrap(),
                unprotected,
            ),
            (
                |root| fs::create_dir_all(root.join("etc/mios/mios.d/1.toml")).unwrap(),
                unprotected,
            ),
            (
                |root| {
                    fs::rename(root.join(VENDOR), root.join("x")).unwrap();
                    symlink(root.join("x"), root.join(VENDOR)).unwrap();
                },
                "Too many levels of symbolic links (os error 40)",
            ),
            (
                |root| {
                    fs::rename(root.join("usr"), root.join("x")).unwrap();
                    symlink(root.join("x"), root.join("usr")).unwrap();
                },
                "Not a directory (os error 20)",
            ),
            (
                |root| {
                    let padding = "#".repeat(MAX_POLICY_BYTES as usize);
                    put(root, HOST, &padding);
                    put(root, VENDOR, &format!("{POLICY}{padding}"));
                },
                "fleet policy exceeds its limit",
            ),
        ];
        for (index, (tamper, expected)) in cases.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), VENDOR, POLICY);
            tamper(dir.path());
            assert_eq!(result(dir.path()), expected, "case {index}");
        }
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
