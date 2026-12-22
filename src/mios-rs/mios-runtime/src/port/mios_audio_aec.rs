// AI-hint: Pulls missing bound images at first boot, checks the self-rebuild's host tools, and keeps a private redacted copy of an image build's journal.
// AI-related: usr/lib/systemd/system/mios-bound-images-firstboot.service, usr/libexec/mios/mios-build-driver, usr/libexec/mios/mios-mon.py, usr/share/mios/mios.toml
use crate::support::{at, config, Outcome};
use regex::Regex;
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::{ChildStdin, Command, ExitStatus, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-bound-images-firstboot", bound_images),
    ("mios-build-deps", build_deps),
    ("mios-build-journal", build_journal),
];

/// A line for the boot journal; losing the log must not stop provisioning.
macro_rules! say {
    ($($part:tt)*) => { let _ = writeln!(io::stdout(), $($part)*); };
}

/// Always 0: a missing registry, runtime or invalid configuration must never block boot.
fn bound_images(_: &[String]) -> i32 {
    let input =
        |name, fallback: &str| PathBuf::from(env::var_os(name).unwrap_or_else(|| fallback.into()));
    let sentinel =
        input("MIOS_BOUND_IMAGES_STATE_DIR", "/var/lib/mios").join(".bound-images-firstboot-done");
    if sentinel.exists() {
        say!(
            "Sentinel {} exists. Bound images provisioner already completed.",
            sentinel.display()
        );
        return 0;
    }
    let tsv = input(
        "MIOS_BOUND_IMAGES_TSV",
        "/usr/share/mios/artifacts/sbom/bound-images.tsv",
    );
    let policy = input("MIOS_CONTAINERS_POLICY", "/usr/lib/containers/policy.json");
    if let Err(error) = config().and_then(|cfg| provision(&cfg, "podman", &tsv, &policy, &sentinel))
    {
        say!("WARN: bound image provisioning incomplete: {error}; sentinel NOT written.");
    }
    0
}

fn provision(
    cfg: &toml::Value,
    podman: &str,
    tsv: &Path,
    policy: &Path,
    sentinel: &Path,
) -> Outcome<()> {
    let flag = |table: &str, key: &str| match at(cfg, table).and_then(|t| t.get(key)) {
        None => Ok(true),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("[{table}].{key} must be a boolean")),
    };
    if !at(cfg, "ai").is_some_and(toml::Value::is_table) {
        return Err("[ai] must be a table".into());
    }
    if !flag("ai", "firstboot_pulls")? {
        say!("[ai].firstboot_pulls is false: no bound image is pulled");
        return Ok(());
    }
    let pin = flag("security.sigstore", "firstboot_digest_pin")?;
    let images = match at(cfg, "ai.firstboot_bound_images") {
        None => &[][..],
        Some(value) => value
            .as_array()
            .ok_or("[ai].firstboot_bound_images must be an array")?,
    };
    say!("Found {} bound images.", images.len());
    let mut failures = 0;
    for entry in images {
        let name = entry.get("image").and_then(toml::Value::as_str);
        let Some(name) = name.filter(|n| !n.is_empty() && *n == n.trim() && !n.starts_with('-'))
        else {
            say!("WARN: invalid firstboot_bound_images entry");
            failures += 1;
            continue;
        };
        // An available local image remains useful when its registry is offline.
        let done = match quietly(podman, &["image", "exists", name]) {
            Ok(true) => {
                say!("Already available: {name}");
                continue;
            }
            Ok(false) => {
                let digest = if pin {
                    recorded_digest(tsv, name)?
                } else {
                    None
                };
                match digest {
                    Some(digest) => pull_pinned(podman, policy, name, &digest),
                    None => {
                        if pin {
                            say!(
                                "WARN: no bake-recorded digest for {name}; tag pull (degrade-open)"
                            );
                        }
                        pull_tag(podman, name)
                    }
                }
            }
            Err(error) => Err(error),
        };
        if !done.unwrap_or_else(|error| {
            say!("WARN: Failed to provision {name}: {error}");
            false
        }) {
            failures += 1;
        }
    }
    if failures > 0 {
        say!("Bound image provisioning incomplete ({failures} failure(s)); sentinel NOT written.");
        return Ok(());
    }
    if let Some(parent) = sentinel.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sentinel)?;
    say!("First-boot bound images provisioning complete (sentinel written).");
    Ok(())
}

