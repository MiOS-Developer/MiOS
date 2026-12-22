// AI-hint: `mios models`: lists the declared first-boot GGUFs against the disk, re-runs their provisioner, edits the user overlay's list and pre-seeds the store from a local mirror.
// AI-related: usr/libexec/mios/mios-models, usr/libexec/mios/mios-models-firstboot, src/mios-rs/mios-runtime/src/support.rs
use crate::support::{self, Outcome};
use mios_resolver::atomic_write::{lock_tier, write_tier, History};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{CStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::Command,
};

pub const TOOLS: &[crate::Tool] = &[("mios-models", main)];

const MODELS_DIR: &str = "/var/lib/mios/llamacpp/models";
const FIRSTBOOT: &str = "/usr/libexec/mios/mios-models-firstboot";
const SENTINEL: &str = "/var/lib/mios/.models-firstboot-done-v2";
const LEDGER: &str = "models.tsv";
const HEADER: &str = "[[ai.firstboot_models]]";

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if let Some(code) = support::standard_flags("mios-models", "mios-models -- MiOS tool", args) {
        return code;
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let user = user_toml(|key| std::env::var_os(key));
    command(&args, &user, Path::new(MODELS_DIR), declared).unwrap_or_else(|error| {
        eprintln!("mios-models: {error}");
        1
    })
}

fn command(
    args: &[&str],
    user: &Path,
    models: &Path,
    declared: impl Fn() -> Vec<(String, toml::Value)>,
) -> Outcome<i32> {
    match args[..] {
        [] => {
            println!("Usage: mios models {{list|sync|add <name> <url> [sha256] [lane]|rm <name>|cache <dir>}}");
            Ok(1)
        }
        ["list", ..] => list(&declared(), models).map(|text| {
            print!("{text}");
            0
        }),
        ["sync", ..] => sync(Path::new(FIRSTBOOT), Path::new(SENTINEL)),
        ["add", name, ref rest @ ..] => add(user, &declared(), name, rest),
        ["rm", name, ..] => remove(user, models, name),
        ["cache", from, ..] => cache(Path::new(from), models, &declared()),
        [command, ..] => {
            println!("Unknown or incomplete command: {command}");
            Ok(1)
        }
    }
}

fn at(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
        && !name.contains("..")
}

fn refuse_name(name: &str) -> Outcome<i32> {
    println!(
        "Invalid model name '{}': use letters, digits, '.', '_', '+', '-' only.",
        name.escape_debug()
    );
    Ok(2)
}

/// The user overlay `add` and `rm` write: the highest tier, so the vendor file is never edited.
fn user_toml(var: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let set = |key| var(key).filter(|value| !value.is_empty());
    set("MIOS_USER_TOML").map_or_else(
        || {
            set("XDG_CONFIG_HOME")
                .map_or_else(
                    || std::env::home_dir().unwrap_or_default().join(".config"),
                    PathBuf::from,
                )
                .join("mios/mios.toml")
        },
        PathBuf::from,
    )
}

/// The first of `keys` that holds a value other than "", 0 or false.
fn field(model: &toml::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|key| model.get(key))
        .map(|value| match value {
            toml::Value::String(text) => text.clone(),
            toml::Value::Boolean(false) | toml::Value::Integer(0) => String::new(),
            other => other.to_string(),
        })
        .find(|text| !text.is_empty())
}

/// (name, entry) of each named [ai].firstboot_models entry.
fn declared() -> Vec<(String, toml::Value)> {
    let config = support::config();
    entries(Some(&config.unwrap_or_else(|_| {
        readable(&mios_resolver::layers::resolve_layer_paths(None))
    })))
}

/// The layers without those that cannot be read or parsed: one broken or private file must not hide the rest.
fn readable(layers: &[PathBuf]) -> toml::Value {
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in layers {
        let text = fs::read_to_string(path).unwrap_or_default();
        if let Ok(layer) = toml::from_str(&text) {
            mios_resolver::merge::deep_merge(&mut merged, layer);
        }
    }
    merged
}

