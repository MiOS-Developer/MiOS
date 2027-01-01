// AI-hint: Tests of the build steps: the image build's source, inputs and secrets, single automation/NN-*.sh stages in a private root, and automation/mios-apply on a running machine.
// AI-related: automation/mios-apply, automation/lib/packages.sh, usr/libexec/mios/mios-build-driver, usr/libexec/mios/57-mios-sys-build.sh, Justfile
use crate::support::*;
use regex::Regex;
use serde_json::Value;
use std::{
    error::Error,
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const DRIVER: &str = "usr/libexec/mios/mios-build-driver";
/// What every builder starts: the driver's own composition of core and full.
const COMPOSE: &str = "mios-build-driver --compose";
const LOGS: &str = r#"for _n in log ok step skip warn err; do
    eval "mios_$_n() { printf '%s %s\n' ${_n^^} \"\$*\"; }"
done
"#;

/// A private folder that stands for / while a stage runs, so that no stage reaches the real one.
struct Root(tempfile::TempDir);

impl Root {
    fn new() -> Root {
        let root = Root(tempfile::tempdir().unwrap());
        fs::create_dir(root.at("tmp")).unwrap();
        root
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn name(&self) -> String {
        self.0.path().display().to_string()
    }
    fn put(&self, name: &str, content: &str) -> PathBuf {
        write(&self.at(name), content);
        self.at(name)
    }
    /// A program in place of a real one.
    fn program(&self, name: &str, script: &str) -> PathBuf {
        stand_in(self.0.path(), name, script)
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }
    /// The host commands that ran, as the stand-ins wrote them down.
    fn calls(&self) -> String {
        fs::read_to_string(self.at("calls")).unwrap_or_default()
    }
    /// A script with its fixed paths under this root.
    fn moved(&self, script: &str) -> String {
        let path = Regex::new(r#"(["\s=])/((?:usr|etc|var/lib|tmp)/)"#).unwrap();
        let to = format!("${{1}}{}/${{2}}", self.name());
        path.replace_all(script, to).into_owned()
    }
    fn bash(&self, script: &str) -> Run {
        self.bash_as(Path::new("stage"), script)
    }
    fn bash_as(&self, name: &Path, script: &str) -> Run {
        run("bash")
            .args([Path::new("-c"), Path::new(script), name])
            .dir(self.0.path())
            .env("ROOT", self.0.path())
            .env("CALLS", self.at("calls"))
            .env("TMPDIR", self.at("tmp"))
    }
    /// Runs automation/STAGE.sh here; `stubs` are bash functions in place of the host's commands.
    fn stage(&self, stage: &str, stubs: &str, live: bool) -> Run {
        let source = self.moved(text(&format!("automation/{stage}.sh")));
        let script = self.put(&format!("automation/{stage}.sh"), &source);
        for library in ["common.sh", "packages.sh"] {
            self.put(&format!("automation/lib/{library}"), stubs);
        }
        self.bash_as(&script, &format!("{LOGS}{stubs}\n. \"$0\""))
            .env("MIOS_LIVE_APPLY", if live { "1" } else { "0" })
    }
    fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let me = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let run = run("git").args(me).args(args).dir(self.0.path());
        Ok(run.ok()?.trim().into())
    }
    fn commit(&self, name: &str, content: &str) -> Check {
        self.put(name, content);
        self.git(&["add", "-A"])?;
        self.git(&["commit", "-qm", name])?;
        Ok(())
    }
}

/// The part of a script from one text up to, but without, another.
fn part<'a>(script: &'a str, from: &str, to: &str) -> &'a str {
    let start = script.find(from).unwrap_or_else(|| panic!("no {from}"));
    let end = script[start..].find(to);
    &script[start..start + end.unwrap_or_else(|| panic!("no {to} after {from}"))]
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o777
}

/// A program at a path that runs this checkout's miosd: `tool` is a tool in it, "" miosd itself.
fn miosd_at(root: &Root, tool: &str) -> PathBuf {
    let repo = repo().display();
    let run = match tool {
        "" => "native.sh' miosd".into(),
        tool => format!("miosd.sh' {tool}"),
    };
    let script = format!("#!/bin/bash\nexec bash '{repo}/tools/lib/{run} \"$@\"\n");
    root.program("programs/miosd", &script)
}

/// The Justfile recipes that bake an image with a caller's credentials, with their bodies.
fn recipes() -> Vec<(&'static str, &'static str)> {
    let justfile = text("Justfile");
    let head = Regex::new(r"(?m)^([A-Za-z][\w-]*)\s*:").unwrap();
    let heads: Vec<_> = head.captures_iter(justfile).collect();
    let ends = heads.iter().skip(1).map(|c| c.get(0).unwrap().start());
    let ends = ends.chain([justfile.len()]);
    heads
        .iter()
        .zip(ends)
        .map(|(c, end)| {
            (
                c.get(1).unwrap().as_str(),
                &justfile[c.get(0).unwrap().end()..end],
            )
        })
        .filter(|(_, body)| body.contains("_gh_tok=\"") && body.contains(COMPOSE))
        .collect()
}

/// The line of a recipe that starts with `from`, and the next one, as a script.
fn two_lines(body: &str, from: &str) -> String {
    let lines = body.lines().map(|l| l.trim().trim_end_matches('\\'));
    let lines: Vec<_> = lines.skip_while(|l| !l.starts_with(from)).take(2).collect();
    assert_eq!(lines.len(), 2, "no {from}");
    lines.join("\n")
}

const TOKEN: &str = "ghs_TESTTOKEN0123456789";

