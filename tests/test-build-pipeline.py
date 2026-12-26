#!/usr/bin/env python3
# AI-hint: The build-pipeline suite: cases that run automation/NN-*.sh bake steps and automation/lib helpers against stub tools, one section per originating task; new cases for a build step extend this file rather than adding a tests/test-task-* file.
# AI-related: automation/02-materialize-build-ctx.sh, automation/61-flatpak-bake.sh, automation/73-model-prep.sh, automation/85-bake-plan.sh, automation/lib/packages.sh, usr/share/mios/mios.toml [ci.tiers]
"""Run: python3 tests/test-build-pipeline.py            (every section)
        python3 tests/test-build-pipeline.py task_2147_PinBase   (one class)

Each section is the body of one former per-task test file, moved here without
edits and wrapped in a function so its helpers and constants keep their names.
"""
import unittest


def _adopt(tag, classes):
    """Publish a section's TestCase classes at module level under a unique name."""
    for cls in classes:
        name = f"{tag}_{cls.__name__}"
        assert name not in globals(), name
        cls.__name__ = cls.__qualname__ = name
        globals()[name] = cls


# ---- class Static moved unchanged from tests/test-task-1625-port-packages-sh-awk.py; its Differential class stays there ----
def _section_task_1625():
    """task_1625: `miosd packages list|enabled` parity with the packages.sh awk helpers.

The static checks only; the differential check against a built miosd stays in
tests/test-task-1625-port-packages-sh-awk.py until the miosd binary suite exists.
"""
    import re
    import unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    PKG_SH = ROOT / "automation/lib/packages.sh"
    MAIN_RS = ROOT / "src/mios-rs/miosd/src/main.rs"


    class Static(unittest.TestCase):
        def test_subcommand_present(self):
            src = MAIN_RS.read_text()
            self.assertIn("Packages {", src)
            self.assertIn("fn run_packages(", src)
            self.assertIn("requires_sections", src)

        def test_shell_calls_binary_with_awk_fallback(self):
            sh = PKG_SH.read_text()
            self.assertIn("_miosd_packages list", sh)
            self.assertIn("_miosd_packages enabled", sh)
            self.assertIn("MIOS_PACKAGES_NATIVE", sh)
            # awk helpers stay as the fallback, and dnf stays shell
            self.assertIn("_get_pkgs_from_single_toml", sh)
            self.assertIn("_dnf_retry_exec", sh)

        def test_negative_unknown_action_is_rejected(self):
            # the shell must not treat a usage error (rc 2/64) as a native answer
            sh = PKG_SH.read_text()
            self.assertRegex(sh, re.compile(r"0\|1\|12\|13\) return 0"))
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_1625", _section_task_1625())


