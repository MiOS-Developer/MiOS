// AI-hint: Tests of what a MiOS machine is built from: the image recipe and its finish, the PS5 and Compute Engine images, the terminal backend, and the fleet's containers.
// AI-related: Containerfile, automation/build.sh, automation/59-tools.sh, usr/libexec/mios/ps5/mios-ps5, tools/ps5-verify-image.sh, tools/ps5-inventory.sh, .devcontainer/cloud-shell/bootstrap.sh, usr/share/mios/webtools/firecrawl.Containerfile
use crate::support::*;
use regex::Regex;
use serde_json::Value as Json;
use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
};
use tempfile::{tempdir, TempDir};

type Out<T> = Result<T, Box<dyn Error>>;
const SSOT: &str = "usr/share/mios/mios.toml";
const PS5: &str = "usr/libexec/mios/ps5/mios-ps5";
const VENV: &str = "/usr/lib/mios/open-terminal/.venv";

/// The text after `from` and before `to`.
fn between<'a>(whole: &'a str, from: &str, to: &str) -> &'a str {
    let rest = whole
        .split_once(from)
        .unwrap_or_else(|| panic!("no {from}"));
    rest.1.split_once(to).unwrap_or_else(|| panic!("no {to}")).0
}
/// Fails unless the texts first appear in this order.
pub(super) fn in_order(whole: &str, wanted: &[&str]) -> Check {
    let mut end = 0;
    for text in wanted {
        let at = whole.find(text).ok_or_else(|| format!("missing: {text}"))?;
        if at < end {
            return Err(format!("too early: {text}").into());
        }
        end = at + text.len();
    }
    Ok(())
}
/// Rows of `a|b|c` text, one a line.
fn rows<const N: usize>(table: &'static str) -> impl Iterator<Item = [&'static str; N]> {
    let rows = table.lines().map(str::trim).filter(|row| !row.is_empty());
    rows.map(|row| row.split('|').collect::<Vec<_>>().try_into().unwrap())
}
fn words(value: &toml::Value) -> Vec<&str> {
    match value {
        toml::Value::Array(all) => all.iter().map(|v| v.as_str().unwrap()).collect(),
        one => one.as_str().unwrap().split_whitespace().collect(),
    }
}
fn list(path: &[&str]) -> Vec<&'static str> {
    words(setting(path))
}
fn word(path: &[&str]) -> &'static str {
    setting(path).as_str().unwrap()
}
fn text_of(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}
fn git(dir: &Path) -> Run {
    let who = "-c user.name=MiOS -c user.email=mios@example.invalid";
    run("git").dir(dir).args(who.split(' '))
}
/// The recipe after the step that puts the sources into the image.
fn after_source_stage() -> &'static str {
    text("Containerfile")
        .split_once("mios-gen source-stage")
        .unwrap()
        .1
}
fn native_programs() -> BTreeSet<&'static str> {
    let groups = setting(&["build", "native", "categories"]).as_table();
    let groups = groups.unwrap().values();
    groups.flat_map(|group| words(&group["binaries"])).collect()
}
/// The Quadlets the image build writes, beside the tracked ones.
fn quadlets() -> Out<TempDir> {
    let mut paths = files(r"^usr/(lib/sysusers\.d|share/containers/systemd)/");
    paths.push(SSOT);
    let dir = tree(&paths);
    native("mios-gen")
        .args(["pod-quadlets", "--root"])
        .args([dir.path()])
        .ok()?;
    Ok(dir)
}

/// Runs the manual step of automation/build.sh with every command replaced by one that only records itself.
fn finalize(renderer_exit: i32) -> Out<(Done, String)> {
    let runner = text("automation/build.sh");
    let from = runner.find("_render_manpages_to_image() {").unwrap();
    let to = runner.find("\n_finding() {").unwrap();
    let dir = tempdir()?;
    let log = dir.path().join("events");
    let script = r#"set -euo pipefail
set -f
DNF_BIN=dnf5 DNF_SETOPT=() MIOS_VERSION_MANIFEST=/not-used
record() { printf '%s\n' "$*" >> "$EVENTS"; }
rm() { record rm "$@"; }
find() { record find "$@"; }
dnf5() { record dnf5 "$@"; }
mkdir() { record mkdir "$@"; }
cp() { record cp "$@"; }
install() { record install "$@"; }
mktemp() { record mktemp "$@"; echo /staging; }
mios-gen() {
    record mios-gen "$@"
    [[ "$*" != *--list* ]] || { printf '%s\n' usr/share/man/man1/mios-build.1 usr/share/man/man7/mios.7; return 0; }
    return "$RENDERER_EXIT"
}
_row() { :; }
PATH=/nonexistent
"#;
    let script = format!("{script}{}\n_post_finalize\n", &runner[from..to]);
    let done = run("bash")
        .args(["-c", &script])
        .env("EVENTS", &log)
        .env("RENDERER_EXIT", renderer_exit.to_string())
        .done()?;
    Ok((done, text_of(&log)))
}

/// The Ignition config for a Compute Engine machine, from settings with one text replaced.
fn ignition(dir: &TempDir, change: (&str, &str), key: Option<&str>) -> Run {
    let at = |name: &str| dir.path().join(name);
    let changed = text(SSOT).replacen(change.0, change.1, 1);
    assert!(changed != text(SSOT) || change.0 == change.1, "{change:?}");
    write(&at("vendor.toml"), &changed);
    let mut run = run("bash")
        .args([".devcontainer/cloud-shell/bootstrap.sh", "gce-ignition"])
        .env("MIOS_VENDOR_TOML", at("vendor.toml"))
        .env("MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY", at("state"));
    let tiers = "VENDOR_TOML_D HOST_TOML HOST_TOML_D USER_TOML USER_TOML_D";
    for tier in tiers.split(' ') {
        run = run.env(&format!("MIOS_{tier}"), at("none"));
    }
    if let Some(key) = key {
        write(&at("key"), key);
        fs::set_permissions(at("key"), fs::Permissions::from_mode(0o600)).unwrap();
        run = run.env(
            "MIOS_DEPLOYMENT_CLOUD_GCE_TAILSCALE_AUTH_KEY_FILE",
            at("key"),
        );
    }
    run
}
/// The text of a file in an Ignition config.
fn ignition_file(config: &Json, path: &str) -> Out<String> {
    let mut files = config["storage"]["files"].as_array().unwrap().iter();
    let file = files.find(|file| file["path"] == path);
    let source = file.ok_or(format!("no {path}"))?["contents"]["source"].as_str();
    let coded = source
        .unwrap()
        .split_once(";base64,")
        .ok_or("not base64")?
        .1;
    run("base64").args(["-d"]).input(coded).ok()
}
const GCE: [&str; 3] = ["deployment", "cloud", "gce"];
const IMAGE: &str = "\"ghcr.io/mios-developer/mios:latest\"";