fn entries(config: Option<&toml::Value>) -> Vec<(String, toml::Value)> {
    config
        .and_then(|config| support::at(config, "ai.firstboot_models")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(|model| Some((field(model, &["name"])?, model.clone())))
        .collect()
}

fn list(declared: &[(String, toml::Value)], models: &Path) -> Outcome<String> {
    let mut present = BTreeMap::new();
    if models.exists() {
        for entry in fs::read_dir(models).map_err(|e| at(models, e))? {
            let path = entry?.path();
            if path.extension().is_some_and(|end| end == "gguf") && path.is_file() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let size = fs::metadata(&path)?.len() as f64 / 1_048_576.0;
                present.insert(name.into_owned(), format!("{size:.2} MB"));
            }
        }
    }
    let mut out = format!("Declared in [ai].firstboot_models: {}\n", declared.len());
    if declared.is_empty() {
        out += "  (none -- the provisioner resolves an empty list and no-ops)\n";
    }
    for (name, model) in declared {
        let lane = field(model, &["lane", "target_lane"]).unwrap_or_else(|| "-".into());
        out += &match present.get(name) {
            Some(size) => format!("  [present] {name}  ({size}, lane={lane})\n"),
            None => format!("  [MISSING] {name}  (lane={lane}) -- run `mios models sync`\n"),
        };
    }
    present.retain(|name, _| declared.iter().all(|model| model.0 != *name));
    if !present.is_empty() {
        out += &format!("\nOn disk but not declared ({}):\n", models.display());
    }
    for (name, size) in present {
        out += &format!("  [undeclared] {name}  ({size})\n");
    }
    Ok(out)
}

fn sync(firstboot: &Path, sentinel: &Path) -> Outcome<i32> {
    if sentinel.exists() {
        fs::remove_file(sentinel).map_err(|e| at(sentinel, e))?;
    }
    println!("Running mios-models-firstboot...");
    let status = Command::new(firstboot)
        .status()
        .map_err(|e| at(firstboot, e))?;
    Ok(status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1)))
}

fn read_overlay(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        text => text
            .map(|text| text.replace("\r\n", "\n"))
            .map_err(|e| at(path, e)),
    }
}

/// Replace the overlay in place of the old one, keeping its mode; a new one is private.
fn write_overlay(path: &Path, text: &str) -> io::Result<()> {
    write_tier(path, text.as_bytes(), &History::at("", 0)).map(drop)
}

fn add(path: &Path, declared: &[(String, toml::Value)], name: &str, rest: &[&str]) -> Outcome<i32> {
    let given = |index: usize| rest.get(index).copied().filter(|text| !text.is_empty());
    let Some(source) = given(0) else {
        println!("Usage: mios models add <name> <source-url> [sha256] [lane]");
        return Ok(2);
    };
    if !valid_name(name) {
        return refuse_name(name);
    }
    // These land inside TOML string literals and must not break out of the quotes.
    for (index, label) in ["source", "sha256", "lane"].into_iter().enumerate() {
        if given(index).is_some_and(|text| text.contains(|c| c < ' ' || c == '"' || c == '\\')) {
            println!(
                "Invalid {label}: control characters, quotes and backslashes are not allowed."
            );
            return Ok(2);
        }
    }
    if declared.iter().any(|model| model.0 == name) {
        println!("{name} is already declared. `mios models rm {name}` first to change it.");
        return Ok(1);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| at(parent, e))?;
    }
    let _lock = lock_tier(path)?;
    let mut text = read_overlay(path)?;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text += &format!("\n{HEADER}\nname   = \"{name}\"\nsource = \"{source}\"\n");
    text += &given(1).map_or_else(
        || "# sha256 = \"\"   # UNSET: the fetcher installs this weight unverified\n".into(),
        |sha256| format!("sha256 = \"{sha256}\"\n"),
    );
    if let Some(lane) = given(2) {
        text += &format!("lane   = \"{lane}\"\n");
    }
    write_overlay(path, &text)?;
    print!("{}", added(name, path, given(1)));
    Ok(0)
}

fn added(name: &str, path: &Path, sha256: Option<&str>) -> String {
    let warning = match sha256 {
        None => "WARNING: no sha256 given -- this model will be provisioned unverified.\n",
        Some(_) => "",
    };
    format!(
        "Added {name} to {}\n{warning}Run `mios models sync` to fetch it.\n",
        path.display()
    )
}