# ---- cases moved unchanged from tests/test-task-2066-bake-native-ssot-workspace.py ----
def _section_task_2066():
    """task_2066: 85-bake-plan.sh runs prebuilt native binaries under a deterministic epoch, never cargo."""
    import os, pathlib, shutil, subprocess, tempfile, unittest

    REPO = pathlib.Path(__file__).resolve().parent.parent


    def make_tree(tmp, git_epoch=None, binary=True):
        root = pathlib.Path(tmp) / "root"
        (root / "automation/lib").mkdir(parents=True)
        (root / "usr/lib/mios").mkdir(parents=True)
        shutil.copy(REPO / "automation/85-bake-plan.sh", root / "automation/")
        shutil.copy(REPO / "automation/lib/common.sh", root / "automation/lib/")
        shutil.copy(REPO / "usr/lib/mios/log.sh", root / "usr/lib/mios/")
        bindir = root / "tools/native/target/release"
        bindir.mkdir(parents=True)
        out = pathlib.Path(tmp) / "seen"
        if binary:
            b = bindir / "mios-bake-plan"
            b.write_text('#!/bin/sh\necho "epoch=$SOURCE_DATE_EPOCH" > "%s"\n' % out)
            b.chmod(0o755)
        stubs = pathlib.Path(tmp) / "stubs"
        stubs.mkdir()
        cargo = stubs / "cargo"
        cargo.write_text('#!/bin/sh\necho called > "%s"\nexit 1\n' % (pathlib.Path(tmp) / "cargo-called"))
        cargo.chmod(0o755)
        if git_epoch is not None:
            env = dict(os.environ, GIT_AUTHOR_DATE=f"{git_epoch} +0000", GIT_COMMITTER_DATE=f"{git_epoch} +0000",
                       GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")
            subprocess.run(["git", "init", "-q", str(root)], check=True, env=env)
            subprocess.run(["git", "-C", str(root), "commit", "-q", "--allow-empty", "-m", "x"], check=True, env=env)
        return root, out, stubs


    def run(root, stubs, **extra):
        env = {k: v for k, v in os.environ.items() if k != "SOURCE_DATE_EPOCH"}
        env["PATH"] = f"{stubs}:{env['PATH']}"
        env["MIOS_LIBEXEC_DIR"] = str(root / "no-libexec")  # keep the host install out of the trial
        env.update(extra)
        return subprocess.run(["bash", str(root / "automation/85-bake-plan.sh")], env=env, capture_output=True, text=True)


    class BakePlanEpoch(unittest.TestCase):
        def test_epoch_from_commit_time(self):
            with tempfile.TemporaryDirectory() as t:
                root, out, stubs = make_tree(t, git_epoch=1700000000)
                r = run(root, stubs)
                self.assertEqual(r.returncode, 0, r.stderr + r.stdout)
                self.assertEqual(out.read_text().strip(), "epoch=1700000000")
                self.assertFalse((pathlib.Path(t) / "cargo-called").exists())

        def test_explicit_epoch_wins(self):
            with tempfile.TemporaryDirectory() as t:
                root, out, stubs = make_tree(t, git_epoch=1700000000)
                self.assertEqual(run(root, stubs, SOURCE_DATE_EPOCH="42").returncode, 0)
                self.assertEqual(out.read_text().strip(), "epoch=42")

        def test_no_commit_time_fails(self):
            with tempfile.TemporaryDirectory() as t:
                root, out, stubs = make_tree(t)
                r = run(root, stubs, GIT_CEILING_DIRECTORIES=t)
                self.assertNotEqual(r.returncode, 0)
                self.assertFalse(out.exists())

        def test_invalid_epoch_fails(self):
            with tempfile.TemporaryDirectory() as t:
                root, out, stubs = make_tree(t, git_epoch=1700000000)
                self.assertNotEqual(run(root, stubs, SOURCE_DATE_EPOCH="abc").returncode, 0)

        def test_missing_binary_hard_fails_without_cargo(self):
            with tempfile.TemporaryDirectory() as t:
                root, out, stubs = make_tree(t, git_epoch=1700000000, binary=False)
                r = run(root, stubs)
                self.assertNotEqual(r.returncode, 0)
                self.assertFalse((pathlib.Path(t) / "cargo-called").exists())


    class NoCompileInChecks(unittest.TestCase):
        def _code_lines(self, rel):
            out = []
            for ln in (REPO / rel).read_text().splitlines():
                if ln.lstrip().startswith("#") or "_violation" in ln or "bad+=" in ln or "_GEN_MISSING=" in ln:
                    continue
                out.append(ln)
            return out

        def test_drift_checks_never_invoke_cargo_build_or_run(self):
            hits = [l for l in self._code_lines("automation/98-drift-checks.sh")
                    if "cargo build" in l or "cargo run" in l]
            self.assertEqual(hits, [])

        def test_edge_status_execs_prebuilt_binary(self):
            text = (REPO / "automation/98-drift-checks.sh").read_text()
            self.assertIn('native_bin mios-edge-status', text)

        def test_native_build_step_exports_epoch_before_cargo(self):
            text = (REPO / "automation/55-native-build.sh").read_text()
            i = text.index("export SOURCE_DATE_EPOCH")
            self.assertLess(i, text.index("cargo build --release --locked"))
            self.assertIn("git -C \"$ROOT_DIR\" log -1 --format=%ct", text)

        def test_negative_detector_catches_a_compile(self):
            self.assertTrue("cargo build --release" in "    cargo build --release -p x")
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2066", _section_task_2066())


# ---- cases moved unchanged from tests/test-task-2147-verify-digest-pin-base.py ----
def _section_task_2147():
    """Task 2147: the bake digest-pins and signature-verifies the base image."""
    import os, stat, subprocess, tempfile, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    SCRIPT = ROOT / "automation/02-materialize-build-ctx.sh"
    DIGEST = "sha256:" + "ab" * 32
    TSV_HEAD = "image\tdigest\tgroup\tsize_gb\nlocalhost/mios-sys\tlocal\tsys\t2.5\n"


    class PinBase(unittest.TestCase):
        def setUp(self):
            self.t = Path(tempfile.mkdtemp())
            self.sbom = self.t / "sbom"; self.sbom.mkdir()
            (self.sbom / "bound-images.tsv").write_text(
                TSV_HEAD + "ghcr.io/ublue-os/ucore-hci:stable-nvidia\tunpinned\tbase\t1.0\n")
            self.log = self.t / "calls.log"
            self.tool("skopeo", f'echo "$@" >> {self.log}; echo {DIGEST}')
            self.tool("cosign", f'echo "cosign $@" >> {self.log}; exit "${{COSIGN_RC:-0}}"')

        def tool(self, name, body):
            p = self.t / name
            p.write_text("#!/bin/sh\n" + body + "\n"); p.chmod(p.stat().st_mode | stat.S_IXUSR)

        def toml(self, **kv):
            d = {"base": "ghcr.io/ublue-os/ucore-hci:stable-nvidia", "base_pin": "true",
                 "base_cosign_key": "/k.pub"}
            d.update(kv)
            body = "[image]\n" + "".join(
                f'{k} = {v}\n' if v in ("true", "false") else f'{k} = "{v}"  # c\n' for k, v in d.items())
            p = self.t / "mios.toml"; p.write_text(body + "[other]\nbase = \"x\"\n"); return p

        def run_pin(self, toml, rc="0"):
            env = dict(os.environ, MIOS_SKOPEO=str(self.t / "skopeo"), MIOS_COSIGN=str(self.t / "cosign"),
                       MIOS_PIN_SBOM_DIR=str(self.sbom), MIOS_BASE_POLICY_OUT=str(self.t / "policy.json"),
                       COSIGN_RC=rc)
            return subprocess.run(["bash", str(SCRIPT), "--pin-base", str(toml)],
                                  capture_output=True, text=True, env=env)

        def test_pins_digest_and_records_row(self):
            r = self.run_pin(self.toml())
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout.strip(), f"BASE_IMAGE=ghcr.io/ublue-os/ucore-hci@{DIGEST}")
            rows = (self.sbom / "bound-images.tsv").read_text().splitlines()
            self.assertEqual([x for x in rows if "ucore-hci" in x],
                             [f"ghcr.io/ublue-os/ucore-hci@{DIGEST}\t{DIGEST}\tbase\t1.0"])
            self.assertIn("sigstoreSigned", (self.t / "policy.json").read_text())
            self.assertIn("cosign verify --key /k.pub", self.log.read_text())

        def test_unsigned_base_rejected(self):
            r = self.run_pin(self.toml(), rc="1")
            self.assertNotEqual(r.returncode, 0)
            self.assertEqual(r.stdout.strip(), "")
            self.assertIn("unpinned", (self.sbom / "bound-images.tsv").read_text())

        def test_foreign_base_rejected(self):
            r = self.run_pin(self.toml(base="docker.io/evil/ucore:latest"))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("allowed namespace", r.stderr)

        def test_missing_key_rejected(self):
            self.assertNotEqual(self.run_pin(self.toml(base_cosign_key="")).returncode, 0)

        def test_bad_digest_rejected(self):
            self.tool("skopeo", "echo not-a-digest")
            self.assertNotEqual(self.run_pin(self.toml()).returncode, 0)

        def test_pin_off_keeps_tag_without_tools(self):
            r = self.run_pin(self.toml(base_pin="false"))
            self.assertEqual(r.stdout.strip(), "BASE_IMAGE=ghcr.io/ublue-os/ucore-hci:stable-nvidia")
            self.assertFalse(self.log.exists())

        def test_committed_tsv_and_toml(self):
            tsv = (ROOT / "usr/share/mios/artifacts/sbom/bound-images.tsv").read_text()
            self.assertRegex(tsv, r"(?m)^ghcr\.io/ublue-os/ucore-hci[^\t]*\t[^\t]+\tbase\t")
            self.assertIn("base_pin", (ROOT / "usr/share/mios/mios.toml").read_text())
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_2147", _section_task_2147())


