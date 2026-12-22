// AI-hint: Creates the machine's container secrets file and one private file per service, tightens secret file modes, and prints rotated keys.
// AI-related: usr/lib/systemd/system/mios-secret-init.service, usr/libexec/mios/sec/rotate-quadlet-secrets.py, tests/test-sec.py
use crate::support::{quiet_pipe, Json, Outcome};
use std::{
    fs::{self, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub const TOOLS: &[crate::Tool] = &[(PROGRAM, main)];

const PROGRAM: &str = "rotate-quadlet-secrets.py";
const USAGE: &str = "usage: rotate-quadlet-secrets.py [-h] [--init] [--audit] [--rotate ROTATE]
                                 [--secrets-file SECRETS_FILE]
                                 [--secrets-dir SECRETS_DIR] [--json]";
const HELP: &str = "
MiOS Quadlet Secrets Permission Hardening and Rotation Engine.

options:
  -h, --help            show this help message and exit
  --init                Initialize /etc/mios/secrets.env non-destructively.
  --audit               Audit and harden permissions in secrets directory.
  --rotate ROTATE       Generate rotated credential for specified key.
  --secrets-file SECRETS_FILE
                        Target secrets.env file path.
  --secrets-dir SECRETS_DIR
                        Target secrets directory.
  --json                Output results in JSON format.";

/// The header name is itself the secret: only the sign-in and the account sync know it, so no client can set it.
const SIGNIN_HEADER: &str = "WEBUI_AUTH_TRUSTED_EMAIL_HEADER";
// The identity password is deliberately absent: a generated login would lock the operator out of every surface.
const KEYS: [&str; 8] = [
    "POSTGRES_PASSWORD",
    "HA_PASSWORD",
    "POSTGRESQL_PASSWORD",
    "K3S_TOKEN",
    "RAG_OPENAI_API_KEY",
    "WEBUI_SECRET_KEY",
    "SEARXNG_SECRET",
    SIGNIN_HEADER,
];
/// Each service reads its key from a file of its own, so no container sees the keys of the others.
const SERVICE_FILES: [(&str, &str); 5] = [
    ("k3s.env", "K3S_TOKEN"),
    ("open-webui.env", "WEBUI_SECRET_KEY"),
    ("searxng.env", "SEARXNG_SECRET"),
    ("open-webui-signin.env", SIGNIN_HEADER),
    ("open-webui-rag.env", "RAG_OPENAI_API_KEY"),
];

type Secrets = Vec<(String, String)>;

/// Name the file an error is about: the unit's journal shows nothing else to go by.
fn about(path: &Path) -> impl Fn(io::Error) -> io::Error + '_ {
    move |error| io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// `count` random bytes in hex. getrandom waits for the kernel's pool, which /dev/urandom does not do at first boot.
fn random_hex(count: usize) -> io::Result<String> {
    let mut bytes = vec![0u8; count];
    let mut filled = 0;
    while filled < count {
        let rest = &mut bytes[filled..];
        // SAFETY: the pointer and length describe `rest`, which outlives the call.
        match unsafe { libc::getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) } {
            got if got > 0 => filled += got as usize,
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// An empty 0600 file beside `path`, removed unless it is put in place.
fn stage(path: &Path) -> io::Result<tempfile::NamedTempFile> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let staged = tempfile::Builder::new()
        .prefix(".mios-secrets-")
        .suffix(".tmp")
        .tempfile_in(folder.unwrap_or(Path::new(".")))?;
    staged
        .as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    Ok(staged)
}

/// Put a complete 0600 file in place in one step.
fn publish(path: &Path, text: &str) -> io::Result<()> {
    let mut staged = stage(path)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}

/// Fill in the missing keys. A file that cannot be read is an error, never a reason to make new keys.
fn init(path: &Path) -> Outcome<Secrets> {
    if path.is_symlink() {
        return Err("refusing a symbolic-link secrets file".into());
    }
    let mut found = Secrets::new();
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path);
    let mut changed = match opened {
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Err(error) => return Err(about(path)(error).into()),
        Ok(mut file) => {
            let mut text = String::new();
            file.read_to_string(&mut text).map_err(about(path))?;
            for line in text.split(['\n', '\r']).map(str::trim) {
                if let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with('#'))
                {
                    set(&mut found, key.trim(), value.trim().to_owned());
                }
            }
            false
        }
    };
    for key in KEYS {
        if found.iter().any(|row| row.0 == key && !row.1.is_empty()) {
            continue;
        }
        let value = if key == SIGNIN_HEADER {
            format!("X-MiOS-Signin-{}", random_hex(16)?)
        } else {
            random_hex(32)?
        };
        set(&mut found, key, value);
        changed = true;
    }
    if !changed {
        fs::set_permissions(path, Permissions::from_mode(0o600)).map_err(about(path))?;
        return Ok(found);
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(about(folder))?;
    }
    let mut text = String::from(
        "# MiOS Container Secrets Environment File (0600)\n# Managed by mios-secret-init / rotate-quadlet-secrets.py\n",
    );
    for (key, value) in &found {
        text.push_str(&format!("{key}={value}\n"));
    }
    publish(path, &text).map_err(about(path))?;
    Ok(found)
}

/// A repeated key keeps its first place and takes the last value.
fn set(rows: &mut Secrets, key: &str, value: String) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.to_owned(), value)),
    }
}

