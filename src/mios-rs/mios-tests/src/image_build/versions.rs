// AI-hint: Tests of pinned and latest versions of what the image build fetches: the newest release is resolved, proven and recorded, a pin stands in by name, and a failed check installs nothing.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/image_build.rs, automation/lib/upstream-latest.sh, automation/lib/tmux-desktop.sh, automation/36-ceph-k3s.sh, automation/55-native-build.sh, automation/70-bake-wayvnc-upstream.sh, tools/fetch-image-facts.sh
use crate::support::*;
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

const LIB: &str = "automation/lib/upstream-latest.sh";
const TMUX: &str = "automation/lib/tmux-desktop.sh";
const K3S: &str = "automation/36-ceph-k3s.sh";
const WAYVNC: &str = "automation/70-bake-wayvnc-upstream.sh";
const NATIVE: &str = "automation/55-native-build.sh";
const GETTER: &str = "usr/libexec/mios/mios-toml-get";
const TOML: &str = "usr/share/mios/mios.toml";
/// A release newer than any pin.
const NEW: &str = "99.0.1";

/// Answers a URL with the file http/HOST/PATH. Beside it, .status and .headers set the HTTP answer of a
/// request that asks for one, and .curlexit makes the transfer itself fail.
const CURL: &str = r#"#!/bin/bash
while (($#)); do
    case $1 in
        -o) out=$2; shift ;; -w) code_wanted=1; shift ;; -D) headers=$2; shift ;;
        -H) sent+=("$2"); shift ;; http*) url=$1 ;;
    esac
    shift
done
echo "$url ${sent[*]}" >>"$T/curl.log"
f=$T/http/${url#*://}
if [[ -f $f.curlexit ]]; then echo "curl: (6) no such host" >&2; exit "$(<"$f.curlexit")"; fi
code=200
[[ -f $f ]] || { code=404 f=/dev/null; }
[[ ! -f $f.status ]] || code=$(<"$f.status")
if [[ -n $code_wanted ]]; then cat "$f.headers" >"$headers" 2>/dev/null; else ((code < 400)) || exit 22; fi
cat "$f" >"${out:-/dev/stdout}"
[[ -z $code_wanted ]] || printf %s "$code"
"#;
/// The newest release the forge names, or nothing: what the real program prints for `latest-git`.
const BAKE_PLAN: &str = "#!/bin/sh\nn=${2#https://github.com/}\ncat \"$T/latest/${n%.git}\"\n";
/// git itself; with FORGED set the server advertises another commit.
const GIT: &str = r#"#!/bin/bash
if [[ -n $FORGED && $1 == ls-remote ]]; then "$GIT" "$@" | sed -E 's/^[0-9a-f]{40}/0123456789abcdef0123456789abcdef01234567/'; exit; fi
exec "$GIT" "$@"
"#;
/// Builds nothing: the "binary" is the source archive it was given.
const MIOS_GEN: &str = r#"#!/bin/bash
echo "$*" >>"$T/gen.log"
while (($#)); do case $1 in --install-root) root=$2 ;; --source-archive) source=$2 ;; esac; shift; done
install -D "$source" "$root$TMUX_BINARY"
echo '{}' >"$root$TMUX_BINARY.build.json"
"#;

/// Writes a program through a child: a file this process holds open for writing cannot be started.
pub fn program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let save = run("sh").args(["-c", "cat >\"$0\" && chmod 755 \"$0\""]);
    save.args([path]).input(script).ok().unwrap();
}

/// The sha256 of these bytes.
fn sha(bytes: &[u8]) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("x"), bytes).unwrap();
    let sum = run("sha256sum").args(["x"]).dir(dir.path()).ok().unwrap();
    sum[..64].into()
}

/// How release assets name this machine.
fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "amd64",
    }
}

/// The script from the first line that starts with `from` to the next one that starts with `to`.
fn part(path: &str, from: &str, to: &str) -> String {
    let lines: Vec<_> = text(path).lines().collect();
    let first = lines.iter().position(|line| line.starts_with(from));
    let first = first.unwrap_or_else(|| panic!("{path} has no line {from}"));
    let last = lines[first..].iter().position(|line| line.starts_with(to));
    let last = last.unwrap_or_else(|| panic!("{path} has no {to} after {from}"));
    lines[first..=first + last].join("\n") + "\n"
}

/// The release asset [build.pins.NAME] names here: repository, version, file, and its place in the settings.
fn pin(name: &str) -> (String, String, String, String) {
    let pin = setting(&["build", "pins", name]);
    let repo = match pin.get("repository") {
        Some(repo) => repo.clone(),
        None => {
            let from = pin["repository_from"].as_str().unwrap();
            setting(&from.split('.').collect::<Vec<_>>()).clone()
        }
    };
    let repo = repo.as_str().unwrap().replace("https://github.com/", "");
    let version = pin["version"].as_str().unwrap().to_string();
    let here = [std::env::consts::ARCH, "noarch"];
    let here = here.into_iter().find(|a| pin["assets"].get(a).is_some());
    let here = here.unwrap().to_string();
    let file = pin["assets"][&here]["name"].as_str().unwrap();
    (repo, version, file.into(), here)
}