const SOURCES: &[Case] = &[
    ("mios build takes / with a recorded history only", || {
        // 0: the live root, 1: the build workspace, 9: the build stops.
        let choose = |root: &Root| {
            let function = part(text(DRIVER), "_root_is_source() {", "\n}\n");
            let script = format!(
                "set -euo pipefail\n_fail() {{ echo \"$*\"; exit 9; }}\n{function}\n}}\n\
                 if _root_is_source \"$ROOT/root\" \"$ROOT/revision.json\"; then exit 0; else exit 1; fi"
            );
            let done = root.bash(&script).done().unwrap();
            (done.code, done.out + &done.err)
        };
        let record = |root: &Root| {
            let sum = "sha256sum < root/.git | cut -d ' ' -f 1";
            let sum = root.bash(sum).ok().unwrap();
            let receipt = serde_json::json!({"root_git": {"gitfile_sha256": sum.trim()}});
            root.put("revision.json", &receipt.to_string());
        };
        let owned = |options: &[&str]| -> Result<Root, Box<dyn Error>> {
            let root = Root::new();
            root.put("root/owner-file", "owner\n");
            root.git(&[&["init", "-q"], options, &["root"]].concat())?;
            root.git(&["-C", "root", "add", "-A"])?;
            root.git(&["-C", "root", "commit", "-qm", "owner"])?;
            Ok(root)
        };
        assert_eq!(choose(&owned(&[])?), (0, "".into()), "a checkout");

        let root = owned(&["--separate-git-dir=store"])?;
        assert_eq!(choose(&root).0, 9, "no receipt");
        record(&root);
        root.put("root/owner-file", "not committed\n");
        let state = || {
            [["rev-parse", "HEAD"], ["status", "--short"]]
                .map(|a| root.git(&[&["-C", "root"], &a[..]].concat()).unwrap())
        };
        let before = state();
        assert_eq!(choose(&root), (0, "".into()), "the recorded store");
        assert_eq!(state(), before, "choosing changes nothing");
        assert_eq!(before[1], "M owner-file");
        // The driver then clones its build context from this root.
        let from = format!("file://{}/root", root.name());
        root.git(&["clone", "-q", "--depth=1", &from, "context"])?;
        assert_eq!(root.read("context/owner-file"), "owner\n");
        root.put("revision.json", r#"{"root_git": {"gitfile_sha256": "00"}}"#);
        let (code, said) = choose(&root);
        assert_eq!(code, 9);
        has(&said, &["did not record"])?;

        let root = Root::new();
        root.put("root/.git", &format!("gitdir: {}/store\n", root.name()));
        record(&root);
        let (code, said) = choose(&root);
        assert_eq!(code, 9, "no store behind the pointer");
        has(&said, &["mios-git-root-init.service"])?;

        let root = Root::new();
        fs::create_dir(root.at("root"))?;
        root.git(&["init", "-q"])?;
        assert_eq!(
            choose(&root),
            (1, "".into()),
            "a repository around the root"
        );
        has(text(DRIVER), &["\nif _root_is_source / "])?;
        lacks(text(DRIVER), &["-d /.git "])
    }),
    ("just builds the image under its name in mios.toml", || {
        if !installed("just") {
            return skip("needs just");
        }
        let name = run("just").args(["--evaluate", "IMAGE_NAME"]).ok()?;
        assert_eq!(Some(name.trim()), setting(&["image", "name"]).as_str());
        Ok(())
    }),
    ("nothing uses the old image name", || {
        // The registry does not redirect that name.
        let files = files(
            r"^(Justfile|\.env\.mios|llms\.txt|automation/.*\.sh|(installation|etc/mios|usr/libexec/mios|usr/lib/mios/tools)/.*|usr/share/mios/.*\.toml)$",
        );
        assert!(files.len() > 100);
        let old = Regex::new(r"ghcr\.io/mios-dev/mios([^-\w]|$)").unwrap();
        let old: Vec<_> = files
            .into_iter()
            .filter(|path| repo().join(path).is_file())
            .flat_map(|path| text(path).lines().map(move |line| (path, line)))
            .filter(|(_, line)| old.is_match(line))
            .map(|(path, line)| format!("{path}: {line}"))
            .collect();
        if old.is_empty() {
            Ok(())
        } else {
            Err(old.join("\n").into())
        }
    }),
    ("just hands token and people over as secrets", || {
        let names: Vec<_> = recipes().iter().map(|r| r.0).collect();
        assert_eq!(names, ["build"]);
        for other in ["\nbuild-logged: artifact\n", "\nbuild-verbose: artifact\n"] {
            has(part(text("Justfile"), other, "\n\n"), &["just build"])?;
        }
        let argument = Regex::new(r"build-arg[^\n]*(GITHUB|GH)_TOKEN").unwrap();
        for (name, body) in recipes() {
            let show =
                "\nprintf '%s|%s|%s' \"$_gh_secret\" \"${GITHUB_TOKEN-}\" \"${_gh_tok-unset}\"";
            let script = two_lines(body, "_gh_tok=\"") + show;
            let shell = || run("sh").args(["-c", &script]);
            let secret = format!("--secret id=mios_github_token,env=GITHUB_TOKEN|{TOKEN}|unset");
            assert_eq!(shell().env("GITHUB_TOKEN", TOKEN).ok()?, secret, "{name}");
            assert_eq!(shell().env("GH_TOKEN", TOKEN).ok()?, secret, "{name}");
            assert_eq!(shell().ok()?, "||unset", "{name}");

            for (people, want) in [
                ("[]", "|[]| --secret id=mios_people,env=MIOS_PEOPLE"),
                ("", "||"),
            ] {
                let script = format!(
                    "python3() {{ printf '%s' '{people}'; }}\n{}\nprintf '|%s|%s' \"$MIOS_PEOPLE\" \"$_gh_secret\"",
                    two_lines(body, "MIOS_PEOPLE=")
                );
                assert_eq!(run("sh").args(["-c", &script]).ok()?, want, "{name}");
            }

            let bake = part(body, COMPOSE, "MIOS_BAKE_BOUND_IMAGES=");
            has(bake, &["$_gh_secret"])?;
            lacks(bake, &["mios_user_password_hash"])?;
            assert!(
                !argument.is_match(bake),
                "{name}: a token is no build argument"
            );
            assert!(body.find("_gh_secret=") < body.find(COMPOSE));
        }
        Ok(())
    }),
    ("mios build keeps the token private", || {
        let start = part(text(DRIVER), "_gh_secret=()", "unset _gh_tok");
        let script = format!(
            "_log() {{ echo \"[log] $*\"; }}\n_secret_dir=\"$ROOT\"\n{start}unset _gh_tok\n\
             printf 'ARGS:%s\\nTOK:%s\\n' \"${{_gh_secret[*]-}}\" \"${{_gh_tok-unset}}\""
        );
        for name in ["GITHUB_TOKEN", "GH_TOKEN"] {
            let root = Root::new();
            let said = root.bash(&script).env(name, TOKEN).ok()?;
            let file = root.at("mios_github_token");
            let secret = format!(
                "ARGS:--secret id=mios_github_token,src={}\nTOK:unset",
                file.display()
            );
            has(&said, &[&secret, "are authenticated"])?;
            lacks(&said, &[TOKEN])?;
            assert_eq!(
                (root.read("mios_github_token").as_str(), mode(&file)),
                (TOKEN, 0o600)
            );
        }
        let root = Root::new();
        has(
            &root.bash(&script).ok()?,
            &["ARGS:\nTOK:unset", "unauthenticated"],
        )?;
        assert!(!root.at("mios_github_token").exists());
        Ok(())
    }),
    ("mios build gives podman every required input", || {
        let root = Root::new();
        for (name, content) in [
            ("usr/libexec/mios/mios-toml-get", "#!/bin/sh\necho registry.example/base:1\n"),
            ("tools/stage-portal.sh", "mkdir \"$(dirname \"$0\")/../.staged-portal\"\n"),
            ("usr/lib/mios/mios_access.py", "print([])\n"),
            ("bin/sudo", "#!/bin/bash\n[[ $* = *--compose* ]] || exec \"$@\"\n\
                          ls -d .git .staged-portal Containerfile && printf '%s\\n' \"$@\" > \"$CALLS\"\n"),
            ("bin/podman", "#!/bin/sh\n"),
            ("Containerfile", "ARG BASE_IMAGE\n"),
        ] {
            stand_in(&root.at("source"), name, content);
        }
        root.git(&["init", "-q", "source"])?;
        root.git(&["-C", "source", "add", "."])?;
        root.git(&["-C", "source", "commit", "-qm", "fixture"])?;
        root.git(&["clone", "-q", "source", "work/clone"])?;
        let source = root.at("source").display().to_string();
        let snippet = part(
            text(DRIVER),
            "BUILD_CTX=\"$MIOS_REPO\"",
            "rm -rf \"$_secret_dir\"\n",
        )
        .replace(
            "\"$MIOS_REPO\" = \"/\"",
            "\"$MIOS_REPO\" = \"$ROOT/source\"",
        )
        .replace("file:///", &format!("file://{source}"))
        .replace(" /etc/mios", " \"$ROOT\"/none")
        .replace("\"/usr/libexec/mios/materialize", "\"/none/materialize")
        .replace(
            " /usr/libexec/mios/mios-build-deps",
            " /none/mios-build-deps",
        );
        let script = format!(
            "set -euo pipefail\n_log() {{ :; }}; _fail() {{ echo \"FATAL: $*\" >&2; exit 1; }}\n{snippet}"
        );
        // / itself is cloned first; a checkout is built where it is.
        for from in [root.at("source"), root.at("work/clone")] {
            fs::remove_file(root.at("calls")).ok();
            root.bash_as(Path::new("/none/driver"), &script)
                .path_first(&root.at("source/bin"))
                .env("MIOS_REPO", &from)
                .env("WORKDIR", root.at("work"))
                .env("LOG_FILE", root.at("log"))
                .env("MIOS_RPM_SIGNING_KEY_FILE", "/key")
                .env("GITHUB_TOKEN", TOKEN)
                .ok()?;
            has(
                &root.calls(),
                &[
                    "MIOS_BASE_IMAGE=registry.example/base:1\nbash\n./usr/libexec/mios/mios-build-driver\n--compose\npair\npodman\nlocalhost/mios:latest\n",
                    "\nid=mios_rpm_signing_key,src=/key\n",
                    "\nid=mios_people,src=",
                    "\nid=mios_github_token,src=",
                ],
            )?;
            lacks(&root.calls(), &[TOKEN])?;
        }
        Ok(())
    }),
    (
        "full is built on the core image that was just built",
        || {
            let revision = |host: &Composer| host.0.git(&["rev-parse", "HEAD"]);
            let host = Composer::new()?;
            let keys = "--secret id=mios_rpm_signing_key,src=/key --secret id=other,src=/o \
                    --build-arg MIOS_BAKE_BOUND_IMAGES=1 --network=host";
            host.run("", &format!("pair podman out:1 {keys}")).ok()?;
            let calls = host.0.calls();
            let builds: Vec<_> = calls.lines().filter(|c| c.starts_with("build ")).collect();
            let [core, full] = builds[..] else {
                panic!("{calls}");
            };
            let same = format!(
            "--build-arg BASE_IMAGE=base:1 --build-arg MIOS_PROFILES_DEFAULT=core --build-arg MIOS_SOURCE_REVISION={}",
            revision(&host)?
        );
            // Core needs no release key and bakes no images.
            has(
                core,
                &[
                    "--target core",
                    &same,
                    "id=other",
                    "--network=host",
                    "MIOS_BAKE_BOUND_IMAGES=0",
                ],
            )?;
            lacks(
                core,
                &[
                    "mios_rpm_signing_key",
                    "MIOS_BAKE_BOUND_IMAGES=1",
                    "CORE_IMAGE",
                ],
            )?;
            let parent = format!("--pull=never --build-arg CORE_IMAGE={}", "c".repeat(64));
            has(
                full,
                &[
                    "--target full",
                    &same.replace("=core", "=full"),
                    &parent,
                    keys,
                ],
            )?;
            lacks(full, &["MIOS_BAKE_BOUND_IMAGES=0"])?;
            let tags = |name: &str| host.0.read(&format!("images/{name}"));
            assert_eq!(
                (tags("core:1"), tags("out:1")),
                ("c".repeat(64) + "\n", "f".repeat(64) + "\n")
            );

            // Each later stage reuses that core, and a changed source needs a new one.
            host.run("", "full podman out:2").ok()?;
            host.0.commit("Containerfile", "FROM other\n")?;
            host.run("", "full podman out:3")
                .refused("Run just build-core")?;

            // CI names the core that it verified by its digest.
            let host = Composer::new()?;
            host.run("", "core podman core:1").ok()?;
            fs::remove_dir_all(host.0.at("state"))?;
            let digest = format!("sha256:{}", "d".repeat(64));
            let digest = format!("full podman out:1 --build-arg CORE_MANIFEST_DIGEST={digest}");
            host.run("", &digest).ok()?;
            has(
                &host.0.calls(),
                &[&format!(
                    "image inspect --format {{{{.ID}}}} name@sha256:{}",
                    "d".repeat(64)
                )],
            )
        },
    ),
    ("a wrong parent or option stops the composition", || {
        // What is odd about the host | the call after a good core build | why it is refused
        for (odd, call, why) in [
            ("", "full podman core:1", ""),
            ("", "core podman out:1", ""),
            ("", "other podman out:1", "Unknown MiOS image stage"),
            (
                "",
                "full podman out:1 --tag x",
                "Reserved image composition option: --tag",
            ),
            (
                "",
                "full podman out:1 --target=core",
                "Reserved image composition option: --target",
            ),
            (
                "",
                "full podman out:1 --build-arg BASE_IMAGE=x",
                "selected by the driver",
            ),
            (
                "",
                "full podman out:1 --build-arg MIOS_PROFILES_DEFAULT=core",
                "selected by the driver",
            ),
            (
                "",
                "full podman out:1 --build-arg CORE_MANIFEST_DIGEST=latest",
                "",
            ),
            ("", "full podman out:1 --build-arg CORE_IMAGE=other", ""),
            (
                "echo changed >> Containerfile",
                "full podman out:1",
                "requires a clean source revision",
            ),
            (
                "printf '%064d\\n' 0 > images/core:1",
                "full podman out:1",
                "no longer points at the verified",
            ),
            (
                "export LABELS='full x 1'",
                "full podman out:1",
                "Wrong Core parent",
            ),
            (
                "export LAYERS=no",
                "full podman out:1",
                "Core image has no layers",
            ),
            (
                "export LAYERS=lost",
                "full podman out:1",
                "lost or rewrote Core layers",
            ),
            ("export BUILT='core x'", "full podman out:1", ""),
        ] {
            let host = Composer::new()?;
            host.run("", "core podman core:1").ok()?;
            host.run(odd, call)
                .refused(why)
                .map_err(|e| format!("{odd} {call}: {e}"))?;
            assert!(
                !host.0.at("images/out:1").exists(),
                "{odd} {call}: it was tagged"
            );
        }
        Ok(())
    }),
    ("the image keeps the people it was built with", || {
        has(
            text("Containerfile"),
            &["--mount=type=secret,id=mios_people,required=false"],
        )?;
        let stage = part(
            text("automation/11-user.sh"),
            "if [[ -s /run/secrets/mios_people",
            "\nfi\n",
        );
        for people in ["", "[]"] {
            let root = Root::new();
            root.put("run/secrets/mios_people", people);
            let stage = root.moved(stage).replace(" /run/", " \"$ROOT\"/run/");
            root.bash(&format!("set -eu\n{stage}\nfi")).ok()?;
            let kept = root.at("usr/share/mios/access/people.json").exists();
            assert_eq!(kept, !people.is_empty());
        }
        Ok(())
    }),
    ("mios-build builds with the driver", || {
        let root = Root::new();
        for name in ["driver", "podman", "bootc"] {
            let script = format!(
                "#!/bin/sh\necho {name} \"$@\" $MIOS_NO_PULL$MIOS_SKIP_BIB >> \"$CALLS\"\n"
            );
            stand_in(&root.at("bin"), name, &script);
        }
        let script = text("usr/bin/mios-build")
            .replace("$EUID -ne 0", "1 -eq 0")
            .replace("/usr/libexec/mios/mios-build-driver", "driver");
        let run = root.bash(&script).args(["--tag", "localhost/x:1"]);
        run.path_first(&root.at("bin")).ok()?;
        assert_eq!(
            root.calls(),
            "driver 11\npodman tag localhost/mios:latest localhost/x:1\n\
             bootc switch --transport containers-storage localhost/x:1\n"
        );
        Ok(())
    }),
    ("a received build journal is whole and private", || {
        let root = Root::new();
        let unit = "mios-ps5-abcdef0-1234567890.service";
        let sent: String = (0..2000).map(|n| format!("line {n}\n")).collect();
        let run = miosd("mios-build-journal").args(["receive", unit]);
        run.env("XDG_STATE_HOME", root.0.path()).input(&sent).ok()?;
        let log = format!("mios/build-journals/{unit}.log");
        assert_eq!(root.read(&log), sent);
        for path in [log.as_str(), "mios/build-journals"] {
            assert_eq!(mode(&root.at(path)) & 0o077, 0, "{path}");
        }
        Ok(())
    }),
];

/// Runs 61-flatpak-bake.sh with a flatpak that knows `remotes`; returns the result and flatpak's calls.
/// `broken` is the end of the remote-list call that fails, empty for none.
fn flatpak_bake(
    findmnt: i32,
    broken: &str,
    remotes: &str,
    preseed: &str,
    apps: &str,
) -> (Done, String) {
    let root = Root::new();
    let bin = root.at("bin");
    stand_in(
        &bin,
        "findmnt",
        &format!("#!/bin/sh\necho rw,nosuid\nexit {findmnt}\n"),
    );
    let flatpak = format!(
        "#!/bin/bash\necho \"$*\" >> \"$CALLS\"\n[[ $1 != remote-info ]] || {{ [[ $* == 'remote-info --system --show-runtime fedora org.gnome.Epiphany' ]] && echo org.fedoraproject.Platform/x86_64/f45; exit; }}\n\
         [[ $1 == remote-list ]] || exit 0\n\
         [[ -z '{broken}' || $* != *'{broken}' ]] || exit 1\n[[ $* == *name,url* ]] && cut=1- || cut=1\n\
         printf '{remotes}' | cut -f $cut\n"
    );
    stand_in(&bin, "flatpak", &flatpak);
    root.put(
        "automation/61-flatpak-bake.sh",
        text("automation/61-flatpak-bake.sh"),
    );
    root.put("automation/lib/common.sh", LOGS);
    let done = run("bash")
        .args([
            &root.at("automation/61-flatpak-bake.sh"),
            Path::new("--mios-flatpak-session"),
        ])
        .path_first(&bin)
        .env("CALLS", root.at("calls"))
        .env("MIOS_DESKTOP_FLATPAKS", apps)
        .env("MIOS_DESKTOP_RUNTIME_PRESEED", preseed)
        .env("MIOS_USR_DIR", root.at("usr"))
        .env("MIOS_SHARE_DIR", root.at("share"))
        .done()
        .unwrap();
    (done, root.calls())
}

/// A checkout with the real driver and an image engine that only remembers names, labels and layers.
struct Composer(Root);
impl Composer {
    fn new() -> Result<Composer, Box<dyn Error>> {
        const ENGINE: &str = r#"#!/bin/bash
cd "$ROOT"; echo "$*" >> "$CALLS"
core=$(printf 'c%.0s' {1..64}) full=$(printf 'f%.0s' {1..64})
if [ "$1" = tag ]; then echo "${2#sha256:}" > "images/$3"; exit; fi
if [ "$1" = build ]; then
    while [ $# -gt 0 ]; do case "$1" in --target) id=${!2}; shift ;; --iidfile) echo "sha256:$id" > "$2"; shift ;; esac; shift; done
    exit
fi
case "$5" in name@*) id=$core ;; *:1) id=$(cat "images/$5") ;; *) id=${5#sha256:} ;; esac
revision=$(git rev-parse HEAD)
case "$4 $id" in
    "{{.ID}} "*) echo "sha256:$id" ;;
    *containers.bootc*) echo "${LABELS:-core $revision 1}" ;;
    *Labels*" $core") echo "core $revision" ;;
    *Labels*) echo "${BUILT:-full $revision}" ;;
    *Layers*" $core") [ "$LAYERS" = no ] || printf 'a\nb\n\n' ;;
    *Layers*) [ "$LAYERS" = lost ] && printf 'a\nx\nc\n\n' || printf 'a\nb\nc\n\n' ;;
