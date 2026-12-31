// AI-hint: Tests: first-boot seeding, unit sandboxing and socket starts, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/libexec/mios/mios-ai-firstboot, usr/libexec/mios/git-root-init.sh, usr/libexec/mios/forge-firstboot.sh
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

const UNITS: &str = "usr/lib/systemd/system";
const AI: &str = "usr/libexec/mios/mios-ai-firstboot";
const ROOT_GIT: &str = "usr/libexec/mios/git-root-init.sh";
const DONE: &str = ".ai-firstboot-done";
const CLOSED_PORT: &str = "1";

fn unit(name: &str) -> &'static str {
    text(&format!("{UNITS}/{name}"))
}

/// A file from the text `from` on.
fn since(path: &str, from: &str) -> &'static str {
    let whole = text(path);
    &whole[whole
        .find(from)
        .unwrap_or_else(|| panic!("{path} has no {from:?}"))..]
}

/// The part of a file that starts with `from` and ends before `to`.
fn part(path: &str, from: &str, to: &str) -> &'static str {
    let rest = since(path, from);
    let end = rest[from.len()..].find(to);
    &rest[..from.len() + end.unwrap_or_else(|| panic!("{path}: no {to:?} after {from:?}"))]
}

fn at(path: &str) -> String {
    repo().join(path).to_string_lossy().into_owned()
}

fn both(done: &Done) -> String {
    format!("exit {}\n{}{}", done.code, done.out, done.err)
}

/// Runs one step of mios-ai-firstboot and its decision whether the first boot is done. `dir` holds the venv and the marker.
fn ai_firstboot(dir: &Path, step: &str) -> Run {
    let place = dir.display();
    let decide = since(AI, "_db_ok=1\n").replace("/var/lib/mios/", &format!("{place}/"));
    let start = "_db_seed_ok=1 _db_config_ok=1 _ggufs_ok=1 _vllm_ok=1 VLLM_MODEL=";
    let script = format!("log(){{ echo \"$*\"; }}\nVENV={place}/venv {start}\n{step}\n{decide}");
    run("bash").args(["-c", &script, &at(AI)])
}

/// What of a line of mios-ai-firstboot a booted host must never do.
fn developer_step(line: &str) -> Option<&'static str> {
    let pip = Regex::new(r"\bpip3?\b.*\binstall\b").unwrap();
    [
        (
            r"\b(dnf5?|yum|microdnf|rpm-ostree)\b.*\binstall\b",
            "package install",
        ),
        ("/mnt/", "developer path"),
        (r"72-hermes-agent\.sh", "build stage"),
        (r"\bpodman\s+run\b.*\btar\b", "copy out of an image"),
    ]
    .into_iter()
    .find(|(rule, _)| Regex::new(rule).unwrap().is_match(line))
    .map(|(_, what)| what)
    .or_else(|| (pip.is_match(line) && !line.contains("--no-index")).then_some("network pip"))
}

/// The accounts that mios-ai-firstboot sends to a database with this many owners: first parameter and SQL.
fn accounts_sent(owners: &str) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let place = dir.path().display();
    write(&dir.path().join("people.json"), "[]");
    write(
        &dir.path().join("client"),
        &format!(
            "import sys\nif '--exec-json' in sys.argv: open('{place}/sent', 'w').write(sys.stdin.read())\nelse: print({owners})\n"
        ),
    );
    write(
        &dir.path().join("host.toml"),
        "identity.default_password = 'fixture'\nautounattend.autologon_enable = false\nautounattend.accounts = [{ name = 'guest', password = 'fixture' }]\n",
    );
    let database = std::net::TcpListener::bind("127.0.0.1:0")?;
    let program = part(AI, "import os, sys, json", "\nPY_SEED")
        .replace(
            "/usr/libexec/mios/mios-pg-query",
            &format!("{place}/client"),
        )
        .replace(
            "import mios_access\n",
            &format!("import mios_access; mios_access.IMAGE_LIST = '{place}/people.json'\n"),
        );
    run("python3")
        .args(["-c", &program, &at("usr/lib/mios")])
        .env("MIOS_VENDOR_TOML", at("usr/share/mios/mios.toml"))
        .env("MIOS_HOST_TOML", dir.path().join("host.toml"))
        .env("MIOS_USER_PASSWORD_HASH", "$6$fixture")
        .env(
            "MIOS_PORTS_PGVECTOR",
            database.local_addr()?.port().to_string(),
        )
        .ok()?;
    let sent: Value = serde_json::from_str(&fs::read_to_string(dir.path().join("sent"))?)?;
    let word = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Ok(sent["statements"]
        .as_array()
        .ok_or("no statements")?
        .iter()
        .map(|one| (word(&one["params"][0]), word(&one["sql"])))
        .filter(|(_, sql)| sql.contains("INTO account "))
        .collect())
}

