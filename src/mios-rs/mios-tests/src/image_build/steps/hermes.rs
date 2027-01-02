// AI-hint: Tests of what the scripts do for the Hermes agent and the package list.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step/hermes.rs, src/mios-rs/mios-tests/src/support.rs, automation/72-hermes-agent.sh, automation/90-generate-sbom.sh
use crate::support::*;
use serde_json::{json, Value};
use std::{fs, path::Path};

pub const CASES: &[Case] = &[
    (
        "npm runs only in the named dev container or an image bake",
        npm_needs_the_builder,
    ),
    (
        "the dashboard folder and archive come from the settings",
        dashboard_settings,
    ),
    (
        "a dashboard page must load its own compiled scripts",
        dashboard_page,
    ),
    (
        "a prebuilt dashboard must match its digest, members, receipt and backend",
        dashboard_archive,
    ),
    (
        "the publish gate refuses a missing or empty package list",
        publish_gate,
    ),
    ("the python lock holds exact pins only", python_lock),
];
const PHASE: &str = "automation/72-hermes-agent.sh";
const INSTALL: &str = "_install_hermes_dashboard_dist";
const PREBUILT: &str = "_install_prebuilt_hermes_dashboard_dist";
const PAGE: &str = r#"<script src="/assets/a.js"></script>"#;
const RECEIPT: &str = "mios-dashboard-artifact.json";

/// One function of the agent phase.
fn function(name: &str) -> &'static str {
    let whole = text(PHASE);
    let start = whole.find(&format!("\n{name}() {{")).unwrap();
    let end = whole[start..].find("\n}\n").unwrap();
    &whole[start..start + end + 3]
}

/// Runs shell with the two programs of this checkout in the places the build has them.
fn shell(dir: &Path, script: &str) -> Run {
    let lib = repo().join("tools/lib").display().to_string();
    let bin = dir.join("bin");
    // The launcher must find the built miosd, not this stand-in.
    let built = std::env::var("MIOS_MIOSD_BIN").unwrap_or_default();
    let miosd =
        format!("#!/bin/sh\nshift\nMIOS_MIOSD_BIN='{built}' exec bash '{lib}/miosd.sh' \"$@\"\n");
    let getter = format!("#!/bin/sh\nexec bash '{lib}/native.sh' mios-toml-get \"$@\"\n");
    let around = "set -euo pipefail\nmios_err() { echo \"$*\" >&2; }\n";
    run("bash")
        .args(["-c", &format!("{around}{script}")])
        .env("MIOS_MIOSD_BIN", stand_in(&bin, "miosd", &miosd))
        .env("MIOS_TOML_GET", stand_in(&bin, "getter", &getter))
}

fn npm_needs_the_builder() -> Check {
    let name = "_guard_hermes_dashboard_build";
    for (engine, host, good) in [
        ("podman-6", "podman-MiOS-DEV", true),
        ("podman-6", "podman-MiOS-DEV-2", true),
        ("buildah-1", "mios-working-container", true),
        ("podman-6", "mios-working-container", false),
        ("buildah-1", "podman-MiOS-DEV", false),
        ("podman-6", "podman-MiOS-DEV2", false),
        ("podman-6", "podman-MiOS-DEV-../x", false),
        ("", "", false),
    ] {
        let dir = tempfile::tempdir()?;
        let marker = dir.path().join("marker");
        if !engine.is_empty() {
            write(
                &marker,
                &format!("engine=\"{engine}\"\nname=\"{host}\"\nid=\"1\"\n"),
            );
        }
        let guard = function(name).replace("/run/.containerenv", &marker.display().to_string());
        let guard = shell(dir.path(), &format!("{guard}{name}"));
        if good {
            guard.ok()?;
        } else {
            guard.refused("refusing live npm")?;
        }
    }
    Ok(())
}