/// `text` without the blocks that declare `name`, or None when there are none.
fn without(text: &str, name: &str) -> Option<String> {
    let names = |line: &&str| {
        let value = line.trim().strip_prefix("name").map(str::trim_start);
        let value = value.and_then(|rest| rest.strip_prefix('=')).map(str::trim);
        value.is_some_and(|v| v == format!("\"{name}\"") || v == format!("'{name}'"))
    };
    let lines: Vec<&str> = text.lines().collect();
    let (mut out, mut from, mut removed) = (Vec::new(), 0, false);
    while from < lines.len() {
        let rest = &lines[from + 1..];
        let end = rest
            .iter()
            .position(|line| line.trim_start().starts_with('['));
        let end = from + 1 + end.unwrap_or(rest.len());
        let block = &lines[from..end];
        if block[0].trim() == HEADER && block.iter().any(names) {
            removed = true;
            while out.last().is_some_and(|line: &&str| line.trim().is_empty()) {
                out.pop();
            }
        } else {
            out.extend_from_slice(block);
        }
        from = end;
    }
    removed.then(|| out.join("\n").trim_end_matches('\n').to_owned() + "\n")
}

/// The declaration and the file are reported apart: either may be there without the other.
fn remove(path: &Path, models: &Path, name: &str) -> Outcome<i32> {
    if !valid_name(name) {
        return refuse_name(name);
    }
    let mut code = 1;
    if path.exists() {
        // Lock only to write: a weight can be removed by someone who may not edit the overlay.
        let declares = without(&read_overlay(path)?, name).is_some();
        let _lock = declares.then(|| lock_tier(path)).transpose()?;
        let text = if declares {
            without(&read_overlay(path)?, name)
        } else {
            None
        };
        if let Some(text) = text {
            write_overlay(path, &text)?;
            println!("Removed the {name} declaration from {}", path.display());
            code = 0;
        } else {
            println!("{name} is not declared in {}", path.display());
        }
    }
    let file = models.join(name);
    if file.exists() {
        fs::remove_file(&file).map_err(|e| at(&file, e))?;
        println!("Removed the file {}", file.display());
        code = 0;
    }
    Ok(code)
}

/// Copy each declared GGUF found in `from` into `models`, checked against the declared sha256, else the
/// mirror's ledger, else recorded as the operator's own word, so first boot needs no network.
pub(super) fn cache(
    from: &Path,
    models: &Path,
    declared: &[(String, toml::Value)],
) -> Outcome<i32> {
    let shown = from.display();
    if !from.is_dir() {
        println!("Error: {shown} is not a valid directory.");
        return Ok(1);
    }
    let mirror = mirror_ledger(from)?;
    fs::create_dir_all(models).map_err(|e| at(models, e))?;
    println!("Pre-seeding models from {shown} to {}...", models.display());
    let mut code = 0;
    for (name, model) in declared
        .iter()
        .map(|m| (&m.0, &m.1))
        .collect::<BTreeMap<_, _>>()
    {
        let file = from.join(name);
        if !storable(name) || !regular(&file) {
            println!("  [absent] {name} not in {shown}");
            continue;
        }
        let expected = field(model, &["sha256"])
            .map(|sha256| sha256.trim().to_lowercase())
            .filter(|sha256| !sha256.is_empty())
            .or_else(|| mirror.get(name).cloned());
        let dest = models.join(name);
        let mut kept = None;
        if regular(&dest) {
            // With no digest an existing weight is trusted only when it equals the file it would come from.
            let wanted = expected.clone().map_or_else(|| sha256(&file), Ok)?;
            kept = sha256(&dest).ok().filter(|have| *have == wanted);
            if kept.is_none() && expected.is_none() {
                println!("  existing {name} differs from {shown}; re-copying");
            }
        }
        let actual = match kept {
            Some(have) => have,
            None => {
                println!("  copying {name}...");
                let part = models.join(format!("{name}.part"));
                let mut source = File::open(&file).map_err(|e| at(&file, e))?;
                File::create(&part)
                    .and_then(|mut to| io::copy(&mut source, &mut to))
                    .map_err(|e| at(&part, e))?;
                let have = sha256(&part)?;
                if expected.as_ref().is_some_and(|wanted| *wanted != have) {
                    fs::remove_file(&part).map_err(|e| at(&part, e))?;
                    println!("  ERROR: sha256 MISMATCH for {name}; not installed");
                    code = 1;
                    continue;
                }
                publish_access(&part, models)?;
                fs::rename(&part, &dest).map_err(|e| at(&dest, e))?;
                have
            }
        };
        if expected.is_none() {
            println!(
                "  NOTE: {name} has no declared digest; recording operator-attested {}",
                &actual[..12]
            );
        }
        let source = field(model, &["source", "url"]).unwrap_or_default();
        record(&format!("{name}\t{source}\t\t{actual}\t"), models)?;
        println!("  [seeded] {name}");
    }
    println!(
        "{}",
        if code == 0 {
            "Cache pre-seed complete."
        } else {
            "Cache pre-seed finished with errors."
        }
    );
    Ok(code)
}

