# AI-hint: Hermetic two-sided tests for the code-server workbench bake (mios-vscode-custom-css patch/verify), the OS-pipeline phases that bake it and the toolchain, the dev container that is the MiOS image, and the IDE image layer (the one image that serves code-server) and its builder.
# AI-related: /usr/libexec/mios/mios-vscode-custom-css, /tools/lib/miosd.sh, /.devcontainer/Containerfile, /automation/59-tools.sh, /automation/lib/upstream-latest.sh, /automation/55-native-build.sh, /tools/ci-suites.py, /.devcontainer/setup-devcontainer.sh, /.devcontainer/boot-mios-systems.sh, /usr/share/mios/ide/Containerfile, /src/mios-rs/miosd/src/main.rs
# AI-functions: TestCodeServerBake, TestDevcontainerLifecycle, TestDevImageWiring, TestOsImageProvides, TestIdeContainerfile, TestBuilders, TestHermesInstallSafety, TestHermesDashboardArtifact

import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import shlex
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path
import unittest
import venv

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
MIOSD_SH = os.path.join(ROOT, "tools/lib/miosd.sh")
CSS = os.path.join(ROOT, "usr/share/mios/themes/code-server-terminal.css")
CF = os.path.join(ROOT, "usr/share/mios/ide/Containerfile")
MAIN_RS = os.path.join(ROOT, "src/mios-rs/miosd/src/main.rs")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
WB = "/usr/lib/code-server/lib/vscode/out/vs/code/browser/workbench/workbench.html"
IMG_TOOL = "/usr/libexec/mios/mios-vscode-custom-css"
IMG_MIOSD = "/usr/bin/miosd"
IMG_CSS = "/usr/share/mios/themes/code-server-terminal.css"
ARGS = {"MIOS_CODE_SERVER_VERSION": ("image.sidecars", "code_server"),
        "CODE_SERVER_SCROLLBAR_PX": ("theme.edge", "code_server_scrollbar_px"),
        "CODE_SERVER_PERIMETER_PX": ("theme.edge", "code_server_perimeter_px"),
        "MIOS_IDE_SYSTEM_ROOT": ("ide", "system_root")}

# Measured once each in code-server 4.139.1 lib/vscode/out/vs/code/browser/workbench/workbench.js.
JS_SCROLLBAR = 'get scrollbarWidth(){return this._configurationService.getValue("workbench.experimental.modernUI")===!0?10:14}'
JS_PERIMETER = ("var L0e=4,fGn=0,vGn=4,Wre=0;function Hre(s){return s.isModernUICompact()?fGn:L0e}"
                "function P0e(s){return s.isModernUICompact()?vGn:L0e}")
HTML = ('<!DOCTYPE html>\n<html>\n<head>\n<meta charset="utf-8" />\n<link rel="stylesheet" href="{{WORKBENCH_WEB_BASE_URL}}'
        '/out/vs/code/browser/workbench/workbench.css">\n</head>\n<body aria-label="">\n</body>\n</html>\n')
START = "<!-- !! VSCODE-CUSTOM-CSS-START !! -->"


