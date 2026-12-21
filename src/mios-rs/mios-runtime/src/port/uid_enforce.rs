// AI-hint: Gives the uid-1000 login of a Fedora installation the MiOS login name during the conversion; home, password, groups and files stay.
// AI-related: usr/libexec/mios/user/uid_enforce.py, installation/mios-install.sh, automation/11-user.sh
//! `usermod -l` refuses to rename the account the installer was started from, so the account files
//! are edited here. A machine without a uid-1000 login gets it from automation/11-user.sh.
use crate::support::{quiet_pipe, Outcome};
use std::{
    fs,
    io::{Error, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{chown, symlink, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

pub const TOOLS: &[crate::Tool] = &[("uid_enforce.py", main)];

/// The account files and which of their fields, besides the first, hold account names.
const TABLES: [(&str, &[usize]); 6] = [
    ("passwd", &[]),
    ("shadow", &[]),
    ("group", &[3]),
    ("gshadow", &[2, 3]),
    ("subuid", &[]),
    ("subgid", &[]),
];
/// Directories with files named after the login.
const STATE: [&str; 5] = [
    "var/lib/systemd/linger",
    "var/lib/AccountsService/users",
    "var/lib/AccountsService/icons",
    "var/spool/cron",
    "var/spool/mail",
];

type Rows = Vec<Vec<String>>;

fn read_table(path: &Path) -> Outcome<Rows> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let fields = |line: &str| line.split(':').map(str::to_owned).collect();
    Ok(text.lines().map(fields).collect())
}

/// Replace the file whole, with the owner, mode, times and SELinux label it had.
fn write_table(path: &Path, rows: &Rows) -> std::io::Result<()> {
    let temporary = path.with_extension("mios-new");
    let source = fs::File::open(path)?;
    let old = source.metadata()?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    let text: String = rows.iter().map(|row| row.join(":") + "\n").collect();
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    chown(&temporary, Some(old.uid()), Some(old.gid()))?;
    copy_xattrs(&source, &file)?;
    file.set_permissions(old.permissions())?;
    let times = fs::FileTimes::new().set_accessed(old.accessed()?);
    file.set_times(times.set_modified(old.modified()?))?;
    fs::rename(temporary, path)
}

/// Attributes the filesystem or the caller's rights cannot carry are skipped; any other failure is an error.
fn copy_xattrs(from: &fs::File, to: &fs::File) -> std::io::Result<()> {
    let (from, to) = (from.as_raw_fd(), to.as_raw_fd());
    let checked = |size: isize| match usize::try_from(size) {
        Ok(size) => Ok(Some(size)),
        Err(_) => match Error::last_os_error() {
            e if matches!(
                e.raw_os_error(),
                Some(libc::EPERM | libc::EACCES | libc::ENOTSUP | libc::ENODATA | libc::EINVAL)
            ) =>
            {
                Ok(None)
            }
            e => Err(e),
        },
    };
    // The kernel's limit for a name list and for one value is 64 KiB.
    let (mut names, mut value) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    // SAFETY: the descriptors are open and the length is the buffer's.
    let size = checked(unsafe { libc::flistxattr(from, names.as_mut_ptr().cast(), names.len()) })?;
    for name in names[..size.unwrap_or(0)].split_inclusive(|b| *b == 0) {
        let name = name.as_ptr().cast();
        // SAFETY: `name` ends with the NUL the kernel wrote; the length is the buffer's.
        let size = unsafe { libc::fgetxattr(from, name, value.as_mut_ptr().cast(), value.len()) };
        if let Some(size) = checked(size)? {
            // SAFETY: as above, and `size` bytes of `value` were just filled.
            checked(unsafe { libc::fsetxattr(to, name, value.as_ptr().cast(), size, 0) } as isize)?;
        }
    }
    Ok(())
}

fn is_login_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        && !["root", "mios", "core"].contains(&name)
}

/// The name uid 1000 had, or None when the machine has no such login.
fn claim_login(new: &str, root: &Path) -> Outcome<Option<String>> {
    if !is_login_name(new) {
        let shown = new.escape_debug();
        return Err(format!(
            "'{shown}' cannot be the MiOS login: it is not a login name or belongs to the system"
        )
        .into());
    }
    let etc = root.join("etc");
    let accounts = read_table(&etc.join("passwd"))?;
    let field = |row: &[String], index: usize| row.get(index).cloned();
    let Some(login) = accounts
        .iter()
        .find(|row| row.get(2).is_some_and(|uid| uid == "1000"))
    else {
        return Ok(None);
    };
    let old = login[0].clone();
    if old == new {
        return Ok(Some(old));
    }
    let home = field(login, 5).ok_or("the uid-1000 line of passwd has no home field")?;
    if let Some(taken) = accounts.iter().find(|row| row[0] == new) {
        let uid = field(taken, 2).unwrap_or_default();
        return Err(format!("uid 1000 is '{old}' and '{new}' already exists with uid {uid}: remove or rename one of them").into());
    }

    let group_taken = read_table(&etc.join("group"))?
        .iter()
        .any(|row| row[0] == new);
    for (name, members) in TABLES {
        let path = etc.join(name);
        if !path.exists() {
            continue;
        }
        let mut rows = read_table(&path)?;
        for row in &mut rows {
            if row[0] == old && !(group_taken && matches!(name, "group" | "gshadow")) {
                row[0] = new.to_owned();
            }
            for list in members {
                if let Some(list) = row.get_mut(*list) {
                    let renamed = list.split(',').map(|m| if m == old { new } else { m });
                    *list = renamed.collect::<Vec<_>>().join(",");
                }
            }
        }
        write_table(&path, &rows).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    for directory in STATE {
        let directory = root.join(directory);
        let (source, target) = (directory.join(&old), directory.join(new));
        if source.exists() && !target.exists() {
            fs::rename(&source, target).map_err(|e| format!("{}: {e}", source.display()))?;
        }
    }
    // Files keep the old home path in them; the new name finds the same directory.
    let parent = home.rsplit_once('/').map_or("", |(parent, _)| parent);
    let parent = root.join(parent.trim_start_matches('/'));
    let link = parent.join(new);
    if parent.is_dir() && link.symlink_metadata().is_err() {
        symlink(&home, &link).map_err(|e| format!("{}: {e}", link.display()))?;
    }
    Ok(Some(old))
}

/// `claim_login` under the lock useradd, usermod and passwd take (lckpwdf).
fn locked_claim(new: &str, root: &Path) -> Outcome<Option<String>> {
    let path = root.join("etc/.pwd.lock");
    let failed = |e: Error| format!("{}: {e}", path.display());
    let lock = fs::File::create(&path).map_err(failed)?;
    // SAFETY: an all-zero flock is valid: the whole file, from its start.
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = libc::F_WRLCK as _;
    // SAFETY: the descriptor is open and `range` outlives the call.
    if unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETLKW, &range) } != 0 {
        return Err(failed(Error::last_os_error()).into());
    }
    claim_login(new, root)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let (new, root) = match args {
        [new] => (new, "/"),
        [new, flag, root] if flag == "--root" => (new, root.as_str()),
        _ => {
            eprintln!("uid_enforce.py <login> [--root DIR]\n\nGives the uid-1000 login the name <login>; its home, files and password stay.");
            return 2;
        }
    };
    match locked_claim(new, Path::new(root)) {
        Ok(Some(old)) if old != *new => {
            let done = writeln!(std::io::stdout(), "The login {old} (uid 1000) is now {new}; its home, files and password are unchanged");
            if let Err(error) = done {
                eprintln!("uid_enforce: standard output: {error}");
                return 1;
            }
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!("uid_enforce: {error}");
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn machine(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for directory in ["etc", "home/fedora", "var/lib/systemd/linger"] {
            fs::create_dir_all(root.path().join(directory)).unwrap();
        }
        for (name, text) in files {
            fs::write(root.path().join(name), text).unwrap();
        }
        root
    }

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\nfedora:x:1000:1000:F é:/home/fedora:/bin/bash\nfedora2:x:1001:1001::/home/fedora2:/bin/bash";

    #[test]
    fn the_login_is_renamed_everywhere_and_a_second_run_changes_nothing() {
        let root = machine(&[
            ("etc/passwd", PASSWD),
            ("etc/shadow", "fedora:$6$x:19000:0:99999:7:::\n"),
            (
                "etc/group",
                "wheel:x:10:fedora,fedora2\nfedora:x:1000:\nshort:x\n",
            ),
            ("etc/gshadow", "wheel:::a,fedora\nfedora:!:fedora:\n"),
            ("etc/subuid", "fedora:524288:65536\n"),
            ("var/lib/systemd/linger/fedora", ""),
        ]);
        let at = |name: &str| root.path().join(name);
        let read = |name: &str| fs::read_to_string(at(name)).unwrap();
        fs::set_permissions(at("etc/shadow"), fs::Permissions::from_mode(0o600)).unwrap();
        let args = ["alice", "--root", root.path().to_str().unwrap()].map(String::from);
        assert_eq!(main(&args), 0);
        assert_eq!(read("etc/passwd"), "root:x:0:0:root:/root:/bin/bash\n\nalice:x:1000:1000:F é:/home/fedora:/bin/bash\nfedora2:x:1001:1001::/home/fedora2:/bin/bash\n");
        assert_eq!(read("etc/shadow"), "alice:$6$x:19000:0:99999:7:::\n");
        assert_eq!(
            fs::metadata(at("etc/shadow")).unwrap().mode() & 0o7777,
            0o600,
            "the mode stays"
        );
        assert_eq!(
            read("etc/group"),
            "wheel:x:10:alice,fedora2\nalice:x:1000:\nshort:x\n"
        );
        assert_eq!(read("etc/gshadow"), "wheel:::a,alice\nalice:!:alice:\n");
        assert_eq!(read("etc/subuid"), "alice:524288:65536\n");
        assert!(at("var/lib/systemd/linger/alice").exists());
        assert_eq!(
            fs::read_link(at("home/alice")).unwrap(),
            Path::new("/home/fedora")
        );
        let inode = fs::metadata(at("etc/passwd")).unwrap().ino();
        assert_eq!(
            claim_login("alice", root.path()).unwrap().as_deref(),
            Some("alice")
        );
        assert_eq!(fs::metadata(at("etc/passwd")).unwrap().ino(), inode);
    }

    #[test]
    fn a_group_that_has_the_name_keeps_it() {
        let group = "fedora:x:1000:\nalice:x:1002:fedora\n";
        let root = machine(&[("etc/passwd", PASSWD), ("etc/group", group)]);
        claim_login("alice", root.path()).unwrap();
        let text = fs::read_to_string(root.path().join("etc/group")).unwrap();
        assert_eq!(text, "fedora:x:1000:\nalice:x:1002:alice\n");
    }

    #[test]
    fn refusals_change_nothing() {
        let root = machine(&[
            ("etc/passwd", PASSWD),
            ("etc/group", "fedora:x:1000:fedora\n"),
        ]);
        let long = "a".repeat(33);
        for name in [
            "", "root", "mios", "core", "Alice", "1a", "-a", "a b", "a\n", "a:b", &long,
        ] {
            assert!(claim_login(name, root.path()).is_err(), "{name:?}");
        }
        assert_eq!(
            claim_login("fedora2", root.path()).unwrap_err().to_string(),
            "uid 1000 is 'fedora' and 'fedora2' already exists with uid 1001: remove or rename one of them"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("etc/passwd")).unwrap(),
            PASSWD
        );
        assert_eq!(main(&["a".into(), "--rot".into(), "/x".into()]), 2);
    }
}