/// mios-ps5's own check of the Wi-Fi firmware, in a fake loader and firmware folder. `odd` is what is wrong.
fn wifi(
    phase: &str,
    source: Option<&str>,
    staged: Option<&str>,
    odd: &str,
) -> Out<(Done, Option<String>)> {
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    let firmware = "nxp/pcieuartiw620_combo_v1.bin";
    let (from, to) = (at("efi/lib").join(firmware), at("firmware").join(firmware));
    for (path, data, link) in [(&from, source, "source link"), (&to, staged, "stage link")] {
        match data {
            Some(data) if odd == link => {
                write(&at(link), data);
                fs::create_dir_all(path.parent().unwrap())?;
                symlink(at(link), path)?;
            }
            Some(data) => write(path, data),
            None => {}
        }
    }
    let class = at(["firmware", "wrong"][usize::from(odd == "class path")]);
    write(&at("class"), class.to_str().unwrap());
    let stubs = r#"die() { echo "$*" >&2; exit 1; }
log() { :; }
mountpoint() { [ "$ODD" != unmounted ]; }
findmnt() { case "$ODD" in ext4) echo ext4 expected;; intruder) echo vfat intruder;; *) echo vfat expected;; esac; }
readlink() { printf '%s\n' "$3"; }
restorecon() { [ "$ODD" != label ]; }
modprobe() { exit 98; }
ln() { [ "$ODD" != race ] || { printf race > "$4"; return 1; }; command ln "$@"; }
"#;
    let name = [firmware, "../other.bin"][usize::from(odd == "name")];
    let script = format!("{stubs}{}wifi_firmware_check \"$@\"", wifi_functions());
    let done = run("bash")
        .args(["-euo", "pipefail", "-c", &script, "_", phase])
        .args([
            at("efi"),
            at("firmware"),
            name.into(),
            at("class"),
            "expected".into(),
        ])
        .env("ODD", odd)
        .limit(5)
        .done()?;
    assert_eq!(fs::read_to_string(&from).ok().as_deref(), source, "{odd}");
    if let Ok(left) = fs::read_dir(to.parent().unwrap()) {
        let mut names = left.map(|e| e.unwrap().file_name());
        let other = names.find(|name| to.file_name() != Some(name));
        assert!(other.is_none(), "{odd}: left behind: {other:?}");
    }
    if done.code == 0 && staged.is_none() {
        assert_eq!(fs::metadata(&to)?.permissions().mode() & 0o777, 0o644);
    }
    Ok((done, fs::read_to_string(to).ok()))
}
fn wifi_functions() -> &'static str {
    let from = text(PS5).find("wifi_iw620_present() {").unwrap();
    let to = text(PS5).find("wifi_firmware_admission() {").unwrap();
    &text(PS5)[from..to]
}

const PS5_SETTINGS: &str = r#"[ps5]
image = "localhost/mios-ps5:latest"
root_label = "mios-ps5-m2"
rescue_label = "mios-ps5-rescue"
kargs = ["console=tty0", "mitigations=off"]
"#;
/// The smallest tree tools/ps5-verify-image.sh accepts.
fn ps5_image(root: &Path) -> Check {
    let table = r"
        lib/modules/7.3.3-ps5/vmlinuz|kernel
        lib/modules/7.3.3-ps5/initramfs.img|initrd
        lib/modules/7.3.3-ps5/config|CONFIG_BLK_DEV_NVME=y\nCONFIG_DRM_AMDGPU=m\nCONFIG_HID_PLAYSTATION=m\nCONFIG_BT_HCIBTUSB=m\n
        lib/firmware/amdgpu/cyan_skillfish2_sdma.bin|x
        lib/systemd/system/mios-ps5-control.service|[Service]\nExecStart=-/usr/libexec/mios/ps5/ps5_control --fan on\n
        lib/systemd/system/mios-ps5-clock-sync.service|[Unit]\n
        lib/systemd/system/mios-ps5-warm-reboot.service|[Unit]\n
        lib/systemd/system/boot-efi.mount|[Unit]\n
        lib/bootc/kargs.d/10-mios-ps5.toml|kargs = [\n'console=tty0',\n'mitigations=off',\n]\n
        share/wayland-sessions/mios-ps5-gaming.desktop|[Desktop Entry]\nExec=/usr/libexec/mios/ps5/mios-ps5 gaming-session\n
        share/mios/source-revision|29ce9ccda205\n
        bin/gamescope|#!/bin/sh\n
        bin/steam|#!/bin/sh\n
        bin/Hyprland|#!/bin/sh\n
        libexec/mios/ps5/ps5_control|elf
        libexec/mios/ps5/mios-ps5|#!/bin/bash\n";
    for [path, content] in rows(table) {
        let content = content.replace(r"\n", "\n").replace('\'', "\"");
        stand_in(&root.join("usr"), path, &content);
    }
    stage1(root, "mios-ps5-m2")
}
/// The boot archive: a cpio with only `init`, compressed as the image build does where zstd is here.
fn stage1(root: &Path, label: &str) -> Check {
    let init = format!("#!/bin/sh\nROOT=LABEL={label}\nFALLBACK=LABEL=mios-ps5-rescue\n");
    let mut archive = String::new();
    for (name, mode, data) in [("init", 0o100644, init.as_str()), ("TRAILER!!!", 0, "")] {
        archive += "070701";
        let (none, size, named) = ("0".repeat(16), data.len(), name.len() + 1);
        archive += &format!("00000001{mode:08x}{none}00000001{:08x}{size:08x}", 0);
        archive += &format!("{none}{none}{named:08x}{:08x}", 0);
        for part in [&format!("{name}\0"), data] {
            archive += part;
            archive += &"\0".repeat(archive.len().wrapping_neg() % 4);
        }
    }
    let path = root.join("usr/lib/ps5-boot/stage1.img");
    write(&path, &archive);
    if installed("zstd") {
        let (plain, packed) = (path.with_extension("cpio"), &path);
        fs::rename(&path, &plain)?;
        run("zstd")
            .args(["-q", "--rm"])
            .args([&plain])
            .args(["-o"])
            .args([packed])
            .ok()?;
    }
    Ok(())
}

/// The Open Terminal installer of automation/59-tools.sh with commands that only record themselves.
fn open_terminal(odd: &str) -> Out<(Done, Vec<Vec<String>>)> {
    let absent = "/usr/lib/mios/mios-terminal-test-absent/.venv";
    let body = between(
        text("automation/59-tools.sh"),
        "# BEGIN MIOS OPEN TERMINAL INSTALL\n",
        "\nmios_install_open_terminal\n",
    )
    .replace(VENV, absent);
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    if odd != "no lock" {
        write(&at("runtime.lock"), "reviewed\n");
    }
    let mut tools: Json =
        serde_json::from_str(text("usr/share/mios/open-terminal/build-tools.json"))?;
    if odd == "bad hash" {
        tools[0]["sha256"] = "invalid".into();
    }
    write(&at("build.json"), &tools.to_string());
    let stubs = r#"set -euo pipefail
_src="$AT"
_toml_get() { case "$1.$2" in
    open_terminal.install.enable) case "$ODD" in off) echo false;; maybe) echo maybe;; *) echo true;; esac;;
    open_terminal.install.architecture) [ "$ODD" = arm ] && echo aarch64 || echo x86_64;;
    open_terminal.install.python) echo mock_python;;
    open_terminal.install.artifact_lock) echo /runtime.lock;;
    open_terminal.install.build_tools) echo /build.json;;
    open_terminal.version) echo 0.17.21;;
    *) return 9;; esac; }
mios_log() { :; }
mios_warn() { :; }
mios_ok() { :; }
mios_err() { printf '%s\n' "$*" >&2; }
mios-unit-gen() { printf '[Unit]\nDescription=fixture\n'; }
install() { :; }
uname() { echo x86_64; }
record() { printf '%s\t' "$@" >> "$AT/calls"; echo >> "$AT/calls"; }
mock_python() { if [[ "$1" == - ]]; then python3 "$@"; else record BASE "$@"; fi; }
"#;
    let venv = r#"/bin/python() { record VENV "$@"; [[ "$ODD" != fails || " $* " != *" --no-build-isolation "* ]] || return 17; }"#;
    let script = format!("{stubs}function {absent}{venv}\n{body}\nmios_install_open_terminal\n");
    let bash = run("bash").args(["--noprofile", "--norc"]);
    let done = with_programs(bash, &at("programs"))
        .input(&script)
        .env("AT", dir.path())
        .env("ODD", odd)
        .done()?;
    assert!(
        !Path::new(absent).exists(),
        "a test must not install anything"
    );
    let calls = fs::read_to_string(at("calls")).unwrap_or_default();
    let split = |line: &str| line.trim_end().split('\t').map(String::from).collect();
    Ok((done, calls.lines().map(split).collect()))
}

