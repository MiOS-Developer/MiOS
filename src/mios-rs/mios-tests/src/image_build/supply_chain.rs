// AI-hint: Tests of what proves an image sound before it ships: SBOMs, the postcheck gates, kernel arguments, package repos, registry mirrors, module signatures and the artifact checks.
// AI-related: automation/90-generate-sbom.sh, automation/99-postcheck.sh, automation/lib/repo-hygiene.sh, usr/libexec/mios/57-mios-sys-build.sh, .github/workflows/mios-ci.yml
use crate::support::*;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

const SSOT: &str = "usr/share/mios/mios.toml";
const GENERATOR: &str = "automation/90-generate-sbom.sh";
const POSTCHECK: &str = "automation/99-postcheck.sh";
const TSVS: [&str; 3] = ["binaries.tsv", "bound-images.tsv", "models.tsv"];
const CDX: &str = "mios-sbom-1.cyclonedx.json";
const SPDX: &str = "mios-sbom-1.spdx.txt";

/// Shell calls to run after sourcing a library, each with whether it must pass and what it must say.
#[derive(Default)]
struct Calls(Vec<(String, bool, String)>);

impl Calls {
    fn pass(&mut self, call: impl Into<String>, said: impl Into<String>) {
        self.0.push((call.into(), true, said.into()));
    }
    fn fail(&mut self, call: impl Into<String>, why: impl Into<String>) {
        self.0.push((call.into(), false, why.into()));
    }

    /// Each call gets a subshell of the one bash that sourced the library, which takes seconds to load.
    fn run(&self, library: &Path, env: &[(&str, &str)]) -> Check {
        let script = r#"source "$1"; shift; set +e
            for call; do
                if said="$( (eval "$call") 2>&1 )"; then ok=pass; else ok=fail; fi
                printf '\036%s\037%s' "$ok" "$said"
            done"#;
        let mut run = run("bash")
            .args(["-c", script, "gate"])
            .args([library])
            .args(self.0.iter().map(|row| &row.0))
            .limit(110);
        for (name, value) in env {
            run = run.env(name, value);
        }
        let here = tempfile::tempdir()?;
        let out = with_programs(run, here.path()).ok()?;
        let results: Vec<_> = out.split('\x1e').skip(1).collect();
        assert_eq!(results.len(), self.0.len(), "{out}");
        for ((call, pass, wanted), result) in self.0.iter().zip(results) {
            let (ended, said) = result.split_once('\x1f').unwrap();
            if (ended == "pass") != *pass || !said.contains(wanted) {
                return Err(format!("{call}\n{ended}, expected {wanted}:\n{said}").into());
            }
        }
        Ok(())
    }
}

/// A full set of SBOM files, by name.
fn sbom_files() -> Vec<(&'static str, &'static str)> {
    let mut files = vec![
        (
            CDX,
            r#"{"bomFormat":"CycloneDX","components":[{"name":"x"}]}"#,
        ),
        (SPDX, "SPDXVersion: SPDX-2.3\n"),
    ];
    files.extend(TSVS.map(|name| (name, "a\tb\tc\n")));
    files
}

/// The generator alone, without the slow libraries of the build.
fn generator() -> tempfile::TempDir {
    tree(&[
        GENERATOR,
        "automation/lib/upstream-latest.sh",
        "automation/lib/masking.sh",
        "usr/lib/mios/log.sh",
    ])
}

fn generate(tree: &Path, usr: &Path) -> Run {
    let bash = run("bash").args([tree.join(GENERATOR)]);
    with_programs(bash, &tree.join("programs"))
        .env("MIOS_SHARE_DIR", usr)
        .env("MIOS_TOML", repo().join(SSOT))
        .env("MIOS_SBOM_PY_FREEZE_FILE", "/dev/null")
        .limit(110)
}

fn sbom_assert_mode() -> Check {
    let here = generator();
    let usr = here.path().join("usr-dir");
    let art = usr.join("artifacts/sbom");
    let gate = |usr: &Path| generate(here.path(), usr).env("MIOS_SBOM_ASSERT", "1");
    for (name, content) in sbom_files() {
        write(&art.join(name), content);
    }
    has(&gate(&usr).ok()?, &["SBOM publish gate: ok"])?;
    for (name, content) in sbom_files() {
        let (missing, empty) = match name {
            CDX => ("missing CycloneDX SBOM", "CycloneDX SBOM unreadable"),
            SPDX => ("missing SPDX SBOM", "SPDX SBOM empty or malformed"),
            tsv => (tsv, tsv),
        };
        fs::remove_file(art.join(name))?;
        gate(&usr).refused(missing)?;
        write(&art.join(name), "");
        gate(&usr).refused(empty)?;
        write(&art.join(name), content);
    }
    write(
        &art.join(CDX),
        r#"{"bomFormat":"CycloneDX","components":[]}"#,
    );
    gate(&usr).refused("CycloneDX SBOM has no components")?;
    assert_eq!(gate(&here.path().join("none")).done()?.code, 1);
    // The same incomplete set never stops a bake.
    fs::remove_file(art.join(TSVS[0]))?;
    generate(here.path(), &usr)
        .env("MIOS_SBOM_PY_ONLY", "1")
        .ok()
        .map(drop)
}

fn sbom_bake_degrades_open() -> Check {
    let here = generator();
    let usr = here.path().join("usr-dir");
    let warned = |run: Run, why: &[&str]| -> Check {
        let done = run.done()?;
        assert_eq!(done.code, 0, "{done:?}");
        has(&done.err, why)
    };
    let bin = here.path().join("bin");
    stand_in(&bin, "syft", "#!/bin/sh\nexit 1\n");
    let failing = |tree| generate(tree, &usr).path_first(&bin);
    warned(failing(here.path()), &["WARN SBOM generation failed"])?;
    // Once with the real build libraries too.
    warned(failing(repo()), &["WARN SBOM generation failed"])?;
    write(&here.path().join("file"), "");
    warned(
        generate(here.path(), &here.path().join("file")),
        &["WARN Cannot create"],
    )?;
    // Without its settings the syft install stops before any download.
    let path = std::env::var("PATH").unwrap_or_default();
    let no_syft: Vec<_> = path
        .split(':')
        .filter(|dir| !Path::new(dir).join("syft").exists())
        .collect();
    let absent = generate(here.path(), &usr)
        .env("PATH", no_syft.join(":"))
        .env("MIOS_TOML_GET", "false");
    let why = [
        "[security.toolchain.syft] incomplete",
        "WARN Syft install failed",
        "WARN Syft unavailable",
    ];
    warned(absent, &why)
}