/// An image's Git seed with its receipt, and a deployed root that has the image's Git pointer.
struct Image {
    dir: tempfile::TempDir,
    commit: String,
    receipt: Value,
    forge: &'static str,
}
fn git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    Ok(run("git").dir(dir).args(args).ok()?.trim().into())
}
fn sha256(what: Run) -> Result<String, Box<dyn Error>> {
    Ok(what.ok()?.split(' ').next().unwrap_or_default().into())
}
impl Image {
    fn new() -> Result<Image, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let (repo, seed) = (dir.path().join("repo"), dir.path().join("source/git-seed"));
        write(&repo.join("tracked"), "source\n");
        let packs = seed.join("objects/pack");
        fs::create_dir_all(&packs)?;
        git(&repo, &["init", "-q", "--initial-branch=main"])?;
        git(&repo, &["add", "tracked"])?;
        let who = ["-c", "user.name=x", "-c", "user.email=x@example.invalid"];
        git(&repo, &[&who[..], &["commit", "-qm", "seed"]].concat())?;
        let commit = git(&repo, &["rev-parse", "HEAD"])?;
        let pack = run("git")
            .dir(&repo)
            .args(["-c", "pack.writeReverseIndex=false", "pack-objects"])
            .args([packs.join("pack").as_os_str(), "--revs".as_ref()])
            .input(&format!("{commit}\n"))
            .ok()?;
        write(&seed.join("HEAD"), "ref: refs/heads/main\n");
        for name in ["refs/heads/main", "shallow"] {
            write(&seed.join(name), &format!("{commit}\n"));
        }
        let mut sums = BTreeMap::new();
        for kind in ["pack", "idx"] {
            let name = format!("pack-{}.{kind}", pack.trim());
            let sum = sha256(run("sha256sum").args([packs.join(&name)]))?;
            sums.insert(name, sum);
        }
        let store = dir.path().join("persistent/root-git");
        let pointer = format!("gitdir: {}\n", store.display());
        let receipt = json!({
            "schema": 1, "commit": commit, "tree": git(&repo, &["rev-parse", "HEAD^{tree}"])?, "pack_sha256": sums,
            "root_git": {"metadata_path": store, "gitfile_installed": true,
                "gitfile_sha256": sha256(run("sha256sum").input(&pointer))?},
        });
        write(&dir.path().join("root/.git"), &pointer);
        write(&dir.path().join("root/tracked"), "installed\n");
        write(&dir.path().join("root/local"), "local\n");
        let image = Image {
            dir,
            commit,
            receipt,
            forge: "http://127.0.0.1:8317",
        };
        image.save();
        // Whatever the umask, only the owner may write.
        run("chmod")
            .args(["-R".as_ref(), "go-w".as_ref(), image.dir.path().as_os_str()])
            .ok()?;
        Ok(image)
    }
    fn save(&self) {
        write(&self.at("source/revision.json"), &self.receipt.to_string());
    }
    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    /// The part of git-root-init.sh that activates the seed.
    fn start(&self) -> Run {
        let program = part(ROOT_GIT, "import ctypes", "\nPYROOT");
        let place = |name| self.at(name).to_string_lossy().into_owned();
        run("python3")
            .args(["-c", program])
            .args([place("root"), place("persistent/root-git"), place("source")])
            .args(["forge", "fixture", "mios", self.forge])
    }
    fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        git(&self.at("root"), args)
    }
    fn bytes(&self, path: &str) -> Vec<u8> {
        fs::read(self.at(path)).unwrap_or_default()
    }
}

/// Runs forge-firstboot.sh with stand-ins for the credential tool, Podman and systemctl; `fault` is a variable to set.
fn forge_firstboot(dir: &Path, token: &str, fault: &str) -> Result<Done, Box<dyn Error>> {
    let place = dir.display();
    let bin = dir.join("bin");
    for (name, script) in [
        ("logger", "exit 0"),
        ("systemctl", "echo \"$*\" >> \"$CALLS\""),
        ("podman", "echo \"$TOKEN\""),
        ("shared-data", "[[ \"$*\" == 'admit-forge forge' && -z \"${REFUSED:-}\" ]]"),
        (
            "credential",
            "[ \"$1\" = get ] || exit \"${UNVERIFIED:-0}\"\ncase \"$2\" in\n\
             services.forge.admin_user) echo fixture;; services.forge.initial_repo) echo mios;;\n\
             ports.forge_http) echo 8317;; network.loopback) echo 127.0.0.1;;\n\
             units.forge) echo mios-forge.service;; units.forge_runner) echo mios-forgejo-runner.service;;\n\
             services.forge.home) echo /data/git;; services.forge.app_ini) echo /data/app.ini;;\n\
             services.forge.runner_instance_url) echo;; *) exit 9;; esac",
        ),
    ] {
        stand_in(&bin, name, &format!("#!/bin/bash\n{script}\n"));
    }
    let script = text("usr/libexec/mios/forge-firstboot.sh")
        .replace(
            "/usr/libexec/mios/mios-credential",
            &format!("{place}/bin/credential"),
        )
        .replace("/var/lib/mios/forge/", &format!("{place}/state/"))
        .replace("/etc/mios/forge", &format!("{place}/forge"))
        // Root owns these files on a real machine; here whoever runs the test does.
        .replace("-o root -g mios-forge", "")
        .replace("-o root -g root", "")
        .replace("chown root:root", ":")
        .replace("st.st_uid != 0", "st.st_uid != os.geteuid()");
    run("bash")
        .args(["-c", &script])
        .path_first(&bin)
        .env("CALLS", dir.join("calls"))
        .env("TOKEN", token)
        .env("MIOS_SHARED_DATA_BIN", bin.join("shared-data"))
        .env(fault, "1")
        .done()
}

/// Runs the part of git-root-init.sh that reads the forge's address, with no HOME as under systemd.
fn forge_address(
    dir: &Path,
    script: &str,
    own: &str,
    env: &[(&str, &str)],
) -> Result<Done, Box<dyn Error>> {
    let script = format!("set -euo pipefail\n{script}\necho \"$forge_url\"");
    let mut run = run("env")
        .args(["-u", "HOME", "bash", "-c", &script, own])
        .env("MIOS_TOML_ROOT", repo())
        .env("MIOS_DB_AUTHORITATIVE", "0")
        .env("XDG_CONFIG_HOME", "");
    for name in ["HOST_TOML", "HOST_TOML_D", "USER_TOML", "USER_TOML_D"] {
        run = run.env(&format!("MIOS_{name}"), dir.join("absent").join(name));
    }
    for (name, value) in env {
        run = run.env(name, value);
    }
    run.done()
}