# ---- cases moved unchanged from tests/test-task-274-task-gb-payload-ships.py ----
def _section_task_274():
    # AI-hint: Heavy-lane AWQ payload is opt-in; the bake gate states the decision and never downloads unless engine+model are set.
    # AI-related: automation/73-model-prep.sh, usr/share/mios/mios.toml [ai.sglang], ADR-0016 D7
    import os
    import subprocess
    import tempfile
    import unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parents[1]


    def run(engine, model):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "automation/lib").mkdir(parents=True)
            (root / "automation/lib/common.sh").write_text(
                'mios_log(){ echo "$*"; }; mios_ok(){ echo "$*"; }; mios_skip(){ echo "$*"; }; '
                'mios_warn(){ echo "$*"; }; mios_err(){ echo "$*"; }\n')
            src = (ROOT / "automation/73-model-prep.sh").read_text()
            for p in ("/usr/share/mios", "/var/lib/mios", "/usr/lib/mios"):
                src = src.replace(p, str(root / p.lstrip("/")))
            (root / "automation/73-model-prep.sh").write_text(src)
            (root / "usr/share/mios").mkdir(parents=True)
            (root / "models").mkdir()
            (root / "models/a.gguf").write_bytes(b"x")
            b = root / "bin"
            b.mkdir()
            log = root / "py.log"
            for n in ("python3", "curl"):
                (b / n).write_text(f"#!/bin/bash\necho {n} >> {log}\nexit 0\n")
                (b / n).chmod(0o755)
            env = {**os.environ, "PATH": f"{b}:{os.environ['PATH']}", "MIOS_LLAMACPP_BAKE_MODELS": "a.gguf=o/r:a",
                   "MIOS_LLAMACPP_MODELS_DIR": str(root / "models"),
                   "MIOS_SGLANG_BAKE_MODEL": model}
            env.pop("MIOS_AI_HEAVY_ENGINE", None)
            if engine:
                env["MIOS_AI_HEAVY_ENGINE"] = engine
            r = subprocess.run(["bash", str(root / "automation/73-model-prep.sh")],
                               capture_output=True, text=True, env=env)
            calls = log.read_text() if log.exists() else ""
            return r.stdout + r.stderr, calls


    class TestHeavyPayloadOptIn(unittest.TestCase):
        M = "stelterlab/Qwen3-30B-A3B-Instruct-2507-AWQ"

        def test_default_is_opt_in_and_says_so(self):
            for engine in ("", "auto", "llamacpp"):
                out, calls = run(engine, self.M)
                self.assertIn("opt-in", out)
                self.assertIn("egress", out)
                self.assertNotIn("Baked " + self.M, out)

        def test_engine_without_model_not_baked(self):
            out, _ = run("vllm", "")
            self.assertIn("opt-in", out)

        def test_opt_in_runs_the_download(self):
            out, calls = run("vllm", self.M)
            self.assertNotIn("opt-in", out)
            self.assertIn("python3", calls)

        def test_ssot_and_adr_record_decision(self):
            toml = (ROOT / "usr/share/mios/mios.toml").read_text()
            self.assertIn("OPT-IN payload", toml)
            adr = (ROOT / "usr/share/doc/mios/adr/0016-blade-node-topology.md").read_text()
            self.assertIn("option (a), opt-in", adr)
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_274", _section_task_274())


