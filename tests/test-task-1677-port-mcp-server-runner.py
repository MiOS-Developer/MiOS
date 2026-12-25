#!/usr/bin/env python3
"""task_1677: mcp-server-runner hands off to the native Rust launcher behind [migration]."""
import atexit, os, shutil, stat, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUNNER = ROOT / "usr/libexec/mios/mcp-server-runner"
TOML = ROOT / "usr/share/mios/mios.toml"


class RunnerShim(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.t = Path(self.tmp.name)
        (self.t / "bin").mkdir()
        self.out = self.t / "argv.txt"
        fake = self.t / "bin/mios-mcp-runner"
        fake.write_text('#!/bin/sh\nfor a in "$@"; do printf "%s\\0" "$a"; done > "$FAKE_OUT"\nprintf "EP=%s\\0" "$MIOS_AI_ENDPOINT" >> "$FAKE_OUT"\n')
        fake.chmod(fake.stat().st_mode | stat.S_IXUSR)

    def tearDown(self):
        self.tmp.cleanup()

    def run_runner(self, args, flag, bindir=None):
        env = {"PATH": os.environ["PATH"], "MIOS_AI_ENDPOINT": "http://x/v1", "MIOS_PORTS_MCP": "1",
               "MIOS_MCP_LOG_DIR": str(self.t / "log"), "FAKE_OUT": str(self.out),
               "MIOS_NATIVE_BIN_DIR": bindir or str(self.t / "bin")}
        if flag is not None:
            env["MIOS_MIGRATION_USE_RUST_MCP_RUNNER"] = flag
        return subprocess.run(["bash", str(RUNNER)] + args, env=env, capture_output=True, text=True)

    def test_toml_declares_flag_default_off(self):
        self.assertIn("use_rust_mcp_runner = false", TOML.read_text())

    def test_enabled_passes_argv_verbatim(self):
        args = ["srv", "a b", "$(touch x)", ";rm", "--k=v w"]
        r = self.run_runner(args, "true")
        self.assertEqual(r.returncode, 0, r.stderr)
        got = self.out.read_bytes().split(b"\0")
        self.assertEqual(got[:5], [a.encode() for a in args])
        self.assertEqual(got[5], b"EP=http://x/v1")

    def test_disabled_does_not_call_native(self):
        r = self.run_runner(["../etc"], "false")
        self.assertEqual(r.returncode, 1)  # bash gatekeeper traversal block
        self.assertFalse(self.out.exists())

    def test_enabled_missing_binary_is_named_error(self):
        r = self.run_runner(["x"], "true", bindir=str(self.t / "nope"))
        self.assertEqual(r.returncode, 127)
        self.assertIn("native launcher unavailable", r.stderr)


NATIVE = ROOT / "tools/native/mios-mcp-runner"


def _build():
    if os.environ.get("MIOS_MCP_RUNNER_BIN"):
        return Path(os.environ["MIOS_MCP_RUNNER_BIN"])
    tc = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
    env = dict(os.environ, PATH=tc + ":" + os.environ["PATH"])
    tmp = tempfile.mkdtemp(prefix="mcp-runner-target-")
    atexit.register(shutil.rmtree, tmp, True)
    tgt = env.setdefault("CARGO_TARGET_DIR", tmp)
    subprocess.run(["cargo", "build", "-q", "-p", "mios-mcp-runner"], cwd=ROOT / "tools/native", env=env, check=True)
    hits = sorted(Path(tgt).glob("*/debug/mios-mcp-runner")) + [Path(tgt) / "debug/mios-mcp-runner"]
    return next(h for h in hits if h.exists())


class NativeGolden(unittest.TestCase):
    """The Rust launcher must spawn byte-identical argv/env/cwd vs the bash on fixtures."""

    @classmethod
    def setUpClass(cls):
        if not (NATIVE / "Cargo.toml").exists():
            raise AssertionError("tools/native/mios-mcp-runner missing")
        cls.bin = _build()

    def setUp(self):
        if any(Path("/srv/ai/mcp", n).exists() for n in ("server.py", "server.sh", "server")):
            self.skipTest("host has /srv/ai/mcp; default-entrypoint fixtures need it absent")
        self.tmp = tempfile.TemporaryDirectory()
        self.t = Path(self.tmp.name)
        b = self.t / "bin"
        b.mkdir()
        dump = ('#!/bin/sh\nprintf "ARGV"; for a in "$0" "$@"; do printf "[%s]" "$a"; done; echo\n'
                'echo "ENV http=$MIOS_MCP_HTTP ep=$MIOS_AI_ENDPOINT port=$MIOS_PORTS_MCP cwd=$(pwd | sed s,^.*/,,)"\n')
        for n in ("podman", "tool"):
            f = b / n
            f.write_text(dump.replace('"$0"', '"%s"' % n))
            f.chmod(0o755)
        for n in ("logger",):
            f = b / n
            f.write_text("#!/bin/sh\nexit 0\n")
            f.chmod(0o755)

    def tearDown(self):
        self.tmp.cleanup()

    def env(self, **kw):
        e = {"PATH": f"{self.t / 'bin'}:/usr/bin:/bin", "MIOS_AI_ENDPOINT": "http://x/v1", "MIOS_PORTS_MCP": "8765",
             "MIOS_MCP_LOG_DIR": str(self.t / "log"),
             "MIOS_NATIVE_BIN_DIR": str(self.bin.parent)}
        e.update(kw)
        return e

    def both(self, args, **kw):
        e = self.env(**kw)
        sh = subprocess.run(["bash", str(RUNNER)] + args, env=e, capture_output=True, text=True)
        ru = subprocess.run([str(self.bin)] + args, env=e, capture_output=True, text=True)
        return sh, ru

    def same(self, args, **kw):
        sh, ru = self.both(args, **kw)
        self.assertEqual((ru.returncode, ru.stdout), (sh.returncode, sh.stdout), (sh.stderr, ru.stderr))
        return sh, ru

    def test_host_exec_hostile_args_identical(self):
        sh, _ = self.same(["tool", "a b", "$(touch pwned)", ";x", "--k=v w", "*"])
        self.assertIn("[$(touch pwned)]", sh.stdout)
        self.assertFalse((Path.cwd() / "pwned").exists())

    def test_sandbox_argv_identical(self):
        sh, _ = self.same(["tool", "a b"], MIOS_MCP_SANDBOX="true")
        self.assertIn("[--network=none]", sh.stdout)
        self.assertIn("[localhost/mios-coderun-sandbox:latest][tool][a b]", sh.stdout)

    def test_builtin_relay_identical(self):
        # plan.rs checks the native launcher's side: its path to the server is fixed. Here a stand-in takes that path.
        runner = self.t / "runner"
        runner.write_text(RUNNER.read_text().replace("/usr/libexec/mios/mios-mcp-server", str(self.t / "bin/tool")).replace(
            '$(dirname "${BASH_SOURCE[0]}")', str(RUNNER.parent)))
        sh = subprocess.run(["bash", str(runner)], env=self.env(), capture_output=True, text=True)
        self.assertEqual((sh.returncode, sh.stdout.splitlines()[0]), (0, "ARGV[tool][--http]"), sh.stderr)
        self.assertIn("http=1", sh.stdout)

    def test_traversal_and_sensitive_blocked_same_code_message(self):
        for bad in ("../x", "a/etc/shadow", "/etc/passwd", "/proc/1/environ"):
            sh, ru = self.same(["tool", bad])
            self.assertEqual(ru.returncode, 1)
            self.assertIn('"error": "security: directory traversal blocked by MCP gatekeeper"', ru.stderr)
            self.assertEqual(ru.stderr.splitlines()[-1], sh.stderr.splitlines()[-1])

    def test_unset_endpoint_named_error_exit_1(self):
        e = self.env()
        del e["MIOS_AI_ENDPOINT"]
        sh = subprocess.run(["bash", str(RUNNER)], env=e, capture_output=True, text=True)
        ru = subprocess.run([str(self.bin)], env=e, capture_output=True, text=True)
        self.assertEqual((ru.returncode, sh.returncode), (1, 1))
        self.assertIn("MIOS_AI_ENDPOINT is unset", ru.stderr)

    def test_unlaunchable_server_is_127_not_shell(self):
        ru = subprocess.run([str(self.bin), "no-such-server-xyz"], env=self.env(), capture_output=True, text=True)
        self.assertEqual(ru.returncode, 127)


if __name__ == "__main__":
    unittest.main()