/// The `prepare` step of the firecrawl recipe: `known` and `fixed` stand for the two artifacts it knows.
fn prepare_elf(known: &[u8], fixed: &[u8], given: &[u8]) -> Run {
    let recipe = text("usr/share/mios/webtools/firecrawl.Containerfile");
    let code = between(recipe, "RUN python3 - <<'MIOS_KOFFI_ELF'\n", "\narch=");
    let call = r#"
known,fixed,given=map(bytes.fromhex,sys.argv[1:])
if known:ORIGINAL,PREPARED=(hashlib.sha256(x).hexdigest() for x in (known,fixed))
print(prepare(given).hex())
"#;
    run("python3")
        .args(["-I", "-"])
        .args([hex(known), hex(fixed), hex(given)])
        .input(&format!("{code}{call}"))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

const CASES: &[Case] = &[
    ("build output stays out of the image's sources", || {
        let rules: Vec<&str> = text(".containerignore").lines().collect();
        let wanted = "**/target **/target/** **/__pycache__ **/__pycache__/** **/*.pyc";
        for rule in wanted.split(' ') {
            assert!(rules.contains(&rule), "{rule}");
        }
        let shared = fs::read_link(repo().join(".dockerignore"))?;
        assert_eq!(shared, Path::new(".containerignore"));
        Ok(())
    }),
    ("the recipe restores only the left-out sources", || {
        let recipe = text("Containerfile");
        lacks(recipe, &["/ctx/bib-configs", "drift-check"])?;
        has(
            recipe,
            &[
                "/ctx/config/artifacts/",
                "MIOS_NATIVE_INSTALL_ROOT=/out bash /build/automation/55-native-build.sh",
            ],
        )?;
        let restore =
            "git -C /tmp/build ls-files --deleted -z | git -C /tmp/build checkout-index -z --stdin";
        in_order(recipe, &[restore, "mios-gen sync --root /tmp/build"])?;

        let dir = tempdir()?;
        let at = |name: &str| dir.path().join(name);
        write(&at("left out.sh"), "tracked");
        write(&at("copied.sh"), "tracked");
        git(dir.path()).args(["init", "-q"]).ok()?;
        git(dir.path()).args(["add", "."]).ok()?;
        fs::remove_file(at("left out.sh"))?;
        write(&at("copied.sh"), "edited");
        write(&at("private"), "untracked");
        let here = restore.replace("/tmp/build", ".");
        run("bash")
            .args(["-euo", "pipefail", "-c", &here])
            .dir(dir.path())
            .ok()?;
        let now = ["left out.sh", "copied.sh", "private"].map(|name| text_of(&at(name)));
        assert_eq!(now, ["tracked", "edited", "untracked"]);
        Ok(())
    }),
    ("the build runs no step twice", || {
        let choose = Regex::new(r#"(?s)case " \$_name " in\n.*?\n    esac"#)?;
        let choose = choose.find(text("automation/build.sh")).unwrap().as_str();
        let script = format!(
            "for _name in 55-native-build.sh new-phase.sh; do\n{choose}\necho $_name\ndone"
        );
        assert_eq!(run("bash").args(["-euc", &script]).ok()?, "new-phase.sh\n");
        Ok(())
    }),
    (
        "the build renders the manual, then drops its source",
        || {
            let (done, events) = finalize(0)?;
            assert_eq!(done.code, 0, "{}", done.err);
            let render = "mios-gen render-manpages --root /staging --validate\n";
            let pages = ["man1/mios-build.1", "man7/mios.7"].map(|page| {
                format!("install -D -m 0644 /staging/usr/share/man/{page} /usr/share/man/{page}\n")
            });
            in_order(
                &events,
                &[
                    render,
                    "mios-gen render-manpages --root /staging --list\n",
                    &pages[0],
                    &pages[1],
                    "rm -rf /usr/share/doc/*\n",
                ],
            )?;
            assert_eq!(events.matches("install ").count(), 2, "{events}");
            has(
                &events,
                &[
                    "cp /usr/share/mios/mios.toml ",
                    "cp /usr/share/mios/VERSION ",
                    "cp /usr/share/doc/mios/manual/ch01-introduction-and-core-concepts.md ",
                    "! -name mios* -delete",
                ],
            )?;
            let wipes = |line: &str| line.starts_with("rm ") && line.contains("/usr/share/man");
            assert!(!events.lines().any(wipes), "{events}");

            let (done, events) = finalize(23)?;
            assert_eq!(done.code, 1, "{}", done.err);
            has(
                &done.err,
                &["[FATAL] man page staging, rendering, validation, or promotion failed"],
            )?;
            has(&events, &[render])?;
            lacks(&events, &["install ", "/usr/share/doc/*"])
        },
    ),
    ("sources are staged from a read-only checkout", || {
        // This step runs last: hours of build used to fail here.
        let context = between(text("Containerfile"), "FROM scratch AS ctx", "\nFROM ");
        for copy in Regex::new(r"(?m)^COPY (\S+)")?.captures_iter(context) {
            let link = repo().join(&copy[1]).is_symlink();
            assert!(
                !link,
                "COPY turns the link {} into a file, which source-stage refuses",
                &copy[1]
            );
        }
        let stage = text("tools/native/mios-gen/src/source_stage.rs").split("\nfn ");
        let stage = stage.filter(|function| function.starts_with("stage_at("));
        let stage: String = stage.collect();
        let dir = tempdir()?;
        git(dir.path()).args(["init", "-q"]).ok()?;
        git(dir.path())
            .args(["commit", "-q", "--allow-empty", "-m", "x"])
            .ok()?;
        // As on a read-only mount, and also for root: the index lock cannot be taken.
        write(&dir.path().join(".git/index.lock"), "");
        let quoted = Regex::new(r#""([^"]*)""#)?;
        let mut seen = 0;
        for call in Regex::new(r"text\(git\(&source\)\.args?\((.*?)\)\)\?")?.captures_iter(&stage) {
            let args = quoted.captures_iter(call.get(1).unwrap().as_str());
            let args: Vec<&str> = args.map(|c| c.get(1).unwrap().as_str()).collect();
            git(dir.path())
                .args(&args)
                .ok()
                .map_err(|e| format!("git {args:?}: {e}"))?;
            seen += 1;
        }
        assert!(seen >= 3, "only {seen} git calls found");
        Ok(())
    }),
    ("every builder gives the recipe its inputs", || {
        let portal = Regex::new(r"tools/stage-portal\.sh|path: \.staged-portal")?;
        let key = Regex::new("id=mios_rpm_signing_key,|_rpm_signing_mount")?;
        for builder in [
            ".github/workflows/mios-ci.yml",
            ".forgejo/workflows/build-mios.yml",
            "Justfile",
            "usr/libexec/mios/mios-build-driver",
        ] {
            let text = text(builder);
            assert!(portal.is_match(text), "{builder}: no Portal browser");
            assert!(key.is_match(text), "{builder}: no signing key");
            assert!(text.contains("BASE_IMAGE="), "{builder}: no base image");
        }
        // From nothing the stages alone take about six hours, GitHub's limit for a job.
        let job = between(
            text(".github/workflows/mios-ci.yml"),
            "\n  build:\n",
            "\n  build-core:\n",
        );
        in_order(
            job,
            &[
                "uses: actions/cache/restore@",
                "mios-build-driver --compose",
                "steps.bake_cache.outputs.host }}:${{",
            ],
        )
    }),
    ("the shipped key is the one that signs the packages", || {
        let rule = setting(&["build", "rpm_artifacts"]);
        let (print, armor) = (
            rule["fingerprint"].as_str().unwrap(),
            rule["public_key"].as_str().unwrap(),
        );
        // From `rpmkeys --checksig --verbose` for hyprland-0.57.2-1.mios3, the package the machines run.
        assert_eq!(
            print.to_lowercase(),
            "844025365bf3724240dac2d623b0b6f5892063cf"
        );
        let armor = text(armor.trim_start_matches('/'));
        assert!(armor.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
        lacks(armor, &["PRIVATE"])?;
        let dir = tempdir()?;
        let key = dir.path().join("key");
        let decode = "base64 -d > \"$0\" && od -An -v -tx1 \"$0\" | tr -d ' \\n'";
        let all = run("sh")
            .args(["-c", decode])
            .args([&key])
            .input(between(armor, "\n\n", "\n="))
            .ok()?;
        assert_eq!(&all[..2], "99", "the file must start with a public key");
        // RFC 4880, 12.2: a fingerprint covers the first packet.
        let size = 3 + usize::from_str_radix(&all[2..6], 16)?;
        let sum = run("sh")
            .args(["-c", "head -c \"$1\" \"$0\" | sha1sum"])
            .args([&key])
            .args([size.to_string()])
            .ok()?;
        assert_eq!(sum[..40].to_uppercase(), print);
        let epoch = |name: &str| rule[name].as_integer().unwrap();
        assert_eq!(
            i64::from_str_radix(&all[8..16], 16)?,
            epoch("created_epoch")
        );
        let life = format!(
            "0509{:08x}",
            epoch("expires_epoch") - epoch("created_epoch")
        );
        has(
            &all[size * 2..],
            &[&life, &hex(rule["authority"].as_str().unwrap().as_bytes())],
        )
    }),
    ("the image carries every image that is bound", || {
        // bootc stops an install at any other file in bound-images.d, or while a bound image cannot be found.
        for path in files("^usr/lib/bootc/bound-images.d/") {
            has(after_source_stage(), &[&format!("rm -f /{path};")])?;
        }
        let bake = |key| list(&["build", "bake", key]);
        let (first, core) = (bake("firstboot_tokens"), bake("core"));
        let name = |image: &str| image.split(':').next().unwrap().to_owned();
        let baked: Vec<String> = core.iter().map(|image| name(image)).collect();
        let dir = quadlets()?;
        let units = dir.path().join("usr/share/containers/systemd");
        let found = run("grep")
            .args(["-rhE", "^Image=", "--include=*.container"])
            .args([&units])
            .ok()?;
        let local: BTreeSet<&str> = found
            .lines()
            .map(|l| &l[6..])
            .filter(|i| i.starts_with("localhost/"))
            .collect();
        assert!(local.len() > 5, "{found}");
        for image in local {
            let ours =
                first.iter().any(|token| image.contains(token)) || baked.contains(&name(image));
            assert!(ours, "no build puts {image} into the image");
        }
        for (part, entry) in [("api", "index.js"), ("worker", "services/queue-worker.js")] {
            let unit = text_of(&units.join(format!("mios-webtools-firecrawl-{part}.container")));
            assert_eq!(
                unit_values(&unit, "Container", "Exec"),
                [format!("node dist/src/{entry}")]
            );
        }
        Ok(())
    }),
    ("the image has every tracked agent command", || {
        // .claude/commands is untracked, so the recipe renders it from the tracked workflows.
        assert!(files(r"^\.claude/commands/").is_empty());
        let call = Regex::new(r"bash /(\S+) (--render-shims);")?;
        let call = call.captures(after_source_stage()).unwrap();
        let workflows = files(r"^\.agents/workflows/[^/]+\.md$");
        let image = tree(&[&workflows[..], &[call.get(1).unwrap().as_str()]].concat());
        run("bash")
            .args([image.path().join(&call[1])])
            .args([&call[2]])
            .ok()?;
        let made = image.path().join(".claude/commands");
        assert_eq!(fs::read_dir(&made)?.count(), workflows.len());
        for path in workflows {
            assert_eq!(
                text_of(&made.join(path.rsplit('/').next().unwrap())),
                text(path),
                "{path}"
            );
        }
        Ok(())
    }),
    ("the recipe runs only programs the image has", || {
        let mut built = native_programs();
        built.insert("miosd");
        for call in Regex::new(r"/usr/libexec/mios/([\w.-]+)")?.captures_iter(text("Containerfile"))
        {
            let path = repo().join("usr/libexec/mios").join(&call[1]);
            // A link may point at a program that only the build puts there.
            let target = fs::read_link(&path).unwrap_or(call[1].into());
            let ours = built.contains(target.file_name().unwrap().to_str().unwrap());
            assert!(ours || path.is_file(), "the tree lacks {}", &call[1]);
        }
        Ok(())
    }),
    ("the installed node service has its port filled in", || {
        let service = setting(&["units", "mios-node.service", "Service"]);
        let command = service["ExecStart"].as_str().unwrap();
        let mut args = command.split(' ');
        assert_eq!(
            (args.next(), args.next()),
            (Some("/usr/bin/mios-node"), Some("run"))
        );
        assert!(
            args.step_by(2).all(|arg| arg.starts_with("--")),
            "{command}"
        );
        let env = words(&service["Environment"]);
        assert!(env.contains(&"MIOS_PORTS_NODE=${MIOS_PORTS_NODE}"));
        lacks(&format!("{command}{env:?}"), &[":-"])?;

        let path = "usr/lib/systemd/system/mios-node.service";
        assert_eq!(unit_values(text(path), "Service", "ExecStart"), [command]);
        assert_eq!(unit_values(text(path), "Service", "Environment"), env);
        // systemd fills ${NAME} only into commands, so the build must do it for Environment=.
        let port = |name: &str| {
            let number = |key| setting(&["ports", key]).as_integer().unwrap();
            (number(name) + number("stack_id") * 10000).to_string()
        };
        let name = Regex::new(r"\$\{MIOS_PORTS_([A-Z0-9_]+)\}")?;
        let filled = env
            .iter()
            .map(|value| name.replace_all(value, |c: &regex::Captures| port(&c[1].to_lowercase())));
        let filled: Vec<_> = filled.collect();
        lacks(&format!("{filled:?}"), &["${"])?;
        let dir = tree(&[SSOT, path]);
        let done = native("mios-render-quadlets")
            .args(["--root"])
            .args([dir.path()])
            .done()?;
        if done.code == 127 {
            return skip("mios-render-quadlets is not built");
        }
        assert_eq!(done.code, 0, "{}", done.err);
        let unit = text_of(&dir.path().join(path));
        assert_eq!(unit_values(&unit, "Service", "ExecStart"), [command]);
        assert_eq!(unit_values(&unit, "Service", "Environment"), filled);
        Ok(())
    }),
    ("the PS5 inventory names what is missing", || {
        let dir = tempdir()?;
        let at = |name: &str| dir.path().join(name);
        fs::create_dir_all(at("store"))?;
        for (log, end) in [
            ("done", "EXIT 0"),
            ("bad", "EXIT 3"),
            ("killed", "error: terminated by signal 15"),
        ] {
            write(
                &at("logs").join(format!("{log}.log")),
                &format!("step\n{end}\n"),
            );
        }
        let look = || {
            let run = run("sh")
                .args(["tools/ps5-inventory.sh", "--root-dir"])
                .args([at("store")]);
            run.args(["--logs"]).args([at("logs")])
        };
        let seen = look().ok()?;
        has(&seen, &["no localhost/mios-ps5* images"])?;
        for (log, state) in [
            ("done", "EXIT 0"),
            ("bad", "EXIT 3"),
            ("killed", "NO-EXIT (running, killed or incomplete)"),
        ] {
            let line = seen
                .lines()
                .find(|l| l.contains(&format!("/{log}.log\t")))
                .unwrap();
            assert_eq!(line.rsplit('\t').next(), Some(state));
        }
        look()
            .args(["--expect", "mios-ps5:deadbeef0000"])
            .refused("MISSING: image tag 'mios-ps5:deadbeef0000'")?;
        let script = r#"#!/bin/sh
case "$*" in *inspect*) echo "id|sha256:1|today|$REVISION" ;; *) echo localhost/mios-ps5:beef ;; esac
"#;
        stand_in(&at("bin"), "podman", script);
        let find = |revision| {
            let run = look().path_first(&at("bin")).env("REVISION", revision);
            run.args(["--expect", "beef"])
        };
        has(&find("29ce9ccda205").ok()?, &["OK: 'beef' present"])?;
        find("<no value>").refused("INCOMPLETE: 'beef' is missing: revision-label")?;
        assert_eq!(
            run("sh")
                .args(["tools/ps5-inventory.sh", "--bogus"])
                .done()?
                .code,
            2
        );
        Ok(())
    }),
    ("the PS5 drops virtiofs only if its kernel lacks it", || {
        let function = between(text(PS5), "\nkernel_has_module() {", "\n}\n");
        let script = format!("kernel_has_module() {{{function}\n}}\nkernel_has_module 1.2 \"$1\"");
        for (name, file, builtin, wanted) in [
            ("virtiofs", "virtiofs.ko.xz", "", 0),
            ("virtiofs", "other.ko", "kernel/fs/fuse/virtiofs.ko\n", 0),
            ("snd-hda", "snd_hda.ko", "", 0),
            ("snd_hda", "snd-hda.ko", "", 0),
            ("virtiofs", "virtio.ko", "kernel/fs/fuse/fuse.ko\n", 1),
        ] {
            let dir = tempdir()?;
            write(&dir.path().join("1.2/kernel").join(file), "");
            write(&dir.path().join("1.2/modules.builtin"), builtin);
            let run = run("bash").args(["-euo", "pipefail", "-c", &script, "_", name]);
            assert_eq!(
                run.env("MIOS_PS5_MODULES", dir.path()).done()?.code,
                wanted,
                "{name} {file}"
            );
        }
        let only_if = "if ! kernel_has_module \"$kver\" virtiofs; then";
        let omit = "omit_dracutmodules+=\" virtiofs import-virtiofs-systemd-credentials \"";
        has(between(text(PS5), only_if, "\n    fi\n"), &[omit])?;
        in_order(text(PS5), &[only_if, omit, "DRACUT_NO_XATTR=1 dracut"])
    }),
    (
        "the PS5 kernel must have what the cluster counts with",
        || {
            let source = text(PS5);
            let function = |name: &str| {
                let body = between(source, &format!("\n{name}() {{"), "\n}\n");
                format!("{name}() {{{body}\n}}\n")
            };
            let script = [
                "die() { echo \"$*\" >&2; exit 1; }\n",
                &function("kernel_has_module"),
                &function("kernel_require_cluster_netfilter"),
                "kernel_require_cluster_netfilter 1.2",
            ]
            .concat();
            // nfacct and netlink in the kernel's settings | module files | built in | why it is refused
            let table = "
                m|m|xt_nfacct.ko.xz nfnetlink_acct.ko.zst||
                y|y||xt_nfacct nfnetlink_acct|
                -|m|nfnetlink_acct.ko||lacks CONFIG_NETFILTER_XT_MATCH_NFACCT
                m|m|xt_nfacct.ko||nfnetlink_acct but its module is not packaged";
            for [nfacct, netlink, modules, builtin, why] in rows(table) {
                let dir = tempdir()?;
                let at = |name: &str| dir.path().join("1.2").join(name);
                let line = |name: &str, value: &str| match value {
                    "-" => format!("# CONFIG_NETFILTER_{name} is not set\n"),
                    _ => format!("CONFIG_NETFILTER_{name}={value}\n"),
                };
                let config = line("XT_MATCH_NFACCT", nfacct) + &line("NETLINK_ACCT", netlink);
                write(&at("config"), &config);
                fs::create_dir(at("kernel"))?;
                for module in modules.split_whitespace() {
                    write(&at("kernel").join(module), "");
                }
                let builtin = builtin.split_whitespace();
                let builtin = builtin.map(|name| format!("kernel/net/netfilter/{name}.ko\n"));
                write(&at("modules.builtin"), &builtin.collect::<String>());
                let run = run("bash").args(["-euo", "pipefail", "-c", &script]);
                let run = run.env("MIOS_PS5_MODULES", dir.path());
                if why.is_empty() {
                    run.ok()?;
                } else {
                    run.refused(why)?;
                }
            }
            let called = "kernel_require_cluster_netfilter \"$kver\"";
            in_order(source, &[called, "DRACUT_NO_XATTR=1 dracut"])
        },
    ),
    ("the PS5 stages only its console's Wi-Fi firmware", || {
        // phase | on the loader partition | staged before | what is odd | staged after, or why it is refused
        let table = "
                pre |firmware |-        |           |firmware
                pre |firmware |firmware |           |firmware
                post|firmware |firmware |           |firmware
                pre |-        |firmware |           |firmware
                post|-        |firmware |           |firmware
                pre |different|firmware |unmounted  |firmware
                post|different|firmware |unmounted  |firmware
                pre |-        |-        |unmounted  |missing Wi-Fi firmware
                pre |different|-        |unmounted  |missing Wi-Fi firmware
                pre |-        |firmware |ext4       |unexpected device or filesystem
                pre |-        |firmware |intruder   |unexpected device or filesystem
                pre |-        |-        |           |missing Wi-Fi firmware
                post|firmware |-        |           |missing Wi-Fi firmware
                pre |         |-        |           |invalid loader-owned
                pre |firmware |         |           |invalid previously staged
                pre |firmware |different|           |firmware differ
                post|firmware |firmware |class path |firmware_class path
                pre |firmware |-        |name       |unsafe PS5 firmware path
                pre |firmware |-        |source link|invalid loader-owned
                pre |firmware |firmware |stage link |invalid previously staged
                pre |firmware |-        |label      |cannot label
                pre |firmware |-        |race       |changed concurrently";
        for row in rows(table) {
            let [phase, source, staged, odd, wanted] = row.map(str::trim);
            let [source, staged] = [source, staged].map(|data| (data != "-").then_some(data));
            let (done, after) = wifi(phase, source, staged, odd)?;
            let (accepted, ok) = (done.code == 0, wanted == "firmware");
            assert!(
                ok || done.err.contains(wanted) && done.code == 1,
                "{row:?}: {done:?}"
            );
            // Bytes that were there, or that another writer put there, stay.
            let kept = if odd == "race" { Some("race") } else { staged };
            let wanted = if ok { Some(wanted) } else { kept };
            assert_eq!(
                (accepted, after.as_deref()),
                (ok, wanted),
                "{row:?}: {done:?}"
            );
        }
        Ok(())
    }),
    ("the PS5 Wi-Fi step runs only for its own chip", || {
        let script = format!(
            "log() {{ :; }}\n{}wifi_iw620_present \"$1\"",
            wifi_functions()
        );
        for (vendor, device, wanted) in [
            ("0x1b4b", "0x2b56", 0),
            ("0x14c3", "0x7925", 1),
            ("0x1b4b", "0x9999", 1),
            ("bad", "0x7925", 255),
            ("0x14c3", "", 255),
            ("", "", 255),
        ] {
            let dir = tempdir()?;
            for (name, value) in [("vendor", vendor), ("device", device)] {
                if !value.is_empty() {
                    write(&dir.path().join("0").join(name), value);
                }
            }
            let run = run("bash")
                .args(["-euo", "pipefail", "-c", &script, "_"])
                .args([dir.path()]);
            assert_eq!(run.done()?.code, wanted, "{vendor} {device}");
        }
        let unit = between(
            text(PS5),
            "ps5-stage-firmware.service.d/10-mios-ps5-admission.conf\"",
            "\nEOF",
        );
        let table = "
                Unit|Wants|boot-efi.mount
                Unit|After|boot-efi.mount
                Service|ExecCondition|/usr/libexec/mios/ps5/mios-ps5 wifi-firmware-hardware
                Service|ExecStartPre|/usr/libexec/mios/ps5/mios-ps5 wifi-firmware-check pre
                Service|ExecStartPost|/usr/libexec/mios/ps5/mios-ps5 wifi-firmware-check post";
        for [section, key, value] in rows(table) {
            assert_eq!(unit_values(unit, section, key), [value]);
        }
        lacks(unit, &["RequiresMountsFor", "ExecStart=", "modprobe"])
    }),
    (
        "the PS5 image keeps only the kernel arguments it names",
        || {
            let own = between(text(PS5), "kernel_arguments() {", "\n}\n");
            let script = format!("set -euo pipefail\ndie() {{ echo \"$*\" >&2; exit 1; }}\nkernel_arguments() {{{own}\n}}\nkernel_arguments \"$@\"");
            let run_in = |dir: &Path, keep: &str, kargs: &str| {
                run("bash")
                    .args(["-c", &script, "mios-ps5"])
                    .args([dir])
                    .args([keep, kargs])
            };
            let dir = tempdir()?;
            let names = || {
                let mut names: Vec<_> = fs::read_dir(dir.path())
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                names.sort();
                names
            };
            for name in ["05-blade.toml", "20-pc.toml", "10-mios-ps5.toml", "README"] {
                write(&dir.path().join(name), "old");
            }
            // Settings that are no list change nothing.
            for (keep, kargs) in [("x", "[]"), ("{}", "[]"), ("[]", "x")] {
                run_in(dir.path(), keep, kargs).refused("is no list")?;
                assert_eq!(names().len(), 4, "{keep} {kargs}");
            }
            for kargs in [&["console=tty0", "x=\"a b\"", "y=\\\u{e9}"][..], &[]] {
                let asked = serde_json::to_string(kargs)?;
                run_in(dir.path(), r#"["05-blade.toml"]"#, &asked).ok()?;
                assert_eq!(names(), ["05-blade.toml", "10-mios-ps5.toml", "README"]);
                let file: toml::Table =
                    fs::read_to_string(dir.path().join("10-mios-ps5.toml"))?.parse()?;
                assert_eq!(serde_json::to_string(&file["kargs"])?, asked);
                assert_eq!(
                    serde_json::to_string(&file["match-architectures"])?,
                    r#"["x86_64"]"#
                );
            }
            Ok(())
        },
    ),
    (
        "mios-ps5 reads the image it follows and the tailnet's state",
        || {
            let dir = tempdir()?;
            for program in ["bootc", "tailscale"] {
                stand_in(dir.path(), program, "#!/bin/sh\nprintf %s \"$SAID\"\n");
            }
            for [said, image, state] in rows(
                r#"
            {"spec":{"image":{"image":"r/x:1","transport":"oci"}}}|oci:r/x:1|
            {"spec":{"image":{"image":"r/x:1"}}}|registry:r/x:1|
            {"spec":{"image":null},"BackendState":"Running"}||Running
            no JSON||"#,
            ) {
                for (from, value) in [
                    ("    ref=\"$(bootc", image),
                    ("    state=\"$(tailscale status", state),
                ] {
                    let own = between(text(PS5), from, "|| true)\"\n");
                    let script = format!(
                        "set -euo pipefail\n{from}{own}|| true)\"\necho \"${{ref-$state}}\""
                    );
                    let seen = run("bash")
                        .args(["-c", &script])
                        .env("SAID", said)
                        .path_first(dir.path());
                    assert_eq!(seen.ok()?, format!("{value}\n"), "{said}");
                }
            }
            Ok(())
        },
    ),
    ("a PS5 root image is served whole to the installer", || {
        if !installed("curl") {
            return skip("needs curl");
        }
        let dir = tempdir()?;
        let image = vec![b'x'; 3_000_000];
        write(&dir.path().join("shared/more/a"), "a");
        write(&dir.path().join("secret"), "secret");
        fs::write(dir.path().join("shared/root image.zst"), &image)?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let script = r#"
            bash tools/lib/miosd.sh mios-build-step serve-folder 127.0.0.1 "$1" "$2/shared" 2>"$2/log" & server=$!
            ask() { curl -s --path-as-is -m 20 -w '%{http_code}|%{size_download}|%header{content-length}\n' "$@"; }
            at="http://127.0.0.1:$1"
            for _ in $(seq 100); do curl -s -o /dev/null "$at/" && break; sleep 0.1; done
            ask -o "$2/got" "$at/root%20image.zst?x"
            ask -I -o /dev/null "$at/root%20image.zst"
            ask "$at/"
            for path in none ../secret %2e%2e/secret more/../../secret; do ask "$at/$path"; done
            ask -X DELETE "$at/more/a"
            kill "$server"; cat "$2/log""#;
        let seen = run("bash")
            .args(["-c", script, "serve", &port.to_string()])
            .args([dir.path()])
            .ok()?;
        has(
            &seen,
            &[
                "200|3000000|3000000\n200|0|3000000\n",
                "more\nroot image.zst\n200|",
                "127.0.0.1 GET /root%20image.zst?x 200\n",
                "\n501|0|",
            ],
        )?;
        assert_eq!(seen.matches("\n404|0|").count(), 4, "{seen}");
        assert!(fs::read(dir.path().join("got"))? == image);
        Ok(())
    }),
    ("the PS5 image check finds each missing part", || {
        let reads_stage1 = installed("cpio");
        // what | file to remove | file to empty | disk in stage 1 | disk in the settings | --revision | failed checks
        let table = "
                complete||||mios-ps5-m2|29ce9ccda205|
                no stage 1|lib/ps5-boot/stage1.img|||mios-ps5-m2||stage1 boot-labels
                empty kernel||lib/modules/7.3.3-ps5/vmlinuz||mios-ps5-m2||kernel
                wrong disk|||mios-ps5-usb|mios-ps5-m2||boot-labels
                wrong settings||||other-label||boot-labels
                wrong revision||||mios-ps5-m2|deadbeef0000|revision
                no ps5_control|libexec/mios/ps5/ps5_control|||mios-ps5-m2||ps5-control";
        for [name, remove, empty, disk, label, revision, wanted] in rows(table) {
            let dir = tempdir()?;
            let (root, config) = (dir.path().join("root"), dir.path().join("mios.toml"));
            ps5_image(&root)?;
            if !remove.is_empty() {
                fs::remove_file(root.join("usr").join(remove))?;
            }
            if !empty.is_empty() {
                fs::write(root.join("usr").join(empty), "")?;
            }
            if !disk.is_empty() {
                stage1(&root, disk)?;
            }
            write(&config, &PS5_SETTINGS.replace("mios-ps5-m2", label));
            let run = run("bash").args(["tools/ps5-verify-image.sh", "--rootfs"]);
            let mut run = run.args([&root]).args(["--config"]).args([config]);
            if !revision.is_empty() {
                run = run.args(["--revision", revision]);
            }
            let done = run.done()?;
            let read = |check: &&str| reads_stage1 || *check != "boot-labels";
            let failed = done
                .out
                .lines()
                .filter_map(|l| l.strip_prefix("FAIL ")?.split(' ').next());
            let failed: Vec<&str> = failed.filter(read).collect();
            let wanted: Vec<&str> = wanted.split_whitespace().filter(read).collect();
            assert_eq!(failed, wanted, "{name}: {}{}", done.out, done.err);
            if reads_stage1 {
                assert_eq!(done.code == 0, wanted.is_empty(), "{name}");
            }
            if name == "complete" {
                for part in ["kernel", "stage1"] {
                    let line = Regex::new(&format!(r"(?m)^PASS {part} .*sha256=[0-9a-f]{{64}}"))?;
                    assert!(line.is_match(&done.out), "{}", done.out);
                }
            }
        }
        if !reads_stage1 {
            return skip("cpio is not installed, so the disk names in stage 1 were not checked");
        }
        Ok(())
    }),
    ("the terminal backend installs only locked packages", || {
        let (done, calls) = open_terminal("")?;
        assert_eq!(done.code, 0, "{}", done.err);
        let has_word = |call: &[String], word: &str| call.iter().any(|w| w == word);
        let installs: Vec<_> = calls.iter().filter(|c| has_word(c, "install")).collect();
        assert_eq!(installs.len(), 2);
        for call in &installs {
            let flags = "--isolated --require-hashes --no-deps --no-cache-dir --no-compile";
            for flag in flags.split(' ') {
                assert!(has_word(call, flag), "{call:?} without {flag}");
            }
        }
        assert!(has_word(installs[1], "--no-build-isolation"));
        assert!(calls.iter().any(|c| has_word(c, "check")));
        assert_eq!(
            calls.last().unwrap().last().unwrap(),
            word(&["open_terminal", "version"])
        );
        // (what is odd, exit code, words no call may have; "" for no call at all)
        for (odd, code, never) in [
            ("off", 0, ""),
            ("arm", 0, ""),
            ("maybe", 1, ""),
            ("no lock", 1, ""),
            ("bad hash", 1, "venv VENV"),
            ("fails", 17, "check"),
        ] {
            let (done, calls) = open_terminal(odd)?;
            assert_eq!(done.code, code, "{odd}: {}", done.err);
            let ran = |word: &str| calls.iter().any(|c| has_word(c, word));
            assert!(
                never.is_empty() == calls.is_empty() && !never.split(' ').any(ran),
                "{odd}: {calls:?}"
            );
        }
        Ok(())
    }),
    ("the terminal's lock file covers its packages", || {
        let read = |name: &str| text(&format!("usr/share/mios/open-terminal/{name}"));
        let plain = |name: &str| name.to_lowercase().replace('_', "-");
        let line = Regex::new(
            r"^([a-zA-Z0-9_.-]+) @ https://files\.pythonhosted\.org/\S+ --hash=sha256:[a-f0-9]{64}$",
        )?;
        let mut locked = Vec::new();
        for row in read("requirements-artifacts.lock")
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        {
            let name = line
                .captures(row)
                .ok_or(format!("not a locked package: {row}"))?;
            locked.push(plain(&name[1]));
        }
        let pins = read("requirements-pinned.txt")
            .lines()
            .filter_map(|l| l.split_once("=="));
        let mut pins: Vec<String> = pins.map(|(name, _)| plain(name)).collect();
        locked.sort();
        pins.sort();
        assert_eq!(locked, pins);
        assert_eq!(locked.len(), 48);
        Ok(())
    }),
    ("the terminal backend runs as the operator", || {
        // The account's name is a setting, so no finished unit may be shipped in /etc.
        assert!(files(
            "^etc/(systemd/system/mios-open-terminal.service|mios/mios.d/58-open-terminal.toml)$"
        )
        .is_empty());
        let unit = setting(&["units", "mios-open-terminal.service"]);
        assert_eq!(
            words(&unit["Service"]["User"]),
            ["${MIOS_IDENTITY_USERNAME}"]
        );
        assert_eq!(words(&unit["Service"]["Restart"]), ["no"]);
        assert_eq!(
            words(&unit["Unit"]["ConditionPathExists"]),
            ["/etc/mios/open-terminal/api.key"]
        );
        assert!(words(&unit["Unit"]["ConditionFileIsExecutable"])
            .contains(&format!("{VENV}/bin/open-terminal").as_str()));
        has(
            unit["Service"]["ExecStart"].as_str().unwrap(),
            &["--host ${MIOS_NETWORK_LOOPBACK:-required}"],
        )?;

        let shell = "mios-open-terminal-shell";
        let services = setting(&["build", "native", "categories", "services"]);
        assert!(words(&services["binaries"]).contains(&shell));
        assert_eq!(services["install_dir"].as_str(), Some("/usr/libexec/mios"));
        let member: toml::Table = text("tools/native/mios-gen/Cargo.toml").parse()?;
        let mut programs = member["bin"].as_array().unwrap().iter();
        let program = programs
            .find(|bin| bin["name"].as_str() == Some(shell))
            .unwrap();
        assert!(repo()
            .join("tools/native/mios-gen")
            .join(program["path"].as_str().unwrap())
            .is_file());
        Ok(())
    }),
    ("the Settings page offers the terminal's settings", || {
        if !installed("node") {
            return skip("node is not installed");
        }
        let mut keys = vec!["ports.open_terminal".to_owned()];
        for part in ["install", "shell"] {
            let table = setting(&["open_terminal", part]).as_table().unwrap();
            keys.extend(
                table
                    .keys()
                    .map(|key| format!("open_terminal.{part}.{key}")),
            );
        }
        // A small table is shown on the page of the table above it.
        let script = r#"
import { readFileSync } from "node:fs";
const at = process.cwd() + "/usr/lib/mios/ts/portal/";
const { parseToml, pathId } = await import(at + "toml.ts");
const page = await import(at + "settings.ts");
const shipped = readFileSync("usr/share/mios/mios.toml", "utf8");
const model = page.makeModel(shipped, parseToml(shipped), null);
for (const key of readFileSync(0, "utf8").split("\n")) {
  const path = page.splitPath(key), mark = `data-field="${pathId(path)}"`;
  const homes = [path.slice(0, -1), path.slice(0, -2)].map(pathId).filter(Boolean);
  const shown = homes.some((home) => page.settingsPage(model, '#', home, "", -1).includes(mark));
  console.log(key, shown ? page.fieldOf(model, path).kind : "missing");
}"#;
        let shown = run("node")
            .args(["--no-warnings", "--input-type=module", "-e", script])
            .input(&keys.join("\n"))
            .ok()?;
        assert_eq!(shown.lines().count(), keys.len());
        lacks(&shown, &["missing"])?;
        has(&shown, &["open_terminal.shell.environment list\n"])
    }),
    ("a cloud machine is only given an image it can pull", || {
        let dir = tempdir()?;
        let digest = format!("ghcr.io/mios-developer/mios@sha256:{}", "ab".repeat(32));
        let with = |new: &str| ignition(&dir, (IMAGE, &format!("\"{new}\"")), None).done();
        for good in ["ghcr.io/mios-developer/mios:latest", &digest] {
            let done = with(good)?;
            assert_eq!(done.code, 0, "{good}: {}", done.err);
            assert!(serde_json::from_str::<Json>(&done.out)?["ignition"].is_object());
        }
        for bad in [
            "not a ref",
            "UPPER/Case:x",
            "ghcr.io/x/y@sha256:zz",
            "nohost",
        ] {
            let done = with(bad)?;
            assert!(done.code != 0 && done.out.is_empty(), "{bad}: {done:?}");
            has(
                &done.err,
                &[&format!("Ignition rebase target '{bad}' is not a")],
            )?;
        }
        Ok(())
    }),
    ("a cloud machine joins and starts as an edge node", || {
        let dir = tempdir()?;
        let config = ignition(
            &dir,
            (IMAGE, IMAGE),
            Some("tskey-auth-test0000-placeholder"),
        )
        .ok()?;
        let config: Json = serde_json::from_str(&config)?;
        let gce = setting(&GCE);
        let at = |key: &str| gce[key].as_str().unwrap();
        // The one-use key must be in the one [tailscale] table: a second one made the file unreadable.
        let network: toml::Table = ignition_file(&config, at("dropin"))?.parse()?;
        assert_eq!(
            network["tailscale"]["auth_key_file"].as_str(),
            Some(at("node_auth_key_file"))
        );
        assert_eq!(
            network["tailscale"]["hostname"],
            gce["overlay"]["tailscale"]["hostname"]
        );

        assert_eq!(at("profile"), "edge");
        let units = config["systemd"]["units"].as_array().unwrap();
        let name = |unit: &Json| unit["name"].as_str().unwrap().to_owned();
        let masked: BTreeSet<String> = units
            .iter()
            .filter(|u| u["mask"] == true)
            .map(name)
            .collect();
        let wanted = [
            list(&["edge", "masked"]),
            list(&["edge", "masked_vm"]),
            words(&gce["mask_extra"]),
            vec!["zincati.service"],
        ];
        assert_eq!(
            masked,
            wanted.concat().into_iter().map(String::from).collect()
        );
        // Without these the firewall never opens SSH, or the node leaves the network, the cluster or the accounts.
        let keep = "mios-libexec-perms mios-additionalimagestores-perms mios-operator-identity \
                mios-firewall-ports firewalld sshd tailscaled mios-tailscale-sync k3s mios-k3s mios-node \
                mios-account-sync";
        for keep in keep.split_whitespace() {
            assert!(!masked.contains(&format!("{keep}.service")), "{keep}");
        }
        // The spent key is removed once the node is on the network, however long that takes.
        let cleanup = units
            .iter()
            .find(|u| u["name"] == "mios-cloud-authkey-cleanup.service")
            .unwrap();
        has(
            cleanup["contents"].as_str().unwrap(),
            &["seq 60", "sleep 10"],
        )
    }),
    ("a cloud machine keeps its assigned network address", || {
        // Its network drops frames from any other address.
        let dir = tempdir()?;
        let config = serde_json::from_str(&ignition(&dir, (IMAGE, IMAGE), None).ok()?)?;
        let path = setting(&GCE)["nm_mac_dropin"].as_str().unwrap();
        let file = ignition_file(&config, path)?;
        assert_eq!(
            unit_values(&file, "connection", "ethernet.cloned-mac-address"),
            ["permanent"]
        );
        // NetworkManager reads /usr/lib and /etc in one order by name, and the last one wins.
        assert!(path.rsplit('/').next().unwrap() > "rand_mac.conf");
        Ok(())
    }),
    ("a cloud machine with an unknown profile is refused", || {
        let edgy = ("profile        = \"edge\"", "profile        = \"edgy\"");
        let done = ignition(&tempdir()?, edgy, None).done()?;
        assert!(done.code != 0 && done.out.is_empty(), "{done:?}");
        has(&done.err, &["edgy"])
    }),
    ("the fleet's services own their sockets", || {
        let native = |key| list(&["build", "native", key]);
        assert!(!native("windows_only").contains(&"mios-wallpaperd"));
        assert!(native("windows_shared").contains(&"mios-wallpaperd"));
        assert!(list(&["packages", "hyprland", "pkgs"]).contains(&"layer-shell-qt"));

        let service = setting(&["units", "mios-agent-pipe.service"]);
        let socket = setting(&["units", "mios-agent-pipe.socket"]);
        let env = words(&service["Service"]["Environment"]);
        let path = env
            .iter()
            .find_map(|v| v.strip_prefix("MIOS_AGENT_PIPE_SOCKET="))
            .unwrap();
        let listens = words(&socket["Socket"]["ListenStream"]);
        assert!(
            listens.contains(&path) && listens[0].contains("127.0.0.1"),
            "{listens:?}"
        );
        assert_eq!(socket["Socket"]["SocketMode"].as_str(), Some("0660"));
        assert_eq!(socket["Socket"]["SocketUser"], service["Service"]["User"]);
        assert_eq!(
            service["Service"]["RuntimeDirectoryPreserve"].as_str(),
            Some("yes")
        );
        for (section, key) in [("Unit", "Requires"), ("Service", "Sockets")] {
            assert!(
                words(&service[section][key]).contains(&"mios-agent-pipe.socket"),
                "{key}"
            );
        }
        // Stopping the service must leave the socket.
        assert!(socket["Unit"].get("PartOf").is_none());
        Ok(())
    }),
    ("the code sandbox allows no kernel changes", || {
        let rules: Json = serde_json::from_str(text("etc/mios/containers/coderun-seccomp.json"))?;
        assert_ne!(rules["defaultAction"], "SCMP_ACT_ALLOW");
        let allowed = |name: &str| {
            let rules = rules["syscalls"].as_array().unwrap().iter();
            let named = rules.filter(|r| r["names"].as_array().unwrap().iter().any(|n| n == name));
            named
                .map(|r| r["action"].as_str().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(allowed("signalfd4"), ["SCMP_ACT_ALLOW"]);
        for name in ["mount", "bpf"] {
            assert!(!allowed(name).contains(&"SCMP_ACT_ALLOW"), "{name}");
        }
        Ok(())
    }),
    ("the firecrawl build repairs only what it knows", || {
        // The smallest program file with one stack header: x86-64, header table at 64, flags at 68.
        let mut header = [0u8; 120];
        header[..6].copy_from_slice(b"\x7fELF\x02\x01");
        let mut good = header;
        (good[18], good[32], good[54], good[56], good[68]) = (62, 64, 56, 1, 7);
        good[64..68].copy_from_slice(&0x6474e551u32.to_le_bytes());
        let mut fixed = good;
        fixed[68] = 6;
        for given in [&good, &fixed] {
            assert_eq!(prepare_elf(&good, &fixed, given).ok()?.trim(), hex(&fixed));
        }
        let mut no_stack = good;
        no_stack[64] = 0;
        let mut zeros = header.to_vec();
        zeros.resize(406, 0);
        for given in [&b""[..], b"not ELF", &zeros] {
            prepare_elf(b"", b"", given).refused("unrecognized Koffi artifact")?;
        }
        // Even a file with the right checksum must have the right layout.
        for (known, why) in [
            ([0; 120], "requires x86_64"),
            (header, "requires x86_64"),
            (no_stack, "unexpected GNU_STACK layout"),
        ] {
            prepare_elf(&known, &fixed, &known).refused(why)?;
        }
        Ok(())
    }),
];
#[test]
fn machines() {
    table(CASES);
}