# ---- cases moved unchanged from tests/test-task-3436-run-dnf-transactions-inside.py ----
def _section_task_3436():
    """task_3436: dnf runs with SYSTEMD_OFFLINE=1 when no systemd manager is reachable."""
    import os, subprocess, tempfile, unittest, re
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    PKG = ROOT / "automation/lib/packages.sh"
    TOML = ROOT / "usr/share/mios/mios.toml"


    def run_dnf(mode, probe_exists, preset=None):
        """Run _dnf_retry_exec with a stub 'dnf' that prints SYSTEMD_OFFLINE; return its output."""
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            toml = d / "mios.toml"
            toml.write_text('[build.dnf]\nsystemd_offline = "%s"\n' % mode if mode else "")
            probe = d / "run-systemd-system"
            if probe_exists:
                probe.mkdir()
            env = {k: v for k, v in os.environ.items() if k != "SYSTEMD_OFFLINE"}
            env.update(MIOS_TOML=str(toml), MIOS_SYSTEMD_PROBE=str(probe), HOME=str(d))
            if preset is not None:
                env["SYSTEMD_OFFLINE"] = preset
            script = ('source "%s" >/dev/null 2>&1; '
                      'stub() { echo "OFFLINE=[${SYSTEMD_OFFLINE-unset}]"; }; _dnf_retry_exec stub' % PKG)
            r = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
            return r.stdout.strip()


    class DnfSystemdOffline(unittest.TestCase):
        def test_auto_without_manager_sets_offline(self):
            self.assertEqual(run_dnf("auto", False), "OFFLINE=[1]")

        def test_default_without_table_sets_offline(self):
            self.assertEqual(run_dnf(None, False), "OFFLINE=[1]")

        def test_auto_with_manager_leaves_env(self):  # negative: reachable manager untouched
            self.assertEqual(run_dnf("auto", True), "OFFLINE=[unset]")

        def test_never_leaves_env(self):  # negative
            self.assertEqual(run_dnf("never", False), "OFFLINE=[unset]")

        def test_always_forces_offline(self):
            self.assertEqual(run_dnf("always", True), "OFFLINE=[1]")

        def test_does_not_leak_to_caller(self):
            with tempfile.TemporaryDirectory() as d:
                env = dict(os.environ, MIOS_TOML="/nonexistent", HOME=d, MIOS_SYSTEMD_PROBE=d + "/x")
                env.pop("SYSTEMD_OFFLINE", None)
                s = 'source "%s" >/dev/null 2>&1; _dnf_retry_exec true; echo "[${SYSTEMD_OFFLINE-unset}]"' % PKG
                r = subprocess.run(["bash", "-c", s], env=env, capture_output=True, text=True)
                self.assertEqual(r.stdout.strip(), "[unset]")

        def test_ssot_declares_table(self):
            t = TOML.read_text()
            m = re.search(r'^\[build\.dnf\]\n(.*?)(?=^\[)', t, re.S | re.M)
            self.assertIsNotNone(m, "[build.dnf] missing from mios.toml")
            self.assertIn('systemd_offline = "auto"', m.group(1))
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_3436", _section_task_3436())