esac
"#;
        const GETTER: &str = "#!/bin/sh\ncase \"$*\" in *core_local_tag) echo core:1;; *base) echo base:1;; *name) echo name;; esac\n";
        let root = Root::new();
        root.program(
            "bin/podman",
            &ENGINE.replace(
                "id=${!2}",
                "id=$([ $2 = core ] && echo $core || echo $full)",
            ),
        );
        root.program("usr/libexec/mios/mios-toml-get", GETTER);
        root.put(DRIVER, text(DRIVER));
        root.git(&["init", "-q", "."])?;
        root.put(".git/info/exclude", "/bin\n/state\n/images\n/calls\n/tmp\n");
        fs::create_dir(root.at("images"))?;
        root.commit("Containerfile", "FROM scratch\n")?;
        Ok(Composer(root))
    }
    fn run(&self, odd: &str, call: &str) -> Run {
        let script = format!("{odd}\nexec bash {DRIVER} --compose {call}");
        let run = self.0.bash(&script).path_first(&self.0.at("bin"));
        run.env("XDG_STATE_HOME", self.0.at("state"))
    }
}

const IMAGE_STAGES: &[Case] = &[
    ("the bake plan compiles nothing, at a fixed time", || {
        // (time of the last commit, SOURCE_DATE_EPOCH, the program is there, the time it saw)
        for (commit, set, program, seen) in [
            (true, None, true, Some("1700000000\n")),
            (true, Some("42"), true, Some("42\n")),
            (true, Some("abc"), true, None),
            (false, None, true, None),
            (true, None, false, None),
        ] {
            let root = Root::new();
            for file in [
                "automation/85-bake-plan.sh",
                "automation/lib/common.sh",
                "usr/lib/mios/log.sh",
            ] {
                root.put(file, text(file));
            }
            let plan = "#!/bin/sh\necho \"$SOURCE_DATE_EPOCH\" > \"$CALLS\"\n";
            if program {
                root.program("tools/native/target/release/mios-bake-plan", plan);
            }
            root.program("bin/cargo", "#!/bin/sh\ntouch \"$ROOT/compiled\"\nexit 1\n");
            if commit {
                let make = "git init -q && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m x";
                let when = "1700000000 +0000";
                let make = root.bash(make).env("GIT_AUTHOR_DATE", when);
                make.env("GIT_COMMITTER_DATE", when).ok()?;
            }
            let mut stage = root
                .bash("exec bash automation/85-bake-plan.sh")
                .path_first(&root.at("bin"))
                .env("MIOS_LIBEXEC_DIR", root.at("none"))
                .env("GIT_CEILING_DIRECTORIES", root.0.path().parent().unwrap());
            if let Some(set) = set {
                stage = stage.env("SOURCE_DATE_EPOCH", set);
            }
            let done = stage.done()?;
            assert_eq!(
                done.code == 0,
                seen.is_some(),
                "{commit} {set:?} {program}: {done:?}"
            );
            assert_eq!(root.calls(), seen.unwrap_or_default());
            assert!(
                !root.at("compiled").exists(),
                "the bake plan must not compile"
            );
        }
        Ok(())
    }),
    ("only the native build compiles", || {
        let compiles = |script: &str| {
            let said = Regex::new(r"^\s*(#|echo )|_violation|bad\+=|_GEN_MISSING=").unwrap();
            let found = script.lines().filter(|line| !said.is_match(line));
            found
                .filter(|l| l.contains("cargo build") || l.contains("cargo run"))
                .count()
        };
        assert_eq!(compiles("# cargo run\n  cargo build --release -p x\n"), 1);
        assert_eq!(compiles(text("automation/98-drift-checks.sh")), 0);
        let build = text("automation/55-native-build.sh");
        has(build, &["git -C \"$ROOT_DIR\" log -1 --format=%ct"])?;
        let at = |wanted: &str| build.find(wanted).unwrap_or_else(|| panic!("no {wanted}"));
        assert!(at("export SOURCE_DATE_EPOCH") < at("cargo build --release --locked"));
        Ok(())
    }),
    ("the base image is pinned to a signed digest", || {
        const BASE: &str = "ghcr.io/ublue-os/ucore-hci";
        let digest = format!("sha256:{}", "ab".repeat(32));
        let pinned = format!("BASE_IMAGE={BASE}@{digest}\n");
        let tagged = format!("BASE_IMAGE={BASE}:stable-nvidia\n");
        let (signed, none) = (digest.as_str(), "no digest");
        // (what is broken, the changed setting, what skopeo says, cosign's exit code, the result)
        let evil = "base = \"docker.io/evil/ucore:latest\"";
        for (case, change, found, cosign, want) in [
            ("nothing", "", signed, "0", Ok(pinned.as_str())),
            ("pin off", "base_pin = false", "", "0", Ok(&tagged)),
            ("signature", "", signed, "1", Err("no valid signature")),
            ("registry", evil, signed, "0", Err("allowed namespace")),
            (
                "key",
                "base_cosign_key = \"\"",
                signed,
                "0",
                Err("key unset"),
            ),
            ("digest", "", none, "0", Err("unusable digest")),
        ] {
            let root = Root::new();
            let shipped = [
                &format!("base = \"{BASE}:stable-nvidia\""),
                "base_pin = true",
                "base_cosign_key = \"/k.pub\"",
            ];
            let mut toml = String::from("[image]\n");
            for line in shipped {
                let key = line.split_once(" = ").unwrap().0;
                let changed = change.starts_with(&format!("{key} ="));
                toml += &format!("{}  # c\n", if changed { change } else { line });
            }
            root.put("mios.toml", &(toml + "[other]\nbase = \"x\"\n"));
            let old = format!("image\tdigest\tgroup\tsize_gb\nlocalhost/mios-sys\tlocal\tsys\t2.5\n{BASE}:stable-nvidia\tunpinned\tbase\t1.0\n");
            root.put("sbom/bound-images.tsv", &old);
            let skopeo = "#!/bin/sh\necho \"skopeo $*\" >> \"$CALLS\"\necho \"$FOUND\"\n";
            let skopeo = root.program("bin/skopeo", skopeo);
            let sign = "#!/bin/sh\necho \"cosign $*\" >> \"$CALLS\"\nexit \"$COSIGN\"\n";
            let sign = root.program("bin/cosign", sign);
            let stage = root
                .stage("02-materialize-build-ctx", "", false)
                .args(["--pin-base", "mios.toml"])
                .env("MIOS_SKOPEO", skopeo)
                .env("MIOS_COSIGN", sign)
                .env("MIOS_PIN_SBOM_DIR", root.at("sbom"))
                .env("MIOS_BASE_POLICY_OUT", root.at("policy.json"))
                .env("FOUND", found)
                .env("COSIGN", cosign);
            let done = stage.done()?;
            let table = root.read("sbom/bound-images.tsv");
            match want {
                Ok(want) => assert_eq!(
                    (done.code, done.out.as_str()),
                    (0, want),
                    "{case}: {}",
                    done.err
                ),
                Err(why) => {
                    assert!(done.code != 0 && done.err.contains(why), "{case}: {done:?}");
                    assert_eq!((done.out.as_str(), &table), ("", &old), "{case}");
                }
            }
            if case == "nothing" {
                let rows: Vec<_> = table
                    .lines()
                    .filter(|row| row.contains("ucore-hci"))
                    .collect();
                assert_eq!(rows, [format!("{BASE}@{digest}\t{digest}\tbase\t1.0")]);
                has(&table, &["localhost/mios-sys\tlocal\tsys\t2.5\n"])?;
                has(&root.read("policy.json"), &["sigstoreSigned"])?;
                has(&root.calls(), &["cosign verify --key /k.pub"])?;
            } else if case == "pin off" {
                assert_eq!(root.calls(), "", "no tool is asked");
            }
        }
        assert!(setting(&["image", "base_pin"]).is_bool());
        let shipped = text("usr/share/mios/artifacts/sbom/bound-images.tsv");
        let base = Regex::new(r"(?m)^ghcr\.io/ublue-os/ucore-hci[^\t]*\t[^\t]+\tbase\t").unwrap();
        assert!(base.is_match(shipped));
        Ok(())
    }),
    ("the heavy model is baked only when chosen", || {
        const MODEL: &str = "org/heavy";
        /// A hub with one file: it lists the file, then saves it where -o says.
        const HUB: &str = r#"curl() {
            local out=; while (($#)); do [[ $1 != -o ]] || out=$2; shift; done
            if [[ -n $out ]]; then echo x >"$out"; return; fi
            echo listed >>"$CALLS"; echo '{"sha":"r","siblings":[{"rfilename":"a"}]}'
        }"#;
        for (engine, model, baked) in [
            ("", MODEL, false),
            ("auto", MODEL, false),
            ("llamacpp", MODEL, false),
            ("vllm", "", false),
            ("vllm", MODEL, true),
        ] {
            let root = Root::new();
            root.put("usr/share/mios/llamacpp/models/a.gguf", "x");
            let stage = root.stage("73-model-prep", HUB, false);
            let said = with_programs(stage, &root.at("programs"))
                .env("MIOS_LLAMACPP_BAKE_MODELS", "a.gguf=o/r:a")
                .env(
                    "MIOS_LLAMACPP_MODELS_DIR",
                    root.at("usr/share/mios/llamacpp/models"),
                )
                .env("MIOS_SGLANG_BAKE_MODEL", model)
                .env("MIOS_AI_HEAVY_ENGINE", engine)
                .ok()?;
            assert_eq!(
                root.calls(),
                if baked { "listed\n" } else { "" },
                "{engine}"
            );
            let done = format!("Baked {MODEL}");
            if baked {
                has(&said, &[&done])?;
                lacks(&said, &["opt-in"])?;
            } else {
                has(&said, &["opt-in", "egress"])?;
                lacks(&said, &[&done])?;
            }
        }
        Ok(())
    }),
    ("dnf is told when no systemd runs", || {
        let root = Root::new();
        fs::create_dir(root.at("systemd"))?;
        let mut script = String::from(
            "source \"$REPO/automation/lib/packages.sh\" >/dev/null 2>&1\nunset SYSTEMD_OFFLINE\n\
             stub() { echo \"${SYSTEMD_OFFLINE-unset}\"; }\n",
        );
        for (mode, probe) in [
            ("auto", "none"),
            ("", "none"),
            ("auto", "systemd"),
            ("never", "none"),
            ("always", "systemd"),
        ] {
            let table = format!("[build.dnf]\nsystemd_offline = \"{mode}\"\n");
            root.put(
                &format!("{mode}.toml"),
                if mode.is_empty() { "" } else { &table },
            );
            script += &format!("MIOS_TOML=\"$ROOT/{mode}.toml\" MIOS_SYSTEMD_PROBE=\"$ROOT/{probe}\"\n_dnf_retry_exec stub; stub\n");
        }
        let said = root.bash(&script).env("REPO", repo()).ok()?;
        let said: Vec<_> = said.split_whitespace().collect();
        assert_eq!(
            said,
            ["1", "unset", "1", "unset", "unset", "unset", "unset", "unset", "1", "unset"]
        );
        assert_eq!(
            setting(&["build", "dnf", "systemd_offline"]).as_str(),
            Some("auto")
        );
        Ok(())
    }),
    ("package lists: miosd, else the shell", || {
        let root = Root::new();
        let toml = root.put(
            "mios.toml",
            "[packages.leaf]\npkgs = [\"a\", \"b\"]\n[packages.top]\nrequires_sections = [\"leaf\"]\npkgs = [\"c\", \"b\"]\n\
             [packages.off]\nenable = false\npkgs = [\"x\"]\n[packages.needy]\nrequires_sections = [\"off\"]\npkgs = [\"y\"]\n",
        );
        root.program(
            "bin/stub",
            "#!/bin/sh\necho native\ncase \"$*\" in 'packages list top' | 'packages enabled top' | 'packages enabled off') exit \"$ANSWER\" ;; esac\nexit 64\n",
        );
        let mut script = String::from(
            "source \"$REPO/automation/lib/packages.sh\" >/dev/null 2>&1\nexport ANSWER\n",
        );
        for (answer, native) in [(0, 1), (1, 1), (12, 1), (13, 1), (2, 1), (64, 1), (0, 0)] {
            script += &format!("ANSWER={answer} MIOS_PACKAGES_NATIVE={native}\nlist=\"$(get_packages top)\"; echo $?:$list\n");
            script +=
                "_is_section_enabled top; top=$?; _is_section_enabled off; echo enabled $top $?\n";
        }
        script += "get_packages needy; echo $?\n";
        let stub = root
            .bash(&script)
            .env("REPO", repo())
            .env("MIOS_TOML", &toml);
        let said = stub.env("MIOSD_BIN", root.at("bin/stub")).ok()?;
        let said: Vec<_> = said.lines().collect();
        assert_eq!(
            said,
            [
                "0:native",
                "enabled 0 0",
                "1:",
                "enabled 1 1",
                "2:",
                "enabled 1 1",
                "0:",
                "enabled 1 1",
                "0:a b c",
                "enabled 0 1",
                "0:a b c",
                "enabled 0 1",
                "0:a b c",
                "enabled 0 1",
                "1",
            ],
            "a usable answer of miosd counts, else the shell reads the file"
        );

        let list = native("miosd")
            .args(["packages", "list", "top"])
            .env("MIOS_TOML", &toml);
        assert_eq!(
            list.ok()?.split_whitespace().collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        for (call, section, code) in [
            ("enabled", "top", 0),
            ("enabled", "off", 1),
            ("list", "needy", 1),
        ] {
            let real = native("miosd")
                .args(["packages", call, section])
                .env("MIOS_TOML", &toml);
            assert_eq!(real.done()?.code, code, "{call} {section}");
        }
        let wrong = native("miosd").args(["packages", "bogus", "top"]).done()?;
        assert_eq!(wrong.code, 64, "a wrong call is no answer");
        Ok(())
    }),
    ("flatpaks: runtimes first, failures stop", || {
        let apps = "fedora:org.gnome.Epiphany,org.gnome.Loupe";
        let both = "fedora\\thttps://example.invalid/f\\nflathub\\thttps://example.invalid/h\\n";
        let platform = "fedora:org.fedoraproject.Platform";
        let install = "install --system --noninteractive --assumeyes --or-update";

        let (done, calls) = flatpak_bake(0, "", both, &format!("{platform},{platform}"), apps);
        assert_eq!(done.code, 0, "{done:?}");
        has(
            &done.out,
            &[
                "[runtime] Installing runtime/org.fedoraproject.Platform/x86_64/f45",
                "[application] Installing org.gnome.Epiphany",
            ],
        )?;
        let installs: Vec<_> = calls.lines().filter(|c| c.starts_with("install")).collect();
        let refs = [
            "fedora runtime/org.fedoraproject.Platform/x86_64/f45",
            "fedora org.gnome.Epiphany",
            "flathub org.gnome.Loupe",
        ];
        assert_eq!(installs, refs.map(|r| format!("{install} {r}")));

        let (done, calls) = flatpak_bake(0, "", both, "", apps);
        assert_eq!(done.code, 0, "{done:?}");
        lacks(&(done.out + &calls), &["Platform", "[runtime]"])?;

        // A remote that a healthy list lacks is added.
        let (done, calls) = flatpak_bake(
            0,
            "",
            "fedora\\toci+https://example.invalid/f\\n",
            "",
            "org.example.App",
        );
        assert_eq!(done.code, 0, "{done:?}");
        has(
            &calls,
            &[
                "remote-add --system --if-not-exists flathub ",
                &format!("{install} flathub org.example.App\n"),
            ],
        )?;

        // Each remote-list call of the script fails once on its own: known remotes, an application's
        // remote URL, a runtime's remote URL.
        for (findmnt, broken, preseed) in [
            (1, "", ""),
            (0, "--columns=name", ""),
            (0, "--columns=name,url", ""),
            (0, "--columns=name,url", platform),
        ] {
            let (done, calls) = flatpak_bake(findmnt, broken, both, preseed, "org.example.App");
            assert_ne!(done.code, 0, "findmnt {findmnt}, {broken}, [{preseed}]");
            lacks(&calls, &["remote-add", "install"])?;
        }
        Ok(())
    }),
    ("the browser comes as a flatpak only", || {
        let strings = |value: &'static toml::Value| -> Vec<&str> {
            value
                .as_array()
                .unwrap()
                .iter()
                .filter_map(toml::Value::as_str)
                .collect()
        };
        let preseed = strings(setting(&["desktop", "runtime_preseed"]));
        assert!(preseed.contains(&"fedora:org.fedoraproject.Platform"));
        let name = Regex::new(r"^[a-z0-9-]+:[A-Za-z0-9_.-]+$").unwrap();
        assert!(preseed.iter().all(|r| name.is_match(r)), "{preseed:?}");
        assert!(strings(setting(&["desktop", "flatpaks"])).contains(&"fedora:org.gnome.Epiphany"));
        let browser = setting(&["desktop", "exclusive_owners", "epiphany"]);
        assert_eq!(browser["owner"].as_str(), Some("flatpak"));
        assert_eq!(browser["rpm"].as_str(), Some("epiphany-runtime"));
        for (section, table) in setting(&["packages"]).as_table().unwrap() {
            let packages = table.get("pkgs").map(strings).unwrap_or_default();
            assert!(
                !packages.contains(&"epiphany-runtime"),
                "[packages.{section}] installs the RPM too"
            );
        }
        Ok(())
    }),
    ("the Python lint fails when pyflakes breaks", || {
        let root = Root::new();
        root.put(
            "automation/lint-python.sh",
            text("automation/lint-python.sh"),
        );
        root.git(&["init", "-q"])?;
        root.commit("sample.py", "import os  # noqa: F401\nx = 1\n")?;
        let lint = |pyflakes: &str| {
            root.program("bin/pyflakes", &format!("#!/bin/sh\n{pyflakes}\n"));
            let path = format!("{}:/usr/bin:/bin", root.at("bin").display());
            root.bash("exec bash automation/lint-python.sh")
                .env("PATH", path)
        };
        let unused = "echo \"$1:1:1 'os' imported but unused\"; exit 1";
        has(&lint(unused).ok()?, &["PASS: no undefined names"])?;
        lint("echo \"$1:1:1 undefined name 'y'\"; exit 1").refused("reference undefined names")?;
        lint("echo internal failure >&2; exit 2").refused("pyflakes failed")?;
        Ok(())
    }),
    ("core scheduling needs a check that succeeds", || {
        let says = "#!/bin/bash\necho 'Core Scheduling (PR_SCHED_CORE): ENABLED'\n";
        for (rest, enabled) in [("seq 1 400\n", true), ("exit 1\n", false)] {
            let root = Root::new();
            root.put("tmp/mios-kver", "0.0.0-nonexistent-fixture\n");
            root.program("usr/libexec/mios/mios-core-sched", &format!("{says}{rest}"));
            let done = run("bash")
                .args(["automation/24-cpu-affinity.sh"])
                .env("CPU_AFFINITY_TARGET_ROOT", root.0.path())
                .done()?;
            assert_eq!(done.code, 0, "{done:?}");
            let failed = (done.out + &done.err).contains("mios-core-sched status failed");
            assert_eq!(failed, !enabled);
            let topology: Value =
                serde_json::from_str(&root.read("var/lib/mios/cpu-topology.json"))?;
            assert_eq!(topology["sched_core_enabled"], enabled);
        }
        Ok(())
    }),
    ("wayvnc must link its own libraries", || {
        let guard = part(
            text("automation/70-bake-wayvnc-upstream.sh"),
            "_ldd_out=\"$(ldd ./build/wayvnc)\"",
            "\nfi",
        );
        let root = Root::new();
        let ldd = |script: &str| {
            root.bash(&format!(
                "set -euo pipefail\ndie() {{ echo \"$*\" >&2; exit 1; }}\nldd() {{ {script}; }}\n{guard}\nfi"
            ))
        };
        ldd("echo 'libc.so.6 => /lib64/libc.so.6'").ok()?;
        ldd("echo 'libneatvnc.so.0 => /lib64/libneatvnc.so.0'").refused("libneatvnc")?;
        ldd("echo 'not a dynamic executable' >&2; return 1").refused("not a dynamic")?;
        Ok(())
    }),
    ("prepare-root.conf follows composefs_mode", || {
        let shipped = text("usr/lib/ostree/prepare-root.conf");
        let line = Regex::new(r"(?m)^composefs_mode = .*$").unwrap();
        let loose = shipped.replace("enabled = verity", "enabled = yes");
        assert_ne!(loose, shipped);
        for (mode, want) in [
            ("verity", Some(shipped)),
            ("yes", Some(loose.as_str())),
            ("off", None),
        ] {
            let root = Root::new();
            let toml = line.replace(
                text("usr/share/mios/mios.toml"),
                format!("composefs_mode = \"{mode}\""),
            );
            let toml = root.put("mios.toml", &toml);
            if want.is_some() {
                root.put("conf", "old\n");
            }
            run("bash")
                .args([repo().join("automation/77-composefs-verity.sh")])
                .dir(root.0.path())
                .env("MIOS_TOML", toml)
                .env("MIOS_TOML_ROOT", repo())
                .env("COMPOSEFS_CONF", root.at("conf"))
                .env(
                    "MIOS_DOTFILES_RENDER",
                    miosd_at(&root, "mios-dotfiles-render"),
                )
                .env("MIOS_COMPOSEFS_NATIVE", "false")
                .ok()?;
            match want {
                Some(want) => {
                    assert_eq!(root.read("conf"), want, "{mode}");
                    assert_eq!(root.read("conf.orig"), "old\n");
                }
                None => assert!(!root.at("conf").exists()),
            }
        }
        Ok(())
    }),
];

const SANDBOX: &str = "etc/mios/containers/coderun-sandbox";

/// sandbox_image of mios-ai-firstboot, with this much free disk space in GB.
fn sandbox_image(root: &Root, argument: &str, free: u32) -> Done {
    root.put(&format!("{SANDBOX}/Dockerfile"), "");
    root.put("usr/libexec/mios/mios-codemode-api.py", "shim\n");
    root.put(
        "usr/libexec/mios/57-mios-sys-build.sh",
        "echo \"base $*\" >> \"$CALLS\"; : > \"$ROOT/base\"\n",
    );
    let from = part(
        text("usr/libexec/mios/mios-ai-firstboot"),
        "sandbox_image() {",
        "if [ \"${1:-}\" = --sandbox-image ]",
    );
    let function = root.moved(&from.replace("/usr/libexec/mios/mios-toml-get", "toml_get"));
    let script = format!(
        r#"
log() {{ echo "$*"; }}
id() {{ echo 850; }}
toml_get() {{ echo 20; }}
df() {{ printf 'Avail\n{free}G\n'; }}
podman() {{ :; }}
sudo() {{
    case "$*" in
        *"image exists localhost/mios-base"*) [[ -e "$ROOT/base" ]] ;;
        *"image exists"*) return 1 ;;
        *" build "*) [[ -e "$ROOT/base" ]] || {{ echo "no mios-base"; return 125; }} ;;
    esac
}}
{function}
sandbox_image {argument}"#
    );
    root.bash(&script).done().unwrap()
}