fn downloads_retry() -> Check {
    has(text(GENERATOR), &["scurl -fsSL"])?;
    let bin = tempfile::tempdir()?;
    stand_in(bin.path(), "curl", "#!/bin/sh\necho \"$@\"\n");
    let sent = run("bash")
        .args([
            "-c",
            "source automation/lib/masking.sh; scurl -fsSL http://127.0.0.1/x",
        ])
        .path_first(bin.path())
        .ok()?;
    has(&sent, &["--retry 5", "--connect-timeout", "-fsSL"])
}

fn sbom_export() -> Check {
    const EXPORT: &str = "automation/92-export-sbom.sh";
    let here = tree(&[EXPORT, "usr/lib/mios/log.sh", "VERSION"]);
    let bin = here.path().join("bin");
    stand_in(&bin, "syft", "#!/bin/sh\nexit 1\n");
    run(here.path().join(EXPORT)).path_first(&bin).ok()?;
    let sbom = fs::read_to_string(here.path().join("usr/share/doc/mios/sbom.json"))?;
    let sbom: serde_json::Value = serde_json::from_str(&sbom)?;
    assert_eq!(sbom["spdxVersion"], "SPDX-2.3");
    assert_eq!(sbom["SPDXID"], "SPDXRef-DOCUMENT");
    assert!(sbom["packages"].as_array().is_some_and(|p| !p.is_empty()));
    Ok(())
}

/// Runs the SBOM part of the local image build in `dir`, where one image may answer badly.
fn producers(dir: &Path, images: &[&str], broken: &str, answer: &str) -> Run {
    let build = text("usr/libexec/mios/57-mios-sys-build.sh");
    let between = |from: &str, to: &str| {
        let start = build.find(from).unwrap();
        &build[start..start + build[start..].find(to).unwrap()]
    };
    let receipt = between("_write_forge_receipt() {", "\nif [[");
    let block = between("SBOM_DIR=\"${SBOM_DIR:-", "log \"Pruning build-stage");
    write(&dir.join("native/manifest.json"), "{}");
    let digest = "1".repeat(64);
    let mut script = format!(
        "set -euo pipefail\nCONF=x\n_native_dir={dir}/native\nlog() {{ echo \"$*\"; }}\n\
         _podman_local() {{ if [[ \"$3\" == '{broken}' ]]; then {answer}; else echo sha256:{digest}; fi; }}\n\
         _forge_ref=v1.2 _forge_commit={commit} _forge_base=b _forge_builder=b _forge_patch_sha={digest}\n\
         _forge_base_digest=sha256:{digest} _forge_builder_digest=sha256:{digest}\n",
        dir = dir.display(),
        commit = "a".repeat(40),
    );
    let names = ["sunshine", "node", "native", "forge", "login_db"];
    for (name, image) in names.iter().zip(&images[4..]) {
        script += &format!("_{name}_image={image}\n");
    }
    run("bash")
        .args(["-c", &format!("{script}{receipt}\n{block}")])
        .env("SBOM_DIR", dir.join("sbom"))
}

fn local_producers() -> Check {
    let images = [
        "localhost/mios-base:latest",
        "localhost/mios-sys:latest",
        "localhost/mios-cuda:latest",
        "localhost/mios-piper:latest",
        "fix/sunshine",
        "fix/node",
        "fix/native",
        "fix/forge",
        "localhost/fix-login-db",
    ];
    let digest = format!("sha256:{}", "1".repeat(64));
    let mut before = "image\tdigest\tgroup\tsize_gb\n".to_owned();
    for (index, image) in images.iter().enumerate() {
        before += &format!("{image}\tlocal\told\t{index}.5\n");
    }
    before += "localhost/mios-sys:latest\tstale\told\t99\nlocalhost/mios-sys\tlocal\tsys\t1.0\n\
        localhost/mios-cuda\tlocal\tcuda\t1.0\nunrelated/image:tag\tkeep\textra\t9.0\n";
    let here = tempfile::tempdir()?;
    let dir = here.path();
    let tsv = dir.join("sbom/bound-images.tsv");
    let receipt = dir.join("sbom/forge-build.json");
    write(&tsv, &before);
    for image in images {
        for answer in ["return 1", "return 0", "echo sha256:bad"] {
            let why = format!("local producer image {image} has no valid SHA-256 digest");
            producers(dir, &images, image, answer).refused(&why)?;
            assert_eq!(fs::read_to_string(&tsv)?, before, "{image} {answer}");
            assert!(!receipt.exists(), "{image} {answer}");
        }
    }

    producers(dir, &images, "", ":").ok()?;
    let after = fs::read_to_string(&tsv)?;
    let rows: Vec<Vec<&str>> = after
        .lines()
        .skip(1)
        .map(|line| line.split('\t').collect())
        .collect();
    assert_eq!(rows.len(), images.len() + 3);
    for (index, image) in images.iter().enumerate() {
        let found: Vec<_> = rows.iter().filter(|row| row[0] == *image).collect();
        assert_eq!(found.len(), 1, "{image}");
        assert_eq!(
            (found[0][1], found[0][3]),
            (&*digest, &*format!("{index}.5"))
        );
    }
    for alias in ["localhost/mios-sys", "localhost/mios-cuda"] {
        assert!(rows.iter().any(|row| row[0] == alias && row[1] == digest));
    }
    has(&after, &["unrelated/image:tag\tkeep\textra\t9.0\n"])?;
    assert!(receipt.exists() && dir.join("sbom/llamacpp-native-build.json").exists());

    fs::remove_file(&tsv)?;
    producers(dir, &images, "", ":").ok()?;
    let fresh = fs::read_to_string(&tsv)?;
    assert!(
        fresh.starts_with("image\tdigest\tgroup\tsize_gb\n"),
        "{fresh}"
    );
    assert_eq!(fresh.lines().count(), images.len() + 3);
    Ok(())
}

