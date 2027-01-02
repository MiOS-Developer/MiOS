// AI-hint: Baking, starting and signing in to the Portal, as rows of the portal table.
// AI-related: src/mios-rs/mios-tests/src/portal.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    os::unix::fs::{symlink, MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

type Made<T> = Result<T, Box<dyn Error>>;

const PHASE: &str = "automation/67-bake-portal.sh";
const BALL: &str = "firefox-1.0.en-US.linux-x86_64.tar.xz";

fn bash(script: &str) -> Run {
    run("bash").args(["-euc", script])
}

/// Sets the variables of these `NAME=value` lines.
fn vars(run: Run, lines: &str) -> Run {
    let set = |run: Run, line: &str| match line.trim().split_once('=') {
        Some((name, value)) => run.env(name, value),
        None => run,
    };
    lines.lines().fold(run, set)
}

/// The lines of a table written as `first => second`.
fn pairs(table: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = table.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.map(|line| line.split_once(" => ").expect(line))
}

/// Runs each `what => why`: it must be refused for that reason, or with `ok TEXT` work and say TEXT.
fn tries(table: &str, make: impl Fn(&str) -> Made<Run>) -> Check {
    for (what, why) in pairs(table) {
        let run = make(what)?;
        let said = match why.strip_prefix("ok ") {
            Some(text) => run.ok().and_then(|said| has(&said, &[text])),
            None => run.refused(why).map(drop),
        };
        said.map_err(|e| format!("{what}: {e}"))?;
    }
    Ok(())
}

/// The part of `whole` between two texts that must both be there, in that order.
fn between<'a>(whole: &'a str, from: &str, to: &str) -> Made<&'a str> {
    let (_, rest) = whole.split_once(from).ok_or(format!("missing: {from}"))?;
    let part = rest
        .split_once(to)
        .ok_or(format!("missing: {from}..{to}"))?;
    Ok(part.0)
}

/// Fails unless the first places of the texts follow each other in this order.
fn in_order(whole: &str, wanted: &[&str]) -> Check {
    let mut last = None;
    for text in wanted {
        let at = whole.find(text).ok_or(format!("missing: {text}"))?;
        if last.is_some_and(|last| at <= last) {
            return Err(format!("too early: {text}").into());
        }
        last = Some(at);
    }
    Ok(())
}

fn names(dir: &Path) -> BTreeSet<String> {
    let entries = fs::read_dir(dir).unwrap();
    let name = |entry: std::io::Result<fs::DirEntry>| entry.unwrap().file_name();
    entries.map(|e| name(e).into_string().unwrap()).collect()
}

/// A copy of what the bake phase needs from the repo, with a real stage of the product packaged like a builder run.
struct Bake {
    top: tempfile::TempDir,
    stage: Arc<tempfile::TempDir>,
}