def _sha(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def _read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def _bash_directory(path):
    """Let Bash name the directory: Windows may dispatch Bash through WSL."""
    return subprocess.run(["bash", "-c", "pwd"], cwd=path, check=True,
                          capture_output=True, text=True).stdout.strip()


class TestDevcontainerLifecycle(unittest.TestCase):
    """Run the merged core hook against fake build/install commands."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="core-hook-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = _bash_directory(self.tmp)
        self.install_dir = self.root + "/installed tools"
        self.log = os.path.join(self.tmp, "calls.log")
        for directory in ("bin", "src/mios-rs", "tools/native", "runtime", ".devcontainer"):
            os.makedirs(os.path.join(self.tmp, directory), exist_ok=True)
        with open(os.path.join(self.tmp, "src/mios-rs/Cargo.toml"), "w") as fh:
            fh.write("# fixture\n")
        for name in ("cargo", "install", "sudo", "miosd"):
            self.shim("bin/" + name,
                      'printf "%s %s\\n" "' + name + '" "$*" >> "$CORE_LOG"\n'
                      'if [[ "' + name + '" == cargo && "${FAIL_BUILD:-}" == 1 ]]; then exit 71; fi\n')
        self.control_binary = self.root + "/custom target/release/miosd"
        self.native_binary = self.root + "/custom target/aarch64-unknown-linux-musl/release/mios-gen"
        for path in (self.control_binary, self.native_binary):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            Path(path).write_text("#!/bin/sh\nexit 0\n")
            os.chmod(path, 0o755)
        def artifact(path):
            return json.dumps({"reason": "compiler-artifact", "target": {
                "name": os.path.basename(path), "kind": ["bin"]}, "executable": path})
        self.shim("bin/cargo",
                  'printf "cargo %s\\n" "$*" >> "$CORE_LOG"\n'
                  '[[ "${FAIL_BUILD:-}" != 1 ]] || exit 71\n'
                  'case "$PWD" in */src/mios-rs) printf "%s\\n" '
                  + shlex.quote(artifact(self.control_binary)) + ' ;;\n'
                  '*/tools/native) [[ "${FAIL_BUILD:-}" != native ]] || exit 75\n'
                  'printf "%s\\n" ' + shlex.quote(artifact(self.native_binary)) + ' ;; esac\n'
                  'printf \'{"reason":"build-finished","success":true}\\n\'\n')
        self.shim("runtime/python", 'printf "runtime import\\n" >> "$CORE_LOG"\n')

    def shim(self, relative, body):
        path = os.path.join(self.tmp, relative)
        with open(path, "w", newline="\n") as fh:
            fh.write("#!/usr/bin/env bash\n" + body)
        os.chmod(path, 0o755)

    def run_core(self, fail=False, after=""):
        if not shutil.which("bash"):
            self.skipTest("bash is required for the lifecycle hook")
        source = _read(os.path.join(ROOT, ".devcontainer/boot-mios-systems.sh"))
        source = source.split('case "${1:-start}" in', 1)[0]
        source = "set -euo pipefail\n" + source[source.index("mios_platform() {"):]
        source = source.replace("local root=/workspaces/MiOS", f'local root="{self.root}"')
        source = source.replace("local install_dir=/opt/mios/bin", f'local install_dir="{self.install_dir}"')
        source = source.replace("local agent_pipe_python=/usr/lib/mios/agents/.venv/bin/python",
                                f'local agent_pipe_python="{self.root}/runtime/python"')
        prefix = (f'export PATH="{self.root}/bin:$PATH"\n'
                  f'export CORE_LOG="{self.root}/calls.log"\n'
                  f'export CORE_INSTALL_DIR="{self.install_dir}"\n'
                  f'export FAIL_BUILD={"native" if fail == "native" else 1 if fail else 0}\n')
        # Send bytes: Windows text-mode pipes turn LF into CRLF, which Bash
        # treats as part of option names (including pipefail).
        result = subprocess.run(["bash", "-s"], input=(prefix + source + "\nmios_core\n" + after).encode(),
                                capture_output=True,
                                env=dict(os.environ))
        result.stdout = result.stdout.decode()
        result.stderr = result.stderr.decode()
        calls = _read(self.log).splitlines() if os.path.isfile(self.log) else []
        return result, calls

    def test_builds_both_workspaces_before_installing(self):
        result, calls = self.run_core()
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("runtime import", calls[0])
        builds = [line for line in calls if line.startswith("cargo ")]
        self.assertEqual(["cargo build --locked --release --message-format=json-render-diagnostics",
                          "cargo build --locked --release --workspace --exclude mios-wallpaperd --message-format=json-render-diagnostics"], builds)
        self.assertLess(calls.index(builds[-1]), next(i for i, line in enumerate(calls) if line.startswith("sudo ")))
        self.assertIn("sudo install -m 0755 " + self.control_binary + " " + self.install_dir + "/miosd", calls)
        self.assertIn("sudo install -m 0755 " + self.native_binary + " " + self.install_dir + "/mios-gen", calls)
        self.assertEqual("miosd --help", calls[-1])

    def test_core_uses_fresh_tools_before_image_tools(self):
        """Install into scratch paths, then execute fresh tools over stale PATH entries."""
        for path in (self.control_binary, self.native_binary):
            Path(path).write_text('#!/usr/bin/env bash\nprintf "fresh %s %s\\n" '
                                  '"${0##*/}" "$*" >> "$CORE_LOG"\n')
        self.shim("bin/mios-gen", 'echo "stale image tool invoked" >&2; exit 78\n')
        self.shim("bin/sudo",
                  'printf "sudo %s\\n" "$*" >> "$CORE_LOG"\n'
                  'case "$1" in\n'
                  'install)\n'
                  '  dest="${!#}"\n'
                  '  [[ "$dest" == "$CORE_INSTALL_DIR" || "$dest" == "$CORE_INSTALL_DIR/"* ]] || exit 76\n'
                  '  if [[ "$2" == -d ]]; then mkdir -p "$dest"; else cp "$4" "$5"; chmod 0755 "$5"; fi ;;\n'
                  'ln) : ;;\n'
                  '*) exit 77 ;; esac\n')
        result, calls = self.run_core(after='mios-gen --help\nprintf "native-bin %s\\n" "${MIOS_NATIVE_BIN_DIR:-}"\n')
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertIn("fresh miosd --help", calls)
        self.assertEqual("fresh mios-gen --help", calls[-1])
        self.assertIn("native-bin " + self.install_dir, result.stdout)

    def test_remote_profiles_select_fresh_native_catalog(self):
        for relative in (".devcontainer/devcontainer.json", ".devcontainer/artifact-builder/devcontainer.json"):
            with self.subTest(profile=relative):
                doc = json.loads(_read(os.path.join(ROOT, relative)))
                self.assertEqual({"PATH": "/opt/mios/bin:${containerEnv:PATH}",
                                  "MIOS_NATIVE_BIN_DIR": "/opt/mios/bin"}, doc["remoteEnv"])

    def test_build_failure_stops_before_install(self):
        result, calls = self.run_core(fail=True)
        self.assertEqual(71, result.returncode, result.stderr)
        self.assertFalse(any(line.startswith("sudo ") for line in calls), calls)
        self.assertEqual(1, sum(line.startswith("cargo ") for line in calls))

    def test_native_build_failure_stops_before_install(self):
        result, calls = self.run_core(fail="native")
        self.assertEqual(75, result.returncode, result.stderr)
        self.assertFalse(any(line.startswith("sudo ") for line in calls), calls)
        self.assertEqual(2, sum(line.startswith("cargo ") for line in calls))

    def test_missing_artifact_receipts_stop_before_install(self):
        self.shim("bin/cargo", 'printf \'{"reason":"build-finished","success":true}\\n\'\n')
        result, calls = self.run_core()
        self.assertEqual(1, result.returncode, result.stderr)
        self.assertIn("Cargo did not report the required", result.stderr)
        self.assertFalse(any(line.startswith("sudo ") for line in calls), calls)

    def test_missing_runtime_fails_before_build(self):
        os.unlink(os.path.join(self.tmp, "runtime/python"))
        result, calls = self.run_core()
        self.assertEqual(1, result.returncode)
        self.assertIn("Missing agent-pipe runtime", result.stderr)
        self.assertEqual([], calls)

    def run_post_start(self, gateway_status=0):
        """Run the real post-start body without installs or background servers."""
        source = _read(os.path.join(ROOT, ".devcontainer/boot-mios-systems.sh"))
        source = source.split('case "${1:-start}" in', 1)[0]
        source = "set -euo pipefail\n" + source[source.index("mios_platform() {"):]
        source = source.replace("/workspaces/MiOS", self.root)
        source = source.replace("/workspaces/-dev-loop", self.root + "/missing-dev-loop")
        self.shim("bin/agy", "exit 0\n")
        # A listening socket takes the existing-server branch without launching
        # a process. No HTTP/application readiness is inferred from this socket.
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            port = listener.getsockname()[1]
            self.shim("bin/python3",
                      'printf "python3 %s\\n" "$*" >> "$CORE_LOG"\n'
                      'case "$1" in */mios-toml-get) printf "%s\\n" "' + str(port) + '" ;;\n'
                      '*) echo "unexpected Python entrypoint: $1" >&2; exit 72 ;; esac\n')
            self.shim(".devcontainer/mios-agent-pipe-dev",
                      'printf "gateway %s\\n" "$*" >> "$CORE_LOG"\n'
                      '[[ "$1" == check ]] || exit 73\n'
                      'exit "${GATEWAY_STATUS}"\n')
            env = dict(os.environ, PATH=self.root + "/bin:" + os.environ["PATH"],
                       CORE_LOG=self.root + "/calls.log", GATEWAY_STATUS=str(gateway_status))
            result = subprocess.run(["bash", "-s"],
                                    input=(source + "\nmios_post_start\n").encode(),
                                    capture_output=True, env=env)
        result.stdout = result.stdout.decode()
        result.stderr = result.stderr.decode()
        calls = _read(self.log).splitlines() if os.path.isfile(self.log) else []
        return result, calls

    def test_post_start_checks_shipped_gateway_without_missing_harness(self):
        result, calls = self.run_post_start()
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertEqual("gateway check", calls[-1])
        self.assertIn("Ready for agent dispatch", result.stdout)

    def test_post_start_gateway_failure_is_fatal(self):
        result, calls = self.run_post_start(gateway_status=74)
        self.assertEqual(74, result.returncode, result.stderr)
        self.assertEqual("gateway check", calls[-1])
        self.assertNotIn("Ready for agent dispatch", result.stdout)


class TestCodeServerBake(unittest.TestCase):

    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.html = os.path.join(self.tmp, "workbench.html")
        self.js = os.path.join(self.tmp, "workbench.js")
        self.css = os.path.join(self.tmp, "code-server-terminal.css")
        with open(self.html, "w") as f:
            f.write(HTML)
        with open(self.js, "w") as f:
            f.write("var a=1;" + JS_PERIMETER + ";class X{" + JS_SCROLLBAR + "}")
        shutil.copyfile(CSS, self.css)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def run_tool(self, *args, env=None):
        r = subprocess.run(["bash", MIOSD_SH, "mios-vscode-custom-css", *args], capture_output=True, text=True, env=env)
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())  # names the build command
        return r

    def bake(self, cmd="patch", sb="0", pm="0"):
        return self.run_tool(cmd, "--target", self.html, "--css", self.css, "--scrollbar-px", sb, "--perimeter-px", pm)

    def test_patch_then_verify(self):
        r = self.bake()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        js = _read(self.js)
        self.assertIn("===!0?0:14}", js)
        self.assertIn("vGn=0,Wre=0", js)
        html = _read(self.html)
        self.assertEqual(html.count(START), 1)
        self.assertIn(_read(CSS), html)
        self.assertIn("--modern-ui-floating-card-outer-margin:0px", html)
        self.assertNotIn("file://", html)
        r = self.bake("verify")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_remote_fonts_use_same_origin_static_assets_and_verify_bytes(self):
        tool = _load_tool()
        from unittest.mock import patch
        faces = []
        for weight in (400, 700):
            path = os.path.join(self.tmp, f"face-{weight}.otf")
            Path(path).write_bytes(b"OTTO" + bytes(str(weight), "ascii"))
            faces.append((path, weight))
        with patch.object(tool, "WEB_FONT_FACES", faces):
            tool.bake_workbench(self.html, self.css, 0, 0)
            html = _read(self.html)
            self.assertNotIn("data:font", html)
            self.assertEqual(html.count("as=\"font\""), 2)
            for source, weight in faces:
                data = Path(source).read_bytes()
                name = f"mios-geist-mono-nerd-{weight}-{hashlib.sha256(data).hexdigest()}.otf"
                self.assertIn(tool.WEB_FONT_URL + name, html)
                self.assertEqual(Path(self.tmp, name).read_bytes(), data)
                self.assertIn(f"font-weight:{weight}", html)
            self.assertEqual(tool.verify_workbench(self.html, self.css, 0, 0), [])
            os.unlink(os.path.join(self.tmp, name))
            self.assertTrue(any("static font missing" in e for e in tool.verify_workbench(self.html, self.css, 0, 0)))
            tool.bake_workbench(self.html, self.css, 0, 0)
            self.assertEqual(tool.verify_workbench(self.html, self.css, 0, 0), [])
            Path(self.tmp, name).write_bytes(b"tampered")
            self.assertTrue(any("static font missing or differs" in e for e in tool.verify_workbench(self.html, self.css, 0, 0)))

    def test_value_is_the_flag_not_a_literal(self):
        self.assertEqual(self.bake(sb="3", pm="2").returncode, 0)
        js = _read(self.js)
        self.assertIn("===!0?3:14}", js)
        self.assertIn("vGn=2,Wre=0", js)
        self.assertEqual(self.bake("verify", sb="3", pm="2").returncode, 0)

    def test_rebake_is_idempotent_and_replaces_block(self):
        self.assertEqual(self.bake().returncode, 0)
        before = (_sha(self.html), _sha(self.js))
        self.assertEqual(self.bake().returncode, 0)
        self.assertEqual((_sha(self.html), _sha(self.js)), before)
        with open(self.css, "a") as f:
            f.write("\n/* changed */\n")
        self.assertEqual(self.bake().returncode, 0)
        html = _read(self.html)
        self.assertEqual(html.count(START), 1)
        self.assertIn("/* changed */", html)
        self.assertEqual(self.bake("verify").returncode, 0)

    def test_verify_catches_edited_block(self):
        self.assertEqual(self.bake().returncode, 0)
        html = _read(self.html)
        planted = re.sub(r"padding-left:[^;]*;", "padding-left: 20px;", html, count=1)
        self.assertNotEqual(planted, html)
        with open(self.html, "w") as f:
            f.write(planted)
        r = self.bake("verify")
        self.assertEqual(r.returncode, 1)
        self.assertIn("code-server workbench.html: injected block differs", r.stdout + r.stderr)

    def test_verify_catches_wrong_values(self):
        self.assertEqual(self.bake().returncode, 0)
        r = self.bake("verify", sb="5", pm="7")
        self.assertEqual(r.returncode, 1)
        out = r.stdout + r.stderr
        self.assertIn("code-server workbench.js: scrollbarWidth ModernUI=0 want 5", out)
        self.assertIn("code-server workbench.js: COMPACT_FLOATING_PANEL_OUTER_MARGIN=0 want 7", out)

    def test_verify_unbaked_tree_fails(self):
        r = self.bake("verify")
        self.assertEqual(r.returncode, 1)
        self.assertIn("scrollbarWidth ModernUI=10 want 0", r.stdout + r.stderr)

    def _assert_anchor_failure(self, needle):
        before = (_sha(self.html), _sha(self.js))
        r = self.bake()
        out = r.stdout + r.stderr
        self.assertEqual(r.returncode, 2, out)
        self.assertIn("anchor not found", out)
        self.assertIn(needle, out)
        self.assertEqual((_sha(self.html), _sha(self.js)), before, "a failed bake wrote a file")

    def test_real_anchor_must_be_found(self):
        # The fixture carries the real 4.139.1 anchor; a tool whose anchor drifted must fail, not return 0.
        r = self.bake()
        out = r.stdout + r.stderr
        if r.returncode != 0:
            self.fail(f"patch of the measured 4.139.1 anchor exited {r.returncode}: {out.strip()}")

    def test_moved_scrollbar_anchor_fails_loud(self):
        with open(self.js, "w") as f:
            f.write(JS_PERIMETER + JS_SCROLLBAR.replace("?10:14", "?10:15"))
        self._assert_anchor_failure("get scrollbarWidth")

    def test_duplicate_scrollbar_anchor_fails_loud(self):
        with open(self.js, "a") as f:
            f.write(JS_SCROLLBAR)
        self._assert_anchor_failure("get scrollbarWidth")

    def test_moved_perimeter_anchor_fails_loud(self):
        with open(self.js, "w") as f:
            f.write(JS_PERIMETER.replace("vGn=4", "vGn=6") + JS_SCROLLBAR)
        self._assert_anchor_failure("COMPACT_FLOATING_PANEL_OUTER_MARGIN")

    def test_missing_js_fails_loud(self):
        os.unlink(self.js)
        r = self.bake()
        self.assertEqual(r.returncode, 2)
        self.assertIn("anchor not found", r.stdout + r.stderr)

    def test_head_anchor_must_be_unique(self):
        for body in (HTML.replace("</head>", ""), HTML.replace("</head>", "</head></head>")):
            with open(self.html, "w") as f:
                f.write(body)
            self._assert_anchor_failure(": </head>")

    def test_defaults_resolve_from_theme_edge(self):
        toml = os.path.join(self.tmp, "mios.toml")
        with open(toml, "w") as f:
            f.write("[theme.edge]\ncode_server_scrollbar_px = 4\ncode_server_perimeter_px = 1\n")
        env = dict(os.environ, MIOS_VENDOR_TOML=toml, MIOS_HOST_TOML=os.path.join(self.tmp, "none-host.toml"),
                   MIOS_USER_TOML=os.path.join(self.tmp, "none-user.toml"),
                   MIOS_VENDOR_TOML_D=os.path.join(self.tmp, "none.d"))
        r = self.run_tool("patch", "--target", self.html, "--css", self.css, env=env)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("===!0?4:14}", _read(self.js))
        self.assertIn("vGn=1,", _read(self.js))

    def test_unpatch_restores_upstream(self):
        before = (_sha(self.html), _sha(self.js))
        self.assertEqual(self.bake().returncode, 0)
        self.assertNotEqual((_sha(self.html), _sha(self.js)), before)
        r = self.run_tool("unpatch", "--target", self.html)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual((_sha(self.html), _sha(self.js)), before)

    def test_retired_fallbacks_are_gone(self):
        """No other stylesheet stands in for a missing one, and no xterm.css is patched."""
        self.assertFalse(os.path.exists(os.path.join(ROOT, "usr/share/mios/theme/code-server-terminal.css")))
        xterm = os.path.join(self.tmp, "xterm.css")
        with open(xterm, "w") as f:
            f.write(".xterm{padding:4px}")
        paths = (self.html, self.js, xterm)
        before = [_sha(p) for p in paths]
        css = _read(self.css)
        os.unlink(self.css)
        r = self.bake()
        self.assertEqual(r.returncode, 2)
        self.assertIn(f"stylesheet not found: {self.css}", r.stdout + r.stderr)
        self.assertEqual([_sha(p) for p in paths], before)
        with open(self.css, "w") as f:
            f.write(css)
        self.assertEqual(self.bake().returncode, 0)
        self.assertEqual(_sha(xterm), before[2])


def _load_ci_suites():
    loader = importlib.machinery.SourceFileLoader("ci_suites", os.path.join(ROOT, "tools/ci-suites.py"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


DEV_CF = os.path.join(ROOT, ".devcontainer/Containerfile")
TOOLS_PHASE = os.path.join(ROOT, "automation/59-tools.sh")
NATIVE_PHASE = os.path.join(ROOT, "automation/55-native-build.sh")
AGENT_PHASE = os.path.join(ROOT, "automation/72-hermes-agent.sh")
OS_CF = os.path.join(ROOT, "Containerfile")


class TestHermesInstallSafety(unittest.TestCase):
    """Execute stage 72's source checks and installer argv in disposable fixtures."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-hermes-install-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.stage = _read(AGENT_PHASE)

    def function(self, name):
        return re.search(r"(?ms)^" + name + r"\(\) \{.*?^\}", self.stage).group(0)

    def run_shell(self, code, **env):
        return subprocess.run(["bash", "-eu", "-c", 'mios_err() { echo "$*" >&2; }; mios_log() { :; }; mios_warn() { :; };\n' + code],
                              env=dict(os.environ, **env), capture_output=True, text=True)

    def test_live_existing_venv_is_refused_before_mutation(self):
        for kind in ("directory", "symlink"):
            with self.subTest(kind=kind):
                target = self.root / kind
                target.mkdir() if kind == "directory" else target.symlink_to(self.root / "absent")
                marker = self.root / (kind + "-mutated")
                code = self.function("_guard_live_agent_venv") + '\n_guard_live_agent_venv\ntouch "$MARKER"'
                r = self.run_shell(code, MIOS_LIVE_APPLY="1", VENV_DIR=str(target), MARKER=str(marker))
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("refusing in-place", r.stderr)
                self.assertFalse(marker.exists())
                self.assertTrue(target.exists() or target.is_symlink())
        self.assertLess(self.stage.index("\n_guard_live_agent_venv\n"), self.stage.index('install -d -m 0755 "${AGENTS_ROOT}"'))

    def test_full_archive_validation_rejects_truncation_before_extraction(self):
        archive = self.root / "source.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            data = b"[project]\nname='fixture'\n"
            member = tarfile.TarInfo("fixture/pyproject.toml")
            member.size = len(data)
            tar.addfile(member, io.BytesIO(data))
        original = archive.read_bytes()
        marker = self.root / "extracted"
        code = self.function("_validate_hermes_tar") + '\n_validate_hermes_tar "$ARCHIVE"\ntouch "$MARKER"'
        env = dict(ARCHIVE=str(archive), MARKER=str(marker))
        self.assertEqual(self.run_shell(code, **env).returncode, 0)
        marker.unlink()
        archive.write_bytes(original[:-8])  # all members exist; the gzip trailer is missing.
        r = self.run_shell(code, **env)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("Invalid Hermes source archive", r.stderr)
        self.assertFalse(marker.exists())
        self.assertLess(self.stage.index("_validate_hermes_tar /usr/share"),
                        self.stage.index('install -d -m 0755 "${AGENTS_ROOT}"'))

    def test_failed_pip_preserves_existing_venv_bytes(self):
        venv = self.root / "venv"
        venv.mkdir()
        marker = venv / "adopted-runtime"
        marker.write_bytes(b"keep-existing-runtime")
        branch = re.search(r'(?ms)^if \[ -z "\$\{_venv_pip_ok\}" \]; then\n.*?^fi', self.stage).group(0)
        r = self.run_shell(branch, VENV_DIR=str(venv), _venv_pip_ok="")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("pip install failed", r.stderr)
        self.assertTrue(marker.is_file(), "failed pip deleted the adopted runtime")
        self.assertEqual(marker.read_bytes(), b"keep-existing-runtime")

    def test_directory_source_uses_persistent_editable_argv(self):
        source = self.root / "unpacked source"
        source.mkdir()
        (source / "pyproject.toml").write_text("[project]\nname='fixture'\n")
        target = self.root / "persistent source"
        target.mkdir()
        selection = self.stage[self.stage.index('# Upstream refuses wheel/sdist'):self.stage.index('"${VENV_DIR}/bin/pip" install')]
        r = self.run_shell(selection + '\nprintf "%s\\n" "${INSTALL_TARGET[@]}"',
                           LOCAL_SOURCE=str(source), VENV_ROOT=str(target))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.splitlines(), ["-e", str(target)])
        self.assertEqual((target / "pyproject.toml").read_bytes(), (source / "pyproject.toml").read_bytes())

    def test_pip_receives_editable_path_as_one_argument(self):
        venv = self.root / "venv"
        (venv / "bin").mkdir(parents=True)
        calls = self.root / "pip-args.json"
        pip = venv / "bin/pip"
        pip.write_text("#!" + sys.executable + "\nimport json,os,sys\nopen(os.environ['CALLS'],'w').write(json.dumps(sys.argv[1:]))\n")
        pip.chmod(0o755)
        command = re.search(r'(?ms)^    if "\$\{VENV_DIR\}/bin/pip" install.*?\| tail -8; then', self.stage).group(0)
        target = self.root / "persistent source"
        code = 'INSTALL_TARGET=(-e "$TARGET"); _REQ_ARGS=(); _pa=""; PIP_CONSTRAINTS_ARG="";\n' + command + '\n :; fi'
        r = self.run_shell(code, VENV_DIR=str(venv), TARGET=str(target), CALLS=str(calls))
        self.assertEqual(r.returncode, 0, r.stderr)
        args = json.loads(calls.read_text())
        index = args.index("-e")
        self.assertEqual(args[index + 1], str(target))
        self.assertNotIn("--ignore-requires-python", args)

    def _run_pip_retry_loop(self, online):
        """Run stage 72's pip retry loop with a stub pip that fails attempt 1; return each attempt's argv."""
        venv = self.root / ("venv-online" if online else "venv-offline")
        (venv / "bin").mkdir(parents=True)
        calls = self.root / ("calls-online.jsonl" if online else "calls-offline.jsonl")
        pip = venv / "bin/pip"
        pip.write_text("#!" + sys.executable + "\nimport json,os,sys\n"
                       "p=os.environ['CALLS']\n"
                       "n=sum(1 for _ in open(p)) if os.path.exists(p) else 0\n"
                       "open(p,'a').write(json.dumps(sys.argv[1:])+'\\n')\n"
                       "sys.exit(1 if n == 0 else 0)\n")
        pip.chmod(0o755)
        loop = re.search(r'(?ms)^_venv_pip_ok=""\n.*?^done\n', self.stage).group(0)
        code = ('set -o pipefail; sleep() { :; };\n'
                'INSTALL_TARGET=(-e "$TARGET"); _REQ_ARGS=(); PIP_CONSTRAINTS_ARG="";\n'
                'PIP_OFFLINE_ARGS="--no-index --find-links=/usr/share/mios/vendored/wheels/";\n'
                + loop + '[ -n "$_venv_pip_ok" ]\n')
        r = self.run_shell(code, VENV_DIR=str(venv), TARGET=str(self.root / "src"), CALLS=str(calls),
                           MIOS_ONLINE_BUILD="1" if online else "0")
        self.assertEqual(r.returncode, 0, r.stderr)
        return [json.loads(line) for line in calls.read_text().splitlines()]

    def test_offline_build_keeps_no_index_on_every_pip_retry(self):
        attempts = self._run_pip_retry_loop(online=False)
        self.assertEqual(len(attempts), 2, attempts)
        for i, argv in enumerate(attempts, 1):
            self.assertIn("--no-index", argv,
                          f"offline build pip attempt {i} dropped --no-index (would reach the package index): {argv}")

    def test_online_build_retry_may_drop_no_index(self):
        attempts = self._run_pip_retry_loop(online=True)
        self.assertEqual(len(attempts), 2, attempts)
        self.assertIn("--no-index", attempts[0])
        self.assertNotIn("--no-index", attempts[1])
        self.assertIn("--find-links=/usr/share/mios/vendored/wheels/", attempts[1])

    def test_import_proof_accepts_persistent_layout_and_refuses_missing_foreign_modules(self):
        source = self.root / "persistent source"
        foreign = self.root / "persistent source-foreign"
        for root in (source, foreign):
            for mod in ("hermes_cli", "gateway"):
                (root / mod).mkdir(parents=True)
                (root / mod / "__init__.py").write_text("")
        venv = self.root / "venv"
        (venv / "bin").mkdir(parents=True)
        (venv / "bin/python3").symlink_to(sys.executable)
        code = self.function("_check_hermes_imports") + '\n_check_hermes_imports'
        env = dict(VENV_DIR=str(venv), VENV_ROOT=str(source), PYTHONPATH=str(source))
        r = self.run_shell(code, **env)
        self.assertEqual(r.returncode, 0, r.stderr)
        (source / "gateway/__init__.py").unlink()
        (source / "gateway").rmdir()
        r = self.run_shell(code, **env)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("gateway", r.stderr)
        r = self.run_shell(code, **{**env, "PYTHONPATH": str(foreign)})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not under", r.stderr)

    def test_import_proof_refuses_unsupported_python_minor(self):
        venv = self.root / "venv"
        (venv / "bin").mkdir(parents=True)
        interpreter = venv / "bin/python3"
        interpreter.write_text("#!" + sys.executable + "\nimport sys\nsys.version_info=(3,14)\nexec(sys.stdin.read())\n")
        interpreter.chmod(0o755)
        code = self.function("_check_hermes_imports") + '\n_check_hermes_imports'
        r = self.run_shell(code, VENV_DIR=str(venv), VENV_ROOT=str(self.root / "source"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("Python >=3.11,<3.14", r.stderr)


class TestHermesDashboardArtifact(unittest.TestCase):
    """Exercise the real publisher and unit condition without an upstream launch."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-hermes-dashboard-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.source = self.root / "paired backend"
        self.built = self.source / "hermes_cli/web_dist"
        self.built.mkdir(parents=True)
        (self.built / "assets").mkdir()
        (self.built / "index.html").write_text('<html><script type="module" src="/assets/index.js"></script><link rel="stylesheet" href="/assets/index.css"></html>')
        (self.built / "assets/index.js").write_text('console.log("real compiled fixture")')
        (self.built / "assets/index.css").write_text('body{margin:0}')
        for rel in ("hermes_cli/main.py", "hermes_cli/web_server.py", "web/package.json", "package-lock.json"):
            file = self.source / rel
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text("{}" if rel.endswith(".json") else "# paired source\n")
        self.destination = self.root / "published SPA"
        self.stage = _read(AGENT_PHASE)
        self.unit = tomllib.loads(_read(TOML))["units"]["hermes-dashboard.service"]["Service"]

    def function(self, name):
        return re.search(r"(?ms)^" + name + r"\(\) \{.*?^\}", self.stage).group(0)

    def run_shell(self, code, **env):
        prefix = 'mios_err() { echo "$*" >&2; }; mios_log() { :; }; mios_warn() { :; }; mios_ok() { :; };\n'
        return subprocess.run(["bash", "-eu", "-c", prefix + code],
                              env=dict(os.environ, **env), capture_output=True, text=True)

    def publish(self):
        return self.run_shell(self.function("_install_hermes_dashboard_dist") +
                              '\n_install_hermes_dashboard_dist "$SOURCE" "$BUILT" "$DEST"',
                              SOURCE=str(self.source), BUILT=str(self.built), DEST=str(self.destination))

    def test_complete_artifact_replaces_atomically_with_paired_input_receipt(self):
        self.destination.mkdir()
        (self.destination / "old-only.js").write_bytes(b"retired")
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.destination / "old-only.js").exists())
        receipt = json.loads((self.destination / "mios-dashboard-artifact.json").read_text())
        self.assertEqual(receipt["source_inputs_sha256"]["hermes_cli/main.py"], _sha(self.source / "hermes_cli/main.py"))
        self.assertEqual(receipt["source_inputs_sha256"]["package-lock.json"], _sha(self.source / "package-lock.json"))
        self.assertEqual(receipt["assets"]["assets/index.js"]["sha256"], _sha(self.destination / "assets/index.js"))
        self.assertEqual(stat.S_IMODE(self.destination.stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE((self.destination / "assets/index.js").stat().st_mode), 0o644)
        self.assertEqual(list(self.root.glob(".mios-hermes-dashboard-*")), [])

    def test_stub_missing_and_escaping_assets_preserve_existing_artifact(self):
        self.destination.mkdir()
        sentinel = self.destination / "adopted-artifact"
        sentinel.write_bytes(b"preserve")
        index = self.built / "index.html"
        variants = {
            "stub": "<html>API only; use curl</html>",
            "missing": '<script type="module" src="/assets/missing.js"></script>',
            "external": '<script src="https://example.invalid/assets/app.js"></script>',
            "escape": '<script src="/assets/../../outside.js"></script>',
        }
        for name, html in variants.items():
            with self.subTest(name=name):
                index.write_text(html)
                result = self.publish()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(sentinel.read_bytes(), b"preserve")
                self.assertFalse((self.destination / "mios-dashboard-artifact.json").exists())

    def test_empty_or_symlinked_assets_are_rejected_before_replacement(self):
        js = self.built / "assets/index.js"
        js.write_bytes(b"")
        self.assertNotEqual(self.publish().returncode, 0)
        js.unlink()
        outside = self.root / "outside.js"
        outside.write_bytes(b"outside")
        js.symlink_to(outside)
        self.assertNotEqual(self.publish().returncode, 0)
        self.assertFalse(self.destination.exists())

    def test_runtime_probe_skips_absent_stub_and_unreferenced_assets_without_imports(self):
        runtime = self.root / "venv"
        venv.EnvBuilder(with_pip=False).create(runtime)
        python = runtime / "bin/python3"
        purelib = Path(subprocess.check_output([str(python), "-I", "-B", "-c", "import sysconfig; print(sysconfig.get_paths()['purelib'])"], text=True).strip())
        for name in ("hermes_cli", "gateway"):
            (purelib / name).mkdir()
            (purelib / name / "__init__.py").write_text('raise RuntimeError("application code must not be imported")\n')
        for rel in ("hermes_cli/main.py", "hermes_cli/web_server.py"):
            (purelib / rel).write_bytes((self.source / rel).read_bytes())
        argv = shlex.split(self.unit["ExecCondition"])
        argv[0] = str(python)
        env = dict(os.environ, HERMES_WEB_DIST=str(self.destination))
        def probe():
            return subprocess.run(argv, env=env, capture_output=True, text=True)
        self.assertEqual(probe().returncode, 1)
        self.destination.mkdir()
        (self.destination / "index.html").write_text("API only")
        (self.destination / "assets").mkdir()
        (self.destination / "assets/unreferenced.js").write_text("unused")
        (self.destination / "mios-dashboard-artifact.json").write_text("{}")
        result = probe()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("requires a real built SPA", result.stderr)
        self.assertEqual(self.publish().returncode, 0)
        result = probe()
        self.assertEqual(result.returncode, 0, result.stderr)
        (purelib / "hermes_cli/web_server.py").write_text("# different backend\n")
        self.assertEqual(probe().returncode, 1)
        (purelib / "hermes_cli/web_server.py").write_bytes((self.source / "hermes_cli/web_server.py").read_bytes())
        (self.destination / "assets/index.js").write_bytes(b"")
        self.assertEqual(probe().returncode, 1)
        self.assertEqual(self.unit["Environment#4"], "HERMES_WEB_DIST=/usr/share/mios/hermes-agent/web_dist")
        self.assertNotIn("web_dist_stub", self.unit["Environment#4"])

    def test_builder_context_uses_natural_name_and_refuses_host_or_other_container(self):
        marker = self.root / "context-fixture"
        code = self.function("_guard_hermes_dashboard_build").replace('"/run/.containerenv"', json.dumps(str(marker)))
        for body, expected in (("", 1), ('engine="podman-6.2"\nname="other"\n', 1),
                               ('engine="podman-6.2"\nname="podman-MiOS-DEV-../outside"\n', 1),
                               ('engine="podman-6.2"\nname="podman-MiOS-DEV"\n', 0),
                               ('engine="buildah-1"\nname="mios-working-container"\n', 0)):
            with self.subTest(body=body):
                marker.write_text(body)
                result = self.run_shell(code + "\n_guard_hermes_dashboard_build")
                self.assertEqual(result.returncode, expected, result.stderr)

    def test_build_uses_same_vendor_tree_and_frozen_workspace_lock(self):
        bins = self.root / "bin"
        bins.mkdir()
        calls = self.root / "calls.jsonl"
        npm = bins / "npm"
        npm.write_text("#!" + sys.executable + "\nimport json,os,sys\nwith open(os.environ['CALLS'],'a') as f:f.write(json.dumps({'cwd':os.getcwd(),'args':sys.argv[1:]})+'\\n')\n")
        npm.chmod(0o755)
        node = bins / "node"
        node.write_text("#!/bin/sh\nexit 0\n")
        node.chmod(0o755)
        code = self.function("_install_hermes_dashboard_dist") + "\n" + self.function("_BUILD_SPA") + '\n_guard_hermes_dashboard_build() { :; }; _hermes_dashboard_dist_root() { printf "%s" "$DEST"; };\n_BUILD_SPA'
        result = self.run_shell(code, PATH=str(bins) + os.pathsep + os.environ["PATH"], CALLS=str(calls),
                                VENV_ROOT=str(self.source), STAGE_ROOT=ROOT, DEST=str(self.destination))
        self.assertEqual(result.returncode, 0, result.stderr)
        recorded = [json.loads(line) for line in calls.read_text().splitlines()]
        self.assertEqual([x["cwd"] for x in recorded], [str(self.source), str(self.source)])
        self.assertEqual(recorded[0]["args"], ["ci", "--workspace=web", "--include-workspace-root=false", "--ignore-scripts", "--no-audit", "--no-fund"])
        self.assertEqual(recorded[1]["args"], ["run", "build", "--workspace=web"])
        self.assertNotIn("git clone", self.function("_BUILD_SPA"))
        self.assertTrue((self.destination / "mios-dashboard-artifact.json").is_file())

    def prebuilt(self):
        self.assertEqual(self.publish().returncode, 0)
        archive = self.root / "paired-spa.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            for path in sorted(self.destination.rglob("*")):
                tar.add(path, arcname=str(path.relative_to(self.destination)), recursive=False)
        return archive

    def install_prebuilt(self, archive, digest=None):
        code = self.function("_install_hermes_dashboard_dist") + "\n" + self.function("_install_prebuilt_hermes_dashboard_dist")
        code += '\n_install_prebuilt_hermes_dashboard_dist "$SOURCE" "$ARCHIVE" "$DIGEST" "$DEST"'
        return self.run_shell(code, SOURCE=str(self.source), ARCHIVE=str(archive),
                              DIGEST=digest or _sha(archive), DEST=str(self.destination))

    def test_prebuilt_installs_real_paired_artifact_without_node_or_npm(self):
        archive = self.prebuilt()
        original = (self.destination / "mios-dashboard-artifact.json").read_bytes()
        (self.destination / "obsolete").write_text("old")
        result = self.install_prebuilt(archive)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.destination / "mios-dashboard-artifact.json").read_bytes(), original)
        self.assertFalse((self.destination / "obsolete").exists())
        self.assertNotIn("npm", self.function("_install_prebuilt_hermes_dashboard_dist"))

    def test_prebuilt_wrong_digest_backend_and_assets_preserve_existing(self):
        archive = self.prebuilt()
        sentinel = self.destination / "operator-artifact"
        sentinel.write_text("keep")
        self.assertNotEqual(self.install_prebuilt(archive, "0" * 64).returncode, 0)
        backend = self.source / "hermes_cli/web_server.py"
        old = backend.read_bytes()
        backend.write_text("# changed backend\n")
        self.assertNotEqual(self.install_prebuilt(archive).returncode, 0)
        backend.write_bytes(old)
        with tarfile.open(archive) as tar:
            members = [(m, tar.extractfile(m).read() if m.isfile() else None) for m in tar]
        with tarfile.open(archive, "w:gz") as tar:
            for member, body in members:
                if member.name == "assets/index.js":
                    body = b"tampered asset"
                    member.size = len(body)
                tar.addfile(member, io.BytesIO(body) if body is not None else None)
        self.assertNotEqual(self.install_prebuilt(archive).returncode, 0)
        self.assertEqual(sentinel.read_text(), "keep")

    def test_prebuilt_rejects_traversal_links_and_incomplete_inventory(self):
        archive = self.prebuilt()
        sentinel = self.destination / "operator-artifact"
        sentinel.write_text("keep")
        for name, kind in (("../escaped", tarfile.REGTYPE), ("/absolute", tarfile.REGTYPE),
                           ("assets/link", tarfile.SYMTYPE), ("assets/link", tarfile.LNKTYPE)):
            with self.subTest(name=name, kind=kind):
                member = tarfile.TarInfo(name)
                member.type = kind
                member.linkname = "../../outside"
                with tarfile.open(archive, "w:gz") as tar:
                    tar.addfile(member, io.BytesIO(b""))
                self.assertNotEqual(self.install_prebuilt(archive).returncode, 0)
                self.assertEqual(sentinel.read_text(), "keep")
        self.assertFalse((self.root / "escaped").exists())


class TestDevImageWiring(unittest.TestCase):
    """The dev container IS [image].ref: its Containerfile adds wiring only, so every
    component it used to install by hand must come from the OS image pipeline."""

    def setUp(self):
        with open(TOML, "rb") as f:
            data = tomllib.load(f)
            self.ref = data["image"]["ref"]
            self.ci_ref = data["ci"]["fedora"]["image"]
        self.ci = _load_ci_suites()

    def test_dev_containerfile_is_the_image(self):
        self.assertEqual(self.ci.devcontainer_violations(_read(DEV_CF), self.ref), [])

    def test_dev_containerfile_mutants_fail(self):
        cf = _read(DEV_CF)
        mutants = {
            "an install": cf + "RUN dnf install -y htop\n",
            "a hand-built code-server": cf + "RUN rpm -Uvh https://example.invalid/code-server-4.0.0-amd64.rpm\n",
            "a toolchain": cf + "RUN rustup-init -y\n",
            "a hardcoded image": cf.replace("FROM ${MIOS_IMAGE_REF}", "FROM " + self.ref),
            "the CI harness": cf.replace("FROM ${MIOS_IMAGE_REF}", "FROM " + self.ci_ref),
            "a stale default": cf.replace("MIOS_IMAGE_REF=" + self.ref, "MIOS_IMAGE_REF=ghcr.io/mios-dev/mios:0.2.4"),
            "files from the context": cf + "COPY usr/ /usr/\n",
        }
        for name, text in mutants.items():
            with self.subTest(name):
                self.assertNotEqual(text, cf, name)
                self.assertNotEqual(self.ci.devcontainer_violations(text, self.ref), [], name)

    def test_dev_image_pulls_a_released_repository(self):
        """[image].ref and the Containerfile default name a published, verified repository."""
        with open(TOML, "rb") as f:
            image = tomllib.load(f)["image"]
        default = self.ci.devcontainer_arg_default(_read(DEV_CF))
        self.assertEqual(default, image["ref"])
        self.assertIn(self.ci.image_repository(image["ref"]), image["released"])
        self.assertEqual(self.ci.image_release_violations(image, default), [])

    def test_unreleased_consumer_mutants_fail(self):
        """A consumer on a not-yet-released publication target fails before a build tries it."""
        with open(TOML, "rb") as f:
            image = tomllib.load(f)["image"]
        # The pre-release state of a registry migration: the target is not recorded yet.
        image = {**image, "released": [r for r in image["released"] if r != image["name"]]
                 or ["ghcr.io/example-released/mios"]}
        target = image["name"] + ":" + image["tag"]
        mutants = {
            "ref on the publication target": ({**image, "ref": target}, None),
            "Containerfile default on the publication target": (image, target),
            "a digest-pinned publication target": ({**image, "ref": image["name"] + "@sha256:" + "0" * 64}, None),
            "no release record": ({k: v for k, v in image.items() if k != "released"}, None),
            "an empty release record": ({**image, "released": []}, None),
            "a release record that is not a list": ({**image, "released": image["name"]}, None),
        }
        for name, (img, default) in mutants.items():
            with self.subTest(name):
                self.assertNotEqual(self.ci.image_release_violations(img, default), [], name)
        cf = _read(DEV_CF).replace("MIOS_IMAGE_REF=" + self.ref, "MIOS_IMAGE_REF=ghcr.io/example/mios:0.1")
        self.assertNotEqual(cf, _read(DEV_CF))
        self.assertEqual(self.ci.devcontainer_arg_default(cf), "ghcr.io/example/mios:0.1")
        # Recording the target as released is what lets the consumer move: the gate
        # reads the record, it does not ban the owner.
        moved = {**image, "ref": target, "released": image["released"] + [image["name"]]}
        self.assertEqual(self.ci.image_release_violations(moved, target), [])

    def test_setup_verify_is_fatal_and_install_is_reported(self):
        sh = _read(os.path.join(ROOT, ".devcontainer/setup-devcontainer.sh"))
        verify = [ln for ln in sh.splitlines() if ln.startswith("vscode_css verify ")]
        self.assertEqual(len(verify), 1)
        self.assertNotIn("||", verify[0])
        self.assertNotIn("install --all || true", sh)
        self.assertIn("custom-css extension install failed (exit", sh)

    def test_post_start_binds_loopback_from_ports(self):
        sh = _read(os.path.join(ROOT, ".devcontainer/boot-mios-systems.sh"))
        self.assertIn("ports code_server", sh)
        self.assertIn("127.0.0.1", sh)
        self.assertIsNone(re.search(r"\b8900\b|\b8080\b", sh), "a code-server port literal in boot-mios-systems.sh")

    def test_lifecycle_uses_checkout_helpers(self):
        """The helpers live in the workspace checkout now; nothing installs them into /usr/local/bin."""
        for rel in (".devcontainer/boot-mios-systems.sh", ".devcontainer/setup-devcontainer.sh"):
            sh = _read(os.path.join(ROOT, rel))
            self.assertNotIn("/usr/local/bin/mios-root-overlay", sh, rel)
            self.assertIsNone(re.search(r"(?m)^\s*mios-agent-pipe-dev\b", sh), f"{rel} relies on an installed helper")


class TestOsImageProvides(unittest.TestCase):
    """Where the OS image pipeline now provides what the old dev Containerfile installed by hand."""

    def test_code_server_is_baked_by_the_tools_phase(self):
        self.assertEqual(code_server_violations(_read(TOOLS_PHASE)), [])

    def test_code_server_mutants_fail(self):
        sh = _read(TOOLS_PHASE)
        mutants = {
            "no verify": sh.replace(f'{IMG_TOOL} verify', f'{IMG_TOOL} true'),
            "masked patch": sh.replace('patch "${_cs_bake[@]}"', 'patch "${_cs_bake[@]}" || true'),
            "a version literal": sh.replace('dnf install -y "$_cs_rpm"',
                                            'dnf install -y "${_cs_dl}/code-server-4.139.1-amd64.rpm"'),
            "an unpinned fetch": sh.replace('mios_pinned_asset code_server "$want"',
                                            'mios_fetch_gh_release_asset code_server "$want"'),
            "no SSOT pin": sh.replace("_toml_get image.sidecars code_server", "echo ghcr.io/coder/code-server:latest"),
        }
        for name, text in mutants.items():
            with self.subTest(name):
                self.assertNotEqual(text, sh, name)
                self.assertNotEqual(code_server_violations(text), [], name)

    def test_tools_phase_runs_in_every_profile(self):
        with open(TOML, "rb") as f:
            data = tomllib.load(f)
        names = {p["name"]: p for p in data["build"]["phases"]["list"]}
        self.assertTrue(names["tools"]["fatal"])
        self.assertIn("tools", data["profiles"]["core"]["phases"])
        self.assertTrue(data["profiles"]["full"]["all"])

    def test_native_toolchain_is_provisioned_by_the_os_build(self):
        self.assertEqual(rust_toolchain_violations(_read(NATIVE_PHASE), _read(OS_CF)), [])

    def test_toolchain_mutants_fail(self):
        sh, cf = _read(NATIVE_PHASE), _read(OS_CF)
        call = "    bash /tmp/build/automation/55-native-build.sh --toolchain; \\\n"
        self.assertIn(call, cf)
        mutants = {
            "never called": (sh, cf.replace(call, "")),
            "called before rustup-init is installed": (sh, cf.replace(call, "").replace(
                "    install_packages_strict base; \\\n", "    install_packages_strict base; \\\n" + call)),
            "literal target": (sh.replace('"$(get build.native.linux.targets "$(uname -m)")"',
                                          '"x86_64-unknown-linux-musl"'), cf),
            "literal home": (sh.replace('"$(get build.toolchain rustup_home)"', '"/usr/lib/mios/rustup"'), cf),
            "unverified std": (sh.replace("libstd-*.rlib", "libcore-*.rlib"), cf),
            "unverified linker": (sh.replace("/bin/${linker}", "/bin/ld"), cf),
        }
        for name, (s, c) in mutants.items():
            with self.subTest(name):
                self.assertNotEqual((s, c), (sh, cf), name)
                self.assertNotEqual(rust_toolchain_violations(s, c), [], name)

    def test_login_env_puts_the_image_toolchain_first(self):
        """The tracked etc/profile.d/50-mios.sh consolidation: RUSTUP_HOME and the proxies' PATH come from the SSOT
        homes only when that toolchain exists; otherwise the environment is untouched."""
        if not shutil.which("sh"):
            self.skipTest("POSIX sh is required")
        src = _read(os.path.join(ROOT, "etc/profile.d/50-mios.sh"))
        fn = re.search(r"(?ms)^_mios_rust_env\(\) \{.*?^\}", src).group(0)
        with tempfile.TemporaryDirectory() as tmp:
            root = _bash_directory(tmp)
            os.makedirs(os.path.join(tmp, "rustup/toolchains"))
            os.makedirs(os.path.join(tmp, "cargo/bin"))
            rustup = os.path.join(tmp, "cargo/bin/rustup")
            with open(rustup, "w") as f:
                f.write("#!/bin/sh\n")
            os.chmod(rustup, 0o755)
            probe = fn + '\n_mios_rust_env\nprintf "%s|%s\\n" "${RUSTUP_HOME:-}" "${PATH%%:*}"\n'
            for home, want in ((f"{root}/rustup", f"{root}/rustup|{root}/cargo/bin"), (f"{root}/missing", "|/usr/bin")):
                with self.subTest(home=home):
                    env = {"PATH": "/usr/bin:/bin", "MIOS_BUILD_TOOLCHAIN_RUSTUP_HOME": home,
                           "MIOS_BUILD_TOOLCHAIN_CARGO_HOME": f"{root}/cargo"}
                    out = subprocess.run(["sh", "-c", probe], capture_output=True, text=True, env=env).stdout.strip()
                    self.assertEqual(out, want)

    def test_core_bakes_the_agent_catalog_without_hermes(self):
        # The IDE is the core image plus account wiring: the tools phase, which the core profile
        # runs, bakes the agent CLIs; the hermes-agent phase (not a core phase) keeps Hermes.
        install = "mios-mcp-server --agent-cli --install"
        tools = _read(os.path.join(ROOT, "automation/59-tools.sh"))
        self.assertIn(install, tools)
        self.assertIn('_in_build_profile "agent_cli"', tools)
        self.assertNotIn(install, _read(AGENT_PHASE))
        self.assertNotIn(install, _read(os.path.join(ROOT, "usr/share/mios/base/Containerfile")))
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            ssot = tomllib.load(f)
        core = ssot["profiles"]["core"]
        self.assertIn("tools", core["phases"])
        self.assertNotIn("hermes-agent", core["phases"])
        self.assertTrue({"agent_cli", "agent_cli_build"} <= set(core["package_sections"]))
        hermes = next(t for t in ssot["agent_cli"]["tools"] if t["name"] == "hermes")
        self.assertTrue(hermes.get("system_owned"), "the CLI installer leaves Hermes to its own phase")
        # The devcontainer still provisions on a base without the catalog, and skips a baked one.
        dev = _read(os.path.join(ROOT, "usr/libexec/mios/mios-dev-agents"))
        self.assertIn(install, dev)
        self.assertRegex(dev, r'if \[\[ ! -x "\$prefix/npm/bin/codex"')
        for path in (DEV_CF, os.path.join(ROOT, ".devcontainer/codespaces/startup.sh")):
            self.assertIn("mios-dev-agents", _read(path))
        # Download caches never stay in the layer.
        self.assertIn('rm -rf -- "$_ac_prefix/cache" /root/.npm', tools)

    def test_an_older_npm_install_no_longer_hides_the_trusted_cli(self):
        loader = importlib.machinery.SourceFileLoader("mios_mcp_wrappers", os.path.join(ROOT, "usr/libexec/mios/mios-mcp-server"))
        server = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(server)
        with tempfile.TemporaryDirectory() as local:
            payload = os.path.join(local, "lib/node_modules/@vendor/tool/bin")
            os.makedirs(payload)
            os.makedirs(os.path.join(local, "bin"))
            open(os.path.join(payload, "tool.js"), "w").close()
            for name, target in (("tool", "../lib/node_modules/@vendor/tool/bin/tool.js"), ("other", "/usr/bin/true")):
                os.symlink(target, os.path.join(local, "bin", name))
                server._drop_shadowing_cli({"name": name, "package": "@vendor/tool"}, local)
            self.assertEqual(os.listdir(os.path.join(local, "bin")), ["other"])
            self.assertTrue(os.path.exists(os.path.join(payload, "tool.js")))
        with open(server.__file__, encoding="utf-8") as fh:
            projection = fh.read().split("def _project_agent_wrappers", 1)[1].split("\ndef ", 1)[0]
        self.assertIn("_drop_shadowing_cli(row)", projection)

    def test_package_and_mcp_sets_are_os_sections(self):
        self.assertRegex(_read(os.path.join(ROOT, "automation/05-repos.sh")),
                         r"for _build_section in [^;]*\bdevcontainer\b")
        cf = _read(OS_CF)
        self.assertIn("install_packages_strict mcp", cf)
        self.assertIn("mios-mcp-server --install-native", cf)


def code_server_violations(text):
    """Every way the tools phase fails to bake the SSOT-pinned ([build.pins] digest), patched and verified code-server."""
    errs = []
    if "set -euo pipefail" not in text:
        errs.append("59-tools.sh: not set -euo pipefail")
    installs = [ln for ln in text.splitlines() if "dnf install" in ln and (".rpm" in ln or "_cs_rpm" in ln)]
    if len(installs) != 1:
        errs.append(f"59-tools.sh: {len(installs)} code-server RPM installs, expected 1")
    elif not re.search(r'dnf install -y "\$_cs_rpm"\s*$', installs[0]):
        errs.append("59-tools.sh: the RPM installed is not the one [build.pins.code_server] proved")
    if not re.search(r'(?m)^\s*mios_pinned_asset code_server "\$want"', text):
        errs.append("59-tools.sh: the RPM is not fetched through [build.pins.code_server]")
    for key in ("image.sidecars code_server", "theme.edge code_server_scrollbar_px", "theme.edge code_server_perimeter_px"):
        if key not in text:
            errs.append(f"59-tools.sh: no read of {key}")
    lines = text.splitlines()
    patch = [i for i, ln in enumerate(lines) if ln.startswith(f'{IMG_TOOL} patch "${{_cs_bake[@]}}"')]
    verify = [i for i, ln in enumerate(lines) if ln.startswith(f'{IMG_TOOL} verify "${{_cs_bake[@]}}"')]
    if len(patch) != 1 or len(verify) != 1 or patch[0] > verify[0]:
        errs.append("59-tools.sh: the workbench is not patched, then verified, once each")
    for i in patch + verify:
        if "||" in lines[i]:
            errs.append("59-tools.sh: a bake step's failure is masked")
    if re.search(r"code-server[-:/]v?\d+\.\d+\.\d+", text):
        errs.append("59-tools.sh: a code-server version literal")
    return errs


def rust_toolchain_violations(script, containerfile):
    """Every way the OS build fails to provision the SSOT Rust toolchain into the image."""
    errs = []
    m = re.search(r'(?ms)^if \[\[ "\$\{1:-\}" == --toolchain \]\]; then\n(.*?)^fi\n', script)
    if not m:
        return ["55-native-build.sh: no --toolchain mode"]
    block = m.group(1)
    for key in ("build.toolchain channel", "build.toolchain components", 'build.native.linux.targets "$(uname -m)"',
                "build.native.linux linker", "build.toolchain rustup_home", "build.toolchain cargo_home"):
        if key not in block:
            errs.append(f"55-native-build.sh --toolchain does not read {key} from the SSOT")
    if re.search(r"\b(x86_64|aarch64)-unknown-linux-\w+\b|\b1\.\d+\.\d+\b|/usr/lib/mios/(rustup|cargo)", block):
        errs.append("55-native-build.sh --toolchain names a target, version or home literal")
    if "rustup-init" not in block:
        errs.append("55-native-build.sh --toolchain never runs rustup-init")
    if "libstd-*.rlib" not in block or "/bin/${linker}" not in block:
        errs.append("55-native-build.sh --toolchain does not verify the target std and the linker")
    lines_no_comments = "\n".join(l for l in containerfile.splitlines() if not l.strip().startswith("#"))
    call = lines_no_comments.find("55-native-build.sh --toolchain")
    packages = lines_no_comments.find("install_packages_strict self-build;")
    if call == -1:
        errs.append("Containerfile never provisions the toolchain")
    elif packages == -1 or call < packages:
        errs.append("Containerfile provisions the toolchain before [packages.self-build] installs rustup-init")
    return errs


def containerfile_violations(text):
    """Every way the IDE layer's Containerfile fails to pin code-server or to bake and verify both patches."""
    errs = []
    lines = [ln.strip() for ln in text.replace("\\\n", " ").splitlines() if ln.strip() and not ln.lstrip().startswith("#")]
    froms = [i for i, ln in enumerate(lines) if ln.startswith("FROM ")]
    cs = [i for i in froms if "ghcr.io/coder/code-server" in lines[i]]
    if not cs:
        errs.append("ide/Containerfile: no FROM ghcr.io/coder/code-server")
    for i in cs:
        if not re.fullmatch(r"FROM ghcr\.io/coder/code-server:\$\{MIOS_CODE_SERVER_VERSION\}(?: AS [A-Za-z0-9_-]+)?", lines[i]):
            errs.append(f"ide/Containerfile: {lines[i]} (unpinned)")
        if "ARG MIOS_CODE_SERVER_VERSION" not in lines[:i]:
            errs.append("ide/Containerfile: ARG MIOS_CODE_SERVER_VERSION (no default) must precede the FROM")
    for ln in lines:
        if re.match(r"ARG (MIOS_CODE_SERVER_VERSION|CODE_SERVER_\w+_PX)=", ln):
            errs.append(f"ide/Containerfile: {ln} (a default bypasses the layered loader)")
    after = lines[cs[0] + 1:] if cs else lines
    for a in ("CODE_SERVER_SCROLLBAR_PX", "CODE_SERVER_PERIMETER_PX"):
        if f"ARG {a}" not in after:
            errs.append(f"ide/Containerfile: ARG {a} missing after FROM")
    for src in (IMG_MIOSD, IMG_CSS):
        if not any(re.fullmatch(rf"COPY --from=mios {re.escape(src)} \S+", ln) for ln in lines):
            errs.append(f"ide/Containerfile: COPY --from=mios {src} missing")
    runs = " ".join(ln for ln in lines if ln.startswith("RUN "))
    if f"wb={WB}" not in runs or 'test -f "$wb"' not in runs:
        errs.append(f"ide/Containerfile: test -f {WB} missing")
    for flag, arg in (("--scrollbar-px", "CODE_SERVER_SCROLLBAR_PX"), ("--perimeter-px", "CODE_SERVER_PERIMETER_PX")):
        if not re.search(rf'{flag} "\$\{{{arg}:\?\}}"', runs):
            errs.append(f"ide/Containerfile: {flag} not fed by a required ${{{arg}}}")
    if not re.search(rf"ln -sfn (?:\.\./\.\./|/usr/)bin/miosd {re.escape(IMG_TOOL)};", runs):
        errs.append(f"ide/Containerfile: {IMG_TOOL} is not made a link to miosd")
    for verb in ("patch", "verify"):
        if not re.search(rf';\s+{re.escape(IMG_TOOL)} {verb} "\$@"', runs):
            errs.append(f"ide/Containerfile: {IMG_TOOL} {verb} not run")
    return errs


def builder_violations(name, text):
    """A builder that does not pass every build arg from its mios-toml-get read, or the mios build-context."""
    errs = []
    for arg, (section, key) in ARGS.items():
        if arg not in text:
            errs.append(f"{name}: --build-arg {arg} missing")
        if not re.search(rf'{re.escape(section)}"?\)?[ ,]+"?{re.escape(key)}\b', text):
            errs.append(f"{name}: no mios-toml-get read of [{section}].{key}")
    if "mios=/" not in text or "--build-context" not in text:
        errs.append(f"{name}: --build-context mios=/ missing")
    if IMG_CSS not in text:
        errs.append(f"{name}: rebuild trigger ignores {IMG_CSS}")
    return errs


class TestIdeContainerfile(unittest.TestCase):

    def test_repo_containerfile_is_clean(self):
        self.assertEqual(containerfile_violations(_read(CF)), [])

    def test_the_layer_sits_on_the_devcontainer_and_keeps_only_a_verified_bake(self):
        lines = [ln.strip() for ln in _read(CF).replace("\\\n", " ").splitlines()
                 if ln.strip() and not ln.lstrip().startswith("#")]
        froms = [ln for ln in lines if ln.startswith("FROM ")]
        self.assertEqual(froms[-1], "FROM ${MIOS_IDE_BASE}", "the IDE layer must sit on the devcontainer image")
        self.assertIn("ARG MIOS_IDE_BASE", lines[:lines.index(froms[-1])])
        run = next(ln for ln in lines if ln.startswith("RUN --mount=type=bind,from=editor"))
        # The base's own code-server is kept only when it is the pinned version AND verifies.
        self.assertRegex(run, r'\[ "\$\(version /usr/lib/code-server\)" = "\$pinned" \]')
        self.assertIn('"$pinned" = "${MIOS_CODE_SERVER_VERSION:?}"', run)
        mutant = _read(CF).replace('[ "$(version /usr/lib/code-server)" = "$pinned" ] && ', "")
        self.assertNotEqual(mutant, _read(CF))
        self.assertNotRegex(mutant.replace("\\\n", " "), r'\[ "\$\(version /usr/lib/code-server\)" = "\$pinned" \]')

    def test_the_war_room_no_longer_bakes_code_server(self):
        agents = _read(os.path.join(ROOT, "usr/share/mios/agents/Containerfile"))
        self.assertIn("ide/Containerfile: no FROM ghcr.io/coder/code-server", containerfile_violations(agents))

    def test_latest_is_named(self):
        text = re.sub(r"(?m)^FROM ghcr\.io/coder/code-server:.*$", "FROM ghcr.io/coder/code-server:latest", _read(CF))
        self.assertIn("ide/Containerfile: FROM ghcr.io/coder/code-server:latest (unpinned)", containerfile_violations(text))

    def test_stage_alias_does_not_hide_an_unpinned_image(self):
        text = re.sub(r"(?m)^FROM ghcr\.io/coder/code-server:.*$", "FROM ghcr.io/coder/code-server:latest AS editor", _read(CF))
        self.assertIn("ide/Containerfile: FROM ghcr.io/coder/code-server:latest AS editor (unpinned)", containerfile_violations(text))

    def test_the_tool_never_arrives_without_its_program(self):
        """The tool is a link to miosd: a copied link alone names nothing in the image."""
        text = _read(CF)
        copied = text.replace(f"COPY --from=mios {IMG_MIOSD} {IMG_MIOSD}", f"COPY --from=mios {IMG_TOOL} {IMG_TOOL}")
        self.assertIn(f"ide/Containerfile: COPY --from=mios {IMG_MIOSD} missing", containerfile_violations(copied))
        unlinked = text.replace(f"ln -sfn ../../bin/miosd {IMG_TOOL}; ", "")
        self.assertIn(f"ide/Containerfile: {IMG_TOOL} is not made a link to miosd", containerfile_violations(unlinked))

    def test_setup_runs_the_css_tool_without_a_built_miosd(self):
        """A checkout with no built miosd falls back to the image's tool; a failure of the tool itself does not."""
        sh = _read(os.path.join(ROOT, ".devcontainer/setup-devcontainer.sh"))
        function = re.search(r"(?ms)^vscode_css\(\) \{.*?^\}", sh).group()
        with tempfile.TemporaryDirectory() as tmp:
            image = os.path.join(tmp, "image-tool")
            with open(image, "w", encoding="utf-8") as fh:
                fh.write('#!/bin/sh\necho "image $*"\n')
            os.chmod(image, 0o755)
            launcher = os.path.join(tmp, "MiOS/tools/lib/miosd.sh")
            os.makedirs(os.path.dirname(launcher))
            script = function.replace(IMG_TOOL, image) + "\nset -e\nvscode_css verify 'a b'\necho went on\n"
            for body, want, code in ((None, "image verify a b\nwent on\n", 0),
                                     ("exit 127", "image verify a b\nwent on\n", 0),
                                     ('echo "built $*"', "built mios-vscode-custom-css verify a b\nwent on\n", 0),
                                     ("exit 1", "", 1)):
                with self.subTest(launcher=body):
                    if body:
                        with open(launcher, "w", encoding="utf-8") as fh:
                            fh.write(body + "\n")
                    r = subprocess.run(["bash", "-c", script], capture_output=True, text=True,
                                       env={**os.environ, "WORKSPACE_DIR": tmp})
                    self.assertEqual((r.stdout, r.returncode), (want, code), r.stderr)

    def test_missing_verify_is_named(self):
        text = _read(CF).replace(f'{IMG_TOOL} verify "$@"', "true")
        self.assertIn(f"ide/Containerfile: {IMG_TOOL} verify not run", containerfile_violations(text))

    def test_defaulted_arg_is_named(self):
        text = _read(CF).replace("ARG CODE_SERVER_PERIMETER_PX\n", "ARG CODE_SERVER_PERIMETER_PX=4\n")
        self.assertTrue(any("CODE_SERVER_PERIMETER_PX=4" in e for e in containerfile_violations(text)))


class TestBuilders(unittest.TestCase):

    # The one builder is miosd (`build-if-missing ide`); its SSOT reads, pin refusal and the
    # devcontainer -> layer order are unit-tested in main.rs (ide_builds_*, ide_refuses_*).
    def test_the_builder_is_clean(self):
        self.assertEqual(builder_violations("miosd main.rs", _read(MAIN_RS)), [])

    def test_dropped_arg_is_named(self):
        text = _read(MAIN_RS).replace("CODE_SERVER_PERIMETER_PX=", "X=")
        self.assertIn("miosd main.rs: --build-arg CODE_SERVER_PERIMETER_PX missing", builder_violations("miosd main.rs", text))

    def test_the_war_room_builder_bakes_no_code_server(self):
        firstboot = _read(os.path.join(ROOT, "usr/libexec/mios/mios-agents-firstboot.sh"))
        for leftover in ("MIOS_CODE_SERVER_VERSION", "--build-context", "code-server-mobile-settings"):
            self.assertNotIn(leftover, firstboot)

    def test_the_war_room_keeps_its_image_when_a_rebuild_fails(self):
        """The service restarted without end on a host that had an image but could not rebuild it."""
        stubs = "logger() { :; }; podman() { return \"$ABSENT\"; }; miosd() { return 1; }; export -f logger podman miosd\n"
        script = os.path.join(ROOT, "usr/libexec/mios/mios-agents-firstboot.sh")
        for absent in (0, 1):
            run = subprocess.run(["bash", "-c", stubs + 'bash "$0"', script], capture_output=True, text=True,
                                 env=dict(os.environ, ABSENT=str(absent)))
            self.assertEqual((run.returncode, "running the existing image" in run.stderr), (absent, not absent), run)


class TestDevcontainerPublicationSmoke(unittest.TestCase):
    """Exercise the actual publication gate across a private container boundary."""

    def _run(self, fault="", revision="", collision=False, minimum=4, dirty="", doc=None, containerfile=None):
        with tempfile.TemporaryDirectory(prefix="mios-devcontainer-publication-") as tmp:
            root = Path(tmp)
            (root / "usr/share/mios").mkdir(parents=True)
            (root / ".devcontainer").mkdir()
            (root / "usr/share/mios/mios.toml").write_text(
                "[identity]\nusername='developer'\n[bootstrap.dev_vm]\nminimum_cpus="
                + str(minimum) + "\n[ci]\nsuite_timeout_s=30\n")
            doc = doc or {"build": {"args": {"MIOS_IDENTITY_USERNAME": "developer"}}}
            (root / ".devcontainer/devcontainer.json").write_text(json.dumps(doc))
            (root / ".devcontainer/Containerfile").write_text(_read(DEV_CF) if containerfile is None else containerfile)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "add", "."], check=True)
            subprocess.run(["git", "-C", str(root), "-c", "user.name=MiOS",
                            "-c", "user.email=mios@example.invalid", "commit", "-qm", "fixture"], check=True)
            expected = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()
            if dirty:
                tracked = root / "usr/share/mios/mios.toml"
                tracked.write_text(tracked.read_text() + "# tracked fixture change\n")
                if dirty == "staged":
                    subprocess.run(["git", "-C", str(root), "add", str(tracked)], check=True)
            tools = root / "bin"
            tools.mkdir()
            calls = root / "calls.json"
            calls.write_text("[]")
            sudo = tools / "sudo"
            sudo.write_text("#!" + sys.executable + "\n" + r'''
import json,os,sys
from pathlib import Path
args=sys.argv[1:]
assert args[0]=="podman"
args=args[1:]
log=Path(os.environ["MIOS_SMOKE_CALLS"])
calls=json.loads(log.read_text());calls.append(args);log.write_text(json.dumps(calls))
fault=os.environ["MIOS_SMOKE_FAULT"]
if args[0]=="create":
    if os.environ["MIOS_SMOKE_COLLISION"]=="1": raise SystemExit(125)
    print("mios-fixture-container")
elif args[0]=="start":
    assert args==["start","mios-fixture-container"]
    if fault=="start": raise SystemExit(125)
elif args[0]=="exec":
    if "/usr/share/mios/source-revision" in args:
        if fault=="missing-revision": raise SystemExit(1)
        print(os.environ["MIOS_SMOKE_REVISION"])
    elif "/usr/share/mios/source-state" in args:
        if fault=="missing-state": raise SystemExit(1)
        print("dirty" if fault=="dirty-state" else "clean")
    elif "/run/mios-devcontainer-smoke/account-wiring.sh" in args:
        if fault=="account": raise SystemExit(7)
    elif "--user" in args:
        assert args[args.index("--user")+1]=="developer"
        if fault=="attach": raise SystemExit(7)
    else: raise AssertionError(args)
elif args[0]=="rm":
    assert args==["rm","--force","mios-fixture-container"]
else: raise AssertionError(args)
''')
            sudo.chmod(0o755)
            state = root / "mios-account-smoke"
            env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"],
                       MIOS_SMOKE_CALLS=str(calls), MIOS_SMOKE_FAULT=fault,
                       MIOS_SMOKE_COLLISION="1" if collision else "0",
                       MIOS_SMOKE_REVISION=revision or expected)
            script = 'source "$1"; mios_ci_require_cpus() { test "$2" -ge 4; }; mios_ci_verify_devcontainer_account "$2" localhost/mios:test "$3"'
            result = subprocess.run(["bash", "-c", script, "mios-publication",
                                     os.path.join(ROOT, "tools/lib/ci-runtime.sh"), str(root), str(state)],
                                    env=env, text=True, capture_output=True)
            wired = (state / "account-wiring.sh").read_text() if (state / "account-wiring.sh").exists() else None
            receipt = (state / "verified-account.txt").read_text() if (state / "verified-account.txt").exists() else None
            return result, json.loads(calls.read_text()), wired, receipt, expected

    def test_current_source_and_actual_wrapper_run_reach_nonroot_attach(self):
        result, calls, wired, receipt, expected = self._run()
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        first = calls[0]
        self.assertEqual("create", first[0])
        self.assertIn("--pull=never", first)
        self.assertEqual("none", first[first.index("--network") + 1])
        self.assertEqual("4", first[first.index("--cpus") + 1])
        self.assertEqual("0:0", first[first.index("--user") + 1])
        actual = re.search(r"(?ms)^RUN (.*?)(?=^ENV )", _read(DEV_CF)).group(1).replace("\\\n", " ")
        self.assertEqual(actual, wired)
        self.assertTrue(any("--user" in call and "developer" in call for call in calls[1:]))
        self.assertEqual(["rm", "--force", "mios-fixture-container"], calls[-1])
        self.assertIn("source_revision=" + expected, receipt)
        self.assertIn("remote_user=developer\nuid=1000\n", receipt)

    def test_missing_or_stale_source_proof_stops_before_account_mutation(self):
        for kwargs in ({"fault": "missing-revision"}, {"revision": "0" * 40},
                       {"fault": "missing-state"}, {"fault": "dirty-state"}):
            with self.subTest(kwargs=kwargs):
                result, calls, _, receipt, _ = self._run(**kwargs)
                self.assertNotEqual(0, result.returncode)
                self.assertFalse(any("/run/mios-devcontainer-smoke/account-wiring.sh" in call for call in calls))
                self.assertEqual("rm", calls[-1][0])
                self.assertIsNone(receipt)

    def test_failed_account_or_nonroot_attach_never_publishes_success_receipt(self):
        for fault in ("account", "attach"):
            with self.subTest(fault=fault):
                result, calls, _, receipt, _ = self._run(fault=fault)
                self.assertNotEqual(0, result.returncode)
                self.assertIsNone(receipt)
                self.assertEqual("rm", calls[-1][0])
                if fault == "account":
                    self.assertFalse(any("--user" in call for call in calls[1:]))

    def test_collision_is_preserved_and_invalid_cpu_floor_never_starts(self):
        result, calls, _, receipt, _ = self._run(collision=True)
        self.assertNotEqual(0, result.returncode)
        self.assertEqual(["create"], [call[0] for call in calls])
        self.assertIsNone(receipt)
        result, calls, _, _, _ = self._run(minimum=2)
        self.assertNotEqual(0, result.returncode)
        self.assertEqual([], calls)

    def test_literal_remote_user_or_fixed_image_user_never_starts_a_probe(self):
        """Attach must select the account the image's own build created: a devcontainer.json
        literal, or a Containerfile that ends on a fixed USER, refuses publication."""
        literal = {"remoteUser": "developer", "build": {"args": {"MIOS_IDENTITY_USERNAME": "developer"}}}
        fixed = _read(DEV_CF).replace("USER ${MIOS_IDENTITY_USERNAME:-1000}\n", "USER 1000\n")
        self.assertNotEqual(fixed, _read(DEV_CF))
        for kwargs, message in (({"doc": literal}, "must not name a remoteUser"),
                                ({"containerfile": fixed}, "must end as USER")):
            with self.subTest(message=message):
                result, calls, _, receipt, _ = self._run(**kwargs)
                self.assertNotEqual(0, result.returncode)
                self.assertIn(message, result.stderr)
                self.assertEqual([], calls)
                self.assertIsNone(receipt)

    def test_failed_start_cleans_only_the_successfully_created_id(self):
        result, calls, _, receipt, _ = self._run(fault="start")
        self.assertNotEqual(0, result.returncode)
        self.assertEqual(["create", "start", "rm"], [call[0] for call in calls])
        self.assertEqual(["rm", "--force", "mios-fixture-container"], calls[-1])
        self.assertIsNone(receipt)

    def test_tracked_checkout_changes_never_start_a_publication_probe(self):
        for dirty in ("unstaged", "staged"):
            with self.subTest(dirty=dirty):
                result, calls, _, receipt, _ = self._run(dirty=dirty)
                self.assertNotEqual(0, result.returncode)
                self.assertIn("Tracked checkout changes", result.stderr)
                self.assertEqual([], calls)
                self.assertIsNone(receipt)

    def test_source_proof_uses_context_git_and_refuses_an_unresolvable_worktree(self):
        producer = next(line.strip().removesuffix("\\").strip().removesuffix(";")
                        for line in _read(OS_CF).splitlines()
                        if "git -c safe.directory=/ctx -C /ctx rev-parse --verify" in line)
        with tempfile.TemporaryDirectory(prefix="mios-source-proof-") as tmp:
            root = Path(tmp) / "checkout"
            root.mkdir()
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "-c", "user.name=MiOS",
                            "-c", "user.email=mios@example.invalid", "commit", "--allow-empty",
                            "-qm", "fixture"], check=True)
            expected = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()
            proof = Path(tmp) / "source-revision"
            command = producer.replace("/ctx", shlex.quote(str(root))).replace(
                "/usr/share/mios/source-revision", shlex.quote(str(proof)))
            result = subprocess.run(["bash", "-c", command], text=True, capture_output=True)
            self.assertEqual(0, result.returncode, result.stderr)
            self.assertEqual(expected, proof.read_text().strip())
            broken = Path(tmp) / "unresolvable-worktree"
            broken.mkdir()
            (broken / ".git").write_text("gitdir: /nonexistent/mios-source-control\n")
            command = producer.replace("/ctx", shlex.quote(str(broken))).replace(
                "/usr/share/mios/source-revision", shlex.quote(str(proof)))
            result = subprocess.run(["bash", "-c", command], text=True, capture_output=True)
            self.assertNotEqual(0, result.returncode)
            self.assertNotEqual(expected, proof.read_text().strip())

    def test_partial_context_records_dirty_copied_inputs_without_rejecting_local_builds(self):
        source = _read(OS_CF)
        start = source.index("    git -c safe.directory=/ctx -C /ctx rev-parse --verify")
        producer = source[start:source.index("    dnf clean all;", start)].replace("\\\n", " ")
        with tempfile.TemporaryDirectory(prefix="mios-context-source-state-") as tmp:
            root = Path(tmp) / "context"
            (root / "usr").mkdir(parents=True)
            tracked = root / "usr/probe"
            tracked.write_text("clean\n")
            omitted = root / "README.md"
            omitted.write_text("intentionally absent from the ctx COPY stage\n")
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "add", "."], check=True)
            subprocess.run(["git", "-C", str(root), "-c", "user.name=MiOS",
                            "-c", "user.email=mios@example.invalid", "commit", "-qm", "fixture"], check=True)
            # Omitted tracked paths must not make the partial readonly context dirty.
            omitted.unlink()
            proof, state = Path(tmp) / "revision", Path(tmp) / "state"
            command = producer.replace("/ctx", shlex.quote(str(root))).replace(
                "/usr/share/mios/source-revision", shlex.quote(str(proof))).replace(
                "/usr/share/mios/source-state", shlex.quote(str(state)))
            result = subprocess.run(["bash", "-c", command], text=True, capture_output=True)
            self.assertEqual(0, result.returncode, result.stderr)
            self.assertEqual("clean", state.read_text().strip())
            for staged in (False, True):
                tracked.write_text("dirty\n")
                if staged:
                    subprocess.run(["git", "-C", str(root), "add", str(tracked)], check=True)
                result = subprocess.run(["bash", "-c", command], text=True, capture_output=True)
                self.assertEqual(0, result.returncode, result.stderr)
                self.assertEqual("dirty", state.read_text().strip())
            tracked.unlink()
            result = subprocess.run(["bash", "-c", command], text=True, capture_output=True)
            self.assertEqual(0, result.returncode, result.stderr)
            self.assertEqual("dirty", state.read_text().strip())

    def test_context_provenance_covers_every_copied_tracked_input(self):
        source = _read(OS_CF)
        ctx = source.split("FROM scratch AS ctx", 1)[1].split("\nFROM ", 1)[0]
        copied = {}
        for line in ctx.splitlines():
            if line.startswith("COPY "):
                _, path, destination = line.split()
                if path not in (".git", ".staged-portal/"):
                    copied[path] = destination
        for path, destination in copied.items():
            self.assertEqual("/ctx/" + path, destination)
        check = re.search(r"if git -c safe.directory=/ctx -C /ctx diff --quiet --no-ext-diff HEAD -- (.*?); then",
                          source.replace("\\\n", " "), re.S)
        self.assertIsNotNone(check)
        self.assertEqual(set(copied), set(check.group(1).split()))
        self.assertIn("Containerfile", copied)

    def test_both_publishers_gate_the_actual_image_before_external_actions(self):
        for relative, external in (
            (".github/workflows/mios-ci.yml", "      - name: Push the image"),
            (".forgejo/workflows/build-mios.yml", "      - name: Record the tag"),
        ):
            source = _read(os.path.join(ROOT, relative))
            gate = source.index("mios_ci_verify_devcontainer_account . localhost/mios:latest")
            self.assertLess(gate, source.index(external))
        source = _read(OS_CF)
        proof = source.index("> /usr/share/mios/source-revision")
        self.assertLess(source.index("git -c safe.directory=/ctx -C /ctx rev-parse --verify 'HEAD^{commit}'"), proof)
        self.assertLess(proof, source.index("rm -rf /tmp/build"))