/// The kernel argument gate, over roots in `dir`.
fn kargs_calls(calls: &mut Calls, dir: &Path) {
    const FLAGS: &str = "15-rootflags.toml";
    const DISCARD: &str = "kargs = [\"rootflags=discard=async,noatime\"]\n";
    let shipped = files(r"^usr/lib/bootc/kargs\.d/.*\.toml$");
    let valid = format!("{} files valid", shipped.len());
    let root = |calls: &Calls, with_shipped: bool, file: &str, content: &str, ssot: &str| {
        let root = dir.join(calls.0.len().to_string());
        fs::create_dir_all(&root).unwrap();
        for path in shipped.iter().filter(|_| with_shipped) {
            write(&root.join(path), text(path));
        }
        for (path, content) in [
            (format!("usr/lib/bootc/kargs.d/{file}"), content),
            (SSOT.into(), ssot),
        ] {
            if !content.is_empty() {
                write(&root.join(path), content);
            }
        }
        format!("mios_postcheck_kargs {}", root.display())
    };
    for ssot in ["", text(SSOT)] {
        calls.pass(root(calls, true, "", "", ssot), &valid);
    }
    let not_strings = "10-type.toml: kargs must be an array of strings";
    for (file, content, why) in [
        ("", "", "Kargs.d missing"),
        ("note", "x", "Kargs.d has no *.toml"),
        ("10-type.toml", "kargs = ['iommu=pt', 3]", not_strings),
        (
            "10-type.toml",
            "match-architectures = ['x86_64']",
            not_strings,
        ),
    ] {
        calls.fail(root(calls, false, file, content, ""), why);
    }
    let broken = root(calls, true, "99-broken.toml", "kargs = ['iommu=pt'\n", "");
    calls.fail(broken, "99-broken.toml");
    for fs in ["xfs", "", "btrfs"] {
        let ssot = format!("[bootc_install]\nroot_fs_type = \"{fs}\"\n");
        let ssot = if fs.is_empty() { "" } else { &ssot };
        let gate = root(calls, true, FLAGS, DISCARD, ssot);
        match fs {
            "btrfs" => calls.pass(gate, &valid),
            _ => calls.fail(
                gate,
                format!(
                    "{FLAGS}: rootflags=discard=async,noatime carries btrfs-only discard=async"
                ),
            ),
        }
    }
}

fn sbom_calls(calls: &mut Calls, dir: &Path) {
    let gate = |name: &str| format!("mios_postcheck_sbom_publish {}", dir.join(name).display());
    let publish = |name: &str| format!("PUBLISH=true {}", gate(name));
    let art = |name: &str| dir.join(name).join("usr/share/mios/artifacts/sbom");
    let fill = |name: &str| {
        write(&dir.join(name).join(SSOT), "x = 1\n");
        for (file, content) in sbom_files() {
            write(&art(name).join(file), content);
        }
    };
    fill("full");
    calls.pass(publish("full"), "verified CycloneDX (with components)");
    calls.fail(publish("none"), "canonical mios.toml missing");
    write(&dir.join("bare").join(SSOT), "x = 1\n");
    calls.fail(publish("bare"), "artifact directory missing");
    calls.pass(gate("none"), "SBOM publish gate");
    calls.pass(
        format!("PUBLISH=false {}", gate("none")),
        "SBOM publish gate",
    );
    for (file, _) in sbom_files() {
        let why = match file {
            CDX => "missing, malformed, or empty-components CycloneDX",
            SPDX => "missing or malformed SPDX",
            tsv => tsv,
        };
        // No file, none of its text, and text that says nothing.
        let hollow = if file == CDX {
            r#"{"bomFormat":"CycloneDX","components":[]}"#
        } else {
            " \n"
        };
        fill(&format!("hollow-{file}"));
        write(&art(&format!("hollow-{file}")).join(file), hollow);
        calls.fail(publish(&format!("hollow-{file}")), why);
        let (missing, empty) = (format!("no-{file}"), format!("empty-{file}"));
        fill(&missing);
        fs::remove_file(art(&missing).join(file)).unwrap();
        fill(&empty);
        write(&art(&empty).join(file), "");
        calls.fail(publish(&missing), why);
        calls.fail(publish(&empty), why);
    }
}

/// The unit gate on the units as shipped; the rules themselves are tested in mios-build.
fn unit_calls(calls: &mut Calls, dir: &Path) {
    const UNITS: &str = "usr/lib/systemd/system";
    const SYNC: &str = "usr/libexec/mios/mios-tailscale-sync";
    const SERVE: &str = "mios-finetune-serve.service";
    let timer = ["mios-tailscale-sync.timer", "mios-tailscale-sync.service"];
    // The first unit is enabled.
    let root = |name: &str, units: &[&str]| {
        let root = dir.join(name);
        for unit in units {
            let path = format!("{UNITS}/{unit}");
            write(&root.join(&path), text(&path));
        }
        let wants = root.join("etc/systemd/system/multi-user.target.wants");
        fs::create_dir_all(&wants).unwrap();
        symlink(format!("/{UNITS}/{}", units[0]), wants.join(units[0])).unwrap();
        root
    };
    let gate = |root: &Path| format!("mios_postcheck_unit_execs {}", root.display());

    let complete = root("complete", &timer);
    stand_in(&complete.join("usr/bin"), "miosd", "");
    fs::create_dir_all(complete.join("usr/libexec/mios")).unwrap();
    let target = fs::read_link(repo().join(SYNC)).unwrap();
    symlink(target, complete.join(SYNC)).unwrap();
    calls.pass(gate(&complete), "");
    let bare = root("bare", &timer);
    calls.fail(gate(&bare), format!("/{SYNC}"));
    calls.fail(gate(&bare), "mios-tailscale-sync.service ExecStart=");

    // Its Python is built by the operator, so only its condition makes it fit to ship enabled.
    calls.pass(gate(&root("guarded", &[SERVE])), "");
    let open = root("open", &[SERVE]);
    let unit = text("usr/lib/systemd/system/mios-finetune-serve.service");
    let unit = unit.replace("ConditionPathExists=", "#");
    write(&open.join(UNITS).join(SERVE), &unit);
    calls.fail(gate(&open), "/var/lib/mios/finetune/venv/bin/python");
}