fn dashboard_settings() -> Check {
    let shipped = text("usr/share/mios/mios.toml");
    let unit = |set: &str| format!("[units.\"hermes-dashboard.service\".Service]\n{set}\n");
    let ai = |path: &str, sha: &str| {
        format!("[ai]\nhermes_dashboard_artifact = \"{path}\"\nhermes_dashboard_artifact_sha256 = \"{sha}\"\n")
    };
    let sha = "a".repeat(64);
    let stubs = "_BUILD_SPA() { echo \"builds, no $artifact\"; }; VENV_ROOT=/v\n";
    let one = "must declare one absolute HERMES_WEB_DIST";
    let both = "requires its SSOT prebuilt artifact path and SHA256";
    let (root, prepare) = ("_hermes_dashboard_dist_root", "_PREPARE_SPA");
    for (name, settings, good, says) in [
        (
            root,
            shipped.into(),
            true,
            "/usr/share/mios/hermes-agent/web_dist\n",
        ),
        (
            root,
            unit("Environment = [\"A=1\", \"HERMES_WEB_DIST=/a b\"]"),
            true,
            "/a b\n",
        ),
        (root, unit("Environment = \"A=1\""), false, one),
        (
            root,
            unit("Environment = \"HERMES_WEB_DIST=x\""),
            false,
            one,
        ),
        (
            root,
            unit("Environment = \"HERMES_WEB_DIST=/\""),
            false,
            one,
        ),
        (
            root,
            unit("Environment = [\"HERMES_WEB_DIST=/a\", \"HERMES_WEB_DIST=/b\"]"),
            false,
            one,
        ),
        (root, "[units]\n".into(), false, "no [Service]"),
        (prepare, ai("/none", &sha), true, "builds, no /none\n"),
        (prepare, ai("none", &sha), false, both),
        (prepare, ai("/none", "aa"), false, both),
        (prepare, "[ai]\n".into(), false, both),
        (prepare, "[ai\n".into(), false, "cannot parse"),
    ] {
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("usr/share/mios/mios.toml"), &settings);
        let script = format!("{}{stubs}{name}", function(name));
        let read = shell(dir.path(), &script).env("STAGE_ROOT", dir.path());
        if good {
            assert_eq!(read.ok()?, says);
        } else {
            read.refused(says)?;
        }
    }
    Ok(())
}

/// A backend in `source`, a built page in `built`, and an older dashboard in `web`.
fn dashboard(dir: &Path, page: &str) {
    for (path, content) in [
        ("source/hermes_cli/main.py", "1"),
        ("source/hermes_cli/web_server.py", "2"),
        ("source/web/package.json", "{}"),
        ("source/package-lock.json", "{}"),
        ("built/index.html", page),
        ("built/assets/a.js", "code"),
        ("built/assets/empty.js", ""),
        ("web/old", "old"),
    ] {
        write(&dir.join(path), content);
    }
}