/// The digest the bake recorded for `name`; none when unrecorded or `local`.
fn recorded_digest(tsv: &Path, name: &str) -> io::Result<Option<String>> {
    let rows = match fs::read_to_string(tsv) {
        // A damaged record must not turn a pinned pull into a tag pull.
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(error),
        rows => rows.unwrap_or_default(),
    };
    let is_digest = |text: &&str| {
        text.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    Ok(rows.lines().find_map(|row| {
        let mut cols = row.split('\t');
        let named = cols.next() == Some(name);
        cols.next()
            .filter(|digest| named && is_digest(digest))
            .map(str::to_owned)
    }))
}

/// Image name without tag or digest (a ':' after the last '/' is a tag).
fn repo_of(name: &str) -> &str {
    let name = name.split('@').next().unwrap_or(name);
    let tail = name.rfind('/').map_or(0, |slash| slash + 1);
    name[tail..]
        .find(':')
        .map_or(name, |colon| &name[..tail + colon])
}

fn code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0))
}

/// Whether this podman command succeeds; its output is dropped.
fn quietly(podman: &str, args: &[&str]) -> io::Result<bool> {
    let mut command = Command::new(podman);
    command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command.status()?.success())
}

fn pull_tag(podman: &str, name: &str) -> io::Result<bool> {
    say!("Pulling {name}...");
    let status = Command::new(podman).args(["pull", name]).status()?;
    if !status.success() {
        say!("WARN: Failed to pull {name} (exit {})", code(status));
        return Ok(false);
    }
    if !quietly(podman, &["image", "exists", name])? {
        say!("WARN: Pulled image is unavailable: {name}");
        return Ok(false);
    }
    say!("Successfully pulled {name}");
    Ok(true)
}

/// Pull by digest under the on-disk signature policy, verify, tag; a mismatch removes the pulled ref.
fn pull_pinned(podman: &str, policy: &Path, name: &str, digest: &str) -> io::Result<bool> {
    say!("Pulling {name} pinned to {digest}...");
    let reference = format!("{}@{digest}", repo_of(name));
    let mut pull = Command::new(podman);
    pull.arg("pull");
    if policy.is_file() {
        pull.arg("--signature-policy").arg(policy);
    }
    let status = pull.arg(&reference).status()?;
    if !status.success() {
        say!(
            "WARN: pinned pull failed for {reference} (exit {})",
            code(status)
        );
        return Ok(false);
    }
    let seen = Command::new(podman)
        .args(["image", "inspect", &reference, "--format", "{{.Digest}}"])
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()?;
    let seen = String::from_utf8_lossy(&seen.stdout);
    let seen = seen.trim();
    if seen != digest {
        let seen = if seen.is_empty() { "unknown" } else { seen };
        say!("ERROR: digest mismatch for {name}: recorded {digest}, pulled {seen}; aborting");
        quietly(podman, &["rmi", "--force", &reference])?;
        return Ok(false);
    }
    let mut tag = Command::new(podman);
    tag.args(["tag", &reference, name]);
    if name != reference && !tag.status()?.success() {
        return Ok(false);
    }
    say!("Successfully pulled {name} (digest verified)");
    Ok(true)
}