fn postcheck_gates() -> Check {
    let wired = [
        "\nmios_postcheck_unit_execs /\n",
        "mios_check_repo_hygiene \"\"",
    ];
    has(text(POSTCHECK), &wired)?;
    let here = tempfile::tempdir()?;
    let mut calls = Calls::default();
    kargs_calls(&mut calls, &here.path().join("kargs"));
    sbom_calls(&mut calls, &here.path().join("sbom"));
    unit_calls(&mut calls, &here.path().join("units"));
    calls.run(&repo().join(POSTCHECK), &[])
}

/// The owner's login ships locked, whichever settings layer names the owner.
fn owner_login() -> Check {
    const HOST: &str = "etc/mios/mios.toml";
    const HASH: &str = "$6$fakehash:19800:0:99999:7:::";
    const LOCKED: &str = "!*:20799:0:99999:7:::";
    const BROKEN: &str = "not toml [[[\n";
    let owner = setting(&["identity", "username"]).as_str().unwrap();
    let other = &format!("{owner}2");
    let named = |name: &str| format!("[identity]\nusername = \"{name}\"\n");
    let (vendor, host) = (&named(owner), &named(other));
    let here = tempfile::tempdir()?;
    let root = |name: &str, vendor: &str, host: &str, shadow: &[(&str, &str)]| {
        let root = here.path().join(name);
        let row = |(name, rest): &(&str, &str)| format!("{name}:{rest}\n");
        let shadow: String = shadow.iter().map(row).collect();
        for (path, content) in [("etc/shadow", &*shadow), (SSOT, vendor), (HOST, host)] {
            if !content.is_empty() {
                write(&root.join(path), content);
            }
        }
        root.display().to_string()
    };
    let gate = |root: &str| format!("mios_postcheck_expired_password {root}");
    let says =
        |name: &str, root: &str, what: &str| format!("User '{name}' in {root}/etc/shadow {what}");
    let (locked, baked) = ("is locked", "has a baked password");
    let mut calls = Calls::default();

    let shipped = root("shipped", text(SSOT), "", &[(owner, LOCKED)]);
    calls.pass(gate(&shipped), says(owner, &shipped, locked));
    let hashes = [
        "$6$x:0:0:99999:7:::",
        HASH,
        "!$6$x:0:0:99999:7:::",
        ":0:0:99999:7:::",
    ];
    for (index, hash) in hashes.iter().enumerate() {
        let root = root(&format!("baked{index}"), vendor, "", &[(owner, hash)]);
        calls.fail(gate(&root), says(owner, &root, baked));
    }
    let bad = root(
        "host-baked",
        vendor,
        host,
        &[(owner, LOCKED), (other, HASH)],
    );
    calls.fail(gate(&bad), says(other, &bad, baked));
    let good = root(
        "host-locked",
        vendor,
        host,
        &[(owner, HASH), (other, LOCKED)],
    );
    calls.pass(gate(&good), says(other, &good, locked));
    // No fallback name: every account below is locked, and the gate still fails.
    for (name, vendor, host, why) in [
        (
            "none",
            "",
            "",
            format!("/none/{SSOT} is missing or unreadable"),
        ),
        (
            "vendor",
            BROKEN,
            "",
            format!("/vendor/{SSOT}:1: does not parse as TOML"),
        ),
        (
            "host",
            vendor,
            BROKEN,
            format!("/host/{HOST}:1: does not parse as TOML"),
        ),
        (
            "nobody",
            "[image]\n",
            "",
            "'identity.username' is missing or empty".into(),
        ),
    ] {
        let safe = [(owner, LOCKED), ("mios", LOCKED)];
        calls.fail(gate(&root(name, vendor, host, &safe)), why);
    }
    calls.run(&repo().join(POSTCHECK), &[])?;

    // The build's own input outranks the settings.
    let mut calls = Calls::default();
    calls.fail(gate(&good), says(owner, &good, baked));
    calls.run(
        &repo().join(POSTCHECK),
        &[("MIOS_IDENTITY_USERNAME", owner)],
    )
}