class TestDevcontainerAccountProvisioning(unittest.TestCase):
    """Run the real Containerfile account flow with a private passwd/tool boundary."""

    def _script(self):
        text = _read(DEV_CF)
        return re.search(r"(?ms)^RUN (.*?)(?=^ENV )", text).group(1).replace("\\\n", " ")

    def _run(self, requested="user", image_user="user", users=None, declared=True, fail="", missing=""):
        with tempfile.TemporaryDirectory(prefix="mios-devcontainer-account-") as tmp:
            root = Path(tmp)
            tools = root / "bin"
            tools.mkdir()
            sudoers = root / "sudoers.d"
            sudoers.mkdir()
            state = root / "accounts.json"
            state.write_text(json.dumps({"users": users or {}, "calls": []}))
            dispatcher = tools / "account-tool"
            dispatcher.write_text("#!" + sys.executable + "\n" + r'''
import json,os,shlex,sys
from pathlib import Path
p=Path(os.environ["MIOS_ACCOUNT_STATE"])
s=json.loads(p.read_text()); command=Path(sys.argv[0]).name; args=sys.argv[1:]
s["calls"].append([command,*args])
def save(): p.write_text(json.dumps(s))
def add(user): s["users"][user]={"uid":1000,"group":user,"home":"/var/home/"+user}
if command==os.environ.get("MIOS_ACCOUNT_FAIL"): save();raise SystemExit(7)
if command=="mios-subuid-alloc":
    if args[0]=="--user": print(args[1]+":100000:65536")
elif command=="mios-toml-get":
    print(os.environ["MIOS_IMAGE_USER"] if args[-1]=="username" else "/bin/bash")
elif command=="getent":
    kind,name=args
    found=next(((u,v) for u,v in s["users"].items() if (v["group"] if kind=="group" else u)==name or str(v["uid"])==name),None)
    if not found: save();raise SystemExit(2)
    u,v=found
    print(f'{u}:x:{v["uid"]}:1000:fixture:{v["home"]}:/bin/bash' if kind=="passwd" else f'{v["group"]}:x:1000:')
elif command=="id":
    u=args[-1]
    if u not in s["users"]: save();raise SystemExit(1)
    print(s["users"][u]["group"] if args[0]=="-gn" else s["users"][u]["uid"])
elif command=="systemd-sysusers":
    if args==["-"]:
        add(shlex.split(sys.stdin.read())[1])
    elif os.environ["MIOS_DECLARED"]=="1":
        add(os.environ["MIOS_IMAGE_USER"])
elif command=="usermod":
    user=args[args.index("--login")+1];old=args[-1]
    s["users"][user]=s["users"].pop(old);s["users"][user]["home"]=args[args.index("--home")+1]
elif command=="groupmod":
    old=args[-1];new=args[args.index("--new-name")+1]
    for v in s["users"].values():
        if v["group"]==old:v["group"]=new
elif command=="setpriv":
    user=args[args.index("--reuid")+1]
    assert s["users"][user]["uid"]==1000
    assert (Path(os.environ["MIOS_ACCOUNT_SUDOERS"])/"90-mios-devcontainer").read_text().startswith(user+" ALL=")
save()
''')
            dispatcher.chmod(0o755)
            for name in ("mios-toml-get", "getent", "id", "systemd-sysusers", "systemd-tmpfiles",
                         "usermod", "groupmod", "chage", "install", "cp", "chown", "visudo", "setpriv", "sudo", "mios-subuid-alloc"):
                if name != missing:
                    (tools / name).symlink_to(dispatcher.name)
            script = self._script().replace("/usr/libexec/mios/mios-toml-get", str(tools / "mios-toml-get"))
            script = script.replace("/usr/libexec/mios/mios-subuid-alloc", str(tools / "mios-subuid-alloc"))
            script = script.replace("/etc/sudoers.d", str(sudoers))
            script = script.replace("/etc/subuid", str(root / "subuid")).replace("/etc/subgid", str(root / "subgid"))
            env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"],
                       MIOS_IDENTITY_USERNAME=requested, MIOS_IMAGE_USER=image_user,
                       MIOS_ACCOUNT_STATE=str(state), MIOS_ACCOUNT_SUDOERS=str(sudoers),
                       MIOS_DECLARED="1" if declared else "0", MIOS_ACCOUNT_FAIL=fail)
            result = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
            return result, json.loads(state.read_text())

    def test_missing_base_account_helpers_fail_before_provisioning(self):
        for helper in ("mios-toml-get", "mios-subuid-alloc"):
            with self.subTest(helper=helper):
                result, state = self._run(missing=helper)
                self.assertNotEqual(0, result.returncode)
                self.assertIn("base image lacks required account helper", result.stderr)
                self.assertIn("publish the current full MiOS image", result.stderr)
                self.assertEqual([], state["calls"])
                self.assertEqual({}, state["users"])

    def test_missing_account_is_materialized_before_nonroot_selection(self):
        result, state = self._run()
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertEqual(1000, state["users"]["user"]["uid"])
        names = [c[0] for c in state["calls"]]
        self.assertLess(names.index("systemd-sysusers"), max(i for i, name in enumerate(names) if name == "getent"))
        self.assertEqual("setpriv", names[-1])
        self.assertEqual("${MIOS_IDENTITY_USERNAME:-1000}", re.findall(r"(?m)^USER (.*)$", _read(DEV_CF))[-1])

    def test_source_identity_replaces_only_the_known_stale_image_identity(self):
        result, state = self._run(requested="developer", image_user="image-user")
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertNotIn("image-user", state["users"])
        self.assertEqual(1000, state["users"]["developer"]["uid"])
        self.assertEqual("developer", state["users"]["developer"]["group"])

    def test_missing_sysusers_declaration_still_provisions_canonical_identity(self):
        result, state = self._run(requested="developer", declared=False)
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertEqual(1000, state["users"]["developer"]["uid"])

    def test_existing_canonical_account_is_preserved_without_replaying_sysusers(self):
        users = {"developer": {"uid": 1000, "group": "custom-group", "home": "/home/developer"}}
        result, state = self._run(requested="developer", image_user="image-user", users=users, declared=False)
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertEqual(users, state["users"])
        self.assertNotIn("usermod", [c[0] for c in state["calls"]])
        self.assertNotIn("systemd-sysusers", [c[0] for c in state["calls"]])

    def test_invalid_or_root_identity_is_rejected_before_account_changes(self):
        for name in ("root", "bad user", "0", "-option", "UPPER"):
            with self.subTest(name=name):
                result, state = self._run(requested=name)
                self.assertNotEqual(0, result.returncode)
                self.assertEqual(["mios-toml-get"], [c[0] for c in state["calls"]])

    def test_unrelated_uid_owner_is_not_renamed(self):
        users = {"someone-else": {"uid": 1000, "group": "someone-else", "home": "/home/someone-else"}}
        result, state = self._run(users=users, declared=False)
        self.assertNotEqual(0, result.returncode)
        self.assertIn("unrelated account", result.stderr)
        self.assertNotIn("usermod", [c[0] for c in state["calls"]])

    def test_wrong_uid_and_failed_account_or_sudo_setup_fail(self):
        users = {"user": {"uid": 2000, "group": "user", "home": "/home/user"}}
        result, _ = self._run(users=users, declared=False)
        self.assertNotEqual(0, result.returncode)
        self.assertIn("must own UID 1000", result.stderr)
        for command in ("systemd-sysusers", "visudo", "setpriv", "sudo", "mios-subuid-alloc"):
            with self.subTest(command=command):
                result, _ = self._run(fail=command)
                self.assertNotEqual(0, result.returncode)

    def test_both_profiles_attach_as_the_account_their_image_builds(self):
        """No profile names a remoteUser: the devcontainer CLI attaches as the image's last
        USER, which is the build argument the RUN provisions, projected from [identity]."""
        canonical = tomllib.loads(_read(os.path.join(ROOT, "usr/share/mios/mios.toml")))["identity"]["username"]
        self.assertEqual("${MIOS_IDENTITY_USERNAME:-1000}", re.findall(r"(?m)^USER (.*)$", _read(DEV_CF))[-1])
        for rel in (".devcontainer/devcontainer.json", ".devcontainer/artifact-builder/devcontainer.json"):
            with self.subTest(rel=rel):
                doc = json.loads(_read(os.path.join(ROOT, rel)))
                self.assertNotIn("remoteUser", doc)
                self.assertNotIn("containerUser", doc)
                self.assertEqual(canonical, doc["build"]["args"]["MIOS_IDENTITY_USERNAME"])
                self.assertNotEqual("root", canonical)