fn dashboard_page() -> Check {
    let with = |more: &str| format!("{PAGE}{more}");
    let outside = "external or escaping asset";
    for (page, why) in [
        (with("<link href='assets/a.js?v=1#x'>"), None),
        (with("<style><link href='/no.css'></style>"), None),
        (String::new(), Some("no nonempty index.html")),
        (format!("<!-- {PAGE} -->"), Some("no compiled script")),
        (
            "<script src='/index.html'></script>".into(),
            Some("no compiled assets/*.js"),
        ),
        (with("<link href='/no.css'>"), Some("incomplete: /no.css")),
        (with("<script src='/assets/empty.js'>"), Some("incomplete")),
        (with("<link href='//x.test/a.css'>"), Some(outside)),
        (with("<link href='https://x.test/a.css'>"), Some(outside)),
        (
            with("<link href='/assets/../../source/web/package.json'>"),
            Some(outside),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        dashboard(dir.path(), &page);
        let script = format!("{}{INSTALL} source built \"$PWD/web\"", function(INSTALL));
        let install = shell(dir.path(), &script).dir(dir.path());
        if let Some(why) = why {
            install.refused(why).map_err(|e| format!("{page}: {e}"))?;
            assert!(dir.path().join("web/old").exists(), "{page}");
        } else {
            has(&install.ok()?, &["installed: 3 files, "])?;
            assert!(!dir.path().join("web/old").exists());
            let receipt = fs::read_to_string(dir.path().join("web").join(RECEIPT))?;
            let receipt: Value = serde_json::from_str(&receipt)?;
            assert_eq!(receipt["assets"]["assets/a.js"]["bytes"], 4);
        }
        let left = fs::read_dir(dir.path())?.count();
        assert_eq!(left, 4, "bin, source, built and web only");
    }
    Ok(())
}

fn dashboard_archive() -> Check {
    // Each change is made to an unpacked good dashboard, which `pack` then archives.
    let pack = "tar -czf ../web.tgz *";
    for (change, pack, sha, why) in [
        ("", pack, "", None),
        ("", "tar -cJf ../web.tgz .", "", None),
        ("", pack, "0", Some("digest differs")),
        ("ln -s a.js assets/l", pack, "", Some("unsafe member")),
        ("ln assets/a.js assets/l", pack, "", Some("unsafe member")),
        ("mkfifo f", pack, "", Some("unsafe member")),
        (
            "",
            "tar -czf ../web.tgz * --transform s,^index,../index,",
            "",
            Some("unsafe member"),
        ),
        (
            "",
            "tar -czPf ../web.tgz \"$PWD\"",
            "",
            Some("unsafe member"),
        ),
        (
            "",
            "tar -czf ../web.tgz * index.html --hard-dereference",
            "",
            Some("unsafe member"),
        ),
        ("truncate -s 33M big", pack, "", Some("bounded artifact")),
        ("touch new", pack, "", Some("inventory differs")),
        (
            "echo >>assets/a.js",
            pack,
            "",
            Some("asset differs from its receipt"),
        ),
        (
            "echo >>../source/package-lock.json",
            pack,
            "",
            Some("does not match the installed backend"),
        ),
        (
            "echo {} >mios-dashboard-artifact.json",
            pack,
            "",
            Some("no complete paired-source receipt"),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        dashboard(dir.path(), PAGE);
        let script = format!(
            "{}{}{INSTALL} source built \"$PWD/web\"\ncd web; {change}\n{pack}\ncd ..; touch web/old\n\
             sha={sha}$(sha256sum web.tgz | cut -d' ' -f1); {PREBUILT} source web.tgz \"$sha\" \"$PWD/web\"",
            function(INSTALL),
            function(PREBUILT)
        );
        let install = shell(dir.path(), &script)
            .dir(dir.path())
            .env("TMPDIR", dir.path().join("bin"));
        let old = dir.path().join("web/old");
        if let Some(why) = why {
            let refused = install.refused(why);
            refused.map_err(|e| format!("{change}; {pack}: {e}"))?;
            assert!(old.exists(), "{change}; {pack}");
        } else {
            install.ok()?;
            assert!(!old.exists() && dir.path().join("web/assets/a.js").exists());
        }
        let left = fs::read_dir(dir.path().join("bin"))?.count();
        assert_eq!(left, 2, "the unpacked copy is gone: {change}; {pack}");
    }
    Ok(())
}

/// What the package list phase needs of the source: without common.sh, which resolves every setting first.
const LISTS: &[&str] = &[
    "automation/90-generate-sbom.sh",
    "automation/lib/packages.sh",
    "usr/lib/mios/log.sh",
];

/// Runs the package list phase in the copied tree `dir`, with these [sbom] settings.
fn package_list(dir: &Path, mode: &str, settings: &str) -> Run {
    write(&dir.join("mios.toml"), settings);
    shell(dir, "bash automation/90-generate-sbom.sh")
        .dir(dir)
        .env("MIOS_SHARE_DIR", dir)
        .env("MIOS_TOML", dir.join("mios.toml"))
        .env("MIOS_VERSION_OVERRIDE", "9.9")
        .env("MIOS_SBOM_PY_FREEZE_FILE", dir.join("freeze"))
        .env(mode, "1")
}

fn publish_gate() -> Check {
    let shipped = text("usr/share/mios/mios.toml");
    let own = "[sbom.publish_gate]\ntsvs = [\"own.tsv\"]\n";
    let blank = "[sbom.publish_gate]\ntsvs = [\"binaries.tsv\", \"\"]\n";
    let (cdx, newer) = ("mios-sbom-1.cyclonedx.json", "mios-sbom-2.cyclonedx.json");
    let empty = r#"{"bomFormat":"CycloneDX","components":[]}"#;
    let other = r#"{"bomFormat":"SPDX","components":[{}]}"#;
    for (settings, file, content, why) in [
        (shipped, "", "", None),
        ("", "", "", None),
        (own, "own.tsv", "a", None),
        (own, "", "", Some("missing or empty own.tsv")),
        ("[sbom\n", "", "", Some("cannot parse")),
        (blank, "", "", Some("missing or empty")),
        ("[[sbom.publish_gate]]\n", "", "", Some("not a table")),
        ("sbom = 1\n", "", "", Some("not a table")),
        (shipped, cdx, "{", Some("SBOM unreadable")),
        (shipped, cdx, empty, Some("has no components")),
        (shipped, cdx, other, Some("has no components")),
        (shipped, newer, empty, Some("has no components")),
        (
            shipped,
            "mios-sbom-1.spdx.txt",
            "x",
            Some("SPDX SBOM empty"),
        ),
        (shipped, "models.tsv", " \n", Some("empty models.tsv")),
    ] {
        let dir = tree(LISTS);
        let good = r#"{"bomFormat":"CycloneDX","components":[{"name":"x"}]}"#;
        for (name, content) in [
            (cdx, good),
            ("mios-sbom-1.spdx.txt", "SPDXVersion: SPDX-2.3\n"),
            ("binaries.tsv", "a\n"),
            ("bound-images.tsv", "a\n"),
            ("models.tsv", "a\n"),
            (file, content),
        ] {
            if !name.is_empty() {
                write(&dir.path().join("artifacts/sbom").join(name), content);
            }
        }
        let gate = package_list(dir.path(), "MIOS_SBOM_ASSERT", settings);
        match why {
            Some(why) => drop(gate.refused(why)?),
            None => has(&gate.ok()?, &["SBOM publish gate: ok"])?,
        }
    }
    Ok(())
}

fn python_lock() -> Check {
    let named = "[sbom.python]\nlock_name = \"own.lock\"\n";
    let pins = "b==1\nA_x==2\r\nno==3 ; x\n-e git\nb==1\nold>=1\n";
    for (settings, freeze, lock) in [
        ("", pins, Some("constraints.lock")),
        (named, pins, Some("own.lock")),
        ("", "old>=1\n", None),
        ("[sbom\n", pins, None),
    ] {
        let dir = tree(LISTS);
        write(&dir.path().join("freeze"), freeze);
        let done = package_list(dir.path(), "MIOS_SBOM_PY_ONLY", settings).done()?;
        assert_eq!(done.code, 0, "the bake goes on: {}", done.err);
        let out = dir.path().join("artifacts/sbom");
        let Some(lock) = lock else {
            has(&(done.out + &done.err), &["lock generation failed"])?;
            assert_eq!(fs::read_dir(out)?.count(), 0);
            continue;
        };
        let lock = fs::read_to_string(out.join(lock))?;
        assert!(
            lock.starts_with('#') && lock.ends_with(".\nA_x==2\nb==1\n"),
            "{lock}"
        );
        let list = fs::read_to_string(out.join("python-components.cyclonedx.json"))?;
        let list: Value = serde_json::from_str(&list)?;
        let first =
            json!({"type": "library", "name": "A_x", "version": "2", "purl": "pkg:pypi/a-x@2"});
        assert_eq!(list["components"][0], first);
        assert_eq!(list["metadata"]["component"]["version"], "9.9");
        let digest = list["metadata"]["properties"][0]["value"].as_str().unwrap();
        has(&done.out, &["python lock: 2 pins, sha256 ", digest])?;
    }
    Ok(())
}
