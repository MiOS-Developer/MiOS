// AI-hint: Tests of what the scripts do for the devcontainer and cloud shell scripts.
// AI-related: .devcontainer/boot-mios-systems.sh, .devcontainer/setup-devcontainer.sh, .devcontainer/cloud-shell/bootstrap.sh, .devcontainer/cloud-shell/inplace-debian/install.sh, .devcontainer/codespaces/native-terminal.sh, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::path::Path;

const BOOT: &str = ".devcontainer/boot-mios-systems.sh";
const DEBIAN: &str = ".devcontainer/cloud-shell/inplace-debian";

/// The script from `from` up to and including the next `to`.
fn part(path: &str, from: &str, to: &str) -> &'static str {
    let script = text(path);
    let first = script.find(from).unwrap_or_else(|| panic!("no {from}"));
    let last = script[first..]
        .find(to)
        .unwrap_or_else(|| panic!("no {to}"));
    &script[first..first + last + to.len()]
}

/// Runs stand-in functions and then a part of a script in `dir`, as the script itself runs; $NATIVE is this checkout's launcher.
fn shell(dir: &Path, stand_ins: &str, script: &str) -> Run {
    run("bash")
        .args(["-euo", "pipefail", "-c", &format!("{stand_ins}\n{script}")])
        .env("NATIVE", repo().join("tools/lib/native.sh"))
        .dir(dir)
}