fn kernel_arguments() -> Check {
    const CMDLINE: &str = "usr/lib/kernel/cmdline";
    let mut from_toml = Vec::new();
    for path in files(r"^usr/lib/bootc/kargs\.d/.*\.toml$") {
        let file: toml::Table = text(path).parse()?;
        let kargs = file["kargs"].as_array().unwrap();
        from_toml.extend(kargs.iter().map(|karg| karg.as_str().unwrap().to_owned()));
    }
    let rendered = text(CMDLINE).split_whitespace().map(String::from).collect();
    for (label, kargs) in [("kargs.d", from_toml), (CMDLINE, rendered)] {
        let of = |key: &str| {
            let mut found = kargs.clone();
            found.retain(|karg| karg.starts_with(key));
            found
        };
        assert_eq!(of("lockdown="), ["lockdown=integrity"], "{label}");
        let iommu = of("iommu=");
        assert!(
            !iommu.is_empty() && iommu.iter().all(|k| *k == "iommu=pt"),
            "{label}: {iommu:?}"
        );
        for bad in ["iommu.passthrough=0", "iommu.strict=1"] {
            assert!(!kargs.iter().any(|karg| karg == bad), "{label}: {bad}");
        }
    }

    let required = setting(&["security", "kargs", "required"])
        .as_array()
        .unwrap();
    let required: Vec<_> = required.iter().map(|k| k.as_str().unwrap()).collect();
    assert!(required.contains(&"enforcing=1"));
    assert!(required.iter().any(|karg| karg.starts_with("lockdown")));
    let here = tempfile::tempdir()?;
    let verify = |cmdline: &str| {
        let file = here.path().join("cmdline");
        write(&file, cmdline);
        run("bash")
            .args(["automation/76-uki-render.sh"])
            .env("MIOS_UKI_VERIFY_ONLY", file)
            .limit(110)
    };
    let good =
        "quiet slab_nomerge module.sig_enforce=1 lockdown=integrity enforcing=1 page_poison=1\n";
    has(&verify(good).ok()?, &["module.sig_enforce=1"])?;
    verify(text(CMDLINE)).ok()?;
    for (from, to, missing) in [
        ("module.sig_enforce=1 ", "", "module.sig_enforce=1"),
        ("enforcing=1 ", "", "enforcing=1"),
        ("enforcing=1", "enforcing=0", "enforcing=1"),
        ("enforcing=1", "xenforcing=1", "enforcing=1"),
        ("lockdown=integrity ", "", "lockdown="),
    ] {
        let said = verify(&good.replace(from, to)).refused("required security kargs missing")?;
        has(&said, &[missing])?;
    }
    Ok(())
}

fn repo_hygiene() -> Check {
    let applied = [
        "lib/repo-hygiene.sh",
        "mios_purge_ephemeral_repos \"\"",
        "mios_pin_releasever \"\"",
    ];
    has(text("automation/05-repos.sh"), &applied)?;
    assert!(files(r"(?i)^(etc|usr)/.*packit[^/]*\.repo$").is_empty());
    const URL: &str = "https://download.copr.fedorainfracloud.org/results";
    const OS: &str = "usr/lib/os-release";
    let kept = [
        ("fedora.repo", "[fedora]\nmetalink=https://mirrors.fedoraproject.org/metalink".to_owned()),
        (
            "_copr:copr.fedorainfracloud.org:aleasto:waydroid.repo",
            format!("[copr:copr.fedorainfracloud.org:aleasto:waydroid]\nbaseurl={URL}/aleasto/waydroid/"),
        ),
    ];
    // Known by its name, by its section, or by its URL.
    let packit = [
        (
            "_copr:copr.fedorainfracloud.org:packit:bootc-1.repo",
            "[x]".to_owned(),
        ),
        (
            "section.repo",
            "[copr:copr.fedorainfracloud.org:packit:dnf5-99]".to_owned(),
        ),
        (
            "url.repo",
            format!("[pr]\nbaseurl={URL}/packit/systemd-7/fedora-$releasever/"),
        ),
    ];
    let here = tempfile::tempdir()?;
    // A root as the base image hands it to the build, under MiOS's own os-release.
    let root = |name: &str, planted: &[(&str, String)], pin: &str| {
        let root = here.path().join(name);
        let mios = "ID=mios\nVERSION_ID=\"0.3.0\"\nPLATFORM_ID=\"platform:f45\"\n";
        write(&root.join(OS), mios);
        for (file, content) in kept.iter().chain(planted) {
            write(&root.join("etc/yum.repos.d").join(file), content);
        }
        if !pin.is_empty() {
            write(&root.join("etc/dnf/vars/releasever"), pin);
        }
        root.display().to_string()
    };
    let gate = |root: &str| format!("mios_check_repo_hygiene {root} 45");
    let mut calls = Calls::default();
    let good = root("good", &packit, "");
    let found = format!("mios_ephemeral_repo_files {good} | wc -l");
    calls.pass(&found, "3");
    calls.pass(format!("mios_purge_ephemeral_repos {good}"), "url.repo");
    calls.pass(&found, "0");
    calls.pass(format!("ls {good}/etc/yum.repos.d | wc -l"), "2");
    calls.pass(format!("mios_pin_releasever {good} 45"), "");
    calls.pass(gate(&good), "");
    let project = "[0.3.0] is not a distribution release number";
    calls.fail(format!("mios_pin_releasever {good} 0.3.0"), project);
    for (pin, why) in [
        ("", "etc/dnf/vars/releasever is missing"),
        ("0.3.0", "holds [0.3.0], not a distribution release number"),
        ("44", "pins 44 but the base release is 45"),
    ] {
        calls.fail(gate(&root(&format!("pin{pin}"), &[], pin)), why);
    }
    for (index, one) in packit.iter().enumerate() {
        let root = root(&format!("packit{index}"), std::slice::from_ref(one), "45");
        let why = "ephemeral packit COPR repo is shipped: ";
        calls.fail(
            gate(&root),
            format!("{why}{root}/etc/yum.repos.d/{}", one.0),
        );
    }
    // Only an os-release that is still Fedora's own tells the base release.
    let base = |root: &str| format!("rpm() {{ false; }}; echo \"[$(mios_base_release {root})]\"");
    calls.pass(base(&good), "[]");
    let fedora = root("fedora", &[], "");
    write(&Path::new(&fedora).join(OS), "ID=fedora\nVERSION_ID=45\n");
    calls.pass(base(&fedora), "[45]");
    calls.run(&repo().join("automation/lib/repo-hygiene.sh"), &[])?;
    let pin = fs::read_to_string(here.path().join("good/etc/dnf/vars/releasever"))?;
    assert_eq!(pin, "45\n", "a refused pin must not overwrite the file");
    Ok(())
}

const IMAGE: &str = "docker.io/library/alpine:latest";