fn build_deps(args: &[String]) -> i32 {
    let toml = args.first().map(PathBuf::from).unwrap_or_else(|| {
        env::var_os("MIOS_VENDOR_TOML")
            .unwrap_or_else(|| "/usr/share/mios/mios.toml".into())
            .into()
    });
    let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    // An empty PATH has no directories; split_paths would yield the current one.
    let dirs: Vec<_> = env::split_paths(&path)
        .filter(|_| !path.is_empty())
        .collect();
    match missing_tools(&toml, &dirs) {
        Ok(problems) => {
            for problem in &problems {
                let _ = writeln!(io::stderr(), "{problem}");
            }
            i32::from(!problems.is_empty())
        }
        Err(error) => {
            let _ = writeln!(io::stderr(), "mios-build-deps: {}: {error}", toml.display());
            1
        }
    }
}

/// One line for each `[build.selfhost.tools]` entry (tool = package) that is not on PATH.
fn missing_tools(toml: &Path, dirs: &[PathBuf]) -> Outcome<Vec<String>> {
    let data: toml::Value = toml::from_str(&fs::read_to_string(toml)?)?;
    // A malformed table must fail the preflight, never pass it as nothing to check.
    for table in ["build.selfhost", "build.selfhost.tools"] {
        if at(&data, table).is_some_and(|value| !value.is_table()) {
            return Err(format!("[{table}] must be a table").into());
        }
    }
    let key = at(&data, "build.selfhost.package_key")
        .map_or(Some("packages.self-build.pkgs"), toml::Value::as_str)
        .filter(|key| key.contains('.'))
        .ok_or("[build.selfhost].package_key must be a dotted name")?;
    let carried = at(&data, key).and_then(toml::Value::as_array);
    let Some(tools) = at(&data, "build.selfhost.tools").and_then(toml::Value::as_table) else {
        return Ok(Vec::new());
    };
    let mut problems = Vec::new();
    for (tool, package) in tools {
        if dirs.iter().any(|dir| executable(&dir.join(tool))) {
            continue;
        }
        let how = if carried.is_some_and(|list| list.contains(package)) {
            "listed but not installed in this image"
        } else {
            "absent from that list: add it"
        };
        let package = package
            .as_str()
            .ok_or("a tool's package must be a string")?;
        problems.push(format!(
            "missing build dependency: {tool} (package {package}); SSOT key {key} -- {how}"
        ));
    }
    problems.sort();
    Ok(problems)
}

fn executable(path: &Path) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|name| {
        // SAFETY: `name` is a NUL-terminated string that outlives the call.
        !path.is_dir() && unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0
    })
}

const JOURNAL_USAGE: &str = "usage: mios-build-journal [-h] {follow,mirror,receive} unit";

fn build_journal(args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        say!("{JOURNAL_USAGE}");
        return 0;
    }
    let done = match args {
        [mode, unit] if is_build_unit(unit) => match mode.as_str() {
            "follow" => journal_dir().and_then(|dir| save(&dir, unit, |out| follow(unit, out))),
            "receive" => journal_dir().and_then(|dir| save(&dir, unit, receive)),
            "mirror" => mirror(unit),
            _ => return journal_misuse("mode must be follow, mirror or receive"),
        },
        [_, _] => return journal_misuse("expected a PS5 image build unit"),
        _ => return journal_misuse("mode and unit are required"),
    };
    if let Err(error) = done {
        let _ = writeln!(io::stderr(), "mios-build-journal: error: {error}");
        return 1;
    }
    0
}

fn journal_misuse(why: &str) -> i32 {
    let _ = writeln!(
        io::stderr(),
        "{JOURNAL_USAGE}\nmios-build-journal: error: {why}"
    );
    2
}

/// `mios-ps5-<commit>-<epoch>.service`; the name becomes a file name and a remote argument.
fn is_build_unit(unit: &str) -> bool {
    Regex::new(r"^mios-ps5-[a-f0-9]{7,40}-[0-9]{9,12}\.service$").is_ok_and(|re| re.is_match(unit))
}