class TestDevcontainerAccountGuard(unittest.TestCase):
    """A container whose account differs from the vendor [identity].username stops and asks for a rebuild."""

    def _run(self, ssot_user, account, uid="1000", toml=True, inherited_layers=False, native_provider=False):
        source = _read(os.path.join(ROOT, ".devcontainer/boot-mios-systems.sh"))
        guard = re.search(r"(?ms)^mios_account_guard\(\) \{.*?^\}", source).group(0)
        with tempfile.TemporaryDirectory(prefix="mios-account-guard-") as tmp:
            root = Path(tmp) / "checkout"
            for rel in ("usr/libexec/mios/mios-toml-get", "usr/lib/mios/mios_toml.py"):
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(os.path.join(ROOT, rel), root / rel)
            (root / "usr/share/mios").mkdir(parents=True)
            if toml:
                (root / "usr/share/mios/mios.toml").write_text(f"[identity]\nusername = '{ssot_user}'\n")
            tools = Path(tmp) / "bin"
            tools.mkdir()
            (tools / "id").write_text('#!/bin/sh\ncase "$1" in -un) echo "$FAKE_USER" ;; -u) echo "$FAKE_UID" ;; *) exit 2 ;; esac\n')
            (tools / "id").chmod(0o755)
            # remoteEnv names a native catalog that a fresh container may not have yet.
            env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"], FAKE_USER=account,
                       FAKE_UID=uid, MIOS_NATIVE_BIN_DIR=str(Path(tmp) / "absent-native-catalog"))
            if inherited_layers:
                vendor = Path(tmp) / "host-vendor.toml"
                vendor.write_text("[identity]\nusername = 'host-user'\n")
                fragments = Path(tmp) / "host-vendor.d"
                fragments.mkdir()
                (fragments / "99-identity.toml").write_text("[identity]\nusername = 'fragment-user'\n")
                env.update(MIOS_VENDOR_TOML=str(vendor), MIOS_VENDOR_TOML_D=str(fragments),
                           MIOS_TOML=str(vendor), MIOS_TOML_ROOT=str(Path(tmp) / "host-root"))
            native_calls = Path(tmp) / "native-calls.json"
            if native_provider:
                native = root / "tools/native/target/release/mios-toml-get"
                native.parent.mkdir(parents=True)
                # Exercise the real delegator's native dispatch. The provider
                # uses the real shared vendor resolver, including its drop-ins,
                # so this boundary fixture also covers fallback semantics.
                native.write_text('''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
Path(os.environ["NATIVE_CALLS"]).write_text(json.dumps(sys.argv[1:]))
sys.path.insert(0, str(Path(os.environ["MIOS_TOML_ROOT"]) / "usr/lib/mios"))
import mios_toml
assert sys.argv[1:] == ["--vendor", "identity", "username"]
print(mios_toml.section(mios_toml.load_vendor(), "identity").get("username", ""))
''')
                native.chmod(0o755)
                env["NATIVE_CALLS"] = str(native_calls)
            script = "set -euo pipefail\n" + guard + '\nmios_account_guard "$1"\necho guard-passed\n'
            result = subprocess.run(["bash", "-c", script, "guard", str(root)], env=env,
                                    capture_output=True, text=True)
            if native_provider:
                self.assertTrue(native_calls.is_file(), "the real delegator did not invoke the native provider")
                self.assertEqual(["--vendor", "identity", "username"], json.loads(native_calls.read_text()))
            return result

    def test_matching_account_passes(self):
        result = self._run("fx-user", "fx-user")
        self.assertEqual(0, result.returncode, result.stderr)
        self.assertIn("guard-passed", result.stdout)

    def test_renamed_identity_stops_with_a_rebuild_instruction(self):
        result = self._run("fx-user", "user")
        self.assertNotEqual(0, result.returncode)
        self.assertNotIn("guard-passed", result.stdout)
        self.assertIn("runs as user (UID 1000), but [identity].username is fx-user", result.stderr)
        self.assertIn("rebuild the container", result.stderr)

    def test_wrong_uid_or_unresolved_identity_stops(self):
        for kwargs in (dict(ssot_user="fx-user", account="fx-user", uid="1001"),
                       dict(ssot_user="fx-user", account="fx-user", toml=False)):
            with self.subTest(kwargs=kwargs):
                result = self._run(**kwargs)
                self.assertNotEqual(0, result.returncode)
                self.assertNotIn("guard-passed", result.stdout)

    def test_inherited_vendor_inputs_cannot_replace_the_checkout_identity(self):
        for account in ("fx-user", "host-user", "fragment-user"):
            with self.subTest(account=account):
                result = self._run("fx-user", account, inherited_layers=True)
                self.assertEqual(account == "fx-user", result.returncode == 0, result.stderr)
                self.assertEqual(account == "fx-user", "guard-passed" in result.stdout)

    def test_native_dispatch_preserves_checkout_vendor_and_fragment_inputs(self):
        for account in ("fx-user", "host-user", "fragment-user"):
            with self.subTest(account=account):
                result = self._run("fx-user", account, inherited_layers=True, native_provider=True)
                self.assertEqual(account == "fx-user", result.returncode == 0, result.stderr)
                self.assertEqual(account == "fx-user", "guard-passed" in result.stdout)

    def test_missing_checkout_vendor_does_not_fall_back_to_inherited_vendor(self):
        for native in (False, True):
            with self.subTest(native_provider=native):
                result = self._run("fx-user", "host-user", toml=False,
                                   inherited_layers=True, native_provider=native)
                self.assertNotEqual(0, result.returncode)
                self.assertNotIn("guard-passed", result.stdout)
                self.assertIn("username did not resolve", result.stderr)

    def test_create_and_start_run_the_guard_first(self):
        source = _read(os.path.join(ROOT, ".devcontainer/boot-mios-systems.sh"))
        for mode in ("create", "start"):
            with self.subTest(mode=mode):
                body = re.search(rf"(?m)^    {mode}\)\n((?:        .*\n)+?)        ;;", source).group(1)
                self.assertEqual('mios_account_guard "$PWD"', body.splitlines()[0].strip())