/// The provisioner's rule for a file name it will install.
fn storable(name: &str) -> bool {
    name == name.trim()
        && !name.contains('/')
        && !name.starts_with('.')
        && name != LEDGER
        && !name.ends_with(".part")
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn sha256(path: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    File::open(path)
        .and_then(|mut file| io::copy(&mut file, &mut hasher))
        .map_err(|e| at(path, e))?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// {name: sha256} from the mirror's ledger. An absent one is empty; a garbled one is refused, since
/// ignoring it would install unchecked what it could have caught.
fn mirror_ledger(from: &Path) -> io::Result<BTreeMap<String, String>> {
    let ledger = from.join(LEDGER);
    let text = match fs::read_to_string(&ledger) {
        Err(error) if error.kind() == ErrorKind::InvalidData => return Err(at(&ledger, error)),
        text => text.unwrap_or_default(),
    };
    let digest = |text: &str| {
        text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let rows = text.lines().skip(1).filter_map(|row| {
        let mut fields = row.split('\t');
        let name = fields.next()?;
        let sha256 = fields.nth(2).filter(|text| digest(text))?;
        Some((name.to_owned(), sha256.to_owned()))
    });
    Ok(rows.collect())
}

/// Add `row` (name, source, commit, digest) to the store's ledger unless it is there.
fn record(row: &str, models: &Path) -> Outcome<()> {
    let ledger = models.join(LEDGER);
    if ledger.is_symlink() {
        return Err("refusing symbolic-link provenance ledger".into());
    }
    let prior = match fs::read_to_string(&ledger) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            "name\tsource\tcommit\tsha256\trecorded_at\n".into()
        }
        text => text.map_err(|e| at(&ledger, e))?,
    };
    if prior.lines().any(|line| line.starts_with(row)) {
        return Ok(publish_access(&ledger, models)?);
    }
    let mut next = tempfile::Builder::new()
        .prefix(".models-ledger-")
        .tempfile_in(models)?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%z");
    writeln!(next, "{prior}{row}{now}")?;
    next.as_file().sync_all()?;
    publish_access(next.path(), models)?;
    next.persist(&ledger)?;
    Ok(())
}

/// Give a verified file its serving directory's owner, mode 0640 and the shared read-only content label.
fn publish_access(path: &Path, models: &Path) -> io::Result<()> {
    let open = |path: &Path, flags| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | flags)
            .open(path)
            .map_err(|e| at(path, e))
    };
    let owner = fs::metadata(models)?;
    let file = open(path, 0)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other(
            "refusing a linked or nonregular model artifact",
        ));
    }
    if (meta.uid(), meta.gid()) != (owner.uid(), owner.gid()) {
        fchown(&file, Some(owner.uid()), Some(owner.gid()))?;
    }
    file.set_permissions(fs::Permissions::from_mode(0o640))?;
    if Path::new("/sys/fs/selinux/enforce").is_file() {
        label(&file)?;
        label(&open(&fs::canonicalize(models)?, libc::O_DIRECTORY)?)?;
    }
    Ok(())
}