# ---- cases moved unchanged from tests/test-task-3439-flatpak-hygiene-pre-seed.py ----
def _section_task_3439():
    """Task 3439: runtime pre-seed installs each runtime once before the apps, and rpm/flatpak Epiphany never coexist."""
    import os, subprocess, tempfile, tomllib, unittest
    from pathlib import Path

    ROOT = Path(__file__).resolve().parent.parent
    BAKE = ROOT / "automation/61-flatpak-bake.sh"
    TOML = ROOT / "usr/share/mios/mios.toml"

    COMMON = '''mios_log() { echo "$*"; }
mios_ok() { echo "OK $*"; }
mios_warn() { echo "WARN $*"; }
mios_err() { echo "ERROR $*"; }
mios_skip() { echo "SKIP $*"; }
'''
    FLATPAK = '''#!/usr/bin/env bash
echo "$*" >> "$MIOS_TEST_LOG"
case "$1" in
  remote-info) [[ "$*" == "remote-info --system --show-runtime fedora org.gnome.Epiphany" ]] || exit 1
               echo org.fedoraproject.Platform/x86_64/f45 ;;
  remote-list) [[ "$*" == *name,url* ]] && printf 'fedora\\thttps://example.invalid/f\\nflathub\\thttps://example.invalid/h\\n' || printf 'fedora\\nflathub\\n';;
esac
exit 0
'''


    def run_bake(preseed, apps="fedora:org.gnome.Epiphany,org.gnome.Loupe", script=BAKE):
        build_dir = os.environ.get("MIOS_BUILD_DIR", "")
        scratch = build_dir if not os.getenv("TMPDIR") and os.path.isdir(build_dir) and os.access(build_dir, os.W_OK) else None
        with tempfile.TemporaryDirectory(prefix="mios-t3439-", dir=scratch) as t:
            t = Path(t)
            (t / "automation/lib").mkdir(parents=True)
            (t / "bin").mkdir()
            (t / "share/vendored").mkdir(parents=True)
            (t / "automation/lib/common.sh").write_text(COMMON)
            stage = t / "automation/61-flatpak-bake.sh"
            stage.write_text(script.read_text())
            for name, body in (("flatpak", FLATPAK), ("findmnt", "#!/bin/sh\necho rw\n")):
                (t / "bin" / name).write_text(body)
                (t / "bin" / name).chmod(0o755)
            log = t / "log"
            log.write_text("")
            env = dict(os.environ, PATH=f"{t/'bin'}:{os.environ['PATH']}", MIOS_TEST_LOG=str(log),
                       MIOS_DESKTOP_FLATPAKS=apps, MIOS_USR_DIR=str(t / "usr"),
                       MIOS_SHARE_DIR=str(t / "share"), MIOS_DESKTOP_RUNTIME_PRESEED=preseed)
            p = subprocess.run(["bash", str(stage), "--mios-flatpak-session"], env=env,
                               capture_output=True, text=True, timeout=60)
            return p.stdout + p.stderr, log.read_text().splitlines()


    def installs(lines):
        return [l for l in lines if l.startswith("install ")]


    class PreSeed(unittest.TestCase):
        def test_runtime_installed_once_before_apps(self):
            out, lines = run_bake("fedora:org.fedoraproject.Platform,fedora:org.fedoraproject.Platform")
            inst = installs(lines)
            runtime = "runtime/org.fedoraproject.Platform/x86_64/f45"
            rt = [i for i, l in enumerate(inst) if "org.fedoraproject.Platform" in l]
            self.assertEqual(len(rt), 1, inst)
            self.assertTrue(inst[rt[0]].endswith("fedora " + runtime), inst)
            app = [i for i, l in enumerate(inst) if "org.gnome.Epiphany" in l]
            self.assertTrue(app and max(rt) < min(app), inst)
            self.assertIn("[runtime] Installing " + runtime, out)
            self.assertIn("[application] Installing org.gnome.Epiphany", out)

        def test_no_preseed_means_no_runtime_phase(self):  # negative control: pre-seed removed
            out, lines = run_bake("")
            self.assertFalse([l for l in installs(lines) if "Platform" in l], lines)
            self.assertNotIn("[runtime]", out)


    class Ssot(unittest.TestCase):
        @classmethod
        def setUpClass(cls):
            cls.t = tomllib.loads(TOML.read_text())

        def test_ssot_preseeds_epiphany_runtime(self):
            d = self.t["desktop"]
            self.assertIn("fedora:org.fedoraproject.Platform", d.get("runtime_preseed", []))
            for ref in d["runtime_preseed"]:
                self.assertRegex(ref, r"^[a-z0-9-]+:[A-Za-z0-9_.-]+$")

        def test_single_browser_owner(self):
            o = self.t["desktop"]["exclusive_owners"]["epiphany"]
            self.assertEqual((o["owner"], o["rpm"]), ("flatpak", "epiphany-runtime"))
            self.assertIn("fedora:org.gnome.Epiphany", self.t["desktop"]["flatpaks"])
            for name, sec in self.t.get("packages", {}).items():
                pkgs = sec.get("pkgs", []) if isinstance(sec, dict) else []
                self.assertNotIn(o["rpm"], pkgs, f"[packages.{name}] co-installs the rpm owner")
    return [v for v in locals().values() if isinstance(v, type) and issubclass(v, unittest.TestCase)]
_adopt("task_3439", _section_task_3439())


if __name__ == "__main__":
    unittest.main()