/// A forge without a network, and the root an image phase installs into.
struct Forge(TempDir);
impl Forge {
    /// With the shipped settings the phases read.
    fn new() -> Forge {
        let forge = Forge(tempfile::tempdir().unwrap());
        for (name, script) in [
            ("curl", CURL),
            ("git", GIT),
            ("mios-bake-plan", BAKE_PLAN),
            ("mios-gen", MIOS_GEN),
            ("dnf5", "#!/bin/sh\necho \"$*\" >>\"$T/dnf.log\"\n"),
            ("go", "#!/bin/sh\nexit 1\n"),
        ] {
            program(&forge.path("bin").join(name), script);
        }
        let getter = format!(
            "#!/bin/sh\nexec '{}' \"$@\"\n",
            repo().join(GETTER).display()
        );
        program(&forge.path(GETTER), &getter);
        for path in [LIB, "automation/lib/masking.sh", "usr/lib/mios/log.sh"] {
            write(&forge.path(path), &forge.moved(text(path)));
        }
        write(&forge.path(TMUX), text(TMUX));
        for dir in ["tmp", "usr/bin", "usr/share/icons", "usr/share/fonts"] {
            fs::create_dir_all(forge.path(dir)).unwrap();
        }
        let mut all = toml::Table::new();
        for path in [
            "build.float",
            "build.pins",
            "desktop.screenshot.satty_repository",
            "keybindings.tmux.desktop",
            "security.sigstore.cosign_major",
            "security.toolchain",
            "theme.cursor_linux",
        ] {
            let keys: Vec<_> = path.split('.').collect();
            put(&mut all, path, setting(&keys).clone());
        }
        write(&forge.path(TOML), &all.to_string());
        forge
    }
    fn set(&self, path: &str, value: impl Into<toml::Value>) {
        let mut all = self.read(TOML).parse().unwrap();
        put(&mut all, path, value.into());
        write(&self.path(TOML), &all.to_string());
    }
    /// With this content as the pinned asset of NAME; `vendored` also puts a copy in the image.
    fn pinned(name: &str, content: &[u8], vendored: bool) -> Forge {
        let (repo, version, file, here) = pin(name);
        let forge = Forge::new();
        let asset = format!("build.pins.{name}.assets.{here}");
        forge.set(&format!("{asset}.sha256"), sha(content));
        if vendored {
            let copy = forge.path("vendored-asset");
            fs::write(&copy, content).unwrap();
            forge.set(&format!("{asset}.vendored"), copy.to_str().unwrap());
        } else {
            let tag = format!("v{version}");
            forge.file(&repo, &tag, &file.replace("{version}", &version), content);
        }
        forge
    }
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap_or_default()
    }
    /// A script whose absolute paths point into this root.
    fn moved(&self, script: &str) -> String {
        let fixed = regex::Regex::new(r#"(?m)(^|[\s"'=:(])/(usr|tmp)/"#).unwrap();
        let root = self.0.path().display();
        let moved = fixed.replace_all(script, format!("${{1}}{root}/$2/"));
        moved.into_owned()
    }
    /// A git repository with one commit and one annotated tag for each of these.
    fn repo(&self, name: &str, tags: &[&str]) {
        let make = r#"git init -q "$0" && cd "$0" && for t; do git commit -q --allow-empty -m "$t" && git tag -a -m "$t" "$t" || exit 1; done"#;
        let dir = self.path("git").join(format!("{name}.git"));
        let make = run("sh").args(["-c", make]).args([dir]).args(tags);
        who(make).ok().unwrap();
    }
    /// The release the forge calls the latest.
    fn latest(&self, name: &str, tag: &str) {
        write(&self.path("latest").join(name), &format!("{tag}\n"));
    }
    fn file(&self, name: &str, tag: &str, file: &str, content: &[u8]) {
        let path = format!("http/github.com/{name}/releases/download/{tag}/{file}");
        write(&self.path(&path), "");
        fs::write(self.path(&path), content).unwrap();
    }
    fn api(name: &str, tag: &str) -> String {
        format!("http/api.github.com/repos/{name}/releases/tags/{tag}")
    }
    /// A release asset with the digest the forge publishes for it. Returns the digest.
    fn asset(&self, name: &str, tag: &str, file: &str, content: &[u8]) -> String {
        self.file(name, tag, file, content);
        let (api, sha) = (self.path(&Forge::api(name, tag)), sha(content));
        let asset = json!({"name": file, "digest": format!("sha256:{sha}")});
        let release = json!({"tag_name": tag, "assets": [asset]});
        write(&api, &release.to_string());
        sha
    }
    /// The forge no longer publishes a digest for the assets of this release.
    fn undigested(&self, name: &str, tag: &str) {
        let api = Forge::api(name, tag);
        let mut release: Value = serde_json::from_str(&self.read(&api)).unwrap();
        for asset in release["assets"].as_array_mut().unwrap() {
            asset.as_object_mut().unwrap().remove("digest").unwrap();
        }
        write(&self.path(&api), &release.to_string());
    }
    fn environment(&self, run: Run) -> Run {
        let (root, bin) = (self.0.path(), self.path("bin"));
        let path = std::env::var_os("PATH").unwrap();
        let mut git = std::env::split_paths(&path).map(|dir| dir.join("git"));
        let tmux = setting(&["keybindings", "tmux", "desktop", "binary"]);
        who(run)
            .dir(root)
            .path_first(&bin)
            .env("T", root)
            .env("GIT", git.find(|git| git.is_file()).unwrap())
            .env("TMUX_BINARY", tmux.as_str().unwrap())
            .env("UL_BAKE_PLAN", bin.join("mios-bake-plan"))
            .env("MIOS_TOML_ROOT", root)
            .env("MIOS_TOML_GET", self.path(GETTER))
            .env("MIOS_NATIVE_BIN_DIR", "")
            .env("MIOS_SBOM_DIR", self.path("sbom"))
            .env("MIOS_VERSION_MANIFEST", self.path("versions.tsv"))
            .env("MIOS_UL_RETRY_DELAY", "0")
            .env("SCURL_SECRETS_DIR", self.path("secrets"))
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}/git/.insteadOf", root.display()),
            )
            .env("GIT_CONFIG_VALUE_0", "https://github.com/")
    }
    /// Runs part of a phase in this root, after what every phase loads first.
    fn sh(&self, script: &str) -> Run {
        let common = part("automation/lib/common.sh", "log_ts()", "die()");
        let load = format!("set -euo pipefail\n. usr/lib/mios/log.sh\n{common}. {LIB}\n");
        let phase = "automation/phase.sh";
        write(&self.path(phase), &(load + &self.moved(script)));
        self.environment(run("bash").args([phase]))
    }
    /// Fails unless the build output names this version with this digest.
    fn recorded(&self, name: &str, version: &str, sha: &str) -> Check {
        let row = format!("{name}\t{version}\t");
        has(&self.read("sbom/binaries.tsv"), &[&format!("{row}{sha}\n")])?;
        has(&self.read("versions.tsv"), &[&row])
    }
}

/// Puts a value at a dotted path.
fn put(table: &mut toml::Table, path: &str, value: toml::Value) {
    let (above, key) = path.rsplit_once('.').unwrap();
    let mut here = table;
    for name in above.split('.') {
        let next = here
            .entry(name)
            .or_insert_with(|| toml::Table::new().into());
        here = next.as_table_mut().unwrap();
    }
    here.insert(key.into(), value);
}

/// git needs a name to commit, and none of this machine's own settings.
fn who(run: Run) -> Run {
    ["GIT_AUTHOR", "GIT_COMMITTER"]
        .iter()
        .fold(run.env("GIT_CONFIG_NOSYSTEM", "1"), |run, who| {
            run.env(&format!("{who}_NAME"), "t")
                .env(&format!("{who}_EMAIL"), "t@example.invalid")
        })
}