/// Give each service its own key; a file that already holds it privately is left alone.
fn write_service_files(secrets: &Secrets, folder: &Path) -> io::Result<()> {
    if !folder.is_dir() {
        if let Some(parent) = folder.parent() {
            fs::create_dir_all(parent).map_err(about(parent))?;
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(folder)
            .map_err(about(folder))?;
    }
    for (name, key) in SERVICE_FILES {
        let path = folder.join(name);
        for (_, value) in secrets.iter().filter(|row| row.0 == key) {
            let line = format!("{key}={value}\n");
            match fs::read_to_string(&path) {
                Ok(text) if text == line && fs::metadata(&path)?.mode() & 0o7777 == 0o600 => {}
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(about(&path)(error))
                }
                _ => publish(&path, &line).map_err(about(&path))?,
            }
        }
    }
    Ok(())
}

/// Set every .env and .secret file under `folder` to 0600 and list the ones that were not.
fn harden(folder: &Path, fixed: &mut Vec<Json>) -> io::Result<()> {
    // A folder that cannot be listed is passed over; a file that cannot be fixed is an error.
    // The files of a folder come before those of its subfolders, so an error deep down leaves none of them open.
    let mut folders = Vec::new();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !path.is_symlink() {
                folders.push(path);
            }
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.ends_with(".env") || name.ends_with(".secret"))
            && fs::metadata(&path).map_err(about(&path))?.mode() & 0o7777 != 0o600
        {
            fs::set_permissions(&path, Permissions::from_mode(0o600)).map_err(about(&path))?;
            fixed.push(Json::Str(path.to_string_lossy().into_owned()));
        }
    }
    for path in folders {
        harden(&path, fixed)?;
    }
    Ok(())
}

struct Options {
    init: bool,
    audit: bool,
    json: bool,
    rotate: String,
    file: String,
    folder: String,
}

