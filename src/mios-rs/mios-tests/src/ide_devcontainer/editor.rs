// AI-hint: Tests of the baked editor, its style sheet and extensions, the image steps that bake it and the devcontainer's lifecycle, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/ide_devcontainer.rs, usr/share/mios/ide/Containerfile, automation/59-tools.sh, automation/55-native-build.sh, .devcontainer/boot-mios-systems.sh
use crate::support::*;
use serde_json::{json, Value};
use std::{fs, net::TcpListener, path::Path};

const LAYER: &str = "usr/share/mios/ide/Containerfile";
const TOOLS_PHASE: &str = "automation/59-tools.sh";
const WORKBENCH: &str = "lib/vscode/out/vs/code/browser/workbench/workbench.html";
const CSS_TOOL: &str = "/usr/libexec/mios/mios-vscode-custom-css";
const CSS: &str = "/usr/share/mios/themes/code-server-terminal.css";
const EXTENSIONS: &str = "usr/share/mios/extensions";

fn json(path: &str) -> Value {
    serde_json::from_str(text(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The part of a script from the first `from` to the end of the next `to`.
fn part(script: &'static str, from: &str, to: &str) -> &'static str {
    let start = script.find(from).unwrap_or_else(|| panic!("no {from}"));
    let end = script[start..]
        .find(to)
        .unwrap_or_else(|| panic!("no {to}"));
    &script[start..start + end + to.len()]
}

/// A temporary tree in which a piece of a script runs: the paths it names point there, and its programs log to `calls`.
struct Stage(tempfile::TempDir);
impl Stage {
    fn new() -> Stage {
        Stage(tempfile::tempdir().unwrap())
    }
    fn at(&self, path: &str) -> String {
        self.0.path().join(path).display().to_string()
    }
    fn write(&self, path: &str, content: &str) {
        write(&self.0.path().join(path), content);
    }
    /// A program that logs its name and arguments, then does `body`.
    fn program(&self, path: &str, body: &str) {
        let log = self.at("calls");
        let script = format!("#!/bin/bash\necho \"${{0##*/}} $*\" >>'{log}'\n{body}\n");
        stand_in(self.0.path(), path, &script);
    }
    /// The three programs that tell a baked agent catalog, without the `missing` one.
    fn agents(&self, missing: &str) {
        let programs = ["npm/bin/codex", "native/zcode", "bin/vibe"].into_iter();
        for program in programs.filter(|program| *program != missing) {
            self.program(&format!("agents/{program}"), "");
        }
    }
    fn calls(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.at("calls")).unwrap_or_default();
        calls.lines().map(String::from).collect()
    }
    fn bash(&self, script: &str) -> Run {
        run("bash")
            .args(["-s"])
            .input(script)
            .path_first(&self.0.path().join("bin"))
            .env("TMPDIR", self.at(""))
            .env("LOG", self.at("calls"))
    }
}

/// The lifecycle's functions in a stand-in workspace, without the account guard and the command switch.
fn lifecycle(stage: &Stage) -> String {
    let functions = part(
        text(".devcontainer/boot-mios-systems.sh"),
        "mios_platform() {",
        "\ncase \"${1:-start}\" in",
    );
    let functions = functions.rsplit_once('\n').unwrap().0;
    let mut script = format!("set -euo pipefail\n{functions}\n");
    for (from, to) in [
        ("/workspaces/MiOS", stage.at("")),
        ("/workspaces/-dev-loop", stage.at("missing")),
        (
            "=/opt/mios/bin",
            format!("='{}'", stage.at("installed tools")),
        ),
        ("/usr/lib/mios/agents/.venv/bin", stage.at("runtime")),
    ] {
        assert!(
            script.contains(from),
            "the lifecycle no longer names {from}"
        );
        script = script.replace(from, &to);
    }
    script
}

/// Runs mios_core with one thing `broken`; `after` runs behind it.
fn core(broken: &str, after: &str) -> Result<(Done, Vec<String>), Box<dyn std::error::Error>> {
    let stage = Stage::new();
    stage.write("src/mios-rs/Cargo.toml", "");
    fs::create_dir_all(stage.at("tools/native"))?;
    let control = "custom target/release/miosd";
    let native = "custom target/aarch64-unknown-linux-musl/release/mios-gen";
    for (path, receipt) in [(control, "control"), (native, "native")] {
        stage.program(path, "echo \"fresh ${0##*/}\" >>\"$LOG\"");
        let name = path.rsplit('/').next().unwrap();
        let artifact = json!({"reason": "compiler-artifact", "executable": stage.at(path),
            "target": {"name": name, "kind": ["bin"]}});
        let done = json!({"reason": "build-finished", "success": true});
        let artifact = if broken == "receipts" {
            "".into()
        } else {
            format!("{artifact}\n")
        };
        stage.write(receipt, &format!("{artifact}{done}\n"));
    }
    stage.program(
        "bin/cargo",
        &format!(
            "case \"$PWD\" in */src/mios-rs) step=control code=71 ;; */tools/native) step=native code=75 ;; esac\n\
             [ \"$BROKEN\" != \"$step\" ] || exit $code\ncat \"{}$step\"",
            stage.at("")
        ),
    );
    // Installs for real, but only below the stand-in install folder.
    stage.program(
        "bin/sudo",
        &format!(
            "case \"$1:${{!#}}\" in install:'{}'*) exec \"$@\" ;; ln:/usr/local/bin/miosd) ;; *) exit 77 ;; esac",
            stage.at("installed tools")
        ),
    );
    for stale in ["bin/miosd", "bin/mios-gen"] {
        stage.program(stale, "exit 78");
    }
    if broken != "runtime" {
        stage.program("runtime/python", "");
    }
    let script = lifecycle(&stage) + "mios_core\n" + after;
    let done = stage.bash(&script).env("BROKEN", broken).done()?;
    let calls = stage.calls().into_iter();
    let calls = calls.map(|call| call.replace(&stage.at(""), "")).collect();
    Ok((done, calls))
}

/// The steps of a Containerfile, one line each and without comments.
fn steps(path: &str) -> Vec<String> {
    let lines = text(path)
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'));
    let whole = lines.collect::<Vec<_>>().join("\n").replace("\\\n", " ");
    let steps = whole.lines().map(str::trim).filter(|l| !l.is_empty());
    steps.map(String::from).collect()
}

/// Runs the layer's own steps that check the base and lay the editor in, over a base that carries `base`
/// (version, workbench text). `broken` names what fails.
fn layer(base: (&str, &str), broken: &str) -> (Done, Vec<String>, String) {
    let stage = Stage::new();
    // Patching marks the page; a page verifies when it is marked.
    stage.program(
        "usr/bin/miosd",
        "[[ $BROKEN != \"$1\" && $BROKEN != \"${0##*/}\" ]] || exit 1\ncase \"$1\" in patch) echo patched >>\"$3\" ;; verify) grep -q patched \"$3\" ;; esac",
    );
    let page = |editor: &str| format!("{editor}/{WORKBENCH}");
    let [installed, pinned] = ["usr/lib/code-server", "run/mios-ide-editor"];
    for (editor, version, content) in [(installed, base.0, base.1), (pinned, "4.1.2", "fresh")] {
        stage.write(
            &format!("{editor}/package.json"),
            &format!("{{\n  \"version\": \"{version}\"\n}}\n"),
        );
        if broken != "page" || editor == installed {
            stage.write(&page(editor), &format!("{content}\n"));
        }
        stage.program(&format!("{editor}/bin/code-server"), "");
    }
    std::os::unix::fs::symlink(
        "../lib/code-server/bin/code-server",
        stage.at("usr/bin/code-server"),
    )
    .unwrap();
    stage.write("tmp/mios-ide-native-ssot.toml", "");
    let strip = regex::Regex::new(r"^RUN (--mount=\S+ +)*").unwrap();
    let steps = steps(LAYER);
    let runs = steps.iter().filter(|step| step.starts_with("RUN"));
    let script: String = runs
        .filter(|step| step.contains(CSS_TOOL))
        .map(|step| format!("({})\n", strip.replace(step, "")))
        .collect();
    let tops = regex::Regex::new("/(usr|run|tmp)/").unwrap();
    let script = tops.replace_all(&script, stage.at("$1/"));
    let mut run = stage
        .bash(&format!("set -e\n{script}"))
        .env("BROKEN", broken);
    for (name, value) in [
        (
            "MIOS_CODE_SERVER_VERSION",
            if broken == "pin" { "9.9.9" } else { "4.1.2" },
        ),
        ("CODE_SERVER_SCROLLBAR_PX", "3"),
        ("CODE_SERVER_PERIMETER_PX", "5"),
    ] {
        if broken != name {
            run = run.env(name, value);
        }
    }
    let done = run.done().unwrap();
    let calls = stage.calls().into_iter();
    let calls = calls.map(|call| call.replace(&stage.at(""), "/")).collect();
    let page = fs::read_to_string(stage.at(&page(installed))).unwrap_or_default();
    (done, calls, page)
}

/// Runs the tools phase's code-server part with [image.sidecars].code_server set to `image`.
fn bake(image: &str, scrollbar: &str, broken: &str) -> (Done, Vec<String>) {
    let stage = Stage::new();
    let phase = text(TOOLS_PHASE);
    let part = part(phase, "_cs_fetch_rpm() {", "baked and verified\"\n");
    stage.program("css-tool", "[ \"$BROKEN\" != \"$1\" ]");
    let script = format!(
        "{}\n_src=/src\n\
         mios_err() {{ echo \"$*\" >&2; }}; mios_ok() {{ :; }}\n\
         _toml_get() {{ case \"$*\" in 'image.sidecars code_server') echo '{image}' ;; \
         'theme.edge code_server_scrollbar_px') echo '{scrollbar}' ;; \
         'theme.edge code_server_perimeter_px') echo 5 ;; *) return 1 ;; esac; }}\n\
         mios_pinned_asset() {{ echo \"pin $1 $2\" >>\"$LOG\"; [ \"$BROKEN\" != pin ] || return 1; \
         mios_pin_version=4.1.2 mios_pin_file=\"$3/proved.rpm\" mios_pin_sha=abc mios_pin_url=url; }}\n\
         dnf() {{ echo \"dnf ${{*//\"$_cs_dl\"/DIR}}\" >>\"$LOG\"; }}\n\
         mios_record_resolved() {{ echo \"record $*\" >>\"$LOG\"; }}\n{}",
        phase.lines().find(|line| line.starts_with("set -")).unwrap(),
        part.replace(CSS_TOOL, &stage.at("css-tool"))
    );
    let done = stage.bash(&script).env("BROKEN", broken).done().unwrap();
    (done, stage.calls())
}

/// The style sheet tool; ends the case as skipped where no miosd is built.
fn css_tool() -> Result<Run, Box<dyn std::error::Error>> {
    let tool = || miosd("mios-vscode-custom-css");
    let help = tool().args(["--help"]).done()?;
    if help.code == 127 {
        skip(&*help.err)?;
    }
    assert_eq!(help.code, 0, "{}", help.err);
    Ok(tool())
}

const CASES: &[Case] = &[
    (
        "the devcontainer builds both workspaces, installs them and uses them",
        || {
            let after = "mios-gen --help\necho \"native $MIOS_NATIVE_BIN_DIR\"\n";
            let (done, calls) = core("", after)?;
            assert_eq!(done.code, 0, "{}", done.err);
            assert!(
                done.out.trim_end().ends_with("/installed tools"),
                "{}",
                done.out
            );
            let want = [
            "python -c import fastapi, httpx, mcp, pydantic, uvicorn",
            "cargo build --locked --release --message-format=json-render-diagnostics",
            "cargo build --locked --release --workspace --exclude mios-wallpaperd --message-format=json-render-diagnostics",
            "sudo install -d -m 0755 installed tools",
            "sudo install -m 0755 custom target/release/miosd installed tools/miosd",
            "sudo install -m 0755 custom target/aarch64-unknown-linux-musl/release/mios-gen installed tools/mios-gen",
            "sudo ln -sfn installed tools/miosd /usr/local/bin/miosd",
            "miosd --help",
            "fresh miosd",
            "mios-gen --help",
            "fresh mios-gen",
        ];
            assert_eq!(calls, want);
            for profile in ["", "artifact-builder/"] {
                let seen = json(&format!(".devcontainer/{profile}devcontainer.json"));
                let want = json!({"PATH": "/opt/mios/bin:${containerEnv:PATH}", "MIOS_NATIVE_BIN_DIR": "/opt/mios/bin"});
                assert_eq!(seen["remoteEnv"], want, "{profile}");
            }
            Ok(())
        },
    ),
    ("a devcontainer build that fails installs nothing", || {
        for (broken, code, builds, why) in [
            ("control", 71, 1, ""),
            ("native", 75, 2, ""),
            ("receipts", 1, 2, "Cargo did not report the required"),
            ("runtime", 1, 0, "Missing agent-pipe runtime"),
        ] {
            let (done, calls) = core(broken, "")?;
            assert_eq!(done.code, code, "{broken}: {}", done.err);
            has(&done.err, &[why])?;
            let count = |name: &str| calls.iter().filter(|c| c.starts_with(name)).count();
            assert_eq!((count("cargo "), count("sudo ")), (builds, 0), "{broken}");
        }
        Ok(())
    }),
    (
        "the devcontainer is ready only when the gateway answers",
        || {
            // An editor that already listens is left alone.
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let port = listener.local_addr()?.port();
            for code in [0, 74] {
                let stage = Stage::new();
                stage.program("bin/agy", "");
                stage.program(
                    "bin/python3",
                    &format!("[[ $1 == */mios-toml-get ]] && echo {port}"),
                );
                stage.program(".devcontainer/mios-agent-pipe-dev", &format!("exit {code}"));
                let done = stage
                    .bash(&(lifecycle(&stage) + "mios_post_start\n"))
                    .done()?;
                assert_eq!(done.code, code, "{}", done.err);
                assert_eq!(done.out.contains("Ready for agent dispatch"), code == 0);
                assert!(done.out.contains("already listening"), "{}", done.out);
                assert_eq!(stage.calls().last().unwrap(), "mios-agent-pipe-dev check");
            }
            Ok(())
        },
    ),
    (
        "the devcontainer's setup falls back to the image's style sheet tool",
        || {
            let setup = text(".devcontainer/setup-devcontainer.sh");
            let function = part(setup, "vscode_css() {", "\n}\n");
            for (launcher, want, code) in [
                (None, "image verify a b\nwent on\n", 0),
                (Some("exit 127"), "image verify a b\nwent on\n", 0),
                (
                    Some("echo built $*"),
                    "built mios-vscode-custom-css verify a b\nwent on\n",
                    0,
                ),
                (Some("exit 1"), "", 1),
            ] {
                let stage = Stage::new();
                stage.program("image-tool", "echo image $*");
                if let Some(launcher) = launcher {
                    stage.write("MiOS/tools/lib/miosd.sh", launcher);
                }
                let function = function.replace(CSS_TOOL, &stage.at("image-tool"));
                let script = format!("set -e\n{function}vscode_css verify 'a b'\necho went on\n");
                let done = stage
                    .bash(&script)
                    .env("WORKSPACE_DIR", stage.at(""))
                    .done()?;
                assert_eq!(
                    (&*done.out, done.code),
                    (want, code),
                    "{launcher:?}: {}",
                    done.err
                );
            }
            Ok(())
        },
    ),
    (
        "the IDE layer names its images and values but sets none",
        || {
            let steps = steps(LAYER);
            let of = |word: &str| {
                let found = steps.iter().filter_map(|step| step.strip_prefix(word));
                found.map(str::trim).collect::<Vec<_>>()
            };
            let editor = "ghcr.io/coder/code-server:${MIOS_CODE_SERVER_VERSION} AS editor";
            assert_eq!(of("FROM "), [editor, "${MIOS_IDE_BASE}"]);
            assert_eq!(
                of("COPY --from=mios "),
                [
                    "/usr/bin/miosd /usr/bin/miosd",
                    "/usr/share/mios/mios.toml /tmp/mios-ide-native-ssot.toml",
                    &format!("{CSS} {CSS}"),
                ]
            );
            // Every value is declared where it is used, and a default would hide an unset one.
            assert_eq!(
                steps[..2],
                ["ARG MIOS_CODE_SERVER_VERSION", "ARG MIOS_IDE_BASE"]
            );
            assert!(
                of("ARG ").iter().all(|arg| !arg.contains('=')),
                "{:?}",
                of("ARG ")
            );
            let base = steps
                .iter()
                .rposition(|step| step.starts_with("FROM "))
                .unwrap();
            for arg in [
                "MIOS_CODE_SERVER_VERSION",
                "CODE_SERVER_SCROLLBAR_PX",
                "CODE_SERVER_PERIMETER_PX",
                "MIOS_IDE_SYSTEM_ROOT",
                "MIOS_IDENTITY_USERNAME",
            ] {
                assert!(steps[base..].contains(&format!("ARG {arg}")), "{arg}");
            }
            // The agents image had its own editor once.
            lacks(
                text("usr/share/mios/agents/Containerfile"),
                &["coder/code-server"],
            )?;
            let agents = text("usr/libexec/mios/mios-agents-firstboot.sh");
            lacks(
                agents,
                &[
                    "CODE_SERVER",
                    "--build-context",
                    "code-server-mobile-settings",
                ],
            )
        },
    ),
    (
        "the IDE layer keeps only a pinned editor that verifies",
        || {
            let options = format!("--target /usr/lib/code-server/{WORKBENCH} --css {CSS} --scrollbar-px 3 --perimeter-px 5");
            let [patch, verify] =
                ["patch", "verify"].map(|verb| format!("mios-vscode-custom-css {verb} {options}"));
            let preflight = "mios-ide-native-preflight /tmp/mios-ide-native-ssot.toml";
            let started = "code-server --version";
            for (base, want, page) in [
                (
                    ("4.1.2", "own patched"),
                    vec![preflight, &verify, &verify, started],
                    "own patched\n",
                ),
                (
                    ("4.1.2", "own"),
                    vec![preflight, &verify, &patch, &verify, started],
                    "fresh\npatched\n",
                ),
                (
                    ("4.1.1", "own patched"),
                    vec![preflight, &patch, &verify, started],
                    "fresh\npatched\n",
                ),
            ] {
                let (done, calls, seen) = layer(base, "");
                assert_eq!(done.code, 0, "{base:?}: {}", done.err);
                assert_eq!(
                    (calls, &*seen),
                    (want.into_iter().map(String::from).collect(), page),
                    "{base:?}"
                );
            }
            for (broken, why) in [
                ("pin", "carries code-server '4.1.2', want 9.9.9"),
                ("page", ""),
                ("patch", ""),
                ("verify", ""),
                ("mios-ide-native-preflight", ""),
                ("CODE_SERVER_SCROLLBAR_PX", "CODE_SERVER_SCROLLBAR_PX"),
                ("CODE_SERVER_PERIMETER_PX", "CODE_SERVER_PERIMETER_PX"),
            ] {
                let (done, calls, _) = layer(("4.1.1", "own"), broken);
                assert_ne!(done.code, 0, "{broken}");
                has(&done.err, &[why])?;
                assert!(!calls.iter().any(|c| c == started), "{broken}: {calls:?}");
            }
            Ok(())
        },
    ),
    (
        "the tools phase bakes the proven editor and verifies it",
        || {
            let options = format!("--target /usr/lib/code-server/{WORKBENCH} --css /src{CSS} --scrollbar-px 3 --perimeter-px 5");
            let want = |asked: &str| {
                [
                    format!("pin code_server {asked}"),
                    "dnf install -y DIR/proved.rpm".into(),
                    "record code-server 4.1.2 url abc".into(),
                    format!("css-tool patch {options}"),
                    format!("css-tool verify {options}"),
                ]
            };
            for (image, asked) in [
                ("x/code-server:4.1.2", "4.1.2"),
                ("x:latest", "latest"),
                ("x", "latest"),
            ] {
                let (done, calls) = bake(image, "3", "");
                assert_eq!((done.code, calls), (0, want(asked).into()), "{}", done.err);
            }
            for (image, scrollbar, broken, why, ran) in [
                ("x:nightly", "3", "", "names non-release 'nightly'", 0),
                ("x:4.1.2", "3", "pin", "no verified RPM", 1),
                ("x:4.1.2", "", "", "is empty", 3),
                ("x:4.1.2", "3", "patch", "", 4),
                ("x:4.1.2", "3", "verify", "", 5),
            ] {
                let (done, calls) = bake(image, scrollbar, broken);
                assert_ne!(done.code, 0, "{broken}{why}");
                has(&done.err, &[why])?;
                assert_eq!(calls, want("4.1.2")[..ran], "{broken}{why}");
            }
            let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
            let tools = phases
                .iter()
                .find(|p| p["name"].as_str() == Some("tools"))
                .unwrap();
            assert_eq!(tools["fatal"].as_bool(), Some(true));
            // The core image has the phase, and the full image is core plus its own.
            let names = |path: &[&str], name: &str| {
                let list = setting(path).as_array().unwrap();
                list.iter().any(|v| v.as_str() == Some(name))
            };
            assert!(names(&["profiles", "core", "phases"], "tools"));
            assert!(names(&["profiles", "full", "extends"], "core"));
            Ok(())
        },
    ),
    (
        "the tools phase bakes the agent programs once and keeps no caches",
        || {
            let block = part(
                text(TOOLS_PHASE),
                "if [[ \"$(_toml_get agent_cli enabled)\"",
                "\nfi\n",
            );
            for (enabled, profile, missing, code, want) in [
                ("true", 0, "npm/bin/codex", 0, "install remove"),
                ("true", 0, "native/zcode", 0, "install remove"),
                ("true", 0, "bin/vibe", 0, "install remove"),
                ("true", 0, "", 0, "remove"),
                ("true", 0, "bin/vibe", 9, "install"),
                ("false", 0, "bin/vibe", 0, ""),
                ("true", 1, "bin/vibe", 0, ""),
            ] {
                let stage = Stage::new();
                let caches = [
                    "agents/cache/x",
                    "root/.npm/x",
                    "root/.cache/uv/x",
                    "root/.cache/node-gyp/x",
                ];
                caches.iter().for_each(|cache| stage.write(cache, ""));
                stage.agents(missing);
                stage.program(
                    "mcp-server",
                    &format!(
                        "[[ \"$*\" == '--agent-cli --install' && $HOME == '{}'?* ]] || exit 3\n\
                          echo install >>steps; exit {code}",
                        stage.at("")
                    ),
                );
                let script = block
                    .replace("/usr/libexec/mios/mios-mcp-server", &stage.at("mcp-server"))
                    .replace("/root/", &stage.at("root/"));
                let script = format!(
                "set -euo pipefail\n\
                 _toml_get() {{ case \"$*\" in 'agent_cli enabled') echo {enabled} ;; 'agent_cli linux_prefix') echo '{}' ;; *) return 1 ;; esac; }}\n\
                 _in_build_profile() {{ [ \"$1\" = agent_cli ] && return {profile}; }}\n\
                 install_packages_strict() {{ echo \"$1-pkg\" >>packages; }}\n\
                 rpm() {{ cat packages; }}\n\
                 dnf() {{ [ \"$*\" = '-y remove --noautoremove agent_cli_build-pkg' ] && echo remove >>steps; }}\n{script}",
                stage.at("agents")
            );
                let done = stage.bash(&script).dir(stage.0.path()).done()?;
                assert_eq!(done.code, code, "{}", done.err);
                let steps = fs::read_to_string(stage.at("steps")).unwrap_or_default();
                assert_eq!(steps.split_whitespace().collect::<Vec<_>>().join(" "), want);
                for cache in caches {
                    let kept = Path::new(&stage.at(cache)).exists();
                    assert_eq!(kept, !want.ends_with("remove"), "{cache}");
                }
            }
            // Hermes has its own phase.
            let core = |key: &str| setting(&["profiles", "core", key]).as_array().unwrap();
            let has = |key: &str, name: &str| core(key).iter().any(|v| v.as_str() == Some(name));
            assert!(has("phases", "tools") && has("phases", "hermes-agent"));
            assert!(
                has("package_sections", "agent_cli") && has("package_sections", "agent_cli_build")
            );
            let tools = setting(&["agent_cli", "tools"]).as_array().unwrap();
            let hermes = tools
                .iter()
                .find(|t| t["name"].as_str() == Some("hermes"))
                .unwrap();
            assert_eq!(hermes["system_owned"].as_bool(), Some(true));
            for other in [
                "automation/72-hermes-agent.sh",
                "usr/share/mios/base/Containerfile",
            ] {
                lacks(text(other), &["--agent-cli --install"])?;
            }
            Ok(())
        },
    ),
    (
        "the devcontainer installs the agent programs only where the image has none",
        || {
            for (missing, verb) in [
                ("npm/bin/codex", "--install"),
                ("native/zcode", "--install"),
                ("bin/vibe", "--install"),
                ("", "--ensure-native-releases"),
            ] {
                let stage = Stage::new();
                stage.agents(missing);
                for program in ["bin/rpm", "bin/gh", "mcp-server", "own/.venv/bin/hermes"] {
                    stage.program(program, "");
                }
                stage.write("mios.toml", &format!(
                "[agent_cli]\nlinux_prefix = '{}'\ntools = [{{ name = 'x', launch_template = 'sh x' }}]\n\
                 [ai]\nhermes_agent_repo = 'r'\nhermes_agent_ref = 'f'\n[packages]\n\
                 agent_cli.pkgs = ['a']\nagent_cli_build.pkgs = ['b']\n", stage.at("agents")));
                let mut script = text("usr/libexec/mios/mios-dev-agents").to_owned();
                for (from, to) in [
                    ("$EUID == 0", "0 == 0".to_owned()),
                    ("/usr/share/mios/mios.toml", stage.at("mios.toml")),
                    ("/usr/libexec/mios/mios-mcp-server", stage.at("mcp-server")),
                    ("/usr/lib/mios/agents", stage.at("own")),
                ] {
                    assert!(script.contains(from), "{from}");
                    script = script.replace(from, &to);
                }
                stage.bash(&script).env("MIOS_DEVCONTAINER", "1").ok()?;
                assert_eq!(
                    stage.calls(),
                    [
                        "rpm -q gh a b",
                        &format!("mcp-server --agent-cli {verb}"),
                        "gh agent-task --help"
                    ]
                );
                assert_ne!(
                    stage.bash(&script).done()?.code,
                    0,
                    "outside a devcontainer"
                );
            }
            for user in [
                ".devcontainer/Containerfile",
                ".devcontainer/codespaces/startup.sh",
            ] {
                has(text(user), &["/usr/libexec/mios/mios-dev-agents"])?;
            }
            Ok(())
        },
    ),
    (
        "the image gets the Rust toolchain its settings name",
        || {
            let arch = std::env::consts::ARCH;
            let keys = [
                ("build.toolchain", "channel", "chan"),
                ("build.toolchain", "components", "lint\nfmt"),
                ("build.toolchain", "rustup_home", "ROOT/rustup"),
                ("build.toolchain", "cargo_home", "ROOT/cargo"),
                ("build.native.linux", "linker", "some-lld"),
                ("build.native.linux.targets", arch, "some-target"),
            ];
            let (std, linker) = (
                "std/libstd-1.rlib",
                "sys/lib/rustlib/some-host/bin/some-lld",
            );
            for (broken, value, why) in [
                ("", "", ""),
                (std, "", "no some-target standard library"),
                (linker, "", "linker some-lld missing"),
                ("channel", "", "is empty"),
                (arch, "", "is empty"),
                ("linker", "", "is empty"),
                ("components", "", "components is empty"),
                ("rustup_home", "rustup", "must be absolute paths"),
            ] {
                let stage = Stage::new();
                for (section, key, own) in keys {
                    let path: Vec<_> = section.split('.').chain([key]).collect();
                    setting(&path);
                    let value = if key == broken { value } else { own };
                    stage.write(
                        &format!("set/{section} {key}"),
                        &value.replace("ROOT/", &stage.at("")),
                    );
                }
                stand_in(
                    stage.0.path(),
                    "getter",
                    &format!(
                        "#!/bin/sh\n[ \"$1\" = --vendor ] && shift || exit 1\n[ \"$1\" != --lines ] || set -- \"${{2%.*}}\" \"${{2##*.}}\"\ncat '{}'\"/$1 $2\"\n",
                        stage.at("set")
                    ),
                );
                [std, linker]
                    .iter()
                    .filter(|path| **path != broken)
                    .for_each(|path| stage.program(path, ""));
                // Provisioning leaves a compiler that names the standard library and the linker's place.
                stage.program("rustc", &format!(
                "case \"$*\" in '--print target-libdir --target some-target') echo '{}' ;; -vV) echo 'host: some-host' ;; \
                 '--print sysroot') echo '{}' ;; *) exit 1 ;; esac", stage.at("std"), stage.at("sys")));
                stage.program(
                    "bin/rustup-init",
                    &format!(
                        "echo \"homes $RUSTUP_HOME $CARGO_HOME\" >>\"$LOG\"\n\
                 mkdir -p \"$RUSTUP_HOME\" \"$CARGO_HOME/bin\"; cp '{}' \"$CARGO_HOME/bin/\"",
                        stage.at("rustc")
                    ),
                );
                let run = run("bash")
                    .args(["automation/55-native-build.sh", "--toolchain"])
                    .path_first(&stage.0.path().join("bin"))
                    .env("MIOS_TOML_GET", stage.at("getter"))
                    .env("LOG", stage.at("calls"));
                if !why.is_empty() {
                    run.refused(why)?;
                    continue;
                }
                run.ok()?;
                let init = "rustup-init -y --no-modify-path --profile minimal --default-toolchain chan --target some-target -c lint -c fmt";
                let homes = format!("homes {} {}", stage.at("rustup"), stage.at("cargo"));
                assert_eq!(stage.calls()[..2], [init.to_owned(), homes]);
            }
            Ok(())
        },
    ),
    (
        "the image installs its build and MCP packages before it uses them",
        || {
            let steps = steps("Containerfile").join("\n");
            let order = [
                "install_packages_strict self-build;",
                "55-native-build.sh --toolchain;",
                "install_packages_strict mcp;",
                "mios-mcp-server --install-native ",
            ];
            let found = order.map(|step| steps.find(step).unwrap_or_else(|| panic!("no {step}")));
            assert!(found.is_sorted(), "{found:?}");
            let sections = part(
                text("automation/05-repos.sh"),
                "for _build_section in ",
                "\ndone",
            );
            let installed = run("bash")
                .args([
                    "-euc",
                    &format!("install_packages_strict() {{ echo \"$1\"; }}\n{sections}"),
                ])
                .ok()?;
            for section in installed.lines() {
                setting(&["packages", section, "pkgs"]);
            }
            assert!(
                installed.lines().any(|s| s == "devcontainer"),
                "{installed}"
            );
            Ok(())
        },
    ),
    (
        "a login finds the image's Rust toolchain only where there is one",
        || {
            let function = part(
                text("etc/profile.d/50-mios.sh"),
                "_mios_rust_env() {",
                "\n}\n",
            );
            let stage = Stage::new();
            fs::create_dir_all(stage.at("rustup/toolchains"))?;
            stage.program("cargo/bin/rustup", "");
            let probe = format!(
                "{function}_mios_rust_env\nprintf '%s|%s' \"${{RUSTUP_HOME:-}}\" \"${{PATH%%:*}}\""
            );
            let there = format!("{}|{}", stage.at("rustup"), stage.at("cargo/bin"));
            for (home, want) in [("rustup", there.as_str()), ("missing", "|/usr/bin")] {
                let seen = run("sh")
                    .args(["-c", &probe])
                    .env("PATH", "/usr/bin:/bin")
                    .env("MIOS_BUILD_TOOLCHAIN_RUSTUP_HOME", stage.at(home))
                    .env("MIOS_BUILD_TOOLCHAIN_CARGO_HOME", stage.at("cargo"));
                assert_eq!(seen.ok()?, want);
            }
            Ok(())
        },
    ),
    (
        "the agents service runs its old image when a rebuild fails",
        || {
            for absent in [0, 1] {
                let stage = Stage::new();
                stage.program("bin/logger", "");
                stage.program("bin/miosd", "exit 1");
                stage.program("bin/podman", &format!("exit {absent}"));
                let done = stage
                    .bash(text("usr/libexec/mios/mios-agents-firstboot.sh"))
                    .done()?;
                assert_eq!(done.code, absent, "{}", done.err);
                assert_eq!(done.err.contains("running the existing image"), absent == 0);
            }
            Ok(())
        },
    ),
    (
        "the shipped extensions, theme and style sheet fit together",
        || {
            let custom_css = format!("{EXTENSIONS}/be5invis.vscode-custom-css/package.json");
            let version = json(&custom_css)["version"].as_str().unwrap().to_owned();
            assert_eq!(version, "7.5.1");
            let package = format!("{EXTENSIONS}/vscode-custom-css-{version}.vsix");
            let unpacked = tempfile::tempdir()?;
            run("python3")
                .args(["-m", "zipfile", "-e", &package])
                .args([unpacked.path()])
                .ok()?;
            let packed = fs::read_to_string(unpacked.path().join("extension/package.json"))?;
            assert_eq!(packed, text(&custom_css));

            let theme = json(&format!("{EXTENSIONS}/mios-theme-mobile/package.json"));
            assert_eq!(theme["name"], "mios-theme-mobile");
            let theme = &theme["contributes"]["themes"][0];
            let file = theme["path"].as_str().unwrap().trim_start_matches("./");
            let colors = json(&format!("{EXTENSIONS}/mios-theme-mobile/{file}"));
            assert!(colors["colors"].is_object() && colors["tokenColors"].is_array());
            let phone = json("usr/share/mios/agents/code-server-mobile-settings.json");
            for name in [
                &theme["label"],
                &colors["name"],
                &phone["workbench.colorTheme"],
            ] {
                assert_eq!(name, "MiOS-Dev");
            }
            assert_eq!(
                phone["vscode_custom_css.imports"],
                json!([format!("file://{CSS}")])
            );

            // One copy of the style sheet: the terminal without a gap, a rounded status bar above the phone's home bar.
            assert_eq!(files(r"/code-server-terminal\.css$"), [&CSS[1..]]);
            let css = regex::Regex::new(r"(?s)/\*.*?\*/")
                .unwrap()
                .replace_all(text(&CSS[1..]), "");
            let rule = |selector: &str| -> String {
                let rules = css.split('}').filter_map(|rule| rule.split_once('{'));
                rules
                    .filter(|r| r.0.split(',').any(|s| s.trim() == selector))
                    .map(|r| r.1)
                    .collect()
            };
            has(&rule("body"), &["padding: 0 !important"])?;
            let gap = setting(&["theme", "edge", "code_server_chrome_px"]);
            has(
                &rule(".terminal-outer-container"),
                &[&format!("padding: {gap}px !important")],
            )?;
            has(
                &rule(":root"),
                &["env(safe-area-inset-top", "env(safe-area-inset-bottom"],
            )?;
            has(
                &rule(".monaco-workbench .part.statusbar"),
                &[
                    "border-radius: var(--mios-radius",
                    "var(--mios-safe-bottom)",
                ],
            )
        },
    ),
    ("the style sheet tool installs what the image ships", || {
        let link = fs::read_link(repo().join(&CSS_TOOL[1..]))?;
        assert_eq!(link, Path::new("../../bin/miosd"));
        has(
            &css_tool()?.args(["status"]).ok()?,
            &["Theme Dir: /usr/share/mios/extensions/mios-theme-mobile (exists)"],
        )?;
        let stage = Stage::new();
        stage.write("settings.json", r#"{"editor.fontSize": 12}"#);
        let (extensions, settings) = (stage.at("new/extensions"), stage.at("settings.json"));
        css_tool()?
            .args([
                "install",
                "--extensions-dir",
                &extensions,
                "--settings-file",
                &settings,
            ])
            .ok()?;
        for name in ["be5invis.vscode-custom-css", "mios-theme-mobile"] {
            let copy = fs::read_to_string(format!("{extensions}/{name}/package.json"))?;
            assert_eq!(copy, text(&format!("{EXTENSIONS}/{name}/package.json")));
        }
        let seen: Value = serde_json::from_str(&fs::read_to_string(settings)?)?;
        for (key, want) in [
            ("editor.fontSize", json!(12)),
            ("workbench.colorTheme", json!("MiOS-Dev")),
            ("dev.containers.dockerPath", json!("podman")),
            ("dev.containers.dockerComposePath", json!("podman-compose")),
            (
                "vscode_custom_css.imports",
                json!([format!("file://{CSS}")]),
            ),
            ("containers.environment", Value::Null),
        ] {
            assert_eq!(seen[key], want, "{key}");
        }
        Ok(())
    }),
    (
        "the style sheet tool takes its pixels from the settings",
        || {
            let stage = Stage::new();
            stage.write(
                "mios.toml",
                "[theme.edge]\ncode_server_scrollbar_px = -47\ncode_server_perimeter_px = -53\n",
            );
            // A flag replaces one setting, so the refusal shows which key feeds the other value.
            for (flag, refusal) in [
                ("--perimeter-px", "scrollbar_px: negative pixel count: -47"),
                ("--scrollbar-px", "perimeter_px: negative pixel count: -53"),
            ] {
                let mut run = css_tool()?
                    .args(["verify", "--target", "x.html", flag, "0"])
                    .env("MIOS_VENDOR_TOML", stage.at("mios.toml"));
                for layer in [
                    "VENDOR_TOML_D",
                    "HOST_TOML",
                    "HOST_TOML_D",
                    "USER_TOML",
                    "USER_TOML_D",
                ] {
                    run = run.env(&format!("MIOS_{layer}"), stage.at("none"));
                }
                run.refused(&format!("[theme.edge].code_server_{refusal}"))?;
            }
            Ok(())
        },
    ),
];
#[test]
fn editor() {
    table(CASES);
}