pub const CASES: &[Case] = &[
    ("the core build installs the programs cargo reports", || {
        const STAND_INS: &str = r#"
            mkdir -p src/mios-rs tools/native built; touch src/mios-rs/Cargo.toml
            for name in miosd mios-gen other; do echo "$name" >built/$name; done
            sudo() { "$@"; }
            cargo() { [[ $PWD != */tools/native ]] || cat "$T/report"; }
            miosd() { :; }
            export TMPDIR=$T/built"#;
        let core = part(BOOT, "mios_core() {", "\n}\n")
            .replace("/workspaces/MiOS", "$T")
            .replace("/opt/mios/bin", "$T/installed")
            .replace("/usr/local/bin/miosd", "$T/linked");
        let line = |name: &str, kind: &str, file: &str| {
            format!("{{\"reason\":\"compiler-artifact\",\"target\":{{\"name\":\"{name}\",\"kind\":[\"{kind}\"]}},\"executable\":{file}}}\n")
        };
        let attempt = |report: &str| {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().to_str().unwrap();
            write(&dir.path().join("report"), &report.replace("$T", at));
            let script = format!("{core}\nmios_core >/dev/null; ls installed; cat linked");
            let done = shell(dir.path(), STAND_INS, &script).env("T", at).done();
            let left = std::fs::read_dir(dir.path().join("built")).unwrap().count();
            assert_eq!(left, 3, "the report is removed");
            done
        };
        let daemon = line("miosd", "bin", "\"$T/built/miosd\"");
        let others = line("other", "bin", "\"$T/built/other\"")
            + &line("mios-lib", "lib", "\"$T/built/other\"")
            + &line("mios-none", "bin", "null")
            + "{\"reason\":\"build-finished\",\"success\":true}\n";
        let full = daemon.clone() + &others + &line("mios-gen", "bin", "\"$T/built/mios-gen\"");
        let good = attempt(&full)?;
        assert_eq!(
            (good.code, &*good.out),
            (0, "mios-gen\nmiosd\nmiosd\n"),
            "{}",
            good.err
        );
        for (report, why) in [
            (
                daemon + &others,
                "did not report the required miosd and mios-gen",
            ),
            (
                String::new(),
                "did not report the required miosd and mios-gen",
            ),
            (full + "warning: not JSON\n", "jq: error"),
        ] {
            let bad = attempt(&report)?;
            assert_eq!((bad.code, &*bad.out), (1, ""));
            has(&bad.err, &[why])?;
        }
        Ok(())
    }),
    (
        "the Blade is the first online peer in the tailnet's range",
        || {
            let connect = part(BOOT, "connect_remote_agy_blade() {", "\n}\n")
                .replace("/usr/libexec", "/nonexistent");
            let script = format!("{connect}\nconnect_remote_agy_blade \"$PWD\"; cat .local/state/mios/*.env 2>/dev/null || echo none");
            let peer =
                |online: bool, ips: &str| format!("{{\"Online\":{online},\"TailscaleIPs\":{ips}}}");
            let two = format!(
                "{{\"Peer\":{{\"z\":{},\"b\":{},\"a\":{}}}}}",
                peer(false, "[\"100.70.0.1\"]"),
                peer(
                    true,
                    "[null,\"fd7a::1\",\"127.0.0.1\",\"100.63.0.1\",\"100.127.0.9\"]"
                ),
                peer(true, "[\"100.64.0.2\"]")
            );
            let lan = format!(
                "{{\"Peer\":{{\"a\":{}}}}}",
                peer(true, "[\"192.168.1.2\",\"169.254.169.254\"]")
            );
            let session = "export MIOS_BLADE_HOST=100.127.0.9\nexport MIOS_BLADE_MCP_URL=http://100.127.0.9:1/mcp\nexport MIOS_BLADE_AI_ENDPOINT=http://100.127.0.9:2/v1\n";
            for (status, exit, want) in [
                (&*two, "0", session),
                (&two, "1", "none\n"),
                (&lan, "0", "none\n"),
                ("{\"Peer\":null}", "0", "none\n"),
                ("not JSON", "0", "none\n"),
            ] {
                let dir = tempfile::tempdir()?;
                let program = "mkdir bin; printf '#!/bin/sh\\n[ \"$*\" = \"status --json\" ] && echo \"$PEERS\" && exit $EXIT' >bin/tailscale; chmod +x bin/tailscale; PATH=$PWD/bin:$PATH HOME=$PWD";
                let seen = shell(dir.path(), program, &script)
                    .env("PEERS", status)
                    .env("EXIT", exit);
                assert_eq!(
                    seen.env("MIOS_PORTS_MCP", "1")
                        .env("MIOS_PORTS_AGENT_PIPE", "2")
                        .ok()?,
                    want,
                    "{status}"
                );
            }
            Ok(())
        },
    ),
    (
        "without the workspace verb every listed repository is cloned",
        || {
            let clone = part(
                ".devcontainer/setup-devcontainer.sh",
                "    while IFS=$'\\t' read -r repo ref",
                ")[]')",
            );
            let stand_ins = r#"
            repo_root=$ROOT WORKSPACE_DIR=$PWD TOML_GET=getter; mkdir -p here/.git
            python3() { shift; "$NATIVE" mios-toml-get "$@"; }
            git() { echo "git $*"; }"#;
            let dir = tempfile::tempdir()?;
            let toml = dir.path().join("usr/share/mios/mios.toml");
            for (repos, want) in [
                (
                    "[{ name = 'here', url = 'x' }, { name = '-b', url = '${MIOS_URLS_B_REPO}' }]",
                    "git clone -- https://b ",
                ),
                ("[]", ""),
                ("[{ name = 'no-url' }]", ""),
            ] {
                write(
                    &toml,
                    &format!("[urls]\nb_repo = 'https://b'\n[workspace]\nrepos = {repos}\n"),
                );
                let seen = shell(dir.path(), stand_ins, clone)
                    .env("ROOT", dir.path())
                    .ok()?;
                has(&seen, &[want])?;
                assert_eq!(
                    seen.matches("git ").count(),
                    usize::from(!want.is_empty()),
                    "{seen}"
                );
            }
            Ok(())
        },
    ),
    ("the terminal build needs a list of packages", || {
        let deps = part(
            ".devcontainer/codespaces/native-terminal.sh",
            "mapfile -t deps",
            "dnf5 -y install \"${deps[@]}\"",
        )
        .replace("/usr/bin/mios-toml-get", "\"$NATIVE\" mios-toml-get");
        let stand_ins = "rpm() { return 1; }; sudo() { echo \"$*\"; }";
        let dir = tempfile::tempdir()?;
        let attempt = |toml: &str| {
            write(&dir.path().join("usr/share/mios/mios.toml"), toml);
            shell(dir.path(), stand_ins, &deps)
        };
        let good = attempt("[packages.tmux-desktop-build]\npkgs = ['gcc', 'make']\n");
        assert_eq!(good.ok()?, "-n dnf5 -y install gcc make\n");
        for bad in ["", "[[", "[packages.tmux-desktop-build]\npkgs = []\n"] {
            assert_eq!(attempt(bad).done()?.code, 1, "{bad}");
        }
        Ok(())
    }),
    ("the cloud check starts every agent of the catalog", || {
        let check = part(
            ".devcontainer/cloud-shell/bootstrap.sh",
            "agents=\"$(mios agents",
            "done <<<\"$agents\"",
        );
        let stand_ins = r#"
            mkdir -p 'a b'; printf '#!/bin/sh\necho "agent $1"\n' >'a b/good'; printf '#!/bin/sh\nexit 3\n' >bad; chmod +x 'a b/good' bad
            mios() { [[ $CATALOG != fail ]] && echo "$CATALOG"; }"#;
        let dir = tempfile::tempdir()?;
        let attempt = |catalog: &str| {
            let run = shell(dir.path(), stand_ins, &format!("{check}\necho checked"));
            run.env("WORKSPACE_ROOT", repo()).env("CATALOG", catalog)
        };
        let good = attempt(
            r#"{"agents":[{"executable":"./a b/good"},{"name":"x","executable":"./a b/good"}]}"#,
        );
        assert_eq!(good.ok()?, "agent --version\nagent --version\nchecked\n");
        for (catalog, why) in [
            (
                r#"{"agents":[{"executable":"./bad"},{"executable":"./a b/good"}]}"#,
                "./bad --version failed",
            ),
            (r#"{"agents":[{"executable":""}]}"#, "--version failed"),
            (r#"{"agents":[{"name":"x"}]}"#, "executable is not set"),
            ("{}", "agents is not set"),
            ("fail", "cannot parse"),
        ] {
            let bad = attempt(catalog).done()?;
            assert_eq!((bad.code, &*bad.out), (1, ""), "{catalog}");
            has(&bad.err, &[why])?;
        }
        Ok(())
    }),
    (
        "the Debian setup stages the built programs and the pinned tmux-mcp",
        || {
            let install = &format!("{DEBIAN}/install.sh");
            let stage = part(install, "programs=\"$(find", "\"$p/native/tmux-mcp\"\nfi\n");
            let stand_ins = r#"
            p=$PWD/p r=$PWD/r; one=$p/target/release two=$p/target/x86_64-unknown-linux-musl/release
            mkdir -p "$p"/{native,downloads} $one/deps $two r/usr/share/mios v
            echo first >$one/both; echo second >$two/both; echo x >$one/notes; echo x >$one/deps/x
            printf '#!/bin/sh\nexec "$NATIVE" mios-toml-get "$@"\n' >$two/mios-toml-get
            chmod 755 $one/{both,deps/x} $two/*
            echo doc >v/README; echo program >v/tmux-mcp; [[ $CHANGE != nomember ]] || rm v/tmux-mcp
            tar -czf r/asset.tgz v; sum=$(sha256sum <r/asset.tgz | cut -c1-64)
            [[ $CHANGE != asset ]] || echo >>r/asset.tgz
            [[ $CHANGE != folder ]] || rm -r $two
            [[ $CHANGE != other ]] || echo other >$p/native/tmux-mcp
            [[ $CHANGE != again ]] || { echo program >$p/native/tmux-mcp; echo old >$p/native/both; }
            printf '[mcp.tmux.assets.x86_64]\npath = "asset.tgz"\nsha256 = "%s"\n' "$sum" >r/usr/share/mios/mios.toml
            [[ $CHANGE != key ]] || : >r/usr/share/mios/mios.toml"#;
            let attempt = |change: &str| {
                let dir = tempfile::tempdir().unwrap();
                let script = format!("{stage}\nls p/native; cat p/native/{{both,tmux-mcp}}");
                shell(dir.path(), stand_ins, &script)
                    .env("CHANGE", change)
                    .done()
            };
            for good in ["", "again"] {
                let done = attempt(good)?;
                assert_eq!(
                    (done.code, &*done.out),
                    (0, "both\nmios-toml-get\ntmux-mcp\nsecond\nprogram\n"),
                    "{}",
                    done.err
                );
            }
            for (change, why) in [
                ("asset", "did NOT match"),
                ("nomember", "holds no tmux-mcp"),
                ("other", "differ"),
                ("folder", "No such file"),
                ("key", "path is not set"),
            ] {
                let bad = attempt(change)?;
                assert_eq!(bad.code, 1, "{change}");
                has(&(bad.out + &bad.err), &[why])?;
            }
            Ok(())
        },
    ),
    ("the Debian setup refuses a changed download", || {
        let install = &format!("{DEBIAN}/install.sh");
        let rustup = part(install, "echo \"$(awk", "sha256sum -c --quiet");
        let editor = part(
            install,
            "echo \"$(setting build.pins.code_server",
            "sha256sum -c --quiet",
        );
        let sum = "$(echo rust | sha256sum | cut -c1-64)";
        let dir = tempfile::tempdir()?;
        let attempt = |listed: &str, check: &str| {
            let files = format!("p=$PWD ide=1; setting() {{ echo \"{listed}\"; }}; mkdir -p downloads; echo rust | tee downloads/rustup-init >downloads/code-server-1.tar.gz; echo \"{listed}\" >downloads/rustup-init.sha256");
            shell(dir.path(), &files, check).done()
        };
        assert_eq!(attempt(&format!("{sum} *./rustup-init"), rustup)?.code, 0);
        assert_eq!(attempt(sum, editor)?.code, 0);
        let other = &*"0".repeat(64);
        for (listed, check) in [(other, rustup), ("", rustup), (other, editor), ("", editor)] {
            assert_eq!(attempt(listed, check)?.code, 1, "{listed} {check}");
        }
        let script = run("sha256sum")
            .args(["install.sh"])
            .dir(&repo().join(DEBIAN))
            .ok()?;
        has(text(&format!("{DEBIAN}/SHA256SUMS")), &[&script])
    }),
];