const SEED: &str = "usr/share/mios/llamacpp/models";
const STORE: &str = "var/lib/mios/llamacpp/models";
const TWO_MODELS: &str = "head.gguf=org/repo:head,embed.gguf=org/repo:embed";

/// Runs 73-model-prep.sh on a live machine; curl downloads only with `net`.
fn model_prep(root: &Root, wanted: &str, net: bool) -> Run {
    let stubs = r#"
restorecon() { echo "label ${1##*/}" >> "$CALLS"; }
curl() { while (($#)); do [[ "$1" != -o ]] || out="$2"; shift; done; [[ -n "$NET" ]] && echo weights > "$out"; }
"#;
    root.stage("73-model-prep", stubs, true)
        .env("NET", if net { "1" } else { "" })
        .env("MIOS_LLAMACPP_BAKE_MODELS", wanted)
        .env("MIOS_LLAMACPP_MODELS_DIR", root.at(SEED))
}

/// Runs the block of 57-gnome.sh that writes the default cursor theme.
fn cursor(root: &Root, stubs: &str) -> Run {
    let block = part(
        text("automation/57-gnome.sh"),
        "# The \"default\" theme",
        "mkdir -p /usr/share/cursors/xorg-x11",
    );
    root.bash(&format!(
        "set -euo pipefail\ndie() {{ echo \"$*\" >&2; exit 1; }}; mios_ok() {{ :; }}\n\
         BIBATA_DIR=/usr/share/icons/Bibata-Modern-Classic\n{stubs}\n{}",
        root.moved(block)
    ))
}

const LIVE_STAGES: &[Case] = &[
    ("a live machine keeps its packages and repositories", || {
        // On a workstation the distro-sync would have downgraded the patched compositor to the stock build.
        let stubs = r#"
DNF_BIN=dnf; DNF_SETOPT=()
dnf() { printf 'dnf %s\n' "$*" >> "$CALLS"; }
rpm() { printf '45\n'; }
install_packages_strict() { printf 'install %s\n' "$1" >> "$CALLS"; }
"#;
        for live in [true, false] {
            let root = Root::new();
            root.put("usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-45-x86_64", "");
            let packit = root.put("etc/yum.repos.d/packit.repo", "[x]\n");
            let hygiene =
                text("automation/lib/repo-hygiene.sh").replace("root=\"${1:-}\"", "root=\"$ROOT\"");
            root.put("automation/lib/repo-hygiene.sh", &hygiene);
            root.stage("05-repos", stubs, live)
                .env("MIOS_VERSIONS_FEDORA", "45")
                .env("MIOS_MIOSD_BIN", "/usr/bin/true")
                .ok()?;
            has(&root.calls(), &["install build-toolchain\n"])?;
            assert_eq!(root.calls().contains("distro-sync"), !live);
            assert_eq!(root.calls().contains("upgrade"), !live);
            assert_eq!(packit.exists(), live, "an operator's repository stays");
            assert_eq!(root.read("etc/dnf/vars/releasever"), "45\n");
        }
        Ok(())
    }),
    ("hv_sock is listed once by its module name", || {
        let root = Root::new();
        let modules = "usr/lib/modules-load.d/mios.conf";
        root.put(modules, "ntsync\n");
        for _ in 0..2 {
            let stage = root.stage("27-vm-gating", "systemctl() { :; }", true);
            stage.env("MIOS_NATIVE", "0").ok()?;
        }
        assert_eq!(root.read(modules), "ntsync\nhv_sock\n");
        Ok(())
    }),
    ("a live machine loads the SELinux modules it stages", || {
        // Staged only, they waited for a reboot and then for a first-boot marker that was already set.
        for live in [true, false] {
            let root = Root::new();
            let load =
                "ls \"$ROOT/usr/share/selinux/packages/mios\" | sed 's/^/load /' >> \"$CALLS\"\n";
            root.put("usr/libexec/mios/selinux-init", load);
            root.put(
                "usr/lib/mios/selinux-rdp.sh",
                "mios_selinux_rdp_port() { :; }\n",
            );
            let stubs = r#"
restorecon() { :; }
semanage() { cat >/dev/null; }
selinuxenabled() { :; }
checkmodule() { touch "${@: -2:1}"; }
semodule_package() { touch "$2"; }
"#;
            root.stage("38-selinux", stubs, live)
                .env("MIOS_MIOSD_BIN", miosd_at(&root, ""))
                .env("MIOS_SELINUX_TOML", repo().join("usr/share/mios/mios.toml"))
                .ok()?;
            assert!(root
                .at("usr/share/selinux/packages/mios/mios_coderun_broker.pp")
                .is_file());
            assert_eq!(root.calls().contains("load mios_coderun_broker.pp"), live);
        }
        Ok(())
    }),
    ("a machine that refuses builds keeps its fan daemon", || {
        // An enforcing fapolicyd refuses the build scripts cargo compiles: the stage failed on every run.
        let check = part(
            text("automation/64-bake-fan-control.sh"),
            "if [[ \"${MIOS_LIVE_APPLY",
            "URL=",
        );
        for (present, permissive) in [(true, 0), (true, 1), (false, 0), (false, 1)] {
            let root = Root::new();
            root.put(
                "etc/fapolicyd/fapolicyd.conf",
                &format!("permissive = {permissive}\n"),
            );
            if present {
                root.program("usr/bin/ventulusd", "");
            }
            let script = format!(
                "mios_warn() {{ :; }}\nsystemctl() {{ :; }}\n{}echo build",
                root.moved(check)
            );
            let said = root.bash(&script).env("MIOS_LIVE_APPLY", "1").ok()?;
            let kept = present && permissive == 0;
            assert_eq!(
                said,
                if kept { "" } else { "build\n" },
                "{present} {permissive}"
            );
        }
        Ok(())
    }),
    ("the sandbox base image is built where it fits", || {
        let root = Root::new();
        let first = sandbox_image(&root, "", 90);
        has(&first.out, &["no mios-base"])?;
        assert_eq!(root.read(&format!("{SANDBOX}/mios_tools.py")), "shim\n");
        assert_eq!(
            root.calls(),
            "",
            "a first boot must not build 13 GB unasked"
        );
        let full = sandbox_image(&root, "build-base", 8);
        assert_eq!((full.code, root.calls()), (1, String::new()), "{full:?}");
        has(&full.out, &["needs 20 GB"])?;
        let fits = sandbox_image(&root, "build-base", 90);
        assert_eq!(
            (fits.code, root.calls().as_str()),
            (0, "base --base-only\n"),
            "{fits:?}"
        );
        Ok(())
    }),
    ("the sandbox stage hands its work on", || {
        let stage = "54-bake-coderun-sandbox";
        let root = Root::new();
        root.put(
            "usr/libexec/mios/mios-ai-firstboot",
            "echo \"firstboot $*\" >> \"$CALLS\"\n",
        );
        root.stage(stage, "log() { :; }\npodman() { :; }", true)
            .ok()?;
        assert_eq!(root.calls(), "firstboot --sandbox-image\n");

        let root = Root::new();
        let context = root.at("ctx").join(SANDBOX);
        root.put(&format!("ctx/{SANDBOX}/Dockerfile"), "FROM scratch\n");
        let shim = root.put("ctx/usr/libexec/mios/mios-codemode-api.py", "shim\n");
        let builder =
            "printf '%s\\n' \"$@\" >> \"$CALLS\"\ntest -f \"$2/Dockerfile\" && test -f \"$3\"\n";
        root.put("usr/libexec/mios/57-mios-sys-build.sh", builder);
        let bake = || {
            let bake = root.stage(stage, "log() { :; }\npodman() { return 99; }", false);
            bake.env("CTX", root.at("ctx"))
        };
        // An image that bakes no containers leaves this one out too.
        bake().ok()?;
        assert!(!root.at("calls").exists());
        bake().env("MIOS_BAKE_BOUND_IMAGES", "1").ok()?;
        let want = format!(
            "--coderun-sandbox\n{}\n{}\n",
            context.display(),
            shim.display()
        );
        assert_eq!(root.calls(), want);
        assert!(
            !context.join("mios_tools.py").exists(),
            "the source stays as it is"
        );
        Ok(())
    }),
    ("the service builder keeps to its own store", || {
        let root = Root::new();
        root.put("usr/lib/mios/paths.sh", "");
        let inputs =
            "#!/bin/bash\nprintf 'MIOS_MCP_PACKAGES=bash\\nMIOS_AGENT_CLI_BUILD_PACKAGES=git\\n'\n";
        let resolver = root.program("usr/bin/mios-resolver", inputs);
        let getter = root.program(
            "usr/bin/mios-toml-get",
            r#"#!/bin/bash
case "$2" in
image|login_db) echo localhost/sample:latest ;;
patroni_version) echo 4.0.1 ;;
source_url) echo https://example.test/sample ;;
build_jobs) echo 2 ;;
build_memory) echo 2g ;;
go_memory_limit) echo 1GiB ;;
*) echo sample ;;
esac
"#,
        );
        root.program(
            "usr/bin/podman",
            r#"#!/bin/bash
printf '%s\n' "$CONTAINERS_STORAGE_CONF $TMPDIR $*" >> "$CALLS"
case "$*" in
  *'build '*'mios-coderun-sandbox:latest '*)
      ctx="${@: -1}"
      [[ "$ctx" == "$SCRATCH/tmp/coderun-context."* ]] || exit 20
      [[ "$(cat "$ctx/mios_tools.py")" == shim ]] || exit 21
      [[ -f "$ctx/Dockerfile" && -f "$ctx/exec-init.c" ]] || exit 22
      [[ "$(stat -c '%a' "$ctx")" == 700 ]] || exit 23
      [[ "$(stat -c '%a' "$ctx/exec-init.c")" == 644 ]] || exit 24 ;;