/// mios-registry-config with [registry] as given, and a podman that logs its arguments and ends as told.
fn registry(dir: &Path, settings: &str, podman: &str, args: &[&str]) -> Run {
    write(
        &dir.join("vendor.toml"),
        &format!("[registry]\n{settings}\n"),
    );
    let podman = format!(
        "#!/bin/sh\necho \"$@\" >> {}/log\ncase $1 in {podman}; esac\n",
        dir.display()
    );
    let podman = stand_in(dir, "podman", &podman);
    miosd("mios-registry-config")
        .args(args)
        .env("MIOS_VENDOR_TOML", dir.join("vendor.toml"))
        .env("MIOS_VENDOR_TOML_D", dir.join("none"))
        .env("MIOS_HOST_TOML", dir.join("none.toml"))
        .env("MIOS_HOST_TOML_D", dir.join("none"))
        .env("MIOS_USER_TOML", dir.join("none.toml"))
        .env("MIOS_USER_TOML_D", dir.join("none"))
        .env("MIOS_CONTAINERS_ETC", dir.join("etc"))
        .env("MIOS_PODMAN", podman)
}

fn registry_config() -> Check {
    const LIMITED: &str =
        "pull) echo 'toomanyrequests: You have reached your pull rate limit' >&2; exit 125";
    let here = tempfile::tempdir()?;
    let dir = here.path();
    let read = |path: &str| fs::read_to_string(dir.join(path)).unwrap();
    let registry =
        |settings: &str, podman: &str, args: &[&str]| registry(dir, settings, podman, args);
    let mirror = "etc/registries.conf.d/50-mios-mirror.conf";
    let retry = "etc/containers.conf.d/50-mios-pull-retry.conf";
    has(
        text("usr/lib/systemd/system-preset/90-mios.preset"),
        &["\nenable mios-registry-config.service\n"],
    )?;
    registry("", "x) :", &["check"]).ok()?;

    let one = "mirrors = [{location='docker.io', mirror='m.example.net/hub', insecure=false}]\nretries = 4";
    registry(one, "x) :", &["render"]).ok()?;
    has(&read(mirror), &["location = \"m.example.net/hub\""])?;
    has(&read(retry), &["\nretry = 4\n"])?;

    let set = "retries = 3\nretry_delay = '2s'\non_rate_limit = 'use-local'";
    let installed = |args: &[&str]| {
        registry(set, "x) :", args)
            .env(
                "MIOS_REGISTRY_MIRROR",
                "mirror-a.example.net/hub, mirror-b.example.net/hub",
            )
            .env("MIOS_REGISTRY_AUTH_FILE", "/run/mios-test/auth.json")
    };
    installed(&["render"]).ok()?;
    let mirrors = read(mirror);
    for host in [
        "docker.io",
        "mirror-a.example.net/hub",
        "mirror-b.example.net/hub",
    ] {
        has(&mirrors, &[&format!("location = \"{host}\"")])?;
    }
    lacks(&mirrors, &["auth.json"])?;
    has(&read(retry), &["retry = 3\n", "retry_delay = \"2s\"\n"])?;
    for file in [mirror, retry] {
        let mode = fs::metadata(dir.join(file))?.permissions().mode();
        assert_eq!(mode & 0o777, 0o644, "{file}");
        // Nothing but the drop-in: no temporary file is left.
        let beside = dir.join(file).parent().unwrap().read_dir()?.count();
        assert_eq!(beside, 1, "{file}");
    }
    installed(&["pull", IMAGE]).ok()?;
    has(
        &read("log"),
        &["--retry 3 --retry-delay 2s --authfile /run/mios-test/auth.json"],
    )?;
    registry("auth_file = '/run/user/0/auth.json'", "x) :", &["render"]).ok()?;

    // $MIOS_TOML_GET is asked instead of the settings files; an empty answer means the default.
    let getter = format!(
        "#!/bin/sh\necho \"$@\" >> {}/asked\ncase $2 in\n\
         mirrors) echo '  [{{\"location\":\"docker.io\",\"mirror\":\"got.example.net/hub\"}}]  ';;\n\
         retry_delay) echo ' 7s ';;\n*) echo;;\nesac\n",
        dir.display()
    );
    let getter = stand_in(dir, "toml-get", &getter);
    let other = "mirrors = [{location='docker.io', mirror='file.example.net/hub'}]\nretries = 9";
    registry(other, "x) :", &["render"])
        .env("MIOS_TOML_GET", format!("sh {}", getter.display()))
        .ok()?;
    has(&read(mirror), &["location = \"got.example.net/hub\""])?;
    lacks(&read(mirror), &["file.example.net"])?;
    has(&read(retry), &["retry = 3\n", "retry_delay = \"7s\"\n"])?;
    has(
        &read("asked"),
        &["registry mirrors []\n", "registry retries 3\n"],
    )?;
    // The repo's own reader answers in a form the tool understands.
    let reader = repo().join("usr/libexec/mios/mios-toml-get");
    registry(one, "x) :", &["render"])
        .env("MIOS_TOML_GET", format!("python3 -IB {}", reader.display()))
        .ok()?;
    has(&read(mirror), &["location = \"m.example.net/hub\""])?;
    has(&read(retry), &["\nretry = 4\n"])?;

    // A rate limit: with a local copy the default policy goes on, without one it is exit 75.
    let have = format!("image) exit 0;; {LIMITED}");
    let lack = format!("image) exit 1;; {LIMITED}");
    for (settings, podman, code, said) in [
        ("retries = 2", &have, 0, "using local copy"),
        ("retries = 2", &lack, 75, "RATE-LIMITED"),
        ("on_rate_limit = 'fail'", &have, 75, "policy=fail"),
    ] {
        let done = registry(settings, podman, &["pull", IMAGE]).done()?;
        assert_eq!(done.code, code, "{settings}: {done:?}");
        has(&done.err, &[said])?;
    }
    has(&read("log"), &["--retry 2 "])?;

    for (args, settings, why) in [
        (&["render"][..], "retries = 99", "bounded"),
        (&["pull", IMAGE], "retries = 99", "bounded"),
        (&["pull", IMAGE], "retries = -1", "bounded"),
        (&["render"], "auth_file = 'relative/auth.json'", "auth_file"),
        (
            &["pull", IMAGE],
            "on_rate_limit = 'ignore-forever'",
            "on_rate_limit",
        ),
        (&["pull", IMAGE], "retry_delay = 'forever'", "retry_delay"),
    ] {
        let refused = registry(settings, "x) :", args).refused(why);
        refused.map_err(|e| format!("{settings}: {e}"))?;
    }
    for (name, value, why) in [
        (
            "MIOS_REGISTRY_MIRROR",
            "user:secret@m.example.net/hub",
            "credentials",
        ),
        (
            "MIOS_REGISTRY_AUTH_FILE",
            "/etc/../root/auth.json",
            "auth_file",
        ),
    ] {
        registry("", "x) :", &["render"])
            .env(name, value)
            .refused(why)?;
    }
    Ok(())
}