fn journal_dir() -> Outcome<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".local/state")))
        .ok_or("no home directory")?;
    let root = state.join("mios/build-journals");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    let meta = fs::symlink_metadata(&root)?;
    // SAFETY: getuid has no preconditions and cannot fail.
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o077 != 0 {
        return Err("private journal directory required".into());
    }
    Ok(root)
}

type Sink<'a> = &'a mut dyn FnMut(&[u8]) -> Outcome<()>;

/// Write what `feed` sends to a private file that replaces the unit's log at the first bytes.
fn save(dir: &Path, unit: &str, feed: impl FnOnce(Sink) -> Outcome<()>) -> Outcome<()> {
    let temp = tempfile::NamedTempFile::new_in(dir)?;
    let mut file = temp.as_file().try_clone()?;
    let mut temp = Some(temp);
    feed(&mut |bytes| {
        file.write_all(bytes)?;
        if let Some(temp) = temp.take() {
            temp.persist(dir.join(format!("{unit}.log")))?;
        }
        Ok(())
    })
}

fn receive(out: Sink) -> Outcome<()> {
    let mut stdin = io::stdin().lock();
    loop {
        let block = stdin.fill_buf()?;
        let size = block.len();
        if size == 0 {
            return Ok(());
        }
        out(block)?;
        stdin.consume(size);
    }
}

fn follow(unit: &str, out: Sink) -> Outcome<()> {
    let mut redactor = Redactor::new()?;
    let mut child = Command::new("journalctl")
        .args(["-b", "--no-pager", "-u", unit, "--all"])
        .args(["--output-fields=MESSAGE", "-o", "json", "-n", "all", "-f"])
        .stdout(Stdio::piped())
        .spawn()?;
    let done = child
        .stdout
        .take()
        .ok_or_else(|| "journal follower has no output".into())
        .and_then(|pipe| {
            for record in BufReader::new(pipe).split(b'\n') {
                out(redactor.record(&record?)?.as_bytes())?;
            }
            Err("journal follower exited".into())
        });
    let _ = child.kill();
    let _ = child.wait();
    done
}

struct Redactor {
    escape: Regex,
    secret: Regex,
    key_start: Regex,
    key_end: Regex,
    in_key: bool,
}

impl Redactor {
    fn new() -> Outcome<Self> {
        Ok(Self {
            escape: Regex::new(
                r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|$))|[\x00-\x08\x0b-\x1f\x7f-\x9f]",
            )?,
            // `\p{N}`: Python's \w also takes digits such as a superscript two.
            secret: Regex::new(
                r#"(?i)(?:authorization\s*:|(?:token|password|passwd|secret|private[_-]?key|api[_-]?key|auth|credential|cookie|signing[_-]?key)[\w\p{N}-]*["']?\s*[:=]\s*\S|--(?:password|token|secret|api-key|passphrase|creds)\b|://[^/\s]+:[^/\s]+@|(?:gh[pousr]_|github_pat_|sk-|AKIA)[A-Za-z0-9_-]{12,}|[?&](?:sig|signature|x-amz-signature)=|gpg .*--export-secret)"#,
            )?,
            key_start: Regex::new("-----BEGIN .*PRIVATE KEY")?,
            key_end: Regex::new("-----END .*PRIVATE KEY")?,
            in_key: false,
        })
    }

    /// One journal record as timestamped lines without terminal escapes or secrets.
    fn record(&mut self, raw: &[u8]) -> Outcome<String> {
        const ODD: &str = "unexpected journal record";
        let record: serde_json::Value = serde_json::from_slice(raw)?;
        let message = match record.get("MESSAGE") {
            None => String::new(),
            Some(serde_json::Value::String(text)) => text.clone(),
            // journalctl gives a message that is not printable UTF-8 as a list of bytes.
            Some(bytes) => {
                let bytes: Vec<u8> = serde_json::from_value(bytes.clone()).map_err(|_| ODD)?;
                String::from_utf8_lossy(&bytes).into_owned()
            }
        };
        let micros = record.get("__REALTIME_TIMESTAMP").and_then(|v| v.as_str());
        let stamp = chrono::DateTime::from_timestamp_micros(micros.ok_or(ODD)?.parse()?)
            .ok_or(ODD)?
            .with_timezone(&chrono::Local)
            .format("%H:%M:%S");
        let mut text = String::new();
        for line in message.split('\n') {
            let line = self.escape.replace_all(line, "");
            self.in_key |= self.key_start.is_match(&line);
            // Python's case folding also reads the dotted and dotless Turkish letters as an i.
            let hidden = self.in_key || self.secret.is_match(&line.replace(['İ', 'ı'], "i"));
            self.in_key &= !self.key_end.is_match(&line);
            let shown = if hidden {
                "[sensitive line redacted]"
            } else {
                &line
            };
            text.push_str(&format!("{stamp}  {shown}\n"));
        }
        Ok(text)
    }
}