impl Bake {
    fn new() -> Made<Bake> {
        // Staging takes seconds, so the rows share one while any of them needs it.
        static STAGE: Mutex<Weak<tempfile::TempDir>> = Mutex::new(Weak::new());
        let mut bake = Bake {
            top: tempfile::tempdir()?,
            stage: Arc::new(tempfile::tempdir()?),
        };
        let root = bake.root();
        fs::create_dir(&root)?;
        let needed = "automation/67-bake-portal.sh src/mios-portal tools/stage-portal.sh tools/lib/miosd.sh \
            usr/lib/mios/log.sh usr/lib/mios/mios_toml.py usr/libexec/mios/mios_cli.py usr/share/mios/mios.toml \
            usr/share/mios/theme/templates usr/share/mios/reference/alias-derivation.tsv usr/share/mios/portal/icon-512.png";
        let copy = run("cp").args(["-a", "--parents"]);
        copy.args(needed.split(' ')).args([&root]).ok()?;
        let source = repo().join("src/mios-rs").canonicalize()?;
        symlink(source, root.join("src/mios-rs"))?;
        // The phase starts the installed tool; its copy starts the one of this checkout.
        let tool = stand_in(
            &root.join("usr/libexec/mios"),
            "mios-portal-tree",
            "#!/bin/sh\nexec \"$MIOS_THEME_ROOT/tools/lib/miosd.sh\" mios-portal-tree \"$@\"\n",
        );
        let installed = "TREE_TOOL=/usr/libexec/mios/mios-portal-tree";
        has(text(PHASE), &[installed])?;
        let ours = format!("TREE_TOOL='{}'", tool.display());
        write(&root.join(PHASE), &text(PHASE).replace(installed, &ours));

        let mut shared = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stage) = shared.upgrade() {
            bake.stage = stage;
        } else {
            bake.stage_into(&bake.stage.path().join("stage"))?;
            *shared = Arc::downgrade(&bake.stage);
        }
        drop(shared);
        // Modes and owners are what packaging under a strict umask leaves behind.
        fs::create_dir_all(bake.good())?;
        let package = bash(
            r#"cp "$STAGE/mios-portal-stage.json" stage.json; cp -a "$STAGE/install" install-overlay
            icons=firefox/browser/chrome/icons/default
            mkdir -p "$PACK/$icons" "$PACK/firefox/defaults/pref"; cd "$PACK"
            printf '#!/bin/sh\necho portal\n' >firefox/firefox; echo program >firefox/firefox-bin
            echo 'pref("app.update.channel", "mios");' >firefox/defaults/pref/channel-prefs.js
            echo icon >$icons/default16.png
            chmod 755 firefox/firefox firefox/firefox-bin; chmod 600 $icons/default16.png
            find firefox -type d -exec chmod 700 {} +
            tar --owner=4242 --group=4242 -cJf "$OLDPWD/$BALL" firefox; cd "$OLDPWD"
            printf '{"package": {"file": "%s", "sha256": "%s", "executable": "firefox/firefox"}, "resolved": {"firefox": "1.0"}}' \
                "$BALL" "$(sha256sum "$BALL" | cut -d' ' -f1)" >manifest.json
            echo '{"exit": 0, "product": "staged:/src/mios-portal", "smoke": "0"}' >metrics.json"#,
        );
        let package = package
            .env("STAGE", bake.stage.path().join("stage"))
            .env("PACK", bake.top.path().join("pack"));
        let package = package.env("BALL", BALL).dir(&bake.good());
        package.ok()?;
        Ok(bake)
    }
    fn root(&self) -> PathBuf {
        self.top.path().join("repo")
    }
    fn good(&self) -> PathBuf {
        self.top.path().join("artifacts/20260101T000000Z")
    }
    fn dest(&self) -> PathBuf {
        self.top.path().join("sysroot/usr/lib/mios/portal")
    }
    /// Runs a command on this copy, with `build` as the builder run to use.
    fn with(&self, run: Run, build: &Path) -> Run {
        let root = self.root();
        let (at, to) = (root.display(), self.dest());
        let lines = format!(
            "MIOS_THEME_ROOT={at}
            MIOS_TOML_ROOT={at}
            MIOS_VENDOR_TOML={at}/usr/share/mios/mios.toml
            MIOS_HOST_TOML=/nonexistent.toml
            MIOS_USER_TOML=/nonexistent.toml
            MIOS_DESKTOP_PORTAL_GECKO_NAME=MiOS Portal
            MIOS_DESKTOP_PORTAL_GECKO_BINARY=mios-portal
            MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR={}
            MIOS_DESKTOP_PORTAL_BUILDER_ARTIFACT_ROOT={}
            MIOS_PORTAL_ARTIFACT_DIR={}",
            to.display(),
            build.parent().unwrap().display(),
            build.display()
        );
        vars(run.dir(&root), &lines)
    }
    fn phase(&self, build: &Path) -> Run {
        let phase = with_programs(run("bash").args([PHASE]), &self.top.path().join("programs"));
        self.with(phase, build)
    }
    fn tool(&self, args: &str) -> Run {
        let tool = run("bash").args(["tools/lib/miosd.sh", "mios-portal-tree"]);
        self.with(tool.args(args.split(' ')), &self.good())
    }
    fn stage_into(&self, out: &Path) -> Check {
        let versions = self.top.path().join("versions.env");
        write(&versions, "firefox_version=1.0\n");
        let stage = self.tool("stage --versions").args([&versions]);
        stage.args([Path::new("--out"), out]).ok().map(drop)
    }
    fn verify_install(&self) -> Run {
        self.tool("verify-install --binary mios-portal --run")
            .args([&self.good(), Path::new("--dest"), &self.dest()])
    }
    /// A builder run with nothing in it.
    fn empty(&self) -> Made<PathBuf> {
        let run = tempfile::tempdir_in(self.top.path())?.keep().join("run");
        fs::create_dir(&run)?;
        Ok(run)
    }
    /// A copy of the good builder run after this shell script ran in it.
    fn damaged(&self, script: &str) -> Made<PathBuf> {
        let (bad, all) = (self.empty()?, self.good().join("."));
        run("cp").args([Path::new("-a"), &all, &bad]).ok()?;
        bash(script).dir(&bad).ok()?;
        Ok(bad)
    }
    /// The lines of the Justfile's image build that stage the Portal, without the container build after them.
    fn recipe(&self, build: &Path) -> Made<Run> {
        let body = between(text("Justfile"), "\nbuild:", "    _gh_tok=")?;
        let at = body.find("    stage=").ok_or("no stage")?;
        let stage = body[at..].replace("\\\n", "");
        let seen =
            "test -s .staged-portal/manifest.json; test ! -e .staged-portal/build.log; echo STAGED";
        let run = bash(&format!("{stage}\n{seen}")).env("MIOS_IMAGE_STAGE", "core");
        Ok(self.with(run, build))
    }
    /// The same command, but finding its build through [desktop.portal.builder].artifact_root.
    fn newest(&self, run: Run) -> Run {
        let getter = "#!/bin/sh\n[ \"$*\" = 'desktop.portal.builder artifact_root' ] || exit 2\n\
            echo \"$MIOS_DESKTOP_PORTAL_BUILDER_ARTIFACT_ROOT\"\n";
        let dir = self.root().join("usr/libexec/mios");
        stand_in(&dir, "mios-toml-get", getter);
        run.env("MIOS_PORTAL_ARTIFACT_DIR", "")
    }
}

/// The Portal launcher with stand-in programs around it and the shipped settings behind it.
struct Launcher(tempfile::TempDir);

const URL: &str = "https://example.invalid/login?next=%2Fpath&state=red%20blue#return";
const HOME: &str = "https://portal.example.invalid/";
const KINDS: &str = "text/html application/xhtml+xml x-scheme-handler/http x-scheme-handler/https";