/// A loopback registry: /limited always answers 429, /soon twice and then 200, the rest 200. Logs each path.
fn flaky_registry() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut part = [0; 1024];
            while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                match stream.read(&mut part) {
                    Ok(size) if size > 0 => request.extend(&part[..size]),
                    _ => break,
                }
            }
            let request = String::from_utf8_lossy(&request);
            let path = request.split(' ').nth(1).unwrap_or("").to_owned();
            let mut log = log.lock().unwrap();
            log.push(path.clone());
            let times = log.iter().filter(|p| **p == path).count();
            let status = match path.as_str() {
                "/limited" => "429 Limited\r\nRetry-After: 0",
                "/soon" if times < 3 => "429 Limited\r\nRetry-After: 1",
                _ => "200 OK",
            };
            let reply =
                format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
            stream.write_all(reply.as_bytes()).ok();
        }
    });
    (base, seen)
}

fn registry_probe() -> Check {
    if !installed("curl") {
        return skip("no curl");
    }
    let here = tempfile::tempdir()?;
    let (base, seen) = flaky_registry();
    let url = |path: &str| format!("{base}{path}");
    // The minute between tries would show if Retry-After were ignored.
    let probe = |retries: usize, urls: &[&str]| {
        let settings = format!("retries = {retries}\nretry_delay = '60s'");
        let args = [&["probe"], urls].concat();
        registry(here.path(), &settings, "x) :", &args).limit(40)
    };
    let start = Instant::now();
    let said = probe(2, &[&url("/soon")]).ok()?;
    has(&said, &[&format!("probe OK {base}/soon (attempts=3)")])?;
    assert!(start.elapsed() >= Duration::from_secs(2), "did not wait");
    let said = probe(2, &[&url("/limited"), &url("/mirror")]).ok()?;
    has(&said, &[&format!("probe OK {base}/mirror (attempts=4)")])?;
    let count = |path: &str| seen.lock().unwrap().iter().filter(|p| *p == path).count();
    assert_eq!((count("/limited"), count("/mirror")), (3, 1));
    for retries in [1, 2] {
        seen.lock().unwrap().clear();
        let done = probe(retries, &[&url("/limited")]).done()?;
        assert_eq!(
            (done.code, count("/limited")),
            (75, retries + 1),
            "{done:?}"
        );
        has(&done.err, &["RATE-LIMITED"])?;
    }
    Ok(())
}

fn bake_group_mirror() -> Check {
    let here = tempfile::tempdir()?;
    let dir = here.path();
    write(&dir.join("plan.d/01-test.list"), "");
    let bake = |mirror: &str| {
        run("bash")
            .args(["usr/libexec/mios/mios-bake-group", "test"])
            .env("STORE", dir.join("store"))
            .env("SCRATCH", dir.join("scratch"))
            .env("MIOS_PLAN_DIR", dir.join("plan.d"))
            .env("MIOS_BAKE_BOUND_IMAGES", "1")
            .env("MIOS_REGISTRY_MIRROR", mirror)
    };
    bake("mirror.example.net/hub").ok()?;
    let conf = fs::read_to_string(dir.join("scratch/registries.conf"))?;
    let at = |host: &str| conf.find(&format!("location = \"{host}\"")).unwrap();
    assert!(at("mirror.example.net/hub") < at("mirror.gcr.io"), "{conf}");
    let done = bake("user:secret@mirror.example.net/hub").done()?;
    assert_eq!(done.code, 2, "{done:?}");
    has(&done.err, &["must not embed credentials"])
}

fn module_signatures() -> Check {
    let script = text("automation/68-bake-kvmfr.sh");
    let start = script.find("mios_verify_module_signatures() {").unwrap();
    let end = start + script[start..].find("\n}\n").unwrap() + 3;
    let sign = script.find("mios_sign_modules \"$KVER\"").unwrap();
    let verify = script.find("mios_verify_module_signatures \"/usr").unwrap();
    assert!(sign < verify, "the check must follow the signing");
    has(&script[verify..], &["|| exit 1"])?;
    let enforce = setting(&["security", "secureboot", "enforce_module_signing"]);
    assert_eq!(enforce.as_bool(), Some(false));

    let here = tempfile::tempdir()?;
    let library = here.path().join("verify.sh");
    let log = "mios_warn() { echo \"WARN $*\"; }\nmios_log() { echo \"$*\"; }\n";
    write(&library, &format!("{log}{}", &script[start..end]));
    let module = format!("\x7fELF{}", "0".repeat(64));
    let signed = format!("{module}~Module signature appended~\n");
    write(&here.path().join("signed/kvmfr/a.ko"), &signed);
    write(&here.path().join("mixed/kvmfr/a.ko"), &signed);
    write(&here.path().join("mixed/kvmfr/kvmfr.ko"), &module);
    let verify = |tree: &str| {
        let tree = here.path().join(tree);
        format!("mios_verify_module_signatures {}", tree.display())
    };
    let unsigned = "UNSIGNED out-of-tree module: ";
    let mut calls = Calls::default();
    calls.pass(verify("signed") + " true", "1/1 signed");
    calls.fail(verify("mixed") + " true", unsigned);
    calls.pass(verify("mixed") + " false", unsigned);
    calls.run(&library, &[])
}