/// What a phase must end with: its exit code, and texts its output has and lacks.
fn ends(what: &str, done: &Done, code: i32, says: &[&str], not: &[&str]) -> Check {
    let all = format!("{}{}", done.out, done.err);
    let wrong = |why: String| format!("{what}: exit {}, {why}\n{all}", done.code);
    if done.code != code {
        return Err(wrong(format!("expected {code}")).into());
    }
    has(&all, says).map_err(|e| wrong(e.to_string()))?;
    lacks(&all, not).map_err(|e| wrong(e.to_string()).into())
}

const CODE_SERVER: &str = "coder/code-server";

/// Fetches the code-server RPM as the tools phase does; the output ends with what it found.
fn code_server(forge: &Forge, tag: &str) -> Result<Done, Box<dyn Error>> {
    let fetch = part("automation/59-tools.sh", "_cs_fetch_rpm() {", "}");
    let image = setting(&["image", "sidecars", "code_server"]);
    let image = image.as_str().unwrap().rsplit_once(':').unwrap().0;
    fs::create_dir_all(forge.path("rpm"))?;
    let show = r#"echo "got $_cs_version $_cs_sha $mios_pin_source $(ls rpm)""#;
    let script = format!("{fetch}_cs_fetch_rpm '{image}:{tag}' rpm\n{show}\n");
    forge.sh(&script).done()
}

/// A gzipped archive with a program and its licence, as the screenshot editor is published.
fn satty(licence: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    write(&dir.path().join("satty"), "editor");
    write(&dir.path().join("LICENSE"), licence);
    let pack = run("tar").args(["-czf", "x.tgz", "./satty", "./LICENSE"]);
    pack.dir(dir.path()).ok()?;
    Ok(fs::read(dir.path().join("x.tgz"))?)
}

/// The wayvnc phase in its own root, with a finished build of this machine's kind in place.
struct Wayvnc {
    root: TempDir,
    native: Vec<u8>,
    receipt: Value,
}
impl Wayvnc {
    const BUILDS: i32 = 42;
    const OUT: &'static str = "out/usr/libexec/mios/wayvnc";
    fn new() -> Result<Wayvnc, Box<dyn Error>> {
        let root = tree(&[WAYVNC]);
        let at = |path: &str| root.path().join(path);
        write(&at("usr/lib/mios/log.sh"), "mios_ok(){ :; }\nmios_skip(){ :; }\nmios_log(){ :; }\ndie(){ echo \"$*\" >&2; exit 2; }\n");
        write(&at("automation/lib/common.sh"), "");
        // Stops at the first step after the cache: no clone, package or compiler.
        let stop = format!("install_packages(){{ exit {}; }}\n", Self::BUILDS);
        write(&at("automation/lib/packages.sh"), &stop);
        write(
            &at("usr/share/mios/wayvnc/detached-size.patch"),
            "fixture\n",
        );
        let commit = "a".repeat(40);
        let git = format!("#!/bin/sh\n[ \"$1\" = ls-remote ] || exit 2\necho '{commit} HEAD'\n");
        program(&at("bin/git"), &git);
        let ask = "import sys, platform; print(sys.executable, platform.machine())";
        let python = run("python3").args(["-I", "-c", ask]).ok()?;
        let (python, machine) = python.trim().rsplit_once(' ').unwrap();
        let native = fs::read(python)?;
        program(&at(Self::OUT).join("wayvnc"), "");
        let from = json!({"commit": commit});
        let receipt = json!({
            "wayvnc": from, "neatvnc": from, "aml": from,
            "patch": sha(b"fixture\n"), "arch": machine, "sha256": sha(&native),
        });
        Ok(Wayvnc {
            root,
            native,
            receipt,
        })
    }
    /// The phase's exit code with this executable and receipt in place.
    fn run(&self, binary: &[u8], receipt: &str) -> Result<i32, Box<dyn Error>> {
        let out = self.root.path().join(Self::OUT);
        fs::write(out.join("wayvnc"), binary)?;
        write(&out.join("build.json"), receipt);
        Ok(self
            .phase()
            .path_first(&self.root.path().join("bin"))
            .done()?
            .code)
    }
    fn phase(&self) -> Run {
        let root = self.root.path();
        let phase = run("bash")
            .args([root.join(WAYVNC)])
            .env("WAYVNC_DESTDIR", root.join("out"))
            .env("WAYVNC_BUILD_DIR", root.join("work"));
        with_programs(phase, &root.join("programs"))
    }
    /// The receipt with one value replaced.
    fn with(&self, key: &str, value: Value) -> String {
        let mut receipt = self.receipt.clone();
        receipt[key] = value;
        receipt.to_string()
    }
}

/// `55-native-build.sh --toolchain` in its own root, with these settings changed.
fn toolchain(
    change: &[(&str, toml::Value)],
    linker: bool,
) -> Result<(TempDir, Done), Box<dyn Error>> {
    let root = tree(&[NATIVE]);
    let at = |path: &str| root.path().join(path);
    let mut all = toml::Table::new();
    for keys in [["build", "toolchain"], ["build", "native"]] {
        put(&mut all, &keys.join("."), setting(&keys).clone());
    }
    for home in ["rustup_home", "cargo_home"] {
        let path = at(home).display().to_string();
        put(&mut all, &format!("build.toolchain.{home}"), path.into());
    }
    for (path, value) in change {
        put(&mut all, path, value.clone());
    }
    write(&at(TOML), &all.to_string());
    let rustc = "#!/bin/sh\ncase \"$*\" in *target-libdir*) echo \"$R/std\" ;; *sysroot*) echo \"$R/sys\" ;; *-vV*) echo 'host: here' ;; esac\n";
    program(&at("rustc"), rustc);
    write(&at("std/libstd-1.rlib"), "");
    if linker {
        let name = setting(&["build", "native", "linux", "linker"]);
        program(
            &at("sys/lib/rustlib/here/bin").join(name.as_str().unwrap()),
            "",
        );
    }
    let init = "#!/bin/sh\necho \"$*\" >\"$R/init.log\"\nmkdir -p \"$RUSTUP_HOME\"\ninstall -D \"$R/rustc\" \"$CARGO_HOME/bin/rustc\"\n";
    program(&at("bin/rustup-init"), init);
    let launcher = repo().join("tools/lib/native.sh");
    let get = format!(
        "#!/bin/sh\nexec bash '{}' mios-toml-get \"$@\"\n",
        launcher.display()
    );
    program(&at("get"), &get);
    let done = run("bash")
        .args([at(NATIVE)])
        .args(["--toolchain"])
        .path_first(&at("bin"))
        .env("R", root.path())
        .env("MIOS_TOML_GET", at("get"))
        .done()?;
    Ok((root, done))
}