/// None asks for the help text.
fn parse(args: &[String]) -> Result<Option<Options>, String> {
    const FLAGS: [&str; 7] = [
        "--help",
        "--init",
        "--audit",
        "--json",
        "--rotate",
        "--secrets-file",
        "--secrets-dir",
    ];
    let mut options = Options {
        init: false,
        audit: false,
        json: false,
        rotate: String::new(),
        file: "/etc/mios/secrets.env".into(),
        folder: "/etc/mios/secrets".into(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "-h" {
            return Ok(None);
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        // Any unambiguous beginning of a flag names it.
        let mut hits = FLAGS
            .iter()
            .filter(|flag| name.len() > 2 && flag.starts_with(name));
        let (Some(&flag), None) = (hits.next(), hits.next()) else {
            return Err(format!("unrecognized arguments: {name}"));
        };
        let target = match flag {
            "--rotate" => &mut options.rotate,
            "--secrets-file" => &mut options.file,
            "--secrets-dir" => &mut options.folder,
            _ if inline.is_some() => return Err(format!("argument {flag}: takes no value")),
            "--help" => return Ok(None),
            "--init" => {
                options.init = true;
                continue;
            }
            "--audit" => {
                options.audit = true;
                continue;
            }
            _ => {
                options.json = true;
                continue;
            }
        };
        *target = inline
            .or_else(|| {
                args.next()
                    .map(String::as_str)
                    .filter(|value| !value.starts_with('-'))
            })
            .ok_or_else(|| format!("argument {flag}: expected one argument"))?
            .to_owned();
    }
    Ok(Some(options))
}

fn act(options: &Options) -> Outcome<String> {
    let text = |value: &str| Json::Str(value.to_owned());
    let (report, line) = if options.init {
        let secrets = init(Path::new(&options.file))?;
        write_service_files(&secrets, Path::new(&options.folder))?;
        (
            vec![
                ("status", text("ok")),
                ("secrets_file", text(&options.file)),
                ("key_count", Json::Int(secrets.len() as i64)),
            ],
            format!(
                "[secrets-init] Initialized {} with {} keys (mode 0600)",
                options.file,
                secrets.len()
            ),
        )
    } else if options.audit {
        let mut fixed = Vec::new();
        harden(Path::new(&options.folder), &mut fixed)?;
        let count = fixed.len();
        (
            vec![
                ("status", text("ok")),
                ("fixed_count", Json::Int(count as i64)),
                ("fixed_files", Json::List(fixed)),
            ],
            format!("[secrets-audit] Hardened {count} file(s) to mode 0600"),
        )
    } else if !options.rotate.is_empty() {
        let token = random_hex(32)?;
        let line = format!("{}={token}", options.rotate);
        (
            vec![
                ("key", text(&options.rotate)),
                ("token", Json::Str(token)),
                ("line", text(line.trim())),
            ],
            line,
        )
    } else {
        return Ok(format!("{USAGE}\n{HELP}"));
    };
    if !options.json {
        return Ok(line);
    }
    let rows = report.into_iter().map(|(key, value)| (key.into(), value));
    Ok(Json::Dict(rows.collect()).pretty(2, false, true))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let result = match parse(args) {
        Err(error) => {
            eprintln!("{USAGE}\n{PROGRAM}: error: {error}");
            return 2;
        }
        Ok(None) => Ok(format!("{USAGE}\n{HELP}")),
        Ok(Some(options)) => act(&options),
    };
    match result.and_then(|text| Ok(writeln!(io::stdout(), "{text}")?)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn call(args: &[&str]) -> Outcome<String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        act(&parse(&args)?.ok_or("help")?)
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    /// Leave `path` readable for everyone.
    fn open_up(path: &Path) {
        fs::set_permissions(path, Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn secret_files_are_created_once_and_kept_private() {
        let home = tempfile::tempdir().unwrap();
        let (file, folder) = (home.path().join("s.env"), home.path().join("d/secrets"));
        fs::write(&file, "FOO = a=b \n#x\nK3S_TOKEN=keep\nHA_PASSWORD=\n").unwrap();
        open_up(&file);
        let args = [
            "--init",
            "--json",
            "--secrets-file",
            file.to_str().unwrap(),
            "--secrets-dir",
            folder.to_str().unwrap(),
        ];
        let expected = format!(
            "{{\n  \"status\": \"ok\",\n  \"secrets_file\": \"{}\",\n  \"key_count\": 9\n}}",
            file.display()
        );
        assert_eq!(call(&args).unwrap(), expected);
        let text = fs::read_to_string(&file).unwrap();
        let hidden = regex::Regex::new("(?m)[0-9a-f]{64}$|[0-9a-f]{32}$").unwrap();
        assert_eq!(
            hidden.replace_all(&text, "HEX"),
            "# MiOS Container Secrets Environment File (0600)\n# Managed by mios-secret-init / rotate-quadlet-secrets.py\nFOO=a=b\nK3S_TOKEN=keep\nHA_PASSWORD=HEX\nPOSTGRES_PASSWORD=HEX\nPOSTGRESQL_PASSWORD=HEX\nRAG_OPENAI_API_KEY=HEX\nWEBUI_SECRET_KEY=HEX\nSEARXNG_SECRET=HEX\nWEBUI_AUTH_TRUSTED_EMAIL_HEADER=X-MiOS-Signin-HEX\n"
        );
        assert_eq!((mode(&file), mode(&folder)), (0o600, 0o700));
        let read = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
        for (name, key) in SERVICE_FILES {
            let line = read(name);
            assert!(line.starts_with(&format!("{key}=")), "{name}");
            assert!(text.contains(&line), "{name}");
            assert_eq!(mode(&folder.join(name)), 0o600, "{name}");
        }
        // A second run changes no key and replaces only the file whose mode drifted.
        let k3s = folder.join("k3s.env");
        let inodes =
            || [&k3s, &folder.join("searxng.env")].map(|path| fs::metadata(path).unwrap().ino());
        let before = inodes();
        open_up(&k3s);
        open_up(&file);
        call(&args).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        assert_eq!((mode(&file), mode(&k3s)), (0o600, 0o600));
        let after = inodes();
        assert_ne!(after[0], before[0]);
        assert_eq!(after[1], before[1]);

        // An absent file is created; after that a changed key replaces its own service's file only.
        let mut keys = init(&home.path().join("new.env")).unwrap();
        write_service_files(&keys, &folder).unwrap();
        let before = SERVICE_FILES.map(|(name, _)| read(name));
        set(&mut keys, "SEARXNG_SECRET", "new".into());
        write_service_files(&keys, &folder).unwrap();
        for ((name, _), old) in SERVICE_FILES.iter().zip(&before) {
            assert_eq!(read(name) != *old, *name == "searxng.env", "{name}");
        }
        assert_eq!(read("searxng.env"), "SEARXNG_SECRET=new\n");

        // A key that cannot be put in place leaves what was there, and no draft.
        let taken = home.path().join("taken");
        fs::create_dir_all(taken.join("kept")).unwrap();
        assert!(publish(&taken, "SECRET=1\n").is_err());
        assert!(taken.join("kept").is_dir());
        // s.env, d, new.env and taken: the writes that worked left no draft either.
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 4);

        // An unreadable or linked file is refused and left alone.
        let refused = home.path().join("refused");
        fs::create_dir(&refused).unwrap();
        let (bad, link) = (refused.join("bad.env"), refused.join("link.env"));
        fs::write(&bad, b"POSTGRES_PASSWORD=\xff\n").unwrap();
        symlink(&bad, &link).unwrap();
        for file in [&bad, &link] {
            assert!(init(file).is_err(), "{}", file.display());
        }
        assert_eq!(fs::read(&bad).unwrap(), b"POSTGRES_PASSWORD=\xff\n");
        assert_eq!(fs::read_dir(&refused).unwrap().count(), 2);

        // The audit tightens secret files only.
        let top = home.path().join("audit");
        let nested = top.join("in");
        fs::create_dir_all(&nested).unwrap();
        let loose = |path: &Path| {
            fs::write(path, "").unwrap();
            open_up(path);
        };
        for name in ["a.env", "b.secret", "c.txt"] {
            loose(&nested.join(name));
        }
        let args = ["--audit", "--secrets-dir", top.to_str().unwrap()];
        assert_eq!(
            call(&args).unwrap(),
            "[secrets-audit] Hardened 2 file(s) to mode 0600"
        );
        assert_eq!(mode(&nested.join("a.env")), 0o600);
        assert_eq!(mode(&nested.join("c.txt")), 0o644);
        // A broken link in a subfolder fails the audit by name, after the files above it were tightened.
        symlink("nowhere", nested.join("x.env")).unwrap();
        let above: Vec<_> = (0..20).map(|n| top.join(format!("{n}.env"))).collect();
        for path in &above {
            loose(path);
        }
        assert!(call(&args).unwrap_err().to_string().contains("in/x.env"));
        assert!(above.iter().all(|path| mode(path) == 0o600));
    }

    #[test]
    fn rotate_prints_a_new_key_and_bad_arguments_are_refused() {
        let (one, two) = (call(&["--rot", "K"]), call(&["--rotate=K"]));
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(one.starts_with("K=") && one.len() == 66 && one != two);
        let made: std::collections::HashSet<_> =
            (0..1000).map(|_| random_hex(32).unwrap()).collect();
        assert_eq!(made.len(), 1000);
        for args in [&["--bogus"][..], &["--rotate"], &["--secrets", "x"], &["x"]] {
            assert!(call(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn from_test_mios_owui_accounts() {
        let home = tempfile::tempdir().unwrap();
        let names = ["a", "b"].map(|machine| {
            let folder = home.path().join(machine);
            write_service_files(&init(&folder.join("s.env")).unwrap(), &folder).unwrap();
            let file = folder.join("open-webui-signin.env");
            crate::shared::mios_owui_accounts::read_header_name(file.to_str().unwrap())
        });
        assert_ne!(names[0], names[1]);
        assert!(
            names
                .iter()
                .all(|name| name.len() == "X-MiOS-Signin-".len() + 32),
            "{names:?}"
        );
    }

    #[test]
    fn from_test_sec() {
        let home = tempfile::tempdir().unwrap();
        let count = |path: &Path| fs::read_dir(path).unwrap().count();
        // A new file is private and out of sight before the first secret is in it.
        let (file, held) = (home.path().join("s.env"), home.path().join("held"));
        let staged = stage(&file).unwrap();
        assert_eq!((mode(staged.path()), staged.path() == file), (0o600, false));
        assert_eq!(
            (fs::read(staged.path()).unwrap().len(), file.exists()),
            (0, false)
        );
        drop(staged);
        assert_eq!(count(home.path()), 0);
        // An existing one is replaced as a whole, never written in place.
        fs::write(&file, "K3S_TOKEN=keep\n").unwrap();
        fs::hard_link(&file, &held).unwrap();
        let mut keys = init(&file).unwrap();
        assert_eq!(fs::read_to_string(&held).unwrap(), "K3S_TOKEN=keep\n");
        assert_eq!(keys[0], ("K3S_TOKEN".into(), "keep".into()));
        assert_eq!(count(home.path()), 2);
        // A file that cannot be put in place is an error, and nothing else changes.
        let taken = home.path().join("taken");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("x"), "").unwrap();
        assert!(publish(&taken, "K=secret\n").is_err());
        assert_eq!((count(home.path()), count(&taken)), (3, 1));
        // A file that is there but cannot be opened is not taken for a missing one.
        let shut = home.path().join("shut");
        let _socket = std::os::unix::net::UnixListener::bind(&shut).unwrap();
        assert!(init(&shut).is_err());
        assert!(!shut.is_file() && shut.exists());
        fs::remove_file(&shut).unwrap();
        // A changed key rewrites the file of its own service only.
        let folder = home.path().join("secrets");
        let inodes =
            || SERVICE_FILES.map(|(name, _)| fs::metadata(folder.join(name)).unwrap().ino());
        write_service_files(&keys, &folder).unwrap();
        assert_eq!(count(&folder), SERVICE_FILES.len());
        let before = inodes();
        set(&mut keys, "SEARXNG_SECRET", "new".into());
        write_service_files(&keys, &folder).unwrap();
        let searxng = fs::read_to_string(folder.join("searxng.env")).unwrap();
        assert_eq!(searxng, "SEARXNG_SECRET=new\n");
        for ((name, _), (old, new)) in SERVICE_FILES.iter().zip(before.iter().zip(inodes())) {
            assert_eq!(*old != new, *name == "searxng.env", "{name}");
        }
        let drawn: std::collections::HashSet<_> =
            (0..1000).map(|_| random_hex(32).unwrap()).collect();
        assert_eq!(drawn.len(), 1000);
    }
}