/// Send the unit's local log, and what is added to it, to `receive` on the workspace host.
fn mirror(unit: &str) -> Outcome<()> {
    let setting = |name: &str| env::var(name).map_err(|_| format!("{name} is not set"));
    let destination = setting("DESTINATION")?;
    let port: u16 = setting("PORT")?.trim().parse().unwrap_or(0);
    if port == 0 || !Regex::new(r"^[a-z_][\w-]*@[a-zA-Z0-9.-]+$")?.is_match(&destination) {
        return Err("invalid workspace endpoint".into());
    }
    let path = journal_dir()?.join(format!("{unit}.log"));
    let ssh = setting("SSH")?;
    let mut source = fs::File::open(&path)?;
    let watch = watch(&path)?;
    let mut remote = Command::new(ssh)
        .args(["-T", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes"])
        .args(["-oConnectTimeout=8", "-oServerAliveInterval=15"])
        .args(["-oServerAliveCountMax=3", "-p", &port.to_string()])
        .args([&destination, "/usr/libexec/mios/mios-build-journal"])
        .args(["receive", unit])
        .stdin(Stdio::piped())
        .spawn()?;
    let done = remote
        .stdin
        .take()
        .ok_or_else(|| "mirror has no input".into())
        .and_then(|mut pipe| send(&path, &mut source, &watch, &mut pipe));
    remote.wait()?;
    done
}

fn send(path: &Path, source: &mut fs::File, watch: &OwnedFd, pipe: &mut ChildStdin) -> Outcome<()> {
    let mut block = [0; 65536];
    loop {
        let size = source.read(&mut block)?;
        if size > 0 {
            pipe.write_all(&block[..size])
                .map_err(|error| format!("mirror disconnected: {error}"))?;
            continue;
        }
        let (ours, named) = (source.metadata()?, fs::metadata(path)?);
        if (ours.dev(), ours.ino()) != (named.dev(), named.ino()) {
            return Err("source rotated".into());
        }
        if !wait_for_change(watch, pipe)? {
            return Err("mirror disconnected".into());
        }
    }
}

/// An inotify descriptor that is readable once `path` grows or is replaced.
fn watch(path: &Path) -> Outcome<OwnedFd> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a non-negative result is a new descriptor nothing else owns; `name` outlives the call.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        // Replacing the file drops the old one's last link, which is an IN_ATTRIB event.
        let events = libc::IN_MODIFY | libc::IN_ATTRIB | libc::IN_MOVE_SELF;
        if libc::inotify_add_watch(fd.as_raw_fd(), name.as_ptr(), events) < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(fd)
    }
}