/// The cargo calls of `miosd native-build` for the shipped catalog, up to the first build, which fails.
fn native_build(auditable: Option<bool>) -> Result<String, Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let at = |path: &str| root.path().join(path);
    let catalog = setting(&["build", "native"]);
    let mut all = toml::Table::new();
    put(&mut all, "build.native", catalog.clone());
    let toolchain = setting(&["build", "toolchain"]);
    put(&mut all, "build.toolchain", toolchain.clone());
    if let Some(auditable) = auditable {
        put(&mut all, "build.native.linux.auditable", auditable.into());
    }
    write(&at(TOML), &all.to_string());
    let groups = catalog["categories"].as_table().unwrap().values();
    let programs = groups.flat_map(|group| group["binaries"].as_array().unwrap());
    let targets: Vec<_> = programs
        .map(|name| json!({"name": name.as_str(), "kind": ["bin"]}))
        .collect();
    let package = json!({"id": "all", "name": "all", "targets": targets});
    let mut packages = json!({"workspace_members": ["all"], "packages": [package]});
    for workspace in catalog["workspaces"].as_array().unwrap() {
        let metadata = at(workspace.as_str().unwrap()).join("metadata.json");
        write(&metadata, &packages.to_string());
        packages = json!({"workspace_members": [], "packages": []});
    }
    program(
        &at("bin/cargo"),
        "#!/bin/sh\n[ \"$1\" != metadata ] || cat metadata.json\n",
    );
    let rustup = "#!/bin/sh\necho \"$*\" >>\"$R/log\"\ncase \"$*\" in *-vV*) echo 'host: here' ;; *sysroot*) echo \"$R/sys\" ;; *target-libdir*) echo \"$R/std\" ;; *' build '*) exit 9 ;; esac\n";
    program(&at("bin/rustup"), rustup);
    write(&at("std/libstd-1.rlib"), "");
    let linker = catalog["linux"]["linker"].as_str().unwrap();
    write(&at("sys/lib/rustlib/here/bin").join(linker), "");
    native("miosd")
        .args(["native-build", "--arch", "x86_64", "--root"])
        .args([root.path()])
        .args(["--target-dir"])
        .args([at("target")])
        .args(["--install-root"])
        .args([at("installed")])
        .path_first(&at("bin"))
        .env("R", root.path())
        .refused("Native build: build ")?;
    Ok(fs::read_to_string(at("log"))?)
}

/// tools/fetch-image-facts.sh with a registry that answers like this: its end, and the facts it wrote.
fn image_facts(tags: &str, inspect: &str) -> Result<(Done, String), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let skopeo =
        format!("#!/bin/bash\ncase $1 in list-tags) {tags} ;; inspect) {inspect} ;; esac\n");
    program(&root.join("bin/skopeo"), &skopeo);
    program(
        &root.join("get"),
        "#!/bin/sh\necho registry.invalid/os/machine\n",
    );
    let done = run("bash")
        .args(["tools/fetch-image-facts.sh"])
        .args([root])
        .path_first(&root.join("bin"))
        .env("MIOS_TOML_GET", root.join("get"))
        .done()?;
    let facts = fs::read_to_string(root.join(".artifacts/image-facts.json"));
    Ok((done, facts.unwrap_or_default()))
}