esac
"#,
        );
        symlink("/usr/bin/env", root.at("usr/bin/env"))?;
        root.put("ctx/Dockerfile", "FROM scratch\n");
        let exec_init = root.put("ctx/exec-init.c", "int main(void) { return 0; }\n");
        let shim = root.put("shim.py", "shim\n");
        let builder = root.put(
            "builder.sh",
            &root.moved(text("usr/libexec/mios/57-mios-sys-build.sh")),
        );
        let build = || {
            run("bash")
                .args([
                    &builder,
                    Path::new("--coderun-sandbox"),
                    &root.at("ctx"),
                    &shim,
                ])
                .env("CALLS", root.at("calls"))
                .env("SCRATCH", root.at("cache"))
                .env("STORE", root.at("store"))
                .env("MIOS_RESOLVER_BIN", &resolver)
                .env("MIOS_TOML_GET", &getter)
        };
        build().ok()?;
        let calls = root.calls();
        let calls: Vec<_> = calls.lines().collect();
        assert_eq!(
            calls.len(),
            4,
            "build and check the base, then the sandbox: {calls:?}"
        );
        let (cache, store) = (root.at("cache"), root.at("store"));
        let (cache, store) = (cache.display(), store.display());
        for (at, call) in calls.iter().enumerate() {
            has(
                call,
                &[
                    &format!("{cache}/storage.conf "),
                    &format!("--root {store} --runroot {cache}/run"),
                ],
            )?;
            assert!(
                at % 2 == 1 || call.contains(&format!(" {cache}/tmp ")),
                "{call}"
            );
        }
        has(
            calls[3],
            &["image exists localhost/mios-coderun-sandbox:latest"],
        )?;
        assert!(!root.at("ctx/mios_tools.py").exists());
        assert_eq!(
            fs::read_dir(root.at("cache/tmp"))?.count(),
            0,
            "its context is removed"
        );

        fs::remove_file(root.at("calls"))?;
        fs::remove_file(&exec_init)?;
        symlink(&shim, &exec_init)?;
        let linked = build().done()?;
        assert_eq!((linked.code, root.calls().as_str()), (2, ""), "{linked:?}");
        has(&linked.out, &["not symlinks"])
    }),
    ("the k3s policy is built in a private folder", || {
        // In /tmp/k3s-selinux, another user of the machine could have put the policy that root then installs.
        let root = Root::new();
        root.put("tmp/k3s-selinux/k3s.te", "planted\n");
        let stubs = r#"
install_packages() { :; }
record_version() { :; }
git() { [[ "$1" != clone ]] || { mkdir -p "${@: -1}/policy/coreos"; echo upstream > "${@: -1}/policy/coreos/k3s.te"; }; }
make() { cp k3s.te k3s.pp; }
"#;
        root.stage("37-k3s-selinux", stubs, true).ok()?;
        assert_eq!(
            root.read("usr/share/selinux/packages/mios/k3s.pp"),
            "upstream\n"
        );
        assert_eq!(root.read("tmp/k3s-selinux/k3s.te"), "planted\n");
        Ok(())
    }),
    ("a live machine keeps its compositor", || {
        let source = text("automation/65-bake-hyprland.sh");
        // A bake-cache hit would install a compositor whose plugins only the build container can compile.
        let produce = part(
            source,
            "_hl_rpms=",
            "install_packages_strict \"console-pointer\"",
        );
        // The strict install names only the version, so a newer stock release would replace the patched build.
        let select = part(source, "_hl_package=\"$(", "_hl_rpms=");
        for (live, rc, calls, package) in [
            ("1", "rc=1\n", "", "hyprland-1.0-1.mios3\n"),
            ("0", "rc=0\n", "install hyprland.rpm\n", "hyprland-1.0\n"),
        ] {
            let root = Root::new();
            let stubs = r#"set -euo pipefail
mios_warn() { :; }
rpm() { echo hyprland; }
dnf() { [[ "$2" != install ]] || echo "install hyprland.rpm" >> "$CALLS"; }
_rpm_artifacts() { :; }
mios-bake-plan() {
    [[ "$2" != key ]] || echo cached
    [[ "$2" != restore ]] || { mkdir "$5/source"; touch "$5/hyprland-0.rpm" "$5/source/hyprland.src.rpm"; }
}
SCRIPT_DIR=.
"#;
            let script = format!(
                "{stubs}{}\necho \"rc=$_hl_rc\"",
                produce.replace("/usr/libexec/mios/", "")
            );
            assert_eq!(root.bash(&script).env("MIOS_LIVE_APPLY", live).ok()?, rc);
            assert_eq!(root.calls(), calls);

            let stubs = r#"set -euo pipefail
rpm() { [[ "$2" == --quiet ]] || echo hyprland-1.0-1.mios3; }
generator() { echo hyprland-1.0; }
install_packages_strict() { echo "$3"; }
"#;
            let script = format!(
                "{stubs}{}",
                select.replace("/usr/libexec/mios/mios-gen", "generator")
            );
            assert_eq!(
                root.bash(&script).env("MIOS_LIVE_APPLY", live).ok()?,
                package
            );
        }
        Ok(())
    }),
    ("the compiled dconf databases stay in /etc", || {
        // Moving them away took the theme, fonts and MiOS shortcuts out of every session.
        for live in [true, false] {
            let root = Root::new();
            root.put(
                "etc/dconf/db/local.d/00-mios-theme",
                "[org/gnome/desktop/interface]\n",
            );
            let stubs = "glib-compile-schemas() { :; }\ndconf() { echo compiled > \"$ROOT/etc/dconf/db/local\"; }";
            let stage = root.stage("10-locale-theme", stubs, live);
            stage.env("MIOS_MIOSD_BIN", "/usr/bin/true").ok()?;
            assert_eq!(root.read("etc/dconf/db/local"), "compiled\n");
        }
        Ok(())
    }),
    ("the default cursor writes through no link", || {
        const THEME: &str = "usr/share/icons/default/index.theme";
        let same = |path: &Path| {
            let file = fs::metadata(path).unwrap();
            (file.ino(), file.mtime(), file.mtime_nsec())
        };
        let root = Root::new();
        let theme = root.put(THEME, "[Icon Theme]\nInherits=Adwaita\n");
        cursor(&root, "").ok()?;
        has(&root.read(THEME), &["Inherits=Bibata-Modern-Classic\n"])?;
        assert_eq!(mode(&theme), 0o644);
        let before = same(&theme);
        cursor(&root, "").ok()?;
        assert_eq!(same(&theme), before, "a second run rewrites nothing");

        let root = Root::new();
        let chosen = root.put("chosen/index.theme", "operator theme\n");
        let before = same(&chosen);
        fs::create_dir_all(root.at("usr/share/icons/default"))?;
        symlink(&chosen, root.at(THEME))?;
        cursor(&root, "").ok()?;
        assert_eq!(
            (root.read("chosen/index.theme").as_str(), same(&chosen)),
            ("operator theme\n", before)
        );
        assert!(!root.at(THEME).is_symlink());
        has(&root.read(THEME), &["Inherits=Bibata-Modern-Classic\n"])?;

        let root = Root::new();
        root.put("chosen/index.theme", "operator theme\n");
        fs::create_dir_all(root.at("usr/share/icons"))?;
        symlink(root.at("chosen"), root.at("usr/share/icons/default"))?;
        cursor(&root, "").refused("directory is a link")?;
        assert!(root.at("usr/share/icons/default").is_symlink());
        assert_eq!(root.read("chosen/index.theme"), "operator theme\n");

        let root = Root::new();
        root.put(THEME, "operator theme\n");
        assert_eq!(cursor(&root, "mv() { return 42; }").done()?.code, 42);
        assert_eq!(root.read(THEME), "operator theme\n");
        assert_eq!(
            fs::read_dir(root.at("usr/share/icons/default"))?.count(),
            1,
            "no temporary file stays"
        );
        Ok(())
    }),
    ("a live model store keeps link and ready mark", || {
        // (models already there, a vendored model, network, success, embed.gguf afterwards)
        for (models, vendored, net, success, embed) in [
            (
                "head.gguf embed.gguf",
                false,
                false,
                true,
                Some("weights\n"),
            ),
            ("head.gguf", false, true, true, Some("weights\n")),
            ("head.gguf", true, false, true, Some("vendored\n")),
            ("head.gguf", false, false, false, None),
        ] {
            let root = Root::new();
            for name in models.split(' ').chain([".ready"]) {
                root.put(&format!("{STORE}/{name}"), "weights\n");
            }
            if vendored {
                let file = root.put("usr/share/mios/vendored/models/embed.gguf", "vendored\n");
                fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
            }
            fs::set_permissions(root.at(STORE), fs::Permissions::from_mode(0o750))?;
            fs::create_dir_all(root.at(SEED).parent().unwrap())?;
            symlink(root.at(STORE), root.at(SEED))?;
            let done = model_prep(&root, TWO_MODELS, net).done()?;
            assert_eq!(done.code == 0, success, "{done:?}");
            assert_eq!(fs::read_link(root.at(SEED))?, root.at(STORE));
            assert!(
                root.at(STORE).join(".ready").is_file(),
                "the lane lost its .ready mark"
            );
            assert_eq!(mode(&root.at(STORE)), 0o750);
            let file = root.at(STORE).join("embed.gguf");
            assert_eq!(fs::read_to_string(&file).ok().as_deref(), embed);
            if vendored {
                // With root's own mode and label the confined inference lane could not read it.
                assert_eq!(mode(&file), 0o640);
                has(&root.calls(), &["label embed.gguf\n"])?;
            }
        }
        Ok(())
    }),
    ("models that are no longer selected are not deleted", || {
        let root = Root::new();
        let snapshot = root.put("usr/share/mios/vllm/model/weights.safetensors", "weights\n");
        let model = root.put(&format!("{SEED}/head.gguf"), "weights\n");
        for wanted in ["", "head.gguf=org/repo:head"] {
            model_prep(&root, wanted, false).ok()?;
            assert!(model.is_file() && snapshot.is_file(), "[{wanted}]");
        }
        Ok(())
    }),
];