/// Two builds of one commit are compared path by path, with the shipped list of paths that may differ.
fn rebuild_compare() -> Check {
    let trigger = setting(&["repro_gate", "trigger"]).as_array().unwrap();
    let on = |name: &str| trigger.iter().any(|one| one.as_str() == Some(name));
    assert!(on("schedule") && !on("push"));
    let here = tempfile::tempdir()?;
    let first = here.path().join("first");
    for (path, content) in [
        ("usr/bin/a", "x"),
        ("usr/bin/z", "y"),
        ("var/log/b.log", "1"),
    ] {
        write(&first.join(path), content);
    }
    symlink("a", first.join("usr/bin/l"))?;
    let copy = |name: &str| {
        let second = here.path().join(name);
        run("cp").args(["-a"]).args([&first, &second]).ok().unwrap();
        write(&second.join("var/log/b.log"), "2");
        second
    };
    let compare = |second: &Path| {
        native("mios-gate")
            .args([Path::new("mios-repro-compare.py"), &first, second])
            .args(["--toml", SSOT])
    };
    has(&compare(&copy("same")).ok()?, &["identical"])?;

    let added = copy("added");
    write(&added.join("usr/bin/stamp"), "now");
    compare(&added).refused("/usr/bin/stamp (only in second build)")?;
    let changed = copy("changed");
    for name in ["usr/bin/a", "usr/bin/z"] {
        write(&changed.join(name), "changed");
    }
    let said = compare(&changed).refused("/usr/bin/a (differs in content")?;
    lacks(&said, &["/usr/bin/z"])?;
    let touched = copy("touched");
    fs::File::options()
        .write(true)
        .open(touched.join("usr/bin/a"))?
        .set_modified(SystemTime::UNIX_EPOCH)?;
    compare(&touched).refused("/usr/bin/a (differs in mtime)")?;
    assert_eq!(compare(Path::new("/nonexistent-x")).done()?.code, 2);
    Ok(())
}

fn artifacts_are_verified() -> Check {
    let formats = setting(&["deploy", "formats"]).as_table().unwrap();
    let mut written = Vec::new();
    for (name, format) in formats {
        let medium = format.get("medium").and_then(|m| m.as_str());
        if medium.is_some_and(|m| m != "container registry") {
            let globs = format.get("artifacts").and_then(|a| a.as_array());
            assert!(
                globs.is_some_and(|g| !g.is_empty()),
                "{name} has no artifact glob"
            );
            written.push(name.as_str());
        }
    }
    assert!(!written.is_empty());
    let floor = setting(&["deploy", "verify", "min_bytes"]).as_integer();
    assert!(floor.is_some_and(|bytes| bytes > 0));
    let empty = tempfile::tempdir()?;
    let said = native("mios-gate")
        .args(["verify-images.py", "--root", ".", "--output-dir"])
        .args([empty.path()])
        .refused("nothing was verified")?;
    has(&said, &written)
}

/// The disk recipes go through the credential guard of `miosd artifact-build`.
fn disk_recipes() -> Check {
    let just = text("Justfile");
    for name in ["iso", "qcow2", "vhdx"] {
        let (_, rest) = just
            .split_once(&format!("\n{name}:"))
            .ok_or(format!("no recipe {name}"))?;
        let body: Vec<&str> = rest
            .lines()
            .skip(1)
            .take_while(|line| line.is_empty() || line.starts_with([' ', '\t']))
            .collect();
        let body = body.join("\n");
        has(&body, &[&format!("artifact-build {name} ")])?;
        lacks(&body, &["config/artifacts/"])?;
    }
    lacks(just, &["MIOS_USER_PASSWORD_HASH:-}|g"])?;
    assert!(!just
        .lines()
        .any(|line| line.contains("sed ") && line.contains("REPLACE")));
    Ok(())
}

fn publish_order() -> Check {
    let workflow = text(".github/workflows/mios-ci.yml");
    for image in ["image", "core image"] {
        let at = |name: String| workflow.find(&name).ok_or(format!("no step {name}"));
        let gate = at(format!(
            "- name: Verify SBOM artifacts before publishing the {image}\n"
        ))?;
        let push = at(format!("- name: Push the {image}\n"))?;
        assert!(gate < push, "{image}");
        let step = workflow[gate + 1..].split("- name: ").next().unwrap();
        has(
            step,
            &[
                "if: env.PUBLISH == 'true' && github.event_name != 'pull_request'",
                "PUBLISH=true bash -c",
                "mios_postcheck_sbom_publish",
            ],
        )?;
    }
    Ok(())
}

const SUPPLY_CHAIN: &[Case] = &[
    (
        "the SBOM assert mode wants every file, and a bake does not",
        sbom_assert_mode,
    ),
    (
        "a failed SBOM scan never stops a bake",
        sbom_bake_degrades_open,
    ),
    ("build downloads are retried", downloads_retry),
    ("the SBOM export writes SPDX without syft", sbom_export),
    (
        "locally built images enter the SBOM with checked digests",
        local_producers,
    ),
    (
        "postcheck gates kernel arguments, SBOMs and unit programs",
        postcheck_gates,
    ),
    ("postcheck wants the owner's login locked", owner_login),
    (
        "the kernel command line carries the security arguments",
        kernel_arguments,
    ),
    (
        "no short-lived package repo ships, and the release is pinned",
        repo_hygiene,
    ),
    ("registry mirrors, retries and rate limits", registry_config),
    (
        "a registry probe honours Retry-After and fails over",
        registry_probe,
    ),
    (
        "the bake uses the mirror first and refuses credentials in it",
        bake_group_mirror,
    ),
    (
        "unsigned kernel modules are found, and stop the bake when told",
        module_signatures,
    ),
    (
        "a rebuild that differs names the first path",
        rebuild_compare,
    ),
    ("an empty build tree is not a pass", artifacts_are_verified),
    (
        "disk images are built behind the credential guard",
        disk_recipes,
    ),
    (
        "an image is pushed only after its SBOM check",
        publish_order,
    ),
];

#[test]
fn supply_chain() {
    table(SUPPLY_CHAIN);
}