impl Launcher {
    fn new() -> Launcher {
        Launcher::set("", "")
    }
    /// `extra` lines (`section.key=value`) win over the shipped settings; `without` names one that is missing.
    fn set(extra: &str, without: &str) -> Launcher {
        fn flat(name: &str, value: &toml::Value, out: &mut String) {
            match value {
                toml::Value::Table(table) => {
                    for (key, value) in table {
                        flat(&format!("{name}.{key}"), value, out);
                    }
                }
                value => {
                    let shown = value.to_string();
                    let value = value.as_str().unwrap_or(&shown);
                    *out += &format!("{name}={value}\n");
                }
            }
        }
        let here = Launcher(tempfile::tempdir().unwrap());
        let mut facts = format!(
            "desktop.portal.runner=/nonexistent\ndesktop.portal.host_qml=/nonexistent\n\
            desktop.portal.gecko.home_url={HOME}\n{extra}\n"
        );
        for name in ["desktop.portal", "desktop.launchers", "theme.web", "ports"] {
            let path: Vec<&str> = name.split('.').collect();
            flat(name, setting(&path), &mut facts);
        }
        let kept = facts
            .lines()
            .filter(|l| without.is_empty() || !l.starts_with(without));
        write(
            &here.path("facts"),
            &kept.map(|l| format!("{l}\n")).collect::<String>(),
        );
        let getter = r#"one() { sed -n "s|^$1=||p" "$FACTS" | head -n 1; }
            [ "$1" = --dump ] || { one "$1.$2"; exit; }
            section=$2; shift 2; for key do echo "$key=$(one "$section.$key")"; done"#;
        here.program("mios-toml-get", getter);
        here.program(
            "gecko",
            r#"printf '%s\n' "$MOZ_APP_LAUNCHER" "$@" >>"$LOG""#,
        );
        here.program("hyprctl", r#"echo "$*" >>"$LOG.hyprctl""#);
        for dir in ["runtime/mios-portal", "config", "system/applications"] {
            fs::create_dir_all(here.path(dir)).unwrap();
        }
        here
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn program(&self, name: &str, script: &str) {
        stand_in(&self.path("bin"), name, &format!("#!/bin/sh\n{script}\n"));
    }
    fn script() -> String {
        repo().join("usr/bin/mios-portal").display().to_string()
    }
    fn env(&self, run: Run) -> Run {
        let (at, portal) = (self.0.path().display(), Launcher::script());
        let lines = format!(
            "PATH={at}/bin:/usr/bin:/bin
            PORTAL={portal}
            WAYLAND_DISPLAY=fixture
            XDG_RUNTIME_DIR={at}/runtime
            XDG_CONFIG_HOME={at}/config
            XDG_CONFIG_DIRS={at}/system-config
            XDG_DATA_HOME={at}/data
            XDG_DATA_DIRS={at}/system
            MIOS_PORTAL_BIN={at}/bin/gecko
            MIOS_PORTAL_PREFIX={at}
            FACTS={at}/facts
            LOG={at}/log"
        );
        vars(run, &lines).limit(20)
    }
    fn open(&self, args: &[&str]) -> Run {
        self.env(run("sh").args([Launcher::script()]).args(args))
    }
    /// The lines a stand-in program logged; none if it never ran.
    fn log(&self, name: &str) -> Vec<String> {
        let log = fs::read_to_string(self.path(name)).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
    fn opened(&self, url: &str) -> Check {
        let log = self.log("log");
        let ends = [log.first(), log.last()].map(|line| line.map(String::as_str));
        assert_eq!(ends, [Some("/usr/bin/mios-portal"), Some(url)]);
        Ok(())
    }
    /// The shipped default applications, and one that says it opens web pages.
    fn application(&self, name: &str, exec: &str) {
        let shipped = text("etc/xdg/mimeapps.list");
        write(&self.path("system-config/mimeapps.list"), shipped);
        let kinds = KINDS.replace(' ', ";");
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec={exec} %u\nMimeType={kinds};\n"
        );
        let file = format!("system/applications/{name}.desktop");
        write(&self.path(&file), &entry);
    }
}

/// Runs a shell script in a new folder, with the Portal builder's own scripts at hand.
fn builder(script: &str, dir: &Path) -> Run {
    let repo = repo().canonicalize().unwrap();
    let (vendor, none) = (repo.join("usr/share/mios/mios.toml"), "/nonexistent");
    let parts = "WRAPPER=$REPO/usr/libexec/mios/mios-portal-build
        INNER=$REPO/usr/share/mios/portal-build/mios-portal-build-inner";
    let run = bash(&format!("{parts}\n{script}")).dir(dir);
    let run = run.env("REPO", &repo).env("MIOS_VENDOR_TOML", vendor);
    run.env("MIOS_HOST_TOML", none).env("MIOS_USER_TOML", none)
}

pub const CASES: &[Case] = &[
    ("the bake installs the built Portal and proves it", || {
        let bake = Bake::new()?;
        let done = bake.phase(&bake.good()).done()?;
        let said = done.out + &done.err;
        assert_eq!(done.code, 0, "{said}");
        has(&said, &["verify-stage:", "verify-install:"])?;
        // The bake makes the icons again and compares them with these.
        let stage = fs::read_to_string(bake.good().join("stage.json"))?;
        has(&stage, &["mios/firefox.ico", "mios/firefox64.ico"])?;
        let dest = bake.dest();
        let program = fs::read_link(dest.join("mios-portal"))?;
        assert_eq!(program, Path::new("firefox"));
        assert_eq!(run(dest.join("mios-portal")).ok()?, "portal\n");
        let settings = "browser/defaults/preferences/mios-portal.js";
        for file in [
            settings,
            "distribution/policies.json",
            "mios-autoconfig.cfg",
        ] {
            let built = fs::read(bake.good().join("install-overlay").join(file))?;
            assert!(fs::read(dest.join(file))? == built, "{file}");
        }
        // The preferences belong to the app, not to the engine.
        assert!(!dest.join("defaults/pref/mios-portal.js").exists());
        // Everybody can read what was private in the package, and only its owner can change it.
        let closed = "! -type l ( ! -perm -004 -o -perm /022 )".split(' ');
        assert_eq!(run("find").args([&dest]).args(closed).ok()?, "");
        bake.verify_install().ok()?;
        let around = names(dest.parent().unwrap());
        assert_eq!(around, ["portal".into()].into(), "work folders left");

        // A change on a live machine is found, and the next bake replaces the whole tree.
        let changes = "echo x >>mios-autoconfig.cfg => mios-autoconfig.cfg
            echo x >extra.js => extra.js: installed but not part of the artifact";
        tries(changes, |change| {
            bash(change).dir(&dest).ok()?;
            Ok(bake.verify_install())
        })?;
        bake.phase(&bake.good()).ok()?;
        assert!(!dest.join("extra.js").exists());
        bake.verify_install().ok().map(drop)
    }),
    ("a live update replaces only a changed browser", || {
        let bake = Bake::new()?;
        let live = || bake.phase(&bake.good()).env("MIOS_LIVE_APPLY", "1").ok();
        live()?;
        let before = fs::metadata(bake.dest())?.ino();
        live()?;
        assert_eq!(fs::metadata(bake.dest())?.ino(), before);
        let change = bash("echo x >>mios-autoconfig.cfg");
        change.dir(&bake.dest()).ok()?;
        live()?;
        assert_ne!(fs::metadata(bake.dest())?.ino(), before);
        Ok(())
    }),
    ("the bake refuses a damaged or unproven build", || {
        let bake = Bake::new()?;
        let damages = r#"
            mv stage.json .. => stage.json must be a regular artifact file
            mv metrics.json .. => metrics.json: No such file
            mv install-overlay .. => install-overlay must be an artifact directory
            sed -i s/staged:/override:/ metrics.json => builder metrics require
            sed -i 's/exit": 0/exit": 2/' metrics.json => builder metrics require
            sed -i 's/smoke": "0/smoke": "1/' metrics.json => builder metrics require
            sed -i 's/smoke": "0/smoke": "skipped/' metrics.json => builder metrics require
            echo x >>firefox-*.tar.xz => sha256 mismatch
            echo x >>install-overlay/mios-autoconfig.cfg => is not the staged
            echo x >install-overlay/extra.js => extra.js: in the artifact's install overlay, never staged
            sed -i -E 's/(mios.firefox.ico": ")[0-9a-f]{4}/\1zzzz/' stage.json => configs/branding/mios/firefox.ico"#;
        tries(damages, |damage| Ok(bake.phase(&bake.damaged(damage)?)))?;
        bake.phase(&bake.empty()?).refused("fatal=true")?;
        let few = bake.top.path().join("few");
        fs::create_dir(&few)?;
        for name in names(Path::new("/usr/bin")).iter().filter(|n| *n != "gzip") {
            symlink(Path::new("/usr/bin").join(name), few.join(name))?;
        }
        let phase = bake.phase(&bake.good()).env("PATH", &few);
        phase.refused("gzip is required")?;
        assert!(!bake.dest().join("mios-portal").exists());
        Ok(())
    }),
    ("the bake refuses a build of another source", || {
        let changes = "
            echo x >>mios-portal/install/mios-autoconfig.cfg => install/mios-autoconfig.cfg
            echo {} >mios-portal/install/distribution/extra.json => absent from the artifact's stage
            mv mios-portal elsewhere => Artifact check failed";
        for (change, why) in pairs(changes) {
            let bake = Bake::new()?;
            bash(change).dir(&bake.root().join("src")).ok()?;
            let said = bake.phase(&bake.good()).refused("Artifact check failed");
            has(&said.map_err(|e| format!("{change}: {e}"))?, &[why])?;
            assert!(!bake.dest().join("mios-portal").exists(), "{change}");
        }
        Ok(())
    }),
    ("the bake writes only to the Portal's own folder", || {
        let bake = Bake::new()?;
        // With an empty build, a missing check could not write anything either.
        let empty = bake.empty()?;
        let places = "
            MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR=/usr => protected system directory
            MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR=/srv/a/../b => is not a dedicated directory
            MIOS_DESKTOP_PORTAL_GECKO_INSTALL_DIR= => DEST is empty
            DEST= => DEST is empty
            DEST=/srv/elsewhere => is not [desktop.portal.gecko].install_dir";
        tries(places, |place| {
            let (name, value) = place.split_once('=').unwrap();
            Ok(bake.phase(&empty).env(name, value))
        })
    }),
    ("the image build gets only a build's verified files", || {
        let bake = Bake::new()?;
        let out = bake.root().join(".staged-portal");
        let stage = |build: &Path| {
            bake.tool("stage-run --out .staged-portal --run")
                .args([build])
        };
        stage(&bake.empty()?).refused("invalid Portal artifact")?;
        let damages = r#"
            sed -i 's/exit": 0/exit": 1/' metrics.json => builder metrics require
            sed -i s/staged:/placeholder:/ metrics.json => builder metrics require
            sed -i 's/smoke": "0/smoke": "skipped/' metrics.json => builder metrics require
            echo x >>firefox-*.tar.xz => sha256 mismatch
            ball=$(echo firefox-*); mv "$ball" ../ball; ln -s ../ball "$ball" => regular artifact file
            sed -i 's|"firefox-|"../firefox-|' manifest.json => incomplete or unsafe
            echo x >>install-overlay/distribution/policies.json => is not the staged
            echo x >install-overlay/extra.js => never staged"#;
        tries(damages, |damage| Ok(stage(&bake.damaged(damage)?)))?;
        assert!(!out.exists());
        stage(&bake.damaged("echo log >build.log")?).ok()?;
        let wanted = [
            BALL,
            "install-overlay",
            "manifest.json",
            "metrics.json",
            "stage.json",
        ];
        assert_eq!(names(&out), wanted.map(str::to_owned).into());
        assert!(fs::read(out.join(BALL))? == fs::read(bake.good().join(BALL))?);
        bake.tool("verify-run --run .staged-portal").ok()?;
        write(&out.join("owner"), "keep");
        stage(&bake.good()).refused("output already exists")?;
        assert_eq!(fs::read_to_string(out.join("owner"))?, "keep");
        Ok(())
    }),
    ("an image build checks the Portal before all else", || {
        let bake = Bake::new()?;
        let plan = bake.top.path().join("plan");
        let check = |phases: &str, build: &Path| {
            write(&plan, phases);
            let check = bake.tool("verify-image-context --run").args([build]);
            check.args([Path::new("--phase-list"), &plan])
        };
        let with = "66-bake-quickshell.sh:true\n67-bake-portal.sh:true\n";
        has(
            &check(with, &bake.good()).ok()?,
            &["verified before system bake"],
        )?;
        let ball = bake.empty()?;
        fs::copy(bake.good().join(BALL), ball.join(BALL))?;
        let said = check(with, &ball).refused("invalid Portal artifact")?;
        has(&said, &["manifest.json"])?;
        assert_eq!(names(&ball), [BALL.into()].into());
        let changes = "
            echo x >>install-overlay/distribution/policies.json => is not the staged
            echo x >install-overlay/extra.js => never staged";
        tries(changes, |change| Ok(check(with, &bake.damaged(change)?)))?;
        let empty = bake.empty()?;
        for without in ["01-a.sh:true\n", "01-a.sh:true\n59-tools.sh:true\n"] {
            has(
                &check(without, &empty).ok()?,
                &["outside the selected profile"],
            )?;
        }
        assert!(names(&empty).is_empty());
        let twice = "59-tools.sh:true\n59-tools.sh:true\n";
        for broken in ["", "not-a-phase\n", "67-bake-portal.sh:maybe\n", twice] {
            check(broken, &bake.good()).refused("native build phase plan")?;
        }

        let packages = "install_packages_strict self-build;";
        let after = text("Containerfile").split_once(packages);
        let after = after.ok_or("the build installs no self-build packages")?.1;
        let gate = "mios-portal-tree verify-image-context";
        let lists = ["miosd build --list --profile", "miosd build --list >"];
        has(between(after, "", gate)?, &lists)?;
        for later in ["55-native-build.sh --toolchain", "automation/build.sh"] {
            in_order(after, &[gate, "--run /ctx/artifacts/portal", later])?;
        }
        Ok(())
    }),
    ("every image recipe stages the Portal and tidies up", || {
        let bake = Bake::new()?;
        let staged = bake.root().join(".staged-portal");
        let bad = bake.damaged("echo x >>firefox-*.tar.xz")?;
        has(&bake.recipe(&bake.good())?.ok()?, &["STAGED"])?;
        assert!(!staged.exists());
        lacks(&bake.recipe(&bad)?.refused("sha256 mismatch")?, &["STAGED"])?;
        assert!(!staged.exists());
        for name in ["build-logged", "build-verbose"] {
            let body = between(text("Justfile"), &format!("\n{name}:"), "\n\n")?;
            let steps = body.lines().filter(|line| line.contains("just build"));
            assert_eq!(steps.count(), 1, "{name}");
            lacks(body, &["podman", "stage-portal"])?;
        }
        // Only the core image carries the Portal; the full one builds on it and has to be signed.
        let full = bake.recipe(&bake.good())?.env("MIOS_IMAGE_STAGE", "full");
        let unsigned = full.env("MIOS_BUILD_RPM_SIGNING", "skip");
        unsigned.refused("Full requires RPM signing")?;
        assert!(!staged.exists());
        let build = || bake.recipe(&bake.good());
        let newest = bake.newest(build()?).done()?;
        has(&newest.out, &["STAGED"])?;
        lacks(&newest.err, &["building it now"])?;
        write(&staged.join("owner"), "keep");
        lacks(&build()?.refused("already exists")?, &["STAGED"])?;
        assert_eq!(fs::read_to_string(staged.join("owner"))?, "keep");
        Ok(())
    }),
    ("a machine without a fitting Portal build makes one", || {
        let bake = Bake::new()?;
        let build = "mios_ci_build_portal() { mkdir \"$1/.staged-portal\"; echo built >\"$1/.staged-portal/manifest.json\"; }\n";
        write(&bake.root().join("tools/lib/ci-runtime.sh"), build);
        let image = "print('registry.example/builder:1')\n";
        write(&bake.root().join("tools/ci-suites.py"), image);
        // No container starts here: sudo answers every podman call itself.
        let bin = bake.top.path().join("bin");
        stand_in(
            &bin,
            "sudo",
            "#!/bin/sh\n[ \"$1\" = podman ] || exec \"$@\"\n",
        );
        for change in [
            ">>install-overlay/mios-autoconfig.cfg",
            ">install-overlay/extra.js",
        ] {
            let old = bake.damaged(&format!("echo x {change}"))?;
            let build = bake.newest(bake.recipe(&old)?);
            let done = build.path_first(&bin).done()?;
            assert_eq!(done.code, 0, "{change}: {}", done.err);
            has(&done.out, &["STAGED"])?;
            has(&done.err, &["building it now"])?;
        }
        Ok(())
    }),
    ("the build machine checks its package sources first", || {
        let bin = tempfile::tempdir()?;
        stand_in(
            bin.path(),
            "dnf",
            "#!/bin/sh\necho \"dnf $*\"; exit \"$DNF\"\n",
        );
        let check = |code: &str| {
            let check = "source tools/lib/ci-runtime.sh; mios_ci_require_portal_repo_access";
            bash(check).path_first(bin.path()).env("DNF", code)
        };
        let asked = "dnf --setopt=timeout=5 --setopt=retries=1 --refresh makecache\n";
        assert_eq!(check("0").ok()?, asked);
        let said = check("1").refused("private network namespace")?;
        has(&said, &[asked, "host connectivity is not sufficient"])?;
        let source = text("tools/lib/ci-runtime.sh");
        has(source, &["timeout --kill-after=5s 60s dnf"])?;
        let next = "mios_ci_verify_devcontainer_account()";
        let build = between(source, "mios_ci_build_portal() (", next)?;
        let steps = [
            "sudo podman exec",
            "mios_ci_require_portal_repo_access",
            "dnf install -y --setopt=install_weak_deps=False",
        ];
        in_order(build, &steps)?;
        lacks(between(build, "", steps[0])?, &["--network=host"])
    }),
    ("the image can check the Portal and may start it", || {
        let packages = setting(&["packages", "self-build", "pkgs"])
            .as_array()
            .unwrap();
        for name in ["gzip", "xz"] {
            assert!(packages.iter().any(|p| p.as_str() == Some(name)), "{name}");
        }
        let trusted = text("etc/fapolicyd/fapolicyd.rules");
        has(trusted, &["dir=/usr/lib/mios/portal/"])?;
        lacks(trusted, &["dir=/usr/lib/mios/webshell/"])
    }),
    ("the builder keeps its limits and pins no version", || {
        let table = setting(&["desktop", "portal", "builder"]);
        let word = |key: &str| table[key].as_str().unwrap();
        let number = |key: &str| table[key].as_integer().unwrap();
        assert!(["artifact", "full"].contains(&word("lane")));
        assert!((1..=6).contains(&number("jobs")));
        assert!(number("min_free_gb") >= 40);
        assert_eq!(word("scope_swap_max"), "0");
        assert_eq!(word("container_memory"), word("container_memory_swap"));
        let memory = word("scope_memory_max").strip_suffix('G').unwrap();
        assert!(memory.parse::<u32>()? <= 13);
        assert!(word("base_image").ends_with(":latest"));
        assert!(!word("artifact_app_name").is_empty());
        let key = word("release_key_fingerprint");
        assert!(regex::Regex::new("^[0-9A-F]{40}$")?.is_match(key));
        let version = regex::Regex::new(r"\b1[0-9]{2}\.[0-9]+(esr)?\b")?;
        assert!(!version.is_match(&table.to_string().replace(key, "")));
        let packages = table["packages"].as_array().unwrap();
        let once: BTreeSet<_> = packages.iter().map(|p| p.as_str()).collect();
        assert!(!once.is_empty() && once.len() == packages.len());
        Ok(())
    }),
    ("the builder stops on an impossible setting", || {
        let edits = r#"
            s/^jobs/jobs/ => ok PB_PORTAL_URL=
            s/^release_key.*// => builder.release_key_fingerprint is missing
            s/^jobs = .*/jobs = 12/ => jobs > 6 is refused
            s/^lane = .*/lane = "turbo"/ => 'turbo' is neither artifact nor full"#;
        let dir = tempfile::tempdir()?;
        let script = r#"sed "/^\[desktop.portal.builder\]/,/^\[/ $EDIT" "$MIOS_VENDOR_TOML" >edited
            MIOS_VENDOR_TOML=$PWD/edited bash "$WRAPPER" config"#;
        tries(edits, |edit| {
            Ok(builder(script, dir.path()).env("EDIT", edit))
        })
    }),
    ("the build's user namespace fits who builds", || {
        // Stops the real script once its container arguments are complete; only who runs it, and where, is made up.
        let script = r#"mkdir work group; echo 1 | tee group/memory.max >group/memory.swap.max
            printf '[desktop.portal.builder]\nwork_root = "%s/work"\nartifact_root = "%s/made"\n' "$PWD" "$PWD" >host.toml
            cat >hook <<'EOF'
id() { case "${1:-}" in -u|-g) echo "$TEST_UID" ;; *) command id "$@" ;; esac; }
awk() { if [ "$1" = -F: ]; then echo "/../../..$GROUP"; else command awk "$@"; fi; }
set -T
trap 'if [[ "$BASH_COMMAND" == "for v in "* ]]; then printf "%s\n" "${RUN_ARGS[@]}"; exit 0; fi' DEBUG
EOF
            export MIOS_HOST_TOML=$PWD/host.toml XDG_RUNTIME_DIR=$PWD MIOS_PORTAL_BUILD_SCOPED=1 MIOS_PORTAL_BUILD_TS=test
            for uid in 0 1000; do
                TEST_UID=$uid GROUP=$PWD/group BASH_ENV=$PWD/hook bash "$WRAPPER" | grep userns
            done
            TEST_UID=0 GROUP=$PWD/none BASH_ENV=$PWD/hook bash "$WRAPPER""#;
        let dir = tempfile::tempdir()?;
        let done = builder(script, dir.path()).done()?;
        assert_eq!(
            done.out, "--userns=host\n--userns=keep-id\n",
            "{}",
            done.err
        );
        assert_eq!(done.code, 1);
        has(&done.err, &["not inside a memory-capped cgroup"])
    }),
    ("the build records the disk space it used, or fails", || {
        let script = r#"source <(sed -n '/^size_of()/,/^M_FREE_GB=/{/^M_FREE_GB=/!p}' "$WRAPPER"); echo "$M_DISK_WORK $M_DISK_STORE""#;
        let before = r#"set -o pipefail; mkdir -p work/ff-1 'a store'; echo work >work/ff-1/a; echo stored >'a store/a'
            PODMAN=(podman); FFV=1; PB_WORK=$PWD; size() { du -sxb "$1" | cut -f1; }
            id() { echo "$TEST_UID"; }
            podman() {
                [ "$TEST_UID" != 0 ] || { echo 'use unshare with rootless' >&2; return 125; }
                [ "$1" = unshare ] || return 2
                shift; echo "NAMESPACE $*" >&2; "$@"
            }
            echo "$(size work/ff-1) $(size 'a store')""#;
        for uid in ["0", "1000"] {
            let measure = |store: &str| {
                let dir = tempfile::tempdir()?;
                let run = builder(&format!("{before}\n{script}"), dir.path());
                run.env("STORE", store).env("TEST_UID", uid).done()
            };
            let done = measure("a store")?;
            let sizes: Vec<&str> = done.out.lines().collect();
            assert!(done.code == 0 && sizes.len() == 2, "{done:?}");
            assert_eq!(sizes[0], sizes[1]);
            assert_eq!(done.err.contains("NAMESPACE du -sxb a store"), uid != "0");
            let gone = measure("gone")?;
            assert!(gone.code != 0 && gone.out.lines().count() == 1, "{gone:?}");
            has(&gone.err, &["No such file or directory"])?;
        }
        Ok(())
    }),
    ("two heavy builds never run at the same time", || {
        let dir = tempfile::tempdir()?;
        let bash = |script: &str| {
            let lib =
                "lock() { mios_heavy_lock_exec \"$@\"; }; . \"$REPO/usr/lib/mios/heavy-lock.sh\"";
            builder(&format!("{lib}\n{script}"), dir.path())
        };
        let said = bash(
            r#"mkfifo go; : >order
            lock file sh -c 'echo first >>order; : >held; read -r _ <go; echo first done >>order' &
            until [ -e held ]; do sleep 0.05; done
            for wait in 0 1; do
                rc=0; HEAVY_LOCK_WAIT=$wait lock file sh -c 'echo beside >>order' || rc=$?
                echo "gave up $rc"
            done
            lock file sh -c 'echo second >>order' 2>waiting &
            until [ -s waiting ]; do sleep 0.05; done
            echo >go; wait; cat order"#,
        );
        let order = "gave up 75\ngave up 75\nfirst\nfirst done\nsecond\n";
        assert_eq!(said.ok()?, order);
        let calls = "lock '' => lock path required
            lock file => command required
            lock none/file true => none is missing";
        tries(calls, |call| Ok(bash(call)))
    }),
    ("the builder refuses changes it cannot carry", || {
        let cases = r#"
            patch_for browser/themes/shared/a.css browser/css.patch; check policy artifact => ok policy ok
            patch_for dom/base/Element.cpp browser/cpp.patch; check policy artifact => dom/base/Element.cpp
            patch_for dom/base/Element.cpp browser/cpp.patch; check policy full => ok policy ok
            echo 'fn main() {}' >src/browser/lib.rs; check policy artifact => lib.rs
            echo 'ac_add_options --enable-lto=cross,full' >configs/common/mozconfig; check policy artifact => LTO
            echo 'ac_add_options --enable-lto=cross,full' >configs/common/mozconfig; check policy full => LTO
            echo 'export MOZ_PGO=1' >mozconfig; check policy full => PGO
            file; link; check copy-patch => ok copy-patches ok
            file; cp src/$f engine/$f; check copy-patch => copy-patches missing from engine/
            file; check copy-patch => copy-patches missing from engine/
            file; link; patch_for browser/b.css browser/b.patch; check copy-patch => Surfer recorded 0 patches, src/ has 1"#;
        let helpers = r#"f=browser/a.js; mkdir -p src/browser configs/common engine/browser .surfer
            : >mozconfig; : >configs/common/mozconfig; echo 0 >.surfer/patchCount
            patch_for() { printf -- '--- a/%s\n+++ b/%s\n@@ -1 +1 @@\n-a\n+b\n' "$1" "$1" >"src/$2"; }
            file() { echo 'pref("a", 1);' >src/$f; }
            link() { ln -s "$PWD/src/$f" engine/$f; }
            check() { bash "$INNER" "$1-check" "$PWD" "${2:-}"; }"#;
        let top = tempfile::tempdir()?;
        tries(cases, |case| {
            let dir = tempfile::tempdir_in(top.path())?.keep();
            Ok(builder(&format!("{helpers}\n{case}"), &dir))
        })
    }),
    ("the builder takes only the newest signed release", || {
        if !installed("gpg") {
            return skip("gpg is not installed");
        }
        // The upstream servers as files, signed with a key made here.
        let site = r#"
            echo '{"LATEST_FIREFOX_VERSION": "158.0.1"}' >firefox_versions.json
            echo '{"releases": {"firefox-158.0.1": {"build_number": 2}}}' >firefox.json
            echo '{"dist-tags": {"latest": "1.2.3"}}' >'@zen-browser%2fsurfer'
            printf '{"source": {"revision": "%040d", "tree": "mozilla-release"}, "target": {"version": "158.0.1"}, "build": {"id": "7"}}' 8 >buildhub.json
            printf '%0128d  source/firefox-158.0.1.source.tar.xz\n' 5 >SHA512SUMS
            mkdir -m 700 keys; export GNUPGHOME="$PWD/keys"
            trap 'gpgconf --homedir "$GNUPGHOME" --kill all' EXIT
            gpg --batch --quiet --passphrase '' --quick-gen-key 'Release <release@example.invalid>' ed25519 sign
            gpg --batch --quiet --armor --export >KEY
            gpg --batch --quiet --armor --detach-sign -o SHA512SUMS.asc SHA512SUMS
            gpg --batch --with-colons --fingerprint | awk -F: '$1=="fpr"{print $10; exit}'"#;
        let made = tempfile::tempdir()?;
        let key = bash(site).dir(made.path()).ok()?;
        let config = builder("bash \"$WRAPPER\" config", made.path()).ok()?;
        let cases = r#"
            inner resolve => ok "firefox": "158.0.1"
            inner resolve => ok "surfer": "1.2.3"
            inner resolve => ok /candidates/158.0.1-candidates/build2/linux-x86_64/en-US/buildhub.json
            inner resolve-env => ok firefox_version=158.0.1
            inner resolve-env => ok firefox_revision=0000000000000000000000000000000000000008
            inner resolve-env => ok surfer_version=1.2.3
            inner verify-sums => ok 5  firefox-158.0.1.source.tar.xz
            PB_KEY_FPR=0 inner verify-sums => is not the SSOT trust anchor
            PB_SURFER_PKG=@a/none inner resolve => npm registry lookup for @a/none failed
            PB_NPM= inner resolve => input PB_NPM is unset
            SITE=/nonexistent inner resolve => product-details lookup failed
            sed -i 's/5  /6  /' SHA512SUMS; inner verify-sums => signature does not verify
            sed -i 's/"000/"/' buildhub.json; inner resolve => is not a full sha
            sed -i 's/158.0.1/157.0/' buildhub.json; inner resolve => is for 157.0, not 158.0.1
            inner bogus => usage:"#;
        let script = r#"cp "$MADE"/*.* "$MADE"/@* "$MADE"/KEY "$MADE"/SHA512SUMS .; eval "$CONFIG"
            export SITE=$PWD PATH=$PWD:$PATH PB_CACHE=$PWD/cache PB_KEY_FPR=$KEY PB_PRODUCT_DETAILS PB_ARCHIVE PB_NPM PB_SURFER_PKG
            inner() { bash "$INNER" "$1"; }
            export TMPDIR=$PWD
            trap 'for keys in "$TMPDIR"/tmp.*/; do gpgconf --homedir "$keys" --kill all; done' EXIT"#;
        tries(cases, |case| {
            let dir = tempfile::tempdir_in(made.path())?.keep();
            let curl = r#"#!/bin/sh
                out=/dev/stdout; last=; for arg do [ "$last" != -o ] || out=$arg; last=$arg; done
                case $last in https://*) ;; *) exit 3 ;; esac
                [ -f "$SITE/${last##*/}" ] || exit 22
                cat "$SITE/${last##*/}" >"$out""#;
            stand_in(&dir, "curl", curl);
            let run = builder(&format!("{script}\n{case}"), &dir);
            Ok(run
                .env("MADE", made.path())
                .env("KEY", key.trim())
                .env("CONFIG", &config))
        })
    }),
    ("the Portal opens an address, home or desktops", || {
        let desktops = "https://portal.example.invalid/#/@mios-ps5/desktops";
        let machine = &["--desktops", "mios-ps5"];
        for (args, url) in [(&[URL][..], URL), (&[], HOME), (machine, desktops)] {
            let portal = Launcher::new();
            portal.open(args).ok()?;
            portal.opened(url)?;
        }
        let portal = Launcher::new();
        for bad in [&[][..], &[""], &["-x"], &["a/b"], &["a b"], &["a#b"]] {
            let args = [&["--desktops"], bad].concat();
            assert_eq!(portal.open(&args).done()?.code, 2, "{bad:?}");
        }
        assert!(portal.log("log").is_empty());
        Ok(())
    }),
    ("an open Portal takes an address or is focused", || {
        let portal = Launcher::new();
        let locked = |args: &[&str]| {
            let lock = run("flock").args([portal.path("runtime/mios-portal/lock")]);
            portal.env(lock.args(["sh", &Launcher::script()]).args(args))
        };
        locked(&[]).ok()?;
        assert!(portal.log("log").is_empty());
        has(
            &portal.log("log.hyprctl").join("\n"),
            &["focus", "mios-portal"],
        )?;
        locked(&[HOME]).ok()?;
        portal.opened(HOME)
    }),
    ("without a browser no address goes in a circle", || {
        let log = "echo \"$*\" >>\"$LOG\"";
        let again = &format!("{log}\nexec sh \"$PORTAL\" \"$@\"");
        for (handler, open, tries, works) in [
            ("echo mios-portal.desktop", log, 0, false),
            ("echo other.desktop", log, 1, true),
            ("exit 1", again, 1, false),
        ] {
            let portal = Launcher::new();
            portal.program("xdg-mime", handler);
            portal.program("xdg-open", open);
            let start = portal.open(&[URL]).env("MIOS_PORTAL_BIN", "/nonexistent");
            match works {
                true => start.ok()?,
                false => start.refused("No viable browser runtime")?,
            };
            assert_eq!(portal.log("log"), vec![URL; tries], "{handler}");
        }
        Ok(())
    }),
    ("a desktop link arrives in the Portal unchanged", || {
        if !installed("gio") {
            return skip("gio is not installed");
        }
        let portal = Launcher::new();
        portal.program("mios-portal", "exec sh \"$PORTAL\" \"$@\"");
        let exec = portal.path("bin/mios-portal").display().to_string();
        portal.application("mios-portal", &exec);
        let open =
            "gio open \"$0\"; for _ in $(seq 100); do [ ! -s \"$LOG\" ] || exit 0; sleep 0.1; done";
        portal.env(bash(open)).args([URL]).ok()?;
        portal.opened(URL)
    }),
    ("the Portal is the default until a person chooses", || {
        let first = &setting(&["desktop", "default_applications", "launchers"])[0];
        assert_eq!(first.as_str(), Some("mios-portal"));
        let entry = setting(&["desktop", "launchers", "mios-portal"]);
        let word = |key: &str| entry[key].as_str().unwrap();
        assert!(word("exec_cmd").split(' ').any(|arg| arg == "%u"));
        let kinds: BTreeSet<&str> = word("mime_type").trim_matches(';').split(';').collect();
        assert_eq!(kinds, KINDS.split(' ').collect());
        if !installed("gio") || !installed("xdg-mime") {
            return skip("gio and xdg-mime are not installed");
        }
        let portal = Launcher::new();
        for name in ["mios-portal", "other"] {
            portal.application(name, "/bin/true");
        }
        let own = portal.path("config/mimeapps.list");
        let choice = KINDS.replace(' ', "=other.desktop;\n");
        let choice = format!("[Default Applications]\n{choice}=other.desktop;\n");
        for wanted in ["mios-portal.desktop", "other.desktop"] {
            if wanted == "other.desktop" {
                write(&own, &choice);
            }
            for kind in KINDS.split(' ') {
                for tool in [&["gio", "mime"][..], &["xdg-mime", "query", "default"]] {
                    let said = portal
                        .env(run(tool[0]).args(&tool[1..]).args([kind]))
                        .ok()?;
                    let line = said.lines().next().unwrap_or_default();
                    assert_eq!(line.rsplit(": ").next(), Some(wanted), "{tool:?} {kind}");
                }
            }
        }
        assert_eq!(fs::read_to_string(own)?, choice);
        Ok(())
    }),
    ("signing in opens the Portal unless told not to", || {
        let key = "desktop.portal.start_on_login";
        let shipped = setting(&key.split('.').collect::<Vec<_>>());
        assert_eq!(shipped.as_bool(), Some(true));
        let open = format!(
            "-q eval hl.dispatch(hl.dsp.exec_cmd('{}'))",
            Launcher::script()
        );
        let off = format!("{key}=false");
        for (extra, without, opens) in [("", "", 1), (&off, "", 0), ("", key, 0)] {
            let portal = Launcher::set(extra, without);
            portal.open(&["--login"]).ok()?;
            assert_eq!(portal.log("log.hyprctl"), vec![open.clone(); opens]);
            assert!(portal.log("log").is_empty());
        }
        Ok(())
    }),
    ("the desktop session starts the Portal once", || {
        let name = "mios-portal-home.service";
        let shipped = text("usr/lib/systemd/user/mios-portal-home.service");
        let values = "Unit PartOf => mios-desktop.target
            Service Type => oneshot
            Service ExecStart => /usr/bin/mios-portal --login
            Service ExecCondition => /usr/bin/hyprctl -q version
            Install WantedBy => mios-desktop.target";
        for (place, wanted) in pairs(values) {
            let (section, key) = place.split_once(' ').unwrap();
            let set = setting(&["user_units", name, section, key]).as_str();
            assert_eq!(set, Some(wanted), "{key}");
            assert_eq!(unit_values(shipped, section, key), [wanted], "{key}");
        }
        let wants = setting(&["user_units", "mios-desktop.target", "Unit", "Wants"]);
        assert!(wants.as_str().unwrap().split(' ').any(|unit| unit == name));
        Ok(())
    }),
    (
        "the Portal's scripts are the build of their sources",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            let made = [
                "usr/share/mios/portal/home.js",
                "usr/share/mios/portal/status.js",
                "usr/share/mios/configurator/mios.html",
            ];
            let check = |root: &Path| {
                let bundle = "--experimental-strip-types --no-warnings usr/lib/mios/ts/portal/bundle.ts --check --root";
                run("node").args(bundle.split(' ')).args([root])
            };
            let fine = check(repo()).done()?;
            let mut copied = files("^usr/lib/mios/ts/portal/");
            copied.extend(made);
            copied.push("usr/share/mios/mios.toml");
            let copy = tree(&copied);
            for file in made {
                has(&fine.out, &[&format!("{file} matches its sources")])?;
                write(&copy.path().join(file), &format!("{} ", text(file)));
            }
            let edited = made.map(|file| format!("{file} differs from"));
            has(
                &check(copy.path()).refused(&edited[0])?,
                &[&edited[1], &edited[2]],
            )
        },
    ),
    ("the Portal page's own tests pass", || {
        if !installed("node") {
            return skip("node is not installed");
        }
        let suites = files(r"^tests/portal-home/.*\.test\.ts$");
        assert!(suites.len() >= 4, "{suites:?}");
        let flags = "--experimental-strip-types --no-warnings --test --test-reporter=tap";
        let said = run("node").args(flags.split(' ')).args(suites).ok()?;
        has(&said, &["\n# fail 0\n"])?;
        lacks(&said, &["\n# pass 0\n"])
    }),
];