fn label(file: &File) -> io::Result<()> {
    const NAME: &CStr = c"security.selinux";
    const LABEL: &CStr = c"system_u:object_r:container_ro_file_t:s0";
    let wanted = LABEL.to_bytes_with_nul();
    let mut have = [0u8; 256];
    // SAFETY: the descriptor is open, both names are NUL-terminated and each length is its buffer's own.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            NAME.as_ptr(),
            have.as_mut_ptr().cast(),
            have.len(),
        )
    };
    let current = match usize::try_from(size) {
        Ok(size) => &have[..size],
        Err(_) => match io::Error::last_os_error() {
            // ERANGE: a label longer than the buffer is not the wanted one.
            e if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::ERANGE)) => &[],
            e => return Err(e),
        },
    };
    if current == wanted || current == LABEL.to_bytes() {
        return Ok(());
    }
    // SAFETY: as above.
    let done = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            NAME.as_ptr(),
            wanted.as_ptr().cast(),
            wanted.len(),
            0,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const GOOD: &str = "770e607624d689265ca6c44884d0807d9b054d23c473c106c72be9de08b7376c";
    const MIRROR: &str = "00154761637ca746c354a6d9cfbf1da1a92e79afa6bb127bb8a1c434e9c73170";
    const PLAIN: &str = "e46a48f2d0fe76b48397ec711ea95dfb6229794c8e7f616e6bc296a6c6cd95c7";

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn cache_list_and_sync_treat_the_store_as_declared() {
        let dir = tempfile::tempdir().unwrap();
        let [from, models, fresh, sentinel] =
            ["usb", "models", "fresh", "done"].map(|name| dir.path().join(name));
        fs::create_dir(&from).unwrap();
        let ledger =
            format!("name\tsource\tcommit\tsha256\trecorded_at\nd.gguf\tx\t\t{MIRROR}\tz\n");
        for (name, text) in [
            ("a.gguf", "good"),
            ("b.gguf", "bad"),
            ("c.gguf", "nodig"),
            ("d.gguf", "mirror"),
            (LEDGER, &ledger),
        ] {
            fs::write(from.join(name), text).unwrap();
        }
        symlink("a.gguf", from.join("s.gguf")).unwrap();
        let config = format!(
            "[ai]\nfirstboot_models = [
             {{name='a.gguf', source='http://h/a', sha256='{}', lane='l1'}},
             {{name='b.gguf', url='http://h/b', sha256='{MIRROR}', target_lane='l2'}},
             {{name='c.gguf', sha256=false, lane=0}}, {{name='d.gguf'}}, {{name='s.gguf'}}, {{name=''}}]",
            GOOD.to_uppercase()
        );
        let declared = entries(Some(&toml::from_str(&config).unwrap()));
        let fill = |models: &Path| cache(&from, models, &declared);
        assert_eq!(fill(&models).unwrap(), 1);
        fs::write(models.join("c.gguf"), "changed").unwrap();
        assert_eq!(fill(&models).unwrap(), 1);
        assert_eq!(fs::read(models.join("c.gguf")).unwrap(), b"nodig");
        assert!(!models.join("b.gguf.part").exists());
        for name in ["c.gguf", LEDGER] {
            assert_eq!(mode(&models.join(name)), 0o640, "{name}");
        }
        let ledger = fs::read_to_string(models.join(LEDGER)).unwrap();
        let rows = ledger.lines().map(|l| l.rsplit_once('\t').unwrap().0);
        assert_eq!(
            rows.collect::<Vec<_>>(),
            [
                "name\tsource\tcommit\tsha256",
                &format!("a.gguf\thttp://h/a\t\t{GOOD}"),
                &format!("c.gguf\t\t\t{PLAIN}"),
                &format!("d.gguf\t\t\t{MIRROR}"),
            ]
        );

        fs::write(models.join("u.gguf"), "z").unwrap();
        assert_eq!(
            list(&declared, &models).unwrap(),
            format!(
                "Declared in [ai].firstboot_models: 5
  [present] a.gguf  (0.00 MB, lane=l1)
  [MISSING] b.gguf  (lane=l2) -- run `mios models sync`
  [present] c.gguf  (0.00 MB, lane=-)
  [present] d.gguf  (0.00 MB, lane=-)
  [MISSING] s.gguf  (lane=-) -- run `mios models sync`

On disk but not declared ({}):
  [undeclared] u.gguf  (0.00 MB)
",
                models.display()
            )
        );

        fs::rename(models.join(LEDGER), models.join("moved")).unwrap();
        symlink("moved", models.join(LEDGER)).unwrap();
        assert_eq!(
            fill(&models).unwrap_err().to_string(),
            "refusing symbolic-link provenance ledger"
        );

        let ledger = format!("h\u{e9}\nc.gguf\t\t\t{MIRROR}\n");
        fs::write(from.join(LEDGER), ledger).unwrap();
        assert_eq!(mirror_ledger(&from).unwrap()["c.gguf"], MIRROR);
        fs::write(from.join(LEDGER), b"h\xff\n").unwrap();
        assert!(fill(&fresh).is_err());
        assert!(!fresh.exists());

        fs::write(&sentinel, "").unwrap();
        assert!(sync(&dir.path().join("no-provisioner"), &sentinel).is_err());
        assert!(!sentinel.exists());
        assert_eq!(sync(Path::new("/bin/false"), &sentinel).unwrap(), 1);
    }

    #[test]
    fn declarations_are_read_from_and_edited_in_the_layers() {
        let dir = tempfile::tempdir().unwrap();
        let layers = [
            ("v", "[ai]\nfirstboot_models=[{name='v'}]\n[a]\nb=1"),
            ("h", "[ai"),
            ("u", "[[ai.firstboot_models]]\nname='u'"),
        ]
        .map(|(name, text)| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            path
        });
        for (label, layers, names) in [
            ("a broken layer in between", &layers[..], &["u"][..]),
            ("a broken layer on top", &layers[..2], &["v"]),
            ("only a broken layer", &layers[1..2], &[]),
        ] {
            let found = entries(Some(&readable(layers))).into_iter().map(|m| m.0);
            assert_eq!(found.collect::<Vec<_>>(), names, "{label}");
        }

        let path = dir.path().join("sub/mios.toml");
        let rm = |name| remove(&path, dir.path(), name).unwrap();
        for bad in ["../x", "a/b", "-x", "..", "x;y", "x\n"] {
            assert_eq!(add(&path, &[], bad, &["u"]).unwrap(), 2, "{bad}");
            assert_eq!(rm(bad), 2, "{bad}");
        }
        for rest in [&["u\"\nname=\"y"][..], &[]] {
            assert_eq!(add(&path, &[], "x.gguf", rest).unwrap(), 2, "{rest:?}");
        }
        assert!(!path.exists());

        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(
            &path,
            "[t]\r\nk = 1\r\n\r\n[[ai.firstboot_models]]\r\n name= \"q.gguf\" \r\n\r\n[z]\r\na=2",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let model = ["http://h/x", "abc", "lane9"];
        assert_eq!(add(&path, &[], "x.gguf", &model).unwrap(), 0);
        let kept = "[t]\nk = 1\n[z]\na=2\n";
        let added = "\n[[ai.firstboot_models]]\nname   = \"x.gguf\"\n\
                     source = \"http://h/x\"\nsha256 = \"abc\"\nlane   = \"lane9\"\n";
        for (name, code, text) in [
            ("q.gguf", 0, kept.to_owned() + added),
            ("x.gguf", 0, kept.into()),
            ("x.gguf", 1, kept.into()),
        ] {
            assert_eq!(rm(name), code, "{name}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text, "{name} {code}");
        }
        assert_eq!(mode(&path), 0o640);

        // Nothing declared: the file goes and the overlay's directory is left alone.
        let (lock, weight) = (
            dir.path().join("sub/.mios.toml.lock"),
            dir.path().join("x.gguf"),
        );
        fs::remove_file(&lock).unwrap();
        fs::write(&weight, "w").unwrap();
        assert_eq!(rm("x.gguf"), 0);
        assert!(!weight.exists() && !lock.exists());
    }

    #[test]
    fn sync_clears_the_sentinel_and_returns_the_provisioners_code() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, sentinel) = (dir.path().join("fb"), dir.path().join("done"));
        fs::write(&sentinel, "").unwrap();
        assert!(sync(&tool, &sentinel).is_err());
        assert!(!sentinel.exists());
        assert_eq!(sync(Path::new("/bin/false"), &sentinel).unwrap(), 1);

        // A shell would split this path and make the marker.
        let tool = dir.path().join("fb; touch PWNED $(touch PWNED)");
        std::os::unix::fs::symlink("/bin/true", &tool).unwrap();
        assert_eq!(sync(&tool, &sentinel).unwrap(), 0);
        assert!(!Path::new("PWNED").exists());
    }

    #[test]
    fn from_test_mios_models() {
        let dir = tempfile::tempdir().unwrap();
        let [vendor, user, models, mirror] =
            ["vendor.toml", "new/mios.toml", "models", "no-such-mirror"]
                .map(|name| dir.path().join(name));
        let shipped = "[ai]\nfirstboot_models = []\n";
        fs::write(&vendor, shipped).unwrap();
        let declared = || entries(Some(&readable(&[vendor.clone(), user.clone()])));
        assert_eq!(
            list(&declared(), &models).unwrap(),
            "Declared in [ai].firstboot_models: 0\n  \
             (none -- the provisioner resolves an empty list and no-ops)\n"
        );

        let (a, b) = ("https://example.invalid/a", "https://example.invalid/b");
        let mirror = mirror.to_str().unwrap();
        // Arguments, exit code, then the (name, source, sha256, lane) entries the layers resolve to.
        type Entry<'a> = (&'a str, &'a str, Option<&'a str>, Option<&'a str>);
        let first: Entry = ("a.gguf", a, None, None);
        let second: Entry = ("b.gguf", b, Some("deadbeef"), Some("llm_light"));
        let rows: &[(&[&str], i32, &[Entry])] = &[
            (&["list"], 0, &[]),
            (&["add", "a.gguf", a], 0, &[first]),
            (
                &["add", "b.gguf", b, "deadbeef", "llm_light"],
                0,
                &[first, second],
            ),
            (&["list"], 0, &[first, second]),
            (&["add", "a.gguf", b], 1, &[first, second]),
            (&["rm", "a.gguf"], 0, &[second]),
            (&["rm", "nope.gguf"], 1, &[second]),
            (&["cache", mirror], 1, &[second]),
        ];
        for (args, code, left) in rows {
            assert_eq!(
                command(args, &user, &models, declared).unwrap(),
                *code,
                "{args:?}"
            );
            let held = declared();
            let text = |model: &toml::Value, key: &str| field(model, &[key]);
            let held: Vec<_> = held
                .iter()
                .map(|(name, model)| {
                    let source = text(model, "source").unwrap();
                    let (sha256, lane) = (text(model, "sha256"), text(model, "lane"));
                    (name.clone(), source, sha256, lane)
                })
                .collect();
            let owned = |text: Option<&str>| text.map(str::to_owned);
            let left: Vec<_> = left
                .iter()
                .map(|m| (m.0.to_owned(), m.1.to_owned(), owned(m.2), owned(m.3)))
                .collect();
            assert_eq!(held, left, "{args:?}");
            assert_eq!(fs::read_to_string(&vendor).unwrap(), shipped, "{args:?}");
            assert!(!models.exists(), "{args:?}");
        }

        for (sha256, warns) in [(None, true), (Some("deadbeef"), false)] {
            let said = added("a.gguf", &user, sha256);
            assert_eq!(said.contains("provisioned unverified"), warns, "{said}");
        }
        for (set, path) in [
            (&[("MIOS_USER_TOML", "/u.toml")][..], "/u.toml"),
            (
                &[("MIOS_USER_TOML", ""), ("XDG_CONFIG_HOME", "/xdg")],
                "/xdg/mios/mios.toml",
            ),
        ] {
            let var = |key: &str| Some(set.iter().find(|row| row.0 == key)?.1.into());
            assert_eq!(user_toml(var), Path::new(path));
        }
    }

    #[test]
    fn from_test_task_1709_no_shell_injection() {
        let dir = tempfile::tempdir().unwrap();
        let (user, marker) = (dir.path().join("mios.toml"), dir.path().join("PWNED"));
        let declared = || entries(Some(&readable(std::slice::from_ref(&user))));
        let run = |args: &[&str]| command(args, &user, dir.path(), declared).unwrap();
        let shell = format!("$(touch {})", marker.display());
        let after = format!("x; touch {}", marker.display());
        for evil in [&shell, &after, "../etc/passwd", "a/b", "-x", ".."] {
            assert!(!valid_name(evil), "{evil}");
            assert_eq!(run(&["add", evil, "http://h/x"]), 2, "{evil}");
            assert_eq!(run(&["rm", evil]), 2, "{evil}");
        }
        assert_eq!(run(&["add", "ok.gguf", "http://h/\"\nname=\"evil"]), 2);
        assert!(!user.exists());

        let source = format!("http://h/{shell}");
        assert_eq!(run(&["add", "ok.gguf", &source]), 0);
        let expected = toml::from_str(&format!("name = 'ok.gguf'\nsource = '{source}'")).unwrap();
        assert_eq!(declared(), [("ok.gguf".to_owned(), expected)]);
        assert!(!marker.exists());
    }
}