/// The state folders that the commands of a sandboxed unit name, and what is wrong with its access to them.
/// `programs` is what the programs it starts say about their paths.
fn sandbox(unit: &str, tmpfiles: &str, programs: &str) -> (Vec<String>, Vec<String>) {
    let unit = unit.replace("\\\n", " ");
    let words = |key: &str| -> Vec<String> {
        let values = unit_values(&unit, "Service", key);
        values
            .iter()
            .flat_map(|v| v.split_whitespace())
            .map(String::from)
            .collect()
    };
    let last = |key: &str, default: &str| words(key).pop().unwrap_or(default.into());
    let mut folders = BTreeMap::new();
    for line in tmpfiles.lines() {
        if let ["d", path, mode, user, group, ..] = line.split_whitespace().collect::<Vec<_>>()[..]
        {
            folders.insert(path, (mode, user, group));
        }
    }
    let commands = [
        "ExecStartPre",
        "ExecStart",
        "ExecStartPost",
        "ExecReload",
        "ExecStop",
    ]
    .map(|key| words(key).join(" "));
    let within = |path: &str, folder: &str| Path::new(path).starts_with(folder);
    let written: BTreeSet<&str> = Regex::new("/var/lib/[A-Za-z0-9._/-]+")
        .unwrap()
        .find_iter(&format!("{} {programs}", commands.join(" ")))
        .filter_map(|path| {
            let known = folders
                .keys()
                .filter(|folder| within(path.as_str(), folder));
            known.max_by_key(|folder| folder.len()).copied()
        })
        .collect();
    let granted = words("ReadWritePaths");
    let state: Vec<String> = words("StateDirectory")
        .iter()
        .map(|name| format!("/var/lib/{name}"))
        .collect();
    let mut wrong = Vec::new();
    if last("ProtectSystem", "") != "strict" {
        wrong.push("ProtectSystem is not strict".into());
    }
    for path in &written {
        if !granted
            .iter()
            .chain(&state)
            .any(|folder| within(path, folder.trim_start_matches('-')))
        {
            wrong.push(format!("cannot write {path}"));
        }
    }
    // systemd gives a StateDirectory= to the unit's account at every start, so it must agree with tmpfiles.d.
    let user = last("User", "root");
    let ours = (
        last("StateDirectoryMode", "0755"),
        user.clone(),
        last("Group", &user),
    );
    for path in &state {
        if let Some((mode, user, group)) = folders.get(path.as_str()) {
            if (&*ours.1, &*ours.2) != (*user, *group) {
                wrong.push(format!("{path} would go to {}:{}", ours.1, ours.2));
            }
            if ours.0 != *mode {
                wrong.push(format!("{path} would get mode {}, not {mode}", ours.0));
            }
        }
        if granted.contains(path) {
            wrong.push(format!("{path} is granted twice"));
        }
    }
    (written.into_iter().map(String::from).collect(), wrong)
}