pub const CASES: &[Case] = &[
    ("the newest git tag of a shape is found, never a pre-release", || {
        let forge = Forge::new();
        forge.repo("acme/tool", &["v1.2.0", "v1.10.0", "v2.0.0-rc1"]);
        let find = |shape: &str| {
            let url = "https://github.com/acme/tool.git";
            forge.sh(&format!("mios_latest_git_tag_matching {url} '{shape}'"))
        };
        assert_eq!(find(r"^v[0-9]+(\.[0-9]+)*$").ok()?, "v1.10.0\n");
        let none = find("^w").done()?;
        assert_eq!((none.code, none.out.as_str()), (1, ""));
        Ok(())
    }),
    ("the signing tools are the newest of their line, proven by the release's own checksums", || {
        let (cosign, rekor) = ("if ! command -v cosign", "if ! command -v rekor-cli");
        // An installed copy would skip the step.
        let hide = "command() { case \"$2\" in cosign|rekor-cli) return 1 ;; esac; builtin command \"$@\"; }\n\
                    _here_root=$T _toml_get=$MIOS_TOML_GET\n";
        let major = setting(&["security", "sigstore", "cosign_major"]);
        let major = major.as_integer().unwrap();
        let line = |version: &str| format!("v{major}.{version}");
        let next = format!("v{}.0.1", major + 1);
        for (tool, step, tags, newest) in [
            ("cosign", cosign, [line("4.0"), line("6.9"), line("7.0-rc1"), next], line("6.9")),
            ("rekor-cli", rekor, ["v1.9.0", "v1.10.0", "v1.11.0-rc1", "v0.9.9"].map(String::from), "v1.10.0".into()),
        ] {
            let name = if tool == "cosign" { "sigstore/cosign" } else { "sigstore/rekor" };
            let sums = if tool == "cosign" {
                "cosign_checksums.txt"
            } else {
                let sums = setting(&["security", "toolchain", tool, "checksums"]);
                sums.as_str().unwrap()
            };
            let phase = part("automation/49-cosign-policy.sh", step, "fi");
            let asset = format!("{tool}-linux-{}", arch());
            for good in [true, false] {
                let forge = Forge::new();
                forge.repo(name, &tags.each_ref().map(String::as_str));
                let digest = sha(b"tool");
                let list = format!("{}  {tool}-linux-other\n{digest}  {asset}\n", "0".repeat(64));
                forge.file(name, &newest, sums, list.as_bytes());
                forge.file(name, &newest, &asset, if good { b"tool" } else { b"evil" });
                let done = forge.sh(&format!("{hide}{phase}")).done()?;
                let installed = forge.path("usr/bin").join(tool);
                if good {
                    ends(tool, &done, 0, &[], &[])?;
                    run("test").args(["-x"]).args([&installed]).ok()?;
                    forge.recorded(tool, &newest, &digest)?;
                } else {
                    ends(tool, &done, 3, &["INTEGRITY"], &[])?;
                    assert!(!installed.exists(), "{tool}: a tampered file was installed");
                }
            }
        }
        Ok(())
    }),
    ("fan control is built from the commit its newest release advertises", || {
        let name = "Plan-B-Development/ventulusd";
        let file = "automation/64-bake-fan-control.sh";
        let phase = part(file, "URL=", "PIN_REF=") + &part(file, "_checkout=", "read -r PIN_REF");
        let phase = format!("WORK=$T\n{phase}echo \"got $PIN_REF $PIN_COMMIT\"\n");
        let forge = Forge::new();
        forge.repo(name, &["v5.1.0", "v5.2.0", "v5.3.0"]);
        forge.latest(name, "v5.2.0");
        let done = forge.sh(&phase).env("FORGED", "1").done()?;
        ends("another commit advertised", &done, 3, &["INTEGRITY"], &["got"])?;
        let tagged = |tag: &str| {
            let dir = forge.path("git").join(format!("{name}.git"));
            run("git").args(["rev-parse", &format!("{tag}^{{commit}}")]).dir(&dir).ok()
        };
        let (want, pinned) = (tagged("v5.2.0")?, tagged("v5.1.0")?);
        let done = forge.sh(&phase).done()?;
        ends("latest", &done, 0, &[&format!("got v5.2.0 {want}")], &[])?;
        assert_eq!(run("git").args(["rev-parse", "HEAD"]).dir(&forge.path("src")).ok()?, want);
        let done = forge.sh(&phase).env("MIOS_BUILD_BAKE_REFS_VENTULUSD", "v5.1.0").done()?;
        ends("a chosen release", &done, 0, &[&format!("got v5.1.0 {pinned}")], &[])?;
        let done = forge.sh(&phase).env("MIOS_BUILD_BAKE_REFS_VENTULUSD", "v9").done()?;
        ends("no such release", &done, 1, &["source unavailable"], &["got"])
    }),
    ("the GPU container tools install only a file the forge publishes a digest for", || {
        let file = "automation/25-gpu-cdi-toolkits.sh";
        let phase = part(file, "AMD_REPO=", "}") + &part(file, "_install_intel_sg() {", "}");
        let forge = Forge::new();
        let (amd, rpm) = ("ROCm/container-toolkit", "amd-container-toolkit-1.4.0-1.el9.x86_64.rpm");
        forge.latest(amd, "v1.4.0");
        let digest = forge.asset(amd, "v1.4.0", rpm, b"rpm");
        forge.sh(&format!("{phase}_install_amd_ctk")).ok()?;
        has(&forge.read("dnf.log"), &["install -y ", rpm])?;
        forge.recorded("amd-container-toolkit", "v1.4.0", &digest)?;

        let (intel, tag) = ("intel/intel-resource-drivers-for-kubernetes", "specs-generator-v0.8.1");
        let (asset, tool) = ("intel-cdi-specs-generator-linux-amd64", "intel-cdi-specs-generator");
        for (what, code) in [("good", 0), ("tampered", 3), ("no digest", 0)] {
            let forge = Forge::new();
            forge.repo(intel, &["specs-generator-v0.7.0", "gpu-v0.9.0", tag]);
            let digest = forge.asset(intel, tag, asset, b"tool");
            match what {
                "tampered" => forge.file(intel, tag, asset, b"evil"),
                "no digest" => forge.undigested(intel, tag),
                _ => {}
            }
            let done = forge.sh(&format!("{phase}_install_intel_sg")).done()?;
            let installed = forge.path("usr/libexec/mios").join(tool);
            assert_eq!(installed.exists(), what == "good", "{what}");
            match what {
                "good" => forge.recorded(tool, tag, &digest)?,
                "tampered" => ends(what, &done, code, &["INTEGRITY"], &[])?,
                _ => {
                    ends(what, &done, code, &["publishes no digest", "not installed"], &[])?;
                    lacks(&forge.read("curl.log"), &["releases/download"])?;
                }
            }
        }
        Ok(())
    }),
    ("the symbols font is the newest release or the build stops", || {
        if !installed("unzip") {
            return skip("no unzip");
        }
        let (name, zip) = ("ryanoasis/nerd-fonts", "NerdFontsSymbolsOnly.zip");
        let dir = tempfile::tempdir()?;
        let pack = "import zipfile; zipfile.ZipFile('x.zip', 'w').writestr('Symbols.ttf', 'ttf')";
        run("python3").args(["-c", pack]).dir(dir.path()).ok()?;
        let font = fs::read(dir.path().join("x.zip"))?;
        let phase = part("automation/56-fonts.sh", "_install_nerd_symbols() {", "}") + "_install_nerd_symbols";
        for (what, code, says) in [
            ("good", 0, "v3.5.0 installed"),
            ("tampered", 3, "INTEGRITY"),
            ("no digest", 1, "Nerd Font not installed (no verified artefact)"),
        ] {
            let forge = Forge::new();
            forge.latest(name, "v3.5.0");
            let digest = forge.asset(name, "v3.5.0", zip, &font);
            match what {
                "tampered" => forge.file(name, "v3.5.0", zip, b"evil"),
                "no digest" => forge.undigested(name, "v3.5.0"),
                _ => {}
            }
            let call = format!("{phase}\n[[ $download_ok == true ]] || exit 9");
            ends(what, &forge.sh(&call).done()?, code, &[says], &[])?;
            let there = forge.path("usr/share/fonts/nerd-symbols/Symbols.ttf").exists();
            assert_eq!(there, what == "good", "{what}");
            if there {
                forge.recorded("NerdFontsSymbolsOnly", "v3.5.0", &digest)?;
            }
        }
        Ok(())
    }),
    ("code-server is the newest proven release, and every failure says what it was", || {
        let (_, _, file, _) = pin("code_server");
        let (tag, rpm) = (format!("v{NEW}"), file.replace("{version}", NEW));
        let api = Forge::api(CODE_SERVER, &tag);
        let api = api.as_str();
        let limits = "x-ratelimit-limit: 60\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: 1795000000\r\n";
        // No pinned file is published here either, so falling back must fail as well.
        type Row<'a> = (&'a str, &'a [(&'a str, &'a str)], i32, &'a [&'a str], &'a [&'a str]);
        let rows: [Row; 5] = [
            ("rate limit", &[("", "{\"message\":\"API rate limit exceeded.\"}"), (".status", "403"), (".headers", limits)], 1,
             &["HTTP 403 (API rate limit exceeded.), unauthenticated, x-ratelimit-remaining 0, x-ratelimit-reset 1795000000",
               "metadata unavailable from the GitHub API", "MIOS-PIN-FALLBACK: code-server 99.0.1"], &["publishes no digest"]),
            ("no transport", &[(".curlexit", "6")], 1,
             &["request failed (curl exit 6: curl: (6) no such host)"], &["publishes no digest"]),
            ("no digest", &[("", "undigested")], 1, &["publishes no digest"], &["GitHub API"]),
            ("good", &[], 0, &[], &["MIOS-PIN"]),
            ("tampered", &[("rpm", "evil")], 3, &["INTEGRITY"], &[]),
        ];
        for (what, changes, code, says, not) in rows {
            let forge = Forge::new();
            forge.latest(CODE_SERVER, &tag);
            let digest = forge.asset(CODE_SERVER, &tag, &rpm, b"rpm");
            for (suffix, content) in changes {
                match (*suffix, *content) {
                    ("", "undigested") => forge.undigested(CODE_SERVER, &tag),
                    ("rpm", _) => forge.file(CODE_SERVER, &tag, &rpm, content.as_bytes()),
                    _ => write(&forge.path(&format!("{api}{suffix}")), content),
                }
            }
            let done = code_server(&forge, "latest")?;
            ends(what, &done, code, says, not)?;
            if code == 0 {
                has(&done.out, &[&format!("got {NEW} {digest} upstream {rpm}")])?;
                continue;
            }
            assert_eq!(fs::read_dir(forge.path("rpm"))?.count(), 0, "{what}: left a file");
            if code == 1 {
                lacks(&forge.read("curl.log"), &[&format!("releases/download/{tag}")])?;
            }
        }
        let done = code_server(&Forge::new(), "beta")?;
        ends("no release name", &done, 1, &["names non-release 'beta'"], &[])
    }),
    ("the build's token goes to the forge and to no log", || {
        let forge = Forge::new();
        let tag = format!("v{NEW}");
        forge.latest(CODE_SERVER, &tag);
        let api = Forge::api(CODE_SERVER, &tag);
        write(&forge.path(&api), "{\"message\":\"Forbidden\"}");
        write(&forge.path(&format!("{api}.status")), "403");
        write(&forge.path("secrets/mios_github_token"), "ghs_TESTTOKEN\n");
        let done = code_server(&forge, "latest")?;
        ends("token", &done, 1, &["HTTP 403 (Forbidden), authenticated"], &["ghs_TESTTOKEN"])?;
        let asked = format!("https://{} ", api.trim_start_matches("http/"));
        let log = forge.read("curl.log");
        let call = log.lines().find(|line| line.starts_with(&asked));
        has(call.unwrap_or("no API call"), &["Authorization: token ghs_TESTTOKEN"])
    }),
    ("the pinned code-server needs no API call and stands in when the forge says nothing", || {
        let (_, version, file, _) = pin("code_server");
        let rpm = file.replace("{version}", &version);
        let got = format!("got {version} {} pin {rpm}", sha(b"pinned"));
        let tag = format!("v{NEW}");
        let forge = Forge::pinned("code_server", b"pinned", false);
        ends("the pinned release", &code_server(&forge, &version)?, 0, &[&got], &["MIOS-PIN"])?;
        lacks(&forge.read("curl.log"), &["api.github.com"])?;

        fs::remove_file(forge.path("rpm").join(&rpm))?;
        forge.latest(CODE_SERVER, &tag);
        write(&forge.path(&Forge::api(CODE_SERVER, &tag)), "");
        let named = format!("MIOS-PIN-FALLBACK: code-server {NEW}");
        ends("an empty answer", &code_server(&forge, "latest")?, 0, &[&got, &named], &[])?;
        lacks(&forge.read("curl.log"), &[&format!("releases/download/{tag}")])?;

        fs::remove_file(forge.path("rpm").join(&rpm))?;
        forge.file(CODE_SERVER, &format!("v{version}"), &rpm, b"evil");
        ends("tampered", &code_server(&forge, &version)?, 3, &["INTEGRITY"], &["got"])?;
        assert_eq!(fs::read_dir(forge.path("rpm"))?.count(), 0);
        Ok(())
    }),
    ("the screenshot editor falls back to its pin by name and keeps its licence", || {
        let phase = part("automation/59-tools.sh", "_satty_repo=", "fi");
        let phase = format!("_toml_get() {{ \"$MIOS_TOML_GET\" --vendor \"$@\"; }}\n{phase}");
        let (name, version, ..) = pin("satty");
        for (licence, code, says) in [
            ("Mozilla Public License Version 2.0\n", 0, "MIOS-PIN-FALLBACK: satty: newest release could not be resolved"),
            ("Something else\n", 1, "no longer MPL-2.0"),
        ] {
            let content = satty(licence)?;
            let forge = Forge::pinned("satty", &content, false);
            ends(licence, &forge.sh(&phase).done()?, code, &[says], &[])?;
            assert_eq!(forge.read("usr/bin/satty") == "editor", code == 0, "{licence}");
            if code == 0 {
                assert_eq!(forge.read("usr/share/licenses/satty/LICENSE"), licence);
                forge.recorded("satty", &version, &sha(&content))?;
                let page = format!("https://github.com/{name}/releases/tag/v{version}");
                has(&forge.read("versions.tsv"), &[&page])?;
            }
        }
        Ok(())
    }),
    ("the cursor theme comes from the vendored copy when that is the newest release", || {
        let phase = part("automation/57-gnome.sh", "_bibata_dl=", "rm -rf");
        let phase = format!("{phase}echo \"got $mios_pin_version $mios_pin_source\"\n");
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("Bibata-Modern-Classic/cursors/default"), "x");
        run("tar").args(["-cf", "x.tar", "Bibata-Modern-Classic"]).dir(dir.path()).ok()?;
        let theme = fs::read(dir.path().join("x.tar"))?;
        let (name, version, ..) = pin("bibata");
        let forge = Forge::pinned("bibata", &theme, true);
        forge.latest(&name, &format!("v{version}"));
        ends("vendored", &forge.sh(&phase).done()?, 0, &[&format!("got {version} vendored")], &["MIOS-PIN"])?;
        assert_eq!(forge.read("curl.log"), "", "nothing is downloaded");
        let there = "usr/share/icons/Bibata-Modern-Classic/cursors/default";
        assert_eq!(forge.read(there), "x");
        fs::remove_file(forge.path(there))?;
        write(&forge.path("vendored-asset"), "tampered");
        ends("tampered", &forge.sh(&phase).done()?, 3, &["INTEGRITY"], &["got"])?;
        assert!(!forge.path(there).exists());
        Ok(())
    }),
    ("without a pin an unproven release fails by name", || {
        let forge = Forge::new();
        for (key, value) in [("repository", "acme/nopin"), ("tag_prefix", "v"), ("assets.noarch.name", "nopin-{version}.tar")] {
            forge.set(&format!("build.pins.nopin.{key}"), value);
        }
        let fetch = "mios_pinned_asset nopin latest dir";
        let unknown = "MIOS-PIN-MISSING: nopin: newest release could not be resolved";
        ends("nothing known", &forge.sh(fetch).done()?, 1, &[unknown], &[])?;
        forge.latest("acme/nopin", "v1.0.0");
        write(&forge.path(&Forge::api("acme/nopin", "v1.0.0")), "");
        ends("empty answer", &forge.sh(fetch).done()?, 1, &["MIOS-PIN-MISSING: nopin 1.0.0"], &[])?;
        lacks(&forge.read("curl.log"), &["releases/download"])
    }),
    ("the desktop tmux is built from the newest release the forge proves, or from a pinned digest", || {
        let source = "keybindings.tmux.desktop.source";
        let binary = setting(&["keybindings", "tmux", "desktop", "binary"]);
        let installed = format!("dest{}", binary.as_str().unwrap());
        let good = sha(b"source");
        // What the forge calls latest, a changed version and sha256 setting, what is wrong with the file, the outcome.
        let rows = [
            ("latest", "3.8", None, "", "", 0, "latest -> 3.8"),
            ("a letter release", "3.8a", None, "", "", 0, "latest -> 3.8a"),
            ("not a release", "next-3.9", None, "", "", 1, "is not a release of shape"),
            ("tampered", "3.8", None, "", "evil", 3, "INTEGRITY"),
            ("no digest", "3.8", None, "", "undigested", 1, "no verified tmux source release"),
            ("pinned", "3.8", Some("3.8"), good.as_str(), "undigested", 0, "3.8 -> 3.8"),
            ("pinned to another file", "3.8", Some("3.8"), &"0".repeat(64), "", 3, "INTEGRITY"),
            ("a pinned digest that floats", "3.8", None, good.as_str(), "", 1, "a floating version pins no sha256"),
        ];
        for (what, tag, version, pinned, wrong, code, says) in rows {
            let forge = Forge::new();
            if let Some(version) = version {
                forge.set(&format!("{source}.version"), version);
            }
            if !pinned.is_empty() {
                forge.set(&format!("{source}.sha256"), pinned);
            }
            let file = format!("tmux-{tag}.tar.gz");
            forge.latest("tmux/tmux", tag);
            forge.asset("tmux/tmux", tag, &file, b"source");
            match wrong {
                "" => {}
                "undigested" => forge.undigested("tmux/tmux", tag),
                content => forge.file("tmux/tmux", tag, &file, content.as_bytes()),
            }
            let build = run("bash").args([TMUX, ".", "dest"]);
            ends(what, &forge.environment(build).done()?, code, &[says], &[])?;
            assert_eq!(forge.read(&installed) == "source", code == 0, "{what}");
            if code == 0 {
                let args = format!("--source-version {tag} --source-sha256 {good}");
                has(&forge.read("gen.log"), &[&args])?;
                forge.recorded("mios-tmux", tag, &good)?;
            } else {
                assert_eq!(forge.read("gen.log"), "", "{what}: something was built");
            }
            if version.is_some() {
                lacks(&forge.read("curl.log"), &["api.github.com"])?;
            }
        }
        Ok(())
    }),
    ("k3s is fetched at build time and installed only when its checksum fits", || {
        let packed = run("tar").args(["-tvf", "usr/share/mios/vendored/bin.tar"]).ok()?;
        has(&packed, &["k3s/sha256sum-amd64.txt", "k3s/k3s-selinux.tar.gz", "tmux-mcp/checksums.txt"])?;
        for line in packed.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            let size: u64 = fields[2].parse()?;
            assert!(size <= 20 << 20 && fields[5] != "k3s/k3s", "too big to track: {line}");
        }
        // mios-size-ceiling keeps the whole checkout small; k3s alone would double this file many times.
        let size = fs::metadata(repo().join("usr/share/mios/vendored/bin.tar"))?.len();
        assert!(size <= 20 << 20, "the vendored programs take {size} bytes");

        let (name, tag) = ("k3s-io/k3s", "v1.2.3+k3s1");
        for (what, content) in [("good", Some("k3s")), ("tampered", Some("evil")), ("missing", None)] {
            let forge = Forge::new();
            write(&forge.path(K3S), &forge.moved(text(K3S)));
            write(&forge.path("automation/lib/common.sh"), ". automation/lib/masking.sh\nrecord_version() { :; }\n");
            write(&forge.path("automation/lib/packages.sh"), "install_packages() { :; }\n");
            let digest = sha(b"k3s");
            let sums = format!("{}  k3s-airgap\n{digest}  k3s\n", "0".repeat(64));
            forge.file(name, tag, "sha256sum-amd64.txt", sums.as_bytes());
            if let Some(content) = content {
                forge.file(name, tag, "k3s", content.as_bytes());
            }
            let script = format!("http/raw.githubusercontent.com/{name}/{tag}/install.sh");
            write(&forge.path(&script), "#!/bin/sh\n");
            let phase = run("bash").args([K3S]).env("MIOS_K3S_VERSION", "v1.2.3-k3s1");
            let done = forge.environment(phase).done()?;
            let says = match what {
                "good" => "SHA256 checksum verified",
                "tampered" => "SHA256 checksum mismatch",
                _ => "K3s download failed",
            };
            ends(what, &done, i32::from(what == "tampered"), &[says], &[])?;
            assert!(!forge.path("tmp/k3s-dl").exists(), "{what}: the download is left behind");
            assert_eq!(forge.read("usr/bin/k3s") == "k3s", what == "good", "{what}");
            assert_eq!(forge.path("usr/bin/k3s").exists(), what == "good", "{what}");
            let row = format!("k3s\t{tag}\t{digest}\n");
            let recorded = forge.read("usr/share/mios/artifacts/sbom/binaries.tsv");
            assert_eq!(recorded == row, what == "good", "{what}: {recorded}");
        }
        Ok(())
    }),
    ("a wayvnc build is reused only when it is this machine's and its receipt fits", || {
        let wayvnc = Wayvnc::new()?;
        let (native, receipt) = (&wayvnc.native, &wayvnc.receipt);
        let sealed = |binary: &[u8]| wayvnc.with("sha256", sha(binary).into());
        assert_eq!(wayvnc.run(native, &receipt.to_string())?, 0, "a fitting build is reused");
        // Another machine, word size or byte order, each with a receipt that fits the file.
        for (at, other) in [
            (18, if native[18] == 183 { 62 } else { 183 }),
            (4, 3 - native[4]),
            (5, 3 - native[5]),
        ] {
            let mut foreign = native.clone();
            foreign[at] = other;
            assert_eq!(wayvnc.run(&foreign, &sealed(&foreign))?, Wayvnc::BUILDS, "byte {at}");
        }
        for broken in [&native[..24], b"not an executable, not an executable, not an executable, not one"] {
            assert_eq!(wayvnc.run(broken, &sealed(broken))?, Wayvnc::BUILDS);
        }
        let changed = [native, &b"changed"[..]].concat();
        assert_eq!(wayvnc.run(&changed, &receipt.to_string())?, Wayvnc::BUILDS, "changed file");
        let mut old = receipt.clone();
        for key in ["arch", "sha256"] {
            old.as_object_mut().unwrap().remove(key);
        }
        let other = json!({"commit": "b".repeat(40)});
        let mut stale = vec!["malformed".to_string(), old.to_string()];
        stale.extend(["patch", "arch", "sha256"].map(|key| wayvnc.with(key, "stale".into())));
        stale.extend(["wayvnc", "neatvnc", "aml"].map(|key| wayvnc.with(key, other.clone())));
        let mut lines = ["arch", "patch", "sha256"].map(|key| receipt[key].as_str().unwrap()).to_vec();
        lines.extend(["wayvnc", "neatvnc", "aml"].map(|key| receipt[key]["commit"].as_str().unwrap()));
        stale.push(json!({"arch": lines.join("\n")}).to_string());
        for receipt in stale {
            assert_eq!(wayvnc.run(native, &receipt)?, Wayvnc::BUILDS, "{receipt}");
        }
        Ok(())
    }),
    ("without a compiler a wayvnc of another machine is refused, not kept", || {
        let wayvnc = Wayvnc::new()?;
        let bin = wayvnc.root.path().join("bin");
        let link = "for p in bash dirname sha256sum cut awk uname; do ln -s \"$(command -v $p)\" \"$0/$p\" || exit 1; done";
        run("sh").args(["-c", link]).args([&bin]).ok()?;
        write(&wayvnc.root.path().join("automation/lib/packages.sh"), "install_packages(){ :; }\n");
        wayvnc.run(&wayvnc.native, &wayvnc.with("arch", "foreign".into()))?;
        let bare = || wayvnc.phase().env("PATH", &bin).done();
        ends("a foreign build", &bare()?, 2, &["cannot replace an unverified cached executable"], &[])?;
        fs::remove_file(wayvnc.root.path().join(Wayvnc::OUT).join("wayvnc"))?;
        ends("no build", &bare()?, 0, &[], &[])
    }),
    ("the compiler and its parts come from the settings, in the checkout and in the image", || {
        let wanted = setting(&["build", "toolchain"]);
        let file: toml::Table = text("rust-toolchain.toml").parse()?;
        for key in ["channel", "components"] {
            assert_eq!(file["toolchain"][key], wanted[key], "rust-toolchain.toml {key}");
        }
        let channel = wanted["channel"].as_str().unwrap();
        assert!(!channel.trim().is_empty());
        let parts = wanted["components"].as_array().unwrap();
        for part in ["clippy", "rustfmt", "llvm-tools-preview"] {
            assert!(parts.contains(&part.into()), "no {part}");
        }
        let (root, done) = toolchain(&[], true)?;
        ends("shipped settings", &done, 0, &[], &[])?;
        let asked = fs::read_to_string(root.path().join("init.log"))?;
        let listed: String = parts.iter().map(|p| format!(" -c {}", p.as_str().unwrap())).collect();
        has(&asked, &[&format!("--default-toolchain {channel} "), &format!("{listed}\n")])?;
        let other = [
            ("build.toolchain.channel", "1.2.3".into()),
            ("build.toolchain.components", vec!["clippy"].into()),
        ];
        let (root, _) = toolchain(&other, true)?;
        let asked = fs::read_to_string(root.path().join("init.log"))?;
        has(&asked, &["--default-toolchain 1.2.3 ", " -c clippy\n"])?;
        let none = [("build.toolchain.components", toml::Value::Array(vec![]))];
        let (root, done) = toolchain(&none, true)?;
        ends("no components", &done, 1, &["components is empty"], &[])?;
        assert!(!root.path().join("init.log").exists());
        ends("no linker", &toolchain(&[], false)?.1, 1, &["linker rust-lld missing"], &[])
    }),
    ("native programs carry the list of what they were built from", || {
        let builds = |log: &str| -> Vec<String> {
            let calls = log.lines().filter_map(|line| line.split_once(" cargo "));
            calls.map(|(_, call)| call.split(" --locked").next().unwrap().into()).collect()
        };
        assert_eq!(builds(&native_build(None)?), ["clippy", "auditable build"]);
        assert_eq!(builds(&native_build(Some(false))?), ["clippy", "build"]);
        // The image installs the cargo command that needs, before the build, and lists it.
        let image = text("Containerfile").replace("\\\n", " ");
        let step = image.lines().find(|line| line.contains("55-native-build.sh") && line.starts_with("RUN"));
        let step = step.ok_or("no RUN of 55-native-build.sh")?;
        let (before, after) = step.split_once("55-native-build.sh").unwrap();
        has(before, &["cargo install --locked cargo-auditable &&"])?;
        has(after, &["\"cargo-auditable\"", "/usr/share/mios/artifacts/sbom/binaries.tsv"])
    }),
    ("image facts name the image and the registry's answer when they cannot be read", || {
        let tags = r#"echo '{"Tags":["5.1","latest"]}'"#;
        let machine = "registry.invalid/os/machine";
        let tagged = format!("{machine}:5.1");
        for (what, tags, inspect, says) in [
            ("no list", "echo 'unexpected HTTP status: 502 Bad Gateway' >&2; exit 1", "exit 1", [machine, "HTTP status: 502"]),
            ("not JSON", "echo '<html>error</html>'", "exit 1", [machine, "list-tags"]),
            ("no image", tags, "echo 'HTTP status: 503' >&2; exit 2", [tagged.as_str(), "HTTP status: 503"]),
            ("no labels", tags, r#"echo '{"config":{}}'"#, ["config.Labels", "is not set"]),
            ("a broken label", tags, r#"echo '{"config":{"Labels":{"com.coreos.stream":"a\"b"}}}'"#, ["cannot parse", "column"]),
        ] {
            let (done, facts) = image_facts(tags, inspect)?;
            ends(what, &done, 1, &says, &["Traceback", "JSONDecodeError"])?;
            assert_eq!(facts, "", "{what}");
        }
        let labels = r#"echo '{"config":{"Labels":{"com.coreos.stream":"stable"}}}'"#;
        let (done, facts) = image_facts(tags, labels)?;
        ends("good", &done, 0, &[], &[])?;
        let facts: Value = serde_json::from_str(&facts)?;
        assert_eq!(facts, json!({ machine: { "5.1": "stable" } }));
        Ok(())
    }),
    ("the full image bakes its containers and an offline install carries them", || {
        let core = setting(&["build", "bake", "core"]).as_array().unwrap();
        assert!(!core.is_empty());
        let bound = setting(&["bootc_install", "bound_images"]);
        assert_eq!(bound.as_str(), Some("stored"));
        Ok(())
    }),
];