class TestCloudContainerAccountReuse(unittest.TestCase):
    """A stale container or missing canonical account cannot reach lifecycle hooks."""

    def _run(self, container_image="sha256:current", account=True, uid="1000", configured="user", config=None):
        source = _read(os.path.join(ROOT, ".devcontainer/cloud-shell/bootstrap.sh"))
        functions = "\n".join(re.search(rf"(?ms)^{name}\(\) \{{.*?^\}}", source).group(0)
                              # selected_ref: up() builds FROM the image the preflight recorded (or [image].ref).
                              for name in ("dc_user", "container_account", "selected_ref", "up"))
        with tempfile.TemporaryDirectory(prefix="mios-cloud-account-") as tmp:
            fixture = os.path.join(tmp, "devcontainer.json")
            Path(fixture).write_text(json.dumps(
                config if config is not None else {"build": {"args": {"MIOS_IDENTITY_USERNAME": configured}}}))
            env = dict(os.environ, TROOT=tmp, TSTATE=os.path.join(tmp, "state"),
                       CALLS=os.path.join(tmp, "calls"), HOOKS=os.path.join(tmp, "hooks"),
                       CONTAINER_IMAGE=container_image, ACCOUNT="1" if account else "0",
                       ACCOUNT_UID=uid, TCONFIG=fixture)
            harness = r'''
set -euo pipefail
ROOT="$TROOT"; STATE="$TSTATE"; CONFIG="$TCONFIG"; RT=mock_runtime
log() { :; }
die() { echo "$*" >&2; exit 1; }
require_root_checkout() { :; }
select_runtime() { :; }
select_config() { :; }
preflight() { :; }
pull_image() { :; }
container_name() { echo mios-private-test; }
ssot() { [[ "$*" == "--vendor identity username" ]] && echo user; }
need() {
    case "$*" in
        "identity username") echo user ;;
        "image ref") echo registry.invalid/mios:latest ;;
        "image dev_local_tag") echo localhost/mios-devcontainer:test ;;
        "workspace root") echo /workspaces ;;
        "workspace primary") echo MiOS ;;
        *) return 2 ;;
    esac
}
dc_json() {
    case "$1" in
        workspaceFolder) echo /workspaces ;;
        *) return 2 ;;
    esac
}
mock_runtime() {
    printf '%s\n' "$*" >> "$CALLS"
    case "$1:$2" in
        build:*) return 0 ;;
        container:inspect) [[ "$3" != --format ]] || echo "$CONTAINER_IMAGE"; return 0 ;;
        image:inspect) echo sha256:current ;;
        start:*) return 0 ;;
        exec:*)
            [[ "$ACCOUNT" == 1 ]] || { echo "no matching entries in passwd file" >&2; return 126; }
            echo "$ACCOUNT_UID" ;;
        *) return 2 ;;
    esac
}
lifecycle() { echo "$1" >> "$HOOKS"; }
status() { :; }
'''
            result = subprocess.run(["bash", "-c", harness + functions + "\nup\n"], env=env,
                                    capture_output=True, text=True)
            calls = Path(env["CALLS"]).read_text() if Path(env["CALLS"]).exists() else ""
            hooks = Path(env["HOOKS"]).read_text().splitlines() if Path(env["HOOKS"]).exists() else []
            created = Path(env["TSTATE"], "lifecycle.created").exists()
            return result, calls, hooks, created

    def test_current_image_and_account_reach_both_lifecycle_hooks(self):
        result, calls, hooks, created = self._run()
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertEqual(["postCreateCommand", "postStartCommand"], hooks)
        self.assertTrue(created)
        self.assertIn("--build-arg MIOS_IDENTITY_USERNAME=user", calls)
        self.assertIn("--build-arg MIOS_IMAGE_REF=registry.invalid/mios:latest", calls)
        self.assertIn("exec -u user mios-private-test id -u", calls)
        self.assertNotIn("exec -u root", calls)

    def test_stale_image_is_preserved_and_rejected_before_start(self):
        result, calls, hooks, created = self._run(container_image="sha256:older")
        self.assertNotEqual(0, result.returncode)
        self.assertIn("older image", result.stderr)
        self.assertNotIn("start ", calls)
        self.assertFalse(hooks or created)
        self.assertFalse(any(calls.startswith(action) for action in ("rm ", "stop ", "rename ")))

    def test_missing_account_reports_rebuild_without_lifecycle_success(self):
        result, _, hooks, created = self._run(account=False)
        self.assertNotEqual(0, result.returncode)
        self.assertIn("cannot select canonical user", result.stderr)
        self.assertFalse(hooks or created)

    def test_a_remote_user_literal_is_not_the_account_source(self):
        """The launcher reads the build account, never remoteUser: a config that names only
        a remoteUser has no account and never builds or reaches a lifecycle hook."""
        result, calls, hooks, created = self._run(config={"remoteUser": "user"})
        self.assertNotEqual(0, result.returncode)
        self.assertIn("needs a non-root build.args.MIOS_IDENTITY_USERNAME", result.stderr)
        self.assertEqual("", calls)
        self.assertFalse(hooks or created)

    def test_root_or_wrong_uid_never_reaches_lifecycle(self):
        for kwargs in (dict(configured="root"), dict(configured="stale-user"), dict(uid="0"), dict(uid="2000")):
            with self.subTest(kwargs=kwargs):
                result, calls, hooks, created = self._run(**kwargs)
                self.assertNotEqual(0, result.returncode)
                self.assertFalse(hooks or created)
                self.assertNotIn("exec -u root", calls)


def main():
    """Unit tests, then the repo agents Containerfile as a gate: exit 1 naming each violation."""
    ok = unittest.main(exit=False, argv=[sys.argv[0]]).result.wasSuccessful()
    for e in containerfile_violations(_read(CF)):
        print(f"VIOLATION: {e}", file=sys.stderr)
        ok = False
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