const PHASES: &str = r#"[build.phases]
list = [
  { ordinal = "10", name = "a", script = "10-a.sh", fatal = true, apply_class = "universal" },
  { ordinal = "20", name = "b", script = "20-b.sh", fatal = true, apply_class = "universal" },
  { ordinal = "25", name = "sshd", script = "25-sshd.sh", fatal = true, apply_class = "universal", access = true },
  { ordinal = "30", name = "c", script = "30-c.sh", fatal = false, apply_class = "universal" },
  { ordinal = "42", name = "n", script = "42-n.sh", native = "chrony", fatal = true, apply_class = "universal", renders = true },
  { ordinal = "55", name = "native-build", script = "55-native-build.sh", fatal = true, apply_class = "universal" },
  { ordinal = "79", name = "boot", script = "79-boot.sh", fatal = true, apply_class = "boot-only" },
  { ordinal = "94", name = "cleanup", script = "94-cleanup.sh", fatal = true, apply_class = "bake-only" },
]
[build.native]
workspaces = ["src"]
[security.fapolicyd_trust]
roots = ["/usr/bin"]
"#;
/// Loads the runner as a module. It has no command line switch for another target, so only a test can set one.
const LOAD: &str = r#"
import importlib.machinery, importlib.util, os, pathlib, subprocess, sys
loader = importlib.machinery.SourceFileLoader("mios_apply", sys.argv.pop(1))
runner = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(runner)
"#;
const ENTER: &str = r#"
real, trusted = subprocess.run, "TRUSTS" in os.environ
def fixture(command, **options):
    if command[0] in ("systemctl", "fapolicyd-cli") or "harden" in command:
        assert "harden" not in command or command[1:] == ["harden", "--refresh-trust-only"], command
        if trusted and command[0] != "systemctl":
            with open(os.environ["CALLS"], "a") as calls:
                calls.write("trust\n")
        return subprocess.CompletedProcess(command, 0 if trusted else 1)
    return real(command, **options)