const CASES: &[Case] = &[
    ("first-boot seeders wait for what they need, in the unit and in the settings", || {
        for (name, needs) in [
            ("mios-ai-firstboot.service", "mios-pgvector.service"),
            ("mios-forgejo-runner-firstboot.service", "mios-forge-firstboot.service"),
        ] {
            for key in ["After", "Wants"] {
                let lists = [unit_values(unit(name), "Unit", key).join(" "), setting(&["units", name, "Unit", key]).to_string()];
                for list in lists {
                    assert!(list.split([' ', '"', '\'']).any(|word| word == needs), "{name}: {key}={list} lacks {needs}");
                }
            }
        }
        Ok(())
    }),
    ("the forge runner reports a missing token, and does nothing once registered", || {
        for (token, registered) in [(None, false), (Some("FORGEJO_RUNNER_REGISTRATION_TOKEN=\n"), false), (None, true)] {
            let dir = tempfile::tempdir()?;
            let place = dir.path().display().to_string();
            if let Some(token) = token {
                write(&dir.path().join("etc/mios/forge/runner-token"), token);
            }
            if registered {
                write(&dir.path().join("srv/mios/forge-runner/.runner"), "{}");
            }
            let script = text("usr/libexec/mios/mios-forgejo-runner-firstboot.sh")
                .replace("/srv/mios/", &format!("{place}/srv/mios/"))
                .replace("/etc/mios/", &format!("{place}/etc/mios/"));
            // With an empty PATH no Podman or miosd of this machine can be reached.
            let run = run("/bin/bash").args(["-c", &script]).env("PATH", &place);
            if registered {
                has(&run.ok()?, &["nothing to do"])?;
            } else {
                run.refused("DEGRADED")?;
            }
        }
        Ok(())
    }),
    ("the first boot of the AI is done only when the database was filled", || {
        let dir = tempfile::tempdir()?;
        let done = dir.path().join(DONE);
        stand_in(&dir.path().join("venv/bin"), "hermes", "#!/bin/sh\n");
        ai_firstboot(dir.path(), "").ok()?;
        assert!(done.is_file(), "a healthy first boot leaves its marker");
        fs::remove_file(&done)?;
        for step in ["_db_seed_ok=0", "_db_config_ok=0"] {
            has(&ai_firstboot(dir.path(), step).ok()?, &["db=skipped/degraded"])?;
            assert!(!done.exists(), "{step}");
        }
        // The real seeders, with no database to reach.
        let env = |run: Run| {
            run.env("MIOS_PORTS_PGVECTOR", CLOSED_PORT)
                .env("MIOS_PGVECTOR_HOST", "127.0.0.1")
                .env("MIOS_PG_WAIT_RETRIES", "1")
                .env("MIOS_TOML", at("usr/share/mios/mios.toml"))
        };
        let seeder = env(miosd("seed-db-config.py")).done()?;
        assert_eq!(seeder.code, 1, "{}", both(&seeder));
        let wrapper = format!("#!/bin/sh\nexec bash '{}' seed-db-config.py\n", at("tools/lib/miosd.sh"));
        let program = stand_in(dir.path(), "seed-db-config.py", &wrapper);
        let step = part(AI, "_db_seed_ok=1\n", "FBLIST=\"")
            .replace("/usr/libexec/mios/seed-db-config.py", &program.to_string_lossy());
        let flags = "\necho seed=$_db_seed_ok config=$_db_config_ok";
        let run = env(ai_firstboot(dir.path(), &(step + flags))).done()?;
        assert_eq!(run.code, 0, "{}", both(&run));
        has(&both(&run), &[
            "DEGRADED: pgvector port not ready", "DEGRADED: pgvector account seeding",
            "DEGRADED: database seeding failed", "DEGRADED: database config seeding", "db=skipped/degraded", "seed=0 config=0",
        ])?;
        assert!(!done.exists(), "{}", both(&run));
        Ok(())
    }),
    ("a missing agent environment is reported, and nothing is installed for it", || {
        let dir = tempfile::tempdir()?;
        let calls = dir.path().join("calls");
        for tool in ["dnf", "dnf5", "yum", "microdnf", "rpm-ostree", "pip", "pip3", "podman", "python3.13"] {
            stand_in(&dir.path().join("bin"), tool, &format!("#!/bin/sh\necho {tool} \"$@\" >> '{}'\n", calls.display()));
        }
        let step = part(AI, "_models_new=0\n", "if [ \"$PULLS\" != false ] && [ ! -f \"${MODELS}/.ready\" ]");
        let start = |step: &str| ai_firstboot(dir.path(), step).path_first(&dir.path().join("bin")).ok();
        has(&start(step)?, &["agent venv missing", "venv=missing"])?;
        assert!(!calls.exists(), "{}", fs::read_to_string(&calls)?);
        assert!(!dir.path().join(DONE).exists());
        start(&format!("{step}\ndnf install -y x"))?;
        assert_eq!(fs::read_to_string(&calls)?, "dnf install -y x\n");
        Ok(())
    }),
    ("the AI's first boot has no step only a developer machine can do", || {
        for line in text(AI).lines().filter(|line| !line.trim_start().starts_with('#')) {
            assert_eq!(developer_step(line), None, "{line}");
        }
        for (line, what) in [
            ("dnf install -y python3.13", "package install"),
            ("bash /mnt/c/MiOS/x.sh", "developer path"),
            ("pip install hermes-agent", "network pip"),
            ("bash automation/72-hermes-agent.sh", "build stage"),
            ("podman run --rm \"$_img\" tar -C /usr/lib -cf - .venv", "copy out of an image"),
        ] {
            assert_eq!(developer_step(line), Some(what), "{line}");
        }
        assert_eq!(developer_step("pip install --no-index x"), None);
        Ok(())
    }),
    ("after the first start the database decides about people", || {
        let (new, known) = (accounts_sent("0")?, accounts_sent("1")?);
        // Only the image's list of people ("[]" here) is new; the accounts of Windows setup never sign in here.
        let added: Vec<_> = new.keys().filter(|name| !known.contains_key(*name)).collect();
        assert_eq!(added, ["[]"]);
        assert!(!new.contains_key("guest") && known.len() > 1);
        for (name, sql) in known {
            for column in ["groups", "is_admin", "enabled"] {
                let kept = sql.contains(&format!("{column} = COALESCE(account.{column},"));
                assert_eq!(kept, !name.starts_with("agent-"), "{name}: {column}");
            }
        }
        Ok(())
    }),
    ("graphics memory is read from the driver, and is 0 when it does not answer", || {
        let step = part("usr/libexec/mios/mios-hermes-firstboot", "_vram_gb=0\n", "_AI_MODEL_RESOLVED=");
        for (driver, expected) in [("return 9", "0\n"), ("echo 8192; echo 24576", "24\n")] {
            let script = format!("set -euo pipefail\nnvidia-smi() {{ {driver}; }}\n{step}\necho $_vram_gb");
            assert_eq!(run("bash").args(["-c", &script]).ok()?, expected);
        }
        Ok(())
    }),
    ("the WSL marker never follows a link and keeps what is there", || {
        let dir = tempfile::tempdir()?;
        let (marker, target) = (dir.path().join("marker"), dir.path().join("target"));
        let script = part("usr/libexec/mios/wsl-early", "_mark_wsl() {", "\nif [[ ! -f /proc/");
        let mark = || run("bash").args(["-c", &format!("{script}\n_mark_wsl \"$1\""), "x"]).args([&marker]).done();
        assert_eq!(mark()?.code, 0);
        assert_eq!(fs::read_to_string(&marker)?, "");
        write(&marker, "keep");
        assert_eq!(mark()?.code, 0);
        assert_eq!(fs::read_to_string(&marker)?, "keep");
        fs::remove_file(&marker)?;
        write(&target, "untouched");
        symlink(&target, &marker)?;
        assert_ne!(mark()?.code, 0);
        assert_eq!(fs::read_to_string(&target)?, "untouched");
        Ok(())
    }),
    ("the root's Git history comes from the image, without touching a file", || {
        // A changeable root has no pointer yet and gets the same one.
        for (forge, pointer) in [("http://127.0.0.1:8317", true), ("http://localhost:8317", false)] {
            let mut image = Image::new()?;
            image.forge = forge;
            let before = image.bytes("root/.git");
            if !pointer {
                fs::remove_file(image.at("root/.git"))?;
            }
            image.start().ok()?;
            assert_eq!(image.bytes("root/.git"), before);
            assert_eq!(image.git(&["rev-parse", "HEAD"])?, image.commit);
            assert_eq!(image.git(&["show", "HEAD:tracked"])?, "source");
            assert_eq!(image.git(&["remote", "get-url", "forge"])?, format!("{forge}/fixture/mios.git"));
            assert_eq!((image.bytes("root/tracked"), image.bytes("root/local")), (b"installed\n".into(), b"local\n".into()));
            let state = |image: &Image| ["index", "config"].map(|name| image.bytes(&format!("persistent/root-git/{name}")));
            let first = state(&image);
            image.start().ok()?;
            assert!(!first[0].is_empty() && state(&image) == first, "a second start changes nothing");
        }
        Ok(())
    }),
    ("a root that already has a Git repository keeps it", || {
        let image = Image::new()?;
        fs::remove_file(image.at("root/.git"))?;
        fs::rename(image.at("repo/.git"), image.at("root/.git"))?;
        let origin = "https://example.invalid/operator/original.git";
        image.git(&["remote", "add", "origin", origin])?;
        image.git(&["add", "tracked"])?;
        let index = image.bytes("root/.git/index");
        fs::remove_dir_all(image.at("source"))?;
        image.start().ok()?;
        assert_eq!(image.bytes("root/.git/index"), index);
        assert_eq!(image.git(&["rev-parse", "HEAD"])?, image.commit);
        assert_eq!(image.git(&["remote", "get-url", "origin"])?, origin);
        assert!(!image.at("persistent").exists());
        Ok(())
    }),
    ("another remote, push address or store is never replaced", || {
        let image = Image::new()?;
        write(&image.at("root/.git"), &format!("gitdir: {}\n", image.at("repo/.git").display()));
        image.git(&["remote", "add", "forge", "https://example.invalid/existing.git"])?;
        let config = image.bytes("repo/.git/config");
        image.start().refused("Forge remote conflicts")?;
        assert!(image.bytes("repo/.git/config") == config && !image.at("persistent").exists());

        let image = Image::new()?;
        image.start().ok()?;
        image.git(&["config", "remote.forge.pushurl", "https://example.invalid/keep.git"])?;
        let config = image.bytes("persistent/root-git/config");
        image.start().refused("Forge push destination conflicts")?;
        assert_eq!(image.bytes("persistent/root-git/config"), config);

        let image = Image::new()?;
        fs::remove_file(image.at("root/.git"))?;
        write(&image.at("persistent/root-git/local"), "keep");
        image.start().refused("no deployed image pointer")?;
        assert!(!image.at("root/.git").exists() && image.bytes("persistent/root-git/local") == b"keep");
        Ok(())
    }),
    ("a damaged or forged image source, or a forge elsewhere, changes nothing", || {
        type Break = fn(&mut Image);
        let defects: [(&str, Break); 13] = [
            ("pack digest mismatch", |i| {
                i.receipt["pack_sha256"].as_object_mut().unwrap().values_mut().for_each(|sum| *sum = json!("0".repeat(64)));
            }),
            ("references do not match", |i| i.receipt["commit"] = json!("0".repeat(40))),
            ("tree differs", |i| i.receipt["tree"] = json!("0".repeat(40))),
            ("lacks matching image provenance", |i| i.receipt["root_git"]["gitfile_sha256"] = json!("0".repeat(64))),
            ("lacks matching image provenance", |i| i.receipt["root_git"]["gitfile_installed"] = json!(false)),
            ("unexpected or linked directory", |i| fs::create_dir(i.at("source/git-seed/hooks")).unwrap()),
            ("unexpected metadata", |i| symlink(i.at("repo/.git/config"), i.at("source/git-seed/config")).unwrap()),
            ("not protected", |i| fs::set_permissions(i.dir.path(), fs::Permissions::from_mode(0o777)).unwrap()),
            ("invalid Forge loopback", |i| i.forge = "http://192.0.2.1:8317"),
            ("invalid Forge address", |i| i.forge = "https://127.0.0.1:8317"),
            ("invalid Forge address", |i| i.forge = "http://127.0.0.1"),
            ("invalid Forge address", |i| i.forge = "http://127.0.0.1:8317/sub"),
            ("invalid Forge address", |i| i.forge = "http://u:p@127.0.0.1:8317"),
        ];
        for (why, damage) in defects {
            let mut image = Image::new()?;
            damage(&mut image);
            image.save();
            let files = |i: &Image| [".git", "tracked", "local"].map(|name| i.bytes(&format!("root/{name}")));
            let before = files(&image);
            image.start().refused(why)?;
            assert!(files(&image) == before && fs::read_dir(image.at("root"))?.count() == 3, "{why}");
            assert!(!image.at("persistent").exists(), "{why}");
        }
        Ok(())
    }),
    ("the forge's first start registers its runner privately and waits for nothing", || {
        let dir = tempfile::tempdir()?;
        let token = "synthetic-registration-0123456789";
        let (runner, done) = (dir.path().join("forge/runner-token"), dir.path().join("state/.firstboot-done"));
        let first = forge_firstboot(dir.path(), token, "NO_FAULT")?;
        assert_eq!(first.code, 0, "{}", both(&first));
        lacks(&both(&first), &[token])?;
        let config = fs::read_to_string(&runner)?;
        has(&config, &[token])?;
        assert!(done.is_file() && fs::metadata(&runner)?.permissions().mode() & 0o777 == 0o600);
        assert_eq!(
            fs::read_to_string(dir.path().join("calls"))?,
            "start --no-block mios-forgejo-runner.service\nstart --no-block mios-git-root-init.service\n"
        );
        fs::remove_file(&done)?;
        assert_eq!(forge_firstboot(dir.path(), "invalid", "NO_FAULT")?.code, 0);
        assert_eq!(fs::read_to_string(&runner)?, config, "a registration is kept");
        Ok(())
    }),
    ("the forge's first start stops at an unverified account, a refused database or an unsafe runner file", || {
        let token = "synthetic-registration-0123456789";
        for (fault, why) in [("UNVERIFIED", "could not be verified"), ("REFUSED", "failed admission")] {
            let dir = tempfile::tempdir()?;
            let run = forge_firstboot(dir.path(), token, fault)?;
            assert!(run.code != 0 && run.err.contains(why), "{}", both(&run));
            for made in ["state", "forge", "calls"] {
                assert!(!dir.path().join(made).exists(), "{fault}: {made}");
            }
        }
        // Both would be accepted if they were a plain file with one address.
        let good = format!("FORGEJO_RUNNER_REGISTRATION_TOKEN={token}\nFORGEJO_INSTANCE_URL=http://127.0.0.1:8317/\n");
        let twice = format!("FORGEJO_INSTANCE_URL=http://other.invalid/\n{good}");
        for (content, link) in [(&good, true), (&twice, false)] {
            let dir = tempfile::tempdir()?;
            let (runner, outside) = (dir.path().join("forge/runner-token"), dir.path().join("outside"));
            let file = if link { &outside } else { &runner };
            write(file, content);
            fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
            if link {
                fs::create_dir(dir.path().join("forge"))?;
                symlink(&outside, &runner)?;
            }
            let run = forge_firstboot(dir.path(), token, "NO_FAULT")?;
            assert!(run.code != 0 && run.err.contains("unsafe or conflicts"), "{}", both(&run));
            assert_eq!(&fs::read_to_string(&runner)?, content);
            assert!(!dir.path().join("state").exists());
        }
        Ok(())
    }),
    ("the forge is built only from a stable release that matches its image", || {
        let script = part("usr/libexec/mios/57-mios-sys-build.sh", "# Resolve latest stable once;", "# Reject a successful build")
            .replace("/usr/bin/mios-bake-plan", "bake_plan")
            .replace("/usr/share/mios/forge/password-stdin.patch", &at("usr/share/mios/forge/password-stdin.patch"));
        let stand_ins = r#"set -euo pipefail
            log() { echo "$*"; }
            bake_plan() { if [[ $1 == latest-git ]]; then echo "$REF"; else echo "$2"; fi; }
            skopeo() { if [[ "$*" == *image.version* ]]; then echo "$VERSION"; else echo "$DIGEST"; fi; }
            git() { printf '%s\trefs/tags/%s\n' "$COMMIT" "$REF"; }
            build_image_with_retry() { printf 'BUILD'; printf ' <%s>' "$@"; }
            _forge_source=https://example.invalid/forge.git _forge_base=example.invalid/forge:latest
            _forge_builder=example.invalid/go:alpine _forge_image=localhost/mios-forge:latest
            _forge_jobs=1 _forge_memory=2g _forge_go_memory=1400MiB
        "#;
        let (digest, commit) = (format!("sha256:{}", "a".repeat(64)), "1".repeat(40));
        let build = |version: &str, tag: &str, digest: &str| {
            run("bash").args(["-c", &format!("{stand_ins}\n{script}")])
                .env("VERSION", version).env("REF", tag).env("DIGEST", digest).env("COMMIT", &commit)
        };
        has(&build("17.0.2", "v17.0.2", &digest).ok()?, &[
            "BUILD <localhost/mios-forge:latest>", &format!("BASE_IMAGE=example.invalid/forge:latest@{digest}"),
            "SOURCE_REF=v17.0.2", &format!("SOURCE_COMMIT={commit}"), "--cpu-quota=100000", "--memory=2g", "GO_MEMORY_LIMIT=1400MiB",
        ])?;
        for (version, tag, digest, why) in [
            ("17.0.1", "v17.0.2", &*digest, "release differ"),
            ("17.0.2", "v18.0.0-rc1", &*digest, "no stable release"),
            ("17.0.2", "v17.0.2", "latest", "provenance is incomplete"),
        ] {
            lacks(&build(version, tag, digest).refused(why)?, &["BUILD"])?;
        }
        Ok(())
    }),
    ("the root's Git set-up reads the forge's address from the settings, or says why it cannot", || {
        let dir = tempfile::tempdir()?;
        let script = part(ROOT_GIT, "_mios_lib=", "\npython3 - \"$root\"");
        let own = at(ROOT_GIT);
        // A vendor file (with its own root) or a host file on top of the shipped settings.
        let file = |name: &str, content: &str| {
            let vendor = dir.path().join(name).join("usr/share/mios/mios.toml");
            write(&vendor, content);
            if name.starts_with("host") { vendor } else { dir.path().join(name) }.to_string_lossy().into_owned()
        };
        let ports = |base| format!("[ports.categories.forge]\nbase = {base}\nstride = 10\nmembers = ['forge_http']\n");
        let url = "[urls]\nforge = 'http://localhost:${MIOS_PORTS_FORGE_HTTP}'\n";
        let shipped = format!("http://localhost:{}", setting(&["ports", "categories", "forge", "base"]));
        let unresolved = "MIOS_URLS_FORGE does not resolve from the layered mios.toml SSOT";
        let library = dir.path().join("library");
        write(&library.join("mios_toml.py"), "raise ImportError('shadowed mios_toml')\n");
        let library = library.to_string_lossy();
        let (root, host) = ("MIOS_TOML_ROOT", "MIOS_HOST_TOML");
        type Expected<'a> = Result<&'a str, &'a str>;
        let cases: [(&[(&str, &str)], Expected); 10] = [
            (&[], Ok(&shipped)),
            (&[(root, &file("vendor", &(ports(8410) + url)))], Ok("http://localhost:8410")),
            (&[(host, &file("host-port", &ports(8500)))], Ok("http://localhost:8500")),
            (&[(host, &file("host-url", "urls.forge = 'http://127.0.0.1:8600'"))], Ok("http://127.0.0.1:8600")),
            (&[(root, &file("missing", "[ports]\nforge_http = 8400\n[urls]\n"))], Err(unresolved)),
            (&[(root, &file("empty", "urls.forge = ''"))], Err(unresolved)),
            (&[(root, &file("unset", "urls.forge = 'http://localhost:${MIOS_PORTS_UNSET}'"))], Err(unresolved)),
            (&[("MIOS_PORT_FORGE_HTTP", "8401"), ("MIOS_FORGE_HTTP_PORT", "8402")], Err("conflicting legacy inputs")),
            (&[(host, &file("host-env", "env = 'bad'")), ("MIOS_PORT_FORGE_HTTP", "8401")], Err("SSOT env must be a table")),
            (&[("MIOS_LIB", &library)], Err("shadowed mios_toml")),
        ];
        let failed = |run: &Done, why: &str| {
            assert!(run.code != 0 && run.err.contains(&format!("[git-root-init] FAILED: {why}")), "{why}: {}", both(run));
            lacks(&both(run), &["Traceback"])
        };
        for native in ["0", ""] {
            for (env, expected) in cases {
                let run = forge_address(dir.path(), script, &own, &[env, &[("MIOS_RESOLVER_NATIVE", native)]].concat())?;
                match expected {
                    Ok(url) => assert_eq!(run.out.trim(), url, "{}", both(&run)),
                    Err(why) => failed(&run, why)?,
                }
            }
        }
        // Without the library.
        let alone = script.replace("/usr/lib/mios", "/nonexistent");
        failed(&forge_address(dir.path(), &alone, "/nonexistent/x", &[])?, "mios_toml.py not found")
    }),
    ("the settings files are found by the caller's HOME, root and explicit paths", || {
        let program = "import sys; sys.path.insert(0, sys.argv[1]); import mios_toml\n\
            for env in ({'HOME': '/home/x'}, {'HOME': ''}, {'MIOS_TOML_ROOT': '/r'}, {'MIOS_TOML_ROOT': '/r', 'MIOS_HOST_TOML': '/h.toml'}):\n\
            \x20   print(*[mios_toml._tier_dirs(environ=env)[i] for i in (0, 2, 4)])";
        let found = run("env").args(["-u", "HOME", "python3", "-c", program, &at("usr/lib/mios")]).env("XDG_CONFIG_HOME", "").ok()?;
        let found: Vec<Vec<&str>> = found.lines().map(|line| line.split(' ').collect()).collect();
        assert_eq!((found[0][2], found[1][2]), ("/home/x/.config/mios/mios.toml", "/.config/mios/mios.toml"));
        assert_eq!(found[2][..2], ["/r/usr/share/mios/mios.toml", "/r/etc/mios/mios.toml"]);
        assert_eq!(found[3][1], "/h.toml");
        Ok(())
    }),
    ("strictly sandboxed units can write their state, and leave its owner to tmpfiles.d", || {
        let tmpfiles = &*files(r"^usr/lib/tmpfiles\.d/.*\.conf$").iter().map(|path| text(path)).collect::<Vec<_>>().join("\n");
        let (agents, cron) = (unit("mios-agents.service"), unit("mios-cron-director.service"));
        let scripts = Regex::new(r"(?m)^ExecStart(?:Pre)?=/(usr/libexec/\S+)")?;
        let first_start = &*scripts.captures_iter(agents).map(|found| text(found.get(1).unwrap().as_str())).collect::<String>();
        let help = miosd("mios-cron-director").args(["--help"]).ok()?;
        let line = Regex::new("(?m)^(ReadWritePaths|ProtectSystem)=.*\n").unwrap();
        for (unit, programs, folder) in [(agents, first_start, "agents"), (cron, &help, "cron-director")] {
            let folder = format!("/var/lib/mios/{folder}");
            let (written, wrong) = sandbox(unit, tmpfiles, programs);
            assert!(written.contains(&folder) && wrong.is_empty(), "{written:?} {wrong:?}");
            let wrong = sandbox(&line.replace_all(unit, ""), tmpfiles, programs).1;
            assert!(wrong.contains(&"ProtectSystem is not strict".into()) && wrong.contains(&format!("cannot write {folder}")), "{wrong:?}");
        }
        let agents = agents.replace("\nReadWritePaths=", "\nStateDirectory=mios/agents\nReadWritePaths=");
        let wrong = sandbox(&agents, tmpfiles, first_start).1.join("\n");
        has(&wrong, &["agents would go to root:root", "agents is granted twice"])?;
        // The same mode as tmpfiles.d passes; another one, in the unit or in tmpfiles.d, does not.
        let folder = "/var/lib/mios/cron-director";
        let mode = Regex::new(&format!(r"(?m)^(d {folder}\s+)(\d+)")).unwrap();
        let shipped = &mode.captures(tmpfiles).ok_or("no folder for the scheduler")?[2];
        let other = mode.replace(tmpfiles, "${1}0700");
        let grant = Regex::new("(?m)^ReadWritePaths=.*").unwrap();
        for (ours, tmpfiles, theirs) in [(shipped, tmpfiles, shipped), ("0770", tmpfiles, shipped), (shipped, &other, "0700")] {
            let state = format!("StateDirectory=mios/cron-director\nStateDirectoryMode={ours}");
            let unit = grant.replace(cron, &state).into_owned();
            let expected = Vec::from_iter((ours != theirs).then(|| format!("{folder} would get mode {ours}, not {theirs}")));
            assert_eq!(sandbox(&unit, tmpfiles, &help).1, expected);
        }
        Ok(())
    }),
    ("the graphics card's keeper starts only while the driver owns a card", || {
        let guard = unit("nvidia-persistenced.service.d/10-mios-akmod-guard.conf");
        let conditions = unit_values(guard, "Service", "ExecCondition");
        assert_eq!(conditions.len(), 2);
        has(conditions[0], &["modules.dep", "nvidia"])?;
        // systemd would expand a dollar sign itself.
        lacks(conditions[1], &["$"])?;
        let command = conditions[1].strip_prefix("/bin/bash -c '").and_then(|rest| rest.strip_suffix('\''));
        let dir = tempfile::tempdir()?;
        let sys = dir.path().join("sys");
        let command = command.ok_or("not a bash command")?.replace("/sys/", &format!("{}/", sys.display()));
        has(&command, &[&*sys.to_string_lossy()])?;
        let owned = |expected| {
            let run = run("bash").args(["-c", &command]).done()?;
            if run.code == expected { Ok(()) } else { Err(format!("expected {expected}, {}", both(&run))) }.map_err(Box::<dyn Error>::from)
        };
        let drivers = sys.join("bus/pci/drivers");
        for entry in ["bind", "unbind", "uevent", "new_id", "remove_id"] {
            write(&drivers.join("nvidia").join(entry), "");
        }
        owned(1)?;
        fs::create_dir(drivers.join("vfio-pci"))?;
        symlink("/", drivers.join("vfio-pci/0000:01:00.0"))?;
        owned(1)?;
        let card = drivers.join("nvidia/0000:01:00.0");
        symlink("/", &card)?;
        owned(0)?;
        fs::remove_file(card)?;
        owned(1)
    }),
    ("the agent-pipe socket listens on the settings' local address and its own Unix socket", || {
        let program = "import json, sys; sys.path.insert(0, sys.argv[1]); import mios_toml\n\
            print(json.dumps(mios_toml.emit_exports(mios_toml.vendor_tree(sys.argv[2]))))";
        let exports: BTreeMap<String, String> =
            serde_json::from_str(&run("python3").args(["-c", program, &at("usr/lib/mios"), &at("")]).ok()?)?;
        let name = Regex::new(r"\$\{(MIOS_[A-Z0-9_]+)(:-[^}]*)?\}").unwrap();
        let socket = name.replace_all(unit("mios-agent-pipe.socket"), |found: &regex::Captures| exports[&found[1]].clone());
        let listens = unit_values(&socket, "Socket", "ListenStream");
        let address = format!("{}:{}", exports["MIOS_NETWORK_LOOPBACK"], exports["MIOS_PORTS_AGENT_PIPE"]);
        assert!(listens.contains(&&*address) && listens.contains(&"/run/mios-agent-pipe/agent-pipe.sock"), "{listens:?}");
        if !installed("systemd-analyze") {
            return skip("systemd-analyze is not installed");
        }
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("mios-agent-pipe.socket"), &socket);
        write(&dir.path().join("mios-agent-pipe.service"), unit("mios-agent-pipe.service"));
        run("systemd-analyze").args(["verify", "--man=no"]).args([dir.path().join("mios-agent-pipe.socket")]).ok()?;
        Ok(())
    }),
    ("a socket swap hands over to a healthy program and keeps the old one when the new one crashes", || {
        let dir = tempfile::tempdir()?;
        let program = at("usr/libexec/mios/mios-socket-swap");
        for args in [&["--help"][..], &["swap", "--help"], &["status", "--help"]] {
            has(&run("python3").args([&*program]).args(args).ok()?, &["usage:"])?;
        }
        // The stand-in program keeps running after the swap, so the script ends it.
        let script = r#"swap() { python3 "$0" --mock --state-dir "$1" --port 0 "${@:2}"; }
            pid() { swap "$1" status --json | sed -n 's/.*"active_pid": \([0-9]*\).*/\1/p'; }
            trap 'kill $(pid "$1")' EXIT
            swap "$1" swap --timeout 20 >"$1/log" 2>&1 || { cat "$1/log"; exit 7; }
            old=$(pid "$1"); [ -n "$old" ] || exit 8
            swap "$1" swap --candidate false --timeout 2 >"$1/log" 2>&1 && exit 9
            grep -q 'ABORTING SWAP' "$1/log" || { cat "$1/log"; exit 11; }
            [ "$(pid "$1")" = "$old" ] || exit 10
            swap "$1" status --json"#;
        let status: Value = serde_json::from_str(&run("bash").args(["-c", script, &program]).args([dir.path()]).ok()?)?;
        assert_eq!((&status["transitions_count"], &status["status"]), (&json!(1), &json!("ACTIVE")));
        Ok(())
    }),
];
#[test]
fn cases() {
    table(CASES);
}