/// Sleep until the watched file changes; false once the reader of `pipe` is gone.
fn wait_for_change(watch: &OwnedFd, pipe: &ChildStdin) -> io::Result<bool> {
    let entry = |fd, events| libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let mut fds = [
        entry(watch.as_raw_fd(), libc::POLLIN),
        entry(pipe.as_raw_fd(), 0),
    ];
    let mut events = [0u8; 4096];
    // SAFETY: both pointers name live buffers of the lengths given.
    unsafe {
        if libc::poll(fds.as_mut_ptr(), 2, -1) < 0 {
            return Err(io::Error::last_os_error());
        }
        if fds[0].revents != 0 {
            libc::read(fds[0].fd, events.as_mut_ptr().cast(), events.len());
        }
    }
    Ok(fds[1].revents == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const GOOD: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn script(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The podman calls made for a one-image fleet and whether the sentinel was written; `signed` puts
    /// a signature policy on disk.
    fn provisioned(pin: bool, signed: bool, recorded: &str, pulled: &str) -> (Vec<String>, bool) {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        script(
            &file("podman"),
            &format!(
                "#!/bin/sh\ncd {}\necho \"$@\" >> log\ncase \"$1 $2\" in\n\
                 'image exists') [ -e present ] ;;\n'image inspect') echo {pulled} ;;\n\
                 pull*) : > present ;;\nesac\n",
                dir.path().display()
            ),
        );
        fs::write(
            file("tsv"),
            format!("image\tdigest\nr.x:5000/v:l\t{recorded}\n"),
        )
        .unwrap();
        let cfg = toml::from_str(&format!(
            "ai.firstboot_bound_images = [{{image = \"r.x:5000/v:l\"}}]\n\
             security.sigstore.firstboot_digest_pin = {pin}"
        ))
        .unwrap();
        let (policy, sentinel) = (file("policy.json"), file("state/done"));
        if signed {
            fs::write(&policy, "{}").unwrap();
        }
        let podman = file("podman").display().to_string();
        provision(&cfg, &podman, &file("tsv"), &policy, &sentinel).unwrap();
        let log = fs::read_to_string(file("log")).unwrap();
        let log = log.replace(&policy.display().to_string(), "POLICY");
        (log.lines().map(str::to_owned).collect(), sentinel.exists())
    }

    #[test]
    fn a_pinned_image_is_pulled_by_digest_verified_and_tagged() {
        let reference = format!("r.x:5000/v@{GOOD}");
        let (log, done) = provisioned(true, true, GOOD, GOOD);
        assert_eq!(
            log,
            [
                "image exists r.x:5000/v:l".to_owned(),
                format!("pull --signature-policy POLICY {reference}"),
                format!("image inspect {reference} --format {{{{.Digest}}}}"),
                format!("tag {reference} r.x:5000/v:l"),
            ]
        );
        assert!(done);
        let (log, done) = provisioned(true, false, GOOD, "sha256:other");
        assert_eq!(log[1], format!("pull {reference}"));
        assert_eq!(log[3..], [format!("rmi --force {reference}")]);
        assert!(!done);
    }

    #[test]
    fn an_unpinned_or_unrecorded_image_is_pulled_by_tag() {
        for (pin, recorded) in [(false, GOOD), (true, "local")] {
            let (log, done) = provisioned(pin, true, recorded, "");
            assert_eq!(log[1], "pull r.x:5000/v:l");
            assert!(done);
        }
    }

    #[test]
    fn incomplete_provisioning_never_writes_the_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        let (tsv, sentinel) = (dir.path().join("tsv"), dir.path().join("done"));
        let run = |text: &str| {
            let cfg = toml::from_str(text).unwrap();
            let podman = dir.path().join("absent").display().to_string();
            let done = provision(&cfg, &podman, &tsv, &tsv, &sentinel);
            assert_eq!(sentinel.exists(), text == "ai.firstboot_bound_images = []");
            done.map_err(|error| error.to_string())
        };
        assert_eq!(run("x = 1").unwrap_err(), "[ai] must be a table");
        assert_eq!(
            run("ai.firstboot_pulls = 'x'").unwrap_err(),
            "[ai].firstboot_pulls must be a boolean"
        );
        run("ai.firstboot_pulls = false").unwrap();
        run("ai.firstboot_bound_images = [{}, {image = '-x'}, {image = 'r/a:1'}]").unwrap();
        fs::write(&tsv, b"\xff").unwrap();
        assert!(recorded_digest(&tsv, "r/a:1").is_err());
        run("ai.firstboot_bound_images = []").unwrap();
    }

    #[test]
    fn a_missing_tool_names_its_package_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("mios.toml");
        fs::write(
            &toml,
            "[build.selfhost]\npackage_key = 'p.k.pkgs'\n[build.selfhost.tools]\n\
             zzz = 'zz-rpm'\nhere = 'x'\naaa = 'aa-rpm'\n[p.k]\npkgs = ['zz-rpm']\n",
        )
        .unwrap();
        script(&dir.path().join("here"), "");
        fs::write(dir.path().join("aaa"), "not executable").unwrap();
        assert_eq!(
            missing_tools(&toml, &[dir.path().into()]).unwrap(),
            [
                "missing build dependency: aaa (package aa-rpm); SSOT key p.k.pkgs -- absent from that list: add it",
                "missing build dependency: zzz (package zz-rpm); SSOT key p.k.pkgs -- listed but not installed in this image",
            ]
        );
        assert!(missing_tools(&dir.path().join("none"), &[]).is_err());
        for (text, fails) in [
            ("a = 1", false),
            ("build.selfhost = 'x'", true),
            ("build.selfhost.tools = 'x'", true),
            ("build.selfhost.package_key = 3", true),
            ("build.selfhost.package_key = 'x'", true),
        ] {
            fs::write(&toml, text).unwrap();
            assert_eq!(missing_tools(&toml, &[]).is_err(), fails, "{text}");
        }
    }

    #[test]
    fn journal_records_lose_escapes_and_secrets() {
        let mut redactor = Redactor::new().unwrap();
        let mut lines = |message: &str| {
            let raw =
                format!(r#"{{"__REALTIME_TIMESTAMP":"1700000000999999","MESSAGE":{message}}}"#);
            let text = redactor.record(raw.as_bytes()).unwrap();
            text.lines().map(|l| l[10..].to_owned()).collect::<Vec<_>>()
        };
        let hidden = "[sensitive line redacted]";
        assert_eq!(
            lines(r#""\u001b[31mCompiling\u001b[0m é\nTOKEN=hidden\nAuthorization: Bearer abc""#),
            ["Compiling é", hidden, hidden]
        );
        assert_eq!(lines("[104,105,255,10,45]"), ["hi\u{fffd}", "-"]);
        for text in ["git https://user:pw@host", "token²=abc", "apİ_key: abc"] {
            assert_eq!(lines(&format!("\"{text}\"")), [hidden]);
        }
        assert_eq!(lines(r#""-----BEGIN RSA PRIVATE KEY-----""#), [hidden]);
        assert_eq!(
            lines(r#""raw\n-----END RSA PRIVATE KEY-----\nok""#),
            [hidden, hidden, "ok"]
        );
        assert!(redactor.record(b"{}").is_err());
    }

    #[test]
    fn a_saved_log_is_private_and_replaces_only_on_data() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("u.log");
        save(dir.path(), "u", |out| out(b"old\n")).unwrap();
        assert!(save(dir.path(), "u", |_| Err("no data".into())).is_err());
        assert_eq!(fs::read(&log).unwrap(), b"old\n");
        save(dir.path(), "u", |out| out(b"a\n").and_then(|()| out(b"b"))).unwrap();
        assert_eq!(fs::read(&log).unwrap(), b"a\nb");
        assert_eq!(fs::metadata(&log).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(!is_build_unit("mios-ps5-abcdef0-1234567890.service.x"));
        assert!(!is_build_unit("../mios-ps5-abcdef0-1234567890.service"));
    }
}