subprocess.run = fixture
runner.mutation_target = lambda: pathlib.Path(os.environ["MIOS_ROOT"])
sys.exit(runner.main())
"#;
const RECEIPT: &str = "var/install-stages.json";
const BACKUPS: &str = "backup with spaces";
const ALL: &str = "55-native-build 10-a 20-b 25-sshd 30-c 79-boot";

/// automation/mios-apply on a private machine whose stages only write down that they ran.
struct Machine(Root);

impl Machine {
    fn new() -> Machine {
        let machine = Machine(Root::new());
        machine.0.put("usr/share/mios/mios.toml", PHASES);
        machine.0.put("etc/ssh/sshd_config", "Port 22\n");
        for name in ALL.split(' ').chain(["94-cleanup"]) {
            machine.stage(name, "");
        }
        machine
    }
    fn stage(&self, name: &str, body: &str) {
        let script = format!("echo \"{name} live=$MIOS_LIVE_APPLY\" >> \"$CALLS\"\n{body}\n");
        self.0.put(&format!("automation/{name}.sh"), &script);
    }
    fn command(&self, args: &str) -> Run {
        fs::remove_file(self.0.at("calls")).ok();
        run("python3")
            .args(["-c", &format!("{LOAD}{ENTER}"), "automation/mios-apply"])
            .args(args.split(' '))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("ROOT", self.0 .0.path())
            .env("CALLS", self.0.at("calls"))
            .env("MIOS_SUBSTRATE", "fhs-host")
            .env("MIOS_ROOT", self.0 .0.path())
            .env("MIOS_VAR_DIR", self.0.at("var"))
            .env("MIOS_APPLY_LOG_DIR", self.0.at("log"))
            .env("MIOS_APPLY_BACKUP_DIR", self.0.at(BACKUPS))
            .env("MIOS_MIOSD_BIN", "/usr/bin/true")
    }
    fn ran(&self) -> String {
        let calls = self.0.calls();
        let names: Vec<_> = calls
            .lines()
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        names.join(" ")
    }
    /// Runs it and expects this exit code and these stages; returns everything it said.
    fn expect(&self, args: &str, code: i32, ran: &str) -> String {
        self.expect_of(self.command(args), args, code, ran)
    }
    fn expect_of(&self, command: Run, args: &str, code: i32, ran: &str) -> String {
        let done = command.done().unwrap();
        let said = done.out + &done.err;
        assert_eq!(
            (done.code, self.ran().as_str()),
            (code, ran),
            "{args}: {said}"
        );
        said
    }
    /// What the receipt says of a stage.
    fn entry(&self, script: &str) -> Value {
        let receipt: Value = serde_json::from_str(&self.0.read(RECEIPT)).unwrap();
        receipt["stages"][script].clone()
    }
    fn is(&self, script: &str) -> String {
        self.entry(script)["status"]
            .as_str()
            .unwrap_or_default()
            .into()
    }
}

/// Fails unless --status lists the stage in this state with this note.
fn listed(said: &str, state: &str, script: &str, note: &str) -> Check {
    let found = said.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some(state) && words.next() == Some(script) && line.contains(note)
    });
    if found {
        Ok(())
    } else {
        Err(format!("no {state} {script} {note}: {said}").into())
    }
}

const APPLY: &[Case] = &[
    ("a failed stage does not withhold the rest", || {
        let machine = Machine::new();
        machine.stage("10-a", "echo 'WARN kept the installed build'");
        machine.stage("20-b", "echo 'no network'; exit 7");
        machine.stage("30-c", "exit 9");
        machine.expect("--apply", 3, ALL);
        assert_eq!(machine.0.calls().matches("live=1").count(), 6);
        for (script, status) in [
            ("10-a.sh", "applied"),
            ("20-b.sh", "failed"),
            ("25-sshd.sh", "applied"),
            ("30-c.sh", "failed"),
            ("42-n.sh", "applied"),
            ("55-native-build.sh", "applied"),
            ("79-boot.sh", "applied"),
            ("94-cleanup.sh", "skipped"),
        ] {
            assert_eq!(machine.is(script), status, "{script}");
        }
        let failed = machine.entry("20-b.sh");
        assert_eq!(
            (&failed["exit"], &failed["reason"]),
            (&7.into(), &"no network".into())
        );
        assert_eq!(
            machine.entry("10-a.sh")["warnings"][0],
            "WARN kept the installed build"
        );
        assert_eq!(machine.entry("94-cleanup.sh")["reason"], "image build only");
        listed(
            &machine.expect("--status", 3, ""),
            "failed",
            "20-b.sh",
            "no network",
        )?;

        // 30-c still fails, but [build.phases] does not require it.
        machine.stage("20-b", "");
        machine.expect("--apply --resume", 0, "20-b 30-c");
        Ok(())
    }),
    ("the access files are saved and can be put back", || {
        let machine = Machine::new();
        machine.stage("20-b", "echo 'Port 8022' > \"$ROOT/etc/ssh/sshd_config\"");
        let said = machine.expect("--apply", 0, ALL);
        machine.expect("--status", 0, "");
        assert_eq!(machine.0.read("etc/ssh/sshd_config"), "Port 8022\n");
        let receipt: Value = serde_json::from_str(&machine.0.read(RECEIPT))?;
        for root in ["source_root", "target_root"] {
            assert_eq!(receipt[root], machine.0.name());
        }
        let saved: Vec<_> = fs::read_dir(machine.0.at(BACKUPS))?.collect::<Result<_, _>>()?;
        assert_eq!(saved.len(), 1);
        assert_eq!(mode(&saved[0].path()), 0o600);
        let undo = said
            .lines()
            .find_map(|l| l.split_once("undo with: "))
            .ok_or("no undo command")?
            .1;
        assert!(
            undo.starts_with(&format!("tar -C {} ", machine.0.name())),
            "{undo}"
        );
        has(undo, &[&saved[0].path().display().to_string()])?;
        machine.0.bash(undo).ok()?;
        assert_eq!(machine.0.read("etc/ssh/sshd_config"), "Port 22\n");
        Ok(())
    }),
    ("a checkout is not the running system", || {
        // Its stages would change the real /etc/ssh, and its own etc would be saved as the way back.
        let machine = Machine::new();
        let live = Root::new();
        for setting in ["MIOS_VAR_DIR", "MIOS_APPLY_BACKUP_DIR"] {
            for args in ["--apply", "--mark-applied --stage 25-sshd"] {
                let command = machine.command(args).env(setting, live.at("tmp"));
                has(
                    &machine.expect_of(command, args, 2, ""),
                    &["not the running system"],
                )?;
                assert_eq!(fs::read_dir(live.at("tmp"))?.count(), 0);
            }
        }
        assert!(!machine.0.at(BACKUPS).exists());

        // The program itself, without the test's target.
        let itself = |source: &str, args: &str| {
            run("python3")
                .args(["automation/mios-apply"])
                .args(args.split(' '))
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env("MIOS_ROOT", source)
                .env("MIOS_SUBSTRATE", "fhs-host")
                .env("MIOS_VAR_DIR", machine.0.at("var"))
                .env("MIOS_APPLY_LOG_DIR", machine.0.at("log"))
                .env("MIOS_APPLY_BACKUP_DIR", machine.0.at(BACKUPS))
                .done()
        };
        let checkout = machine.0.name();
        for source in [checkout.as_str(), "/"] {
            for args in ["--apply", "--mark-applied --stage 10-a"] {
                let refused = itself(source, args)?;
                assert_eq!(refused.code, 2, "{refused:?}");
                has(&refused.err, &["installed /automation/mios-apply"])?;
            }
        }
        // Looking is allowed anywhere.
        for (args, code) in [("--list-stages", 0), ("--status", 3)] {
            let looked = itself(&checkout, args)?;
            assert_eq!(looked.code, code, "{args}: {looked:?}");
            has(&looked.out, &["55-native-build.sh"])?;
        }
        for written in ["var", "log", BACKUPS] {
            assert!(!machine.0.at(written).exists(), "{written}");
        }
        Ok(())
    }),
    ("only an installed, booted MiOS is a target", || {
        let script = format!(
            r#"{LOAD}
good = dict(source=pathlib.Path("/"), runner=pathlib.Path("/automation/mios-apply"), uid=0,
            manager=True, pid1="systemd", top="/", tracked=True, head="a" * 40)
print("good:", runner.target_refusal(**good))
for key, bad in (("source", pathlib.Path("/checkout")), ("runner", pathlib.Path("/checkout/automation/mios-apply")),
                 ("uid", 1000), ("manager", False), ("pid1", "bash"), ("top", "/parent"),
                 ("tracked", False), ("head", "unknown")):
    print(key + ":", runner.target_refusal(**{{**good, key: bad}}))
"#
        );
        let said = run("python3")
            .args(["-c", &script, "automation/mios-apply"])
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .ok()?;
        let said: Vec<_> = said.lines().map(|l| l.split_once(": ").unwrap()).collect();
        let committed = "committed MiOS Git top level";
        for ((name, reason), want) in said.iter().zip([
            "",
            "require the installed",
            "require the installed",
            "requires root",
            "running systemd",
            "running systemd",
            committed,
            committed,
            committed,
        ]) {
            assert!(
                reason.contains(want) && reason.is_empty() == want.is_empty(),
                "{name}: {reason}"
            );
        }
        assert_eq!(said.len(), 9);
        Ok(())
    }),
    ("named stages run alone, image stages never", || {
        let machine = Machine::new();
        machine.expect("--apply --stage 20-b", 0, "20-b");
        machine.expect("--apply --stage 94-cleanup", 2, "");
        let image = machine
            .command("--apply")
            .env("MIOS_SUBSTRATE", "bootc-live");
        machine.expect_of(image, "--apply", 2, "");
        Ok(())
    }),
    ("a moved head repeats no access stage", || {
        // HEAD of / moved four times in two hours; each retry would have run the firewall and sshd stages again.
        let machine = Machine::new();
        machine.0.git(&["init", "-q"])?;
        machine.0.commit("first", "")?;
        machine.expect("--apply", 0, ALL);
        machine.0.commit("second", "")?;
        machine.expect("--apply --resume", 0, "");
        machine.expect("--apply", 0, "55-native-build 10-a 20-b 30-c 79-boot");
        machine.expect("--apply --stage 25-sshd", 0, "25-sshd");
        Ok(())
    }),
    ("a machine older than its receipt keeps its access", || {
        let machine = Machine::new();
        machine.0.put("usr/libexec/mios/miosd", "");
        machine.expect("--apply", 0, "55-native-build 10-a 20-b 30-c 79-boot");
        listed(
            &machine.expect("--status", 3, ""),
            "unconfirmed",
            "25-sshd.sh",
            "--mark-applied",
        )?;
        machine.expect("--mark-applied --stage 25-sshd", 0, "");
        machine.expect("--status", 0, "");
        Ok(())
    }),
    ("old native programs write no configuration", || {
        // The installed generator was older than the committed compositor configuration and would have undone it.
        let machine = Machine::new();
        machine.0.git(&["init", "-q"])?;
        machine.0.commit("src/main.rs", "old")?;
        machine.expect("--apply", 0, ALL);
        machine.0.commit("src/tests/case.rs", "")?;
        machine.expect("--status", 0, "");
        machine.0.commit("src/main.rs", "new")?;
        listed(
            &machine.expect("--status", 3, ""),
            "stale",
            "55-native-build.sh",
            "",
        )?;
        machine.stage("55-native-build", "echo 'this host cannot compile'; exit 1");
        machine.expect("--apply", 3, "55-native-build 10-a 20-b 30-c 79-boot");
        assert_eq!(
            (machine.is("55-native-build.sh"), machine.is("42-n.sh")),
            ("failed".into(), "held".into())
        );
        machine.expect("--apply --stage 42-n", 3, "");
        machine.stage("55-native-build", "");
        machine.expect("--apply --resume", 0, "55-native-build");
        assert_eq!(machine.is("42-n.sh"), "applied");
        Ok(())
    }),
    ("a run that did not happen is no failed stage", || {
        // The installer went on after a damaged receipt or a failed backup.
        let machine = Machine::new();
        let receipt = machine.0.put(RECEIPT, "");
        has(&machine.expect("--apply", 2, ""), &["damaged"])?;
        fs::remove_file(receipt)?;
        machine.0.put(BACKUPS, "a file");
        let refused = machine.command("--apply").done()?;
        assert!(![0, 3].contains(&refused.code), "{refused:?}");
        assert_eq!(machine.ran(), "");
        Ok(())
    }),
    ("a missing image-only feature is reported", || {
        let machine = Machine::new();
        let phases = PHASES.replace(
            "\"bake-only\" }",
            "\"bake-only\", product = \"/usr/bin/feature*\" }",
        );
        machine.0.put("usr/share/mios/mios.toml", &phases);
        machine.expect("--apply", 0, ALL);
        listed(
            &machine.expect("--status", 3, ""),
            "missing",
            "94-cleanup.sh",
            "",
        )?;
        machine.0.put("usr/bin/feature-1", "");
        machine.expect("--status", 0, "");
        Ok(())
    }),
    ("a new program is trusted before the next stage", || {
        // Trusted only at the end, a replaced prompt program failed in every shell until then.
        let machine = Machine::new();
        fs::create_dir_all(machine.0.at("usr/bin"))?;
        machine.stage("10-a", "touch \"$ROOT/usr/bin/program\"");
        let args = "--apply --stage 10-a --stage 20-b";
        machine.command(args).env("TRUSTS", "1").ok()?;
        assert!(
            machine.ran().starts_with("10-a trust trust 20-b"),
            "{}",
            machine.ran()
        );
        Ok(())
    }),
    ("every stage names the class mios.toml gives it", || {
        let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
        assert!(phases.len() > 70);
        let header = Regex::new(r"(?m)^# MIOS_APPLY_CLASS=(\S+)$").unwrap();
        for phase in phases.iter().filter(|phase| phase.get("native").is_none()) {
            let script = phase["script"].as_str().unwrap();
            let class = header.captures(text(&format!("automation/{script}")));
            let class = class.map(|found| found.get(1).unwrap().as_str());
            assert_eq!(class, phase["apply_class"].as_str(), "{script}");
        }
        let access = |name: &str| {
            let mut phases = phases
                .iter()
                .filter(|phase| phase["name"].as_str() == Some(name));
            phases.any(|phase| phase.get("access").and_then(toml::Value::as_bool) == Some(true))
        };
        for name in [
            "user",
            "accounts-db",
            "dns-config",
            "subuid-alloc",
            "fapolicyd-trust",
            "firewall-ports",
            "firewall",
            "sshd-port",
            "hardening",
        ] {
            assert!(access(name), "{name} decides who can log in");
        }
        Ok(())
    }),
    ("a running machine takes no image-only stage", || {
        let stages = run("python3")
            .args(["automation/mios-apply", "--list-stages"])
            .env("MIOS_SUBSTRATE", "fhs-host")
            .env("MIOS_ROOT", repo())
            .ok()?;
        assert!(stages.starts_with("55-native-build.sh\n"));
        has(&stages, &["\n42-chrony-render.sh\n"])?;
        lacks(
            &stages,
            &[
                "01-system-files-overlay.sh",
                "88-finalize.sh",
                "91-strip-build-toolchain.sh",
                "92-export-sbom.sh",
                "94-cleanup.sh",
                "97-ssot-lint.sh",
                "98-drift-checks.sh",
            ],
        )
    }),
];

#[test]
fn image_builds() {
    table(&[SOURCES, IMAGE_STAGES].concat());
}

#[test]
fn running_machines() {
    table(&[LIVE_STAGES, APPLY].concat());
}
