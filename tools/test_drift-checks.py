#!/usr/bin/env python3
# AI-hint: Tests of tools/drift-checks.py, the residual-placeholder gate check, the legacy archive and the monitor collectors.
# AI-related: tools/drift-checks.py, automation/98-drift-checks.sh, tools/lib/native.sh, tools/native/mios-gen, usr/libexec/mios/mios-mon.py
"""Drives tools/drift-checks.py, and the gate checks and collectors that have no other test."""
import ast
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.dirname(_HERE)
_MOD_PATH = os.path.join(_HERE, "drift-checks.py")

def _load():
    spec = importlib.util.spec_from_file_location("drift_checks", _MOD_PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

MOD = _load()


class TestConfiguredResolver(unittest.TestCase):
    def test_missing_catalog_binary_refuses_installed_fallback(self):
        with tempfile.TemporaryDirectory() as catalog:
            env = dict(os.environ, MIOS_NATIVE_BIN_DIR=catalog, MIOS_DRIFT_ROOT=_ROOT)
            r = subprocess.run([sys.executable, _MOD_PATH, "resolver-differential-parity"],
                               env=env, capture_output=True, text=True)
            self.assertEqual(1, r.returncode, r.stdout + r.stderr)
            self.assertIn("configured resolver is missing", r.stderr)
            self.assertNotIn("Traceback", r.stderr)

    def test_unexecutable_catalog_binary_refuses_installed_fallback(self):
        with tempfile.TemporaryDirectory() as catalog:
            name = "mios-resolver" + (".exe" if sys.platform == "win32" else "")
            path = os.path.join(catalog, name)
            with open(path, "w") as f:
                f.write("invalid executable\n")
            os.chmod(path, 0o755)
            env = dict(os.environ, MIOS_NATIVE_BIN_DIR=catalog, MIOS_DRIFT_ROOT=_ROOT)
            r = subprocess.run([sys.executable, _MOD_PATH, "resolver-differential-parity"],
                               env=env, capture_output=True, text=True)
            self.assertEqual(1, r.returncode, r.stdout + r.stderr)
            self.assertIn("execution failed", r.stderr)
            self.assertIn(path, r.stderr)
            self.assertNotIn("Traceback", r.stderr)


class TestDispatch(unittest.TestCase):
    def _run(self, *args, root=_ROOT):
        return subprocess.run([sys.executable, _MOD_PATH, *args], capture_output=True, text=True,
                              cwd=_ROOT, env=dict(os.environ, MIOS_DRIFT_ROOT=str(root), MIOS_ROOT=str(root)))

    def test_an_unknown_or_missing_subcommand_exits_two(self):
        for args in (("no-such-check",), ()):
            with self.subTest(args=args):
                self.assertEqual(2, self._run(*args).returncode)

    def test_each_check_runs_against_the_shipped_tree(self):
        for name in MOD.SUBCOMMANDS:
            r = self._run(name)
            if r.returncode == 0:
                continue
            # A check may report a real violation or an input tool this host lacks; it may
            # not crash, nor exit non-zero saying nothing.
            out = r.stdout + r.stderr
            self.assertNotIn("Traceback", out, "%s crashed instead of reporting" % name)
            self.assertTrue(out.strip(), "%s exited %d silently" % (name, r.returncode))

    def test_a_dropped_or_broken_subject_is_never_a_pass(self):
        agent = "usr/lib/mios/agent-pipe/"
        surface = {agent + "mios_surface.py": "def project_package(path):\n    return {}\n"
                                              "def diff_surface(new, old):\n    return []\n",
                   agent + "server.py": "", "usr/share/mios/ai/v1/surface.generated.json": "{}"}
        rows = (
            ("surface-parity", surface, agent + "mios_surface.py", None, "is tracked but missing"),
            ("surface-parity", surface, agent + "server.py", None, "is tracked but missing"),
            ("surface-parity", surface, "usr/share/mios/ai/v1/surface.generated.json", None, "golden unreadable"),
            ("surface-parity", surface, agent + "mios_surface.py", "import no_such_module\n", "did not import"),
            ("test-hermeticity", {agent + "a.py": "", "tests/test_a.py": ""}, "tests/test_a.py", None,
             "tests is tracked but missing"),
            ("test-hermeticity", {"tests/test_a.py": ""}, "tests/test_a.py", "link", "cannot be read"),
            ("test-hermeticity", {"tests/test_a.py": ""}, "tests/test_a.py", "flat", "cannot be listed"),
            ("config-history", {"usr/libexec/mios/test_config_history.py": ""},
             "usr/libexec/mios/test_config_history.py", None, "missing"),
        )
        for name, files, subject, broken, expect in rows:
            with self.subTest(name, subject=subject, broken=broken), tempfile.TemporaryDirectory() as d:
                root = Path(d)
                for rel, body in files.items():
                    (root / rel).parent.mkdir(parents=True, exist_ok=True)
                    (root / rel).write_text(body)
                subprocess.run(["git", "-C", d, "init", "-q"], check=True)
                subprocess.run(["git", "-C", d, "add", "-A"], check=True)
                self.assertEqual(0, self._run(name, root=root).returncode, "the untouched fixture must pass")
                path = root / subject
                path.unlink()
                if broken == "link":
                    path.symlink_to("gone")
                elif broken == "flat":  # what cannot be listed even by root: no directory at all
                    path.parent.rmdir()
                    path.parent.write_text("")
                elif broken:
                    path.write_text(broken)
                elif not any(path.parent.iterdir()):
                    path.parent.rmdir()
                r = self._run(name, root=root)
                self.assertEqual(1, r.returncode, r.stdout + r.stderr)
                self.assertIn(expect, r.stderr)


# A checkout that never had a file is a skip; a tracked file that has gone
# missing is the subject of the check disappearing.
class TestMissingDeliverable(unittest.TestCase):
    def _repo(self, rel, track=True):
        d = tempfile.mkdtemp(prefix="absent-")
        self.addCleanup(shutil.rmtree, d, True)
        full = os.path.join(d, rel)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "w") as fh:
            fh.write("x\n")
        subprocess.run(["git", "-C", d, "init", "-q"], check=True)
        if track:
            subprocess.run(["git", "-C", d, "add", "-A"], check=True,
                           capture_output=True)
        return d, full

    def test_a_present_file_is_not_a_verdict(self):
        d, full = self._repo("usr/share/mios/mios.toml")
        self.assertIsNone(MOD._absent(d, full))

    def test_a_tracked_file_that_went_missing_fails(self):
        d, full = self._repo("usr/share/mios/mios.toml")
        os.remove(full)
        self.assertEqual(1, MOD._absent(d, full))

    def test_an_untracked_missing_file_still_skips(self):
        d, full = self._repo("usr/share/mios/mios.toml", track=False)
        os.remove(full)
        self.assertEqual(0, MOD._absent(d, full))

    def test_a_root_that_is_not_a_checkout_still_skips(self):
        """Fixture roots are bare temp directories, not repositories."""
        d = tempfile.mkdtemp(prefix="absent-plain-")
        self.addCleanup(shutil.rmtree, d, True)
        self.assertEqual(0, MOD._absent(d, os.path.join(d, "nothing/here.toml")))


class TestHermeticityWalk(unittest.TestCase):
    LIVE = "import psycopg\nconn = psycopg.connect('dbname=x')\n"

    def test_untracked_files_count_and_tool_caches_and_nested_repos_do_not(self):
        with tempfile.TemporaryDirectory(prefix="mios-hermeticity-") as td:
            tests = Path(td) / "tests"
            tests.mkdir()
            (tests / "test_ok.py").write_text("import unittest\n")
            subprocess.run(["git", "init", "-q", td], check=True)
            subprocess.run(["git", "-C", td, "add", "-A"], check=True)
            for skipped in ("vendored/tool", ".cargo/registry/src/crate", "target/debug", ".devloop/scratch",
                            "nested-repo"):
                (tests / skipped).mkdir(parents=True)
                (tests / skipped / "test_live.py").write_text(self.LIVE)
            (tests / "nested-repo/.git").mkdir()
            run = lambda: subprocess.run([sys.executable, _MOD_PATH, "test-hermeticity"], capture_output=True,
                                         text=True, env=dict(os.environ, MIOS_DRIFT_ROOT=td))
            r = run()
            self.assertEqual(0, r.returncode, r.stdout + r.stderr)
            # The same file in an active directory, still untracked, is a finding.
            (tests / "active").mkdir()
            (tests / "active/test_live.py").write_text(self.LIVE)
            r = run()
            self.assertEqual(1, r.returncode, r.stdout + r.stderr)
            self.assertEqual(["tests/active/test_live.py:2"],
                             [line.split()[1] for line in r.stderr.splitlines()])


class TestMonitorRegistry(unittest.TestCase):
    """Exercise monitor collectors without importing or launching the UI."""
    def setUp(self):
        import json
        import platform
        import socket
        from unittest.mock import patch
        self.patch = patch
        library = os.path.join(_ROOT, "usr", "lib", "mios")
        sys.path.insert(0, library)
        self.addCleanup(lambda: sys.path.remove(library))
        import mios_toml
        path = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-mon.py")
        with open(path, encoding="utf-8") as source:
            tree = ast.parse(source.read())
        names = {"monitor_config", "_load_monitor_config", "_monitor_layer_paths",
                 "monitor_sources_config", "listening_tcp_ports", "check_port",
                 "engine_online", "get_services", "load_ssot_colors", "running_wsl_distros"}
        nodes = [node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name in names]
        self.assertEqual(names, {node.name for node in nodes})
        # engine_online's TTL cache and its locks are module globals: take their assignments from the same
        # source, so the harness follows mios-mon instead of a hand-copied value.
        engine_state = [node for node in tree.body if isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id.startswith("_ENGINE_ONLINE_") for target in node.targets)]
        self.assertTrue(engine_state, "mios-mon.py defines engine_online's _ENGINE_ONLINE_* state")
        nodes = engine_state + nodes
        self.ns = {"os": os, "glob": __import__("glob"), "subprocess": subprocess, "json": json,
                   "socket": socket, "platform": platform, "time": __import__("time"),
                   "threading": __import__("threading"), "IS_WINDOWS": False, "__file__": path,
                   "layer_paths": mios_toml.layer_paths, "load_merged": mios_toml.load_merged,
                   "process_val": mios_toml.process_val, "mios_colors": mios_toml.colors,
                   "running_wsl_distros": lambda: set(), "_MONITOR_CONFIG_CACHE": None}
        exec(compile(ast.Module(body=nodes, type_ignores=[]), path, "exec"), self.ns)

    def test_registry_uses_layered_categories_and_shared_offset_rules(self):
        import mios_toml
        with tempfile.TemporaryDirectory() as directory:
            paths = [os.path.join(directory, name) for name in ("vendor.toml", "host.toml", "user.toml")]
            for path, text in zip(paths, ('[ports]\nstack_id = 1\nllm_light = 1\nadguard_dns = 53\n[ports.categories.ai]\nbase = 32000\nstride = 10\nmembers = ["llm_light"]\n', '[ports.categories.ai]\nbase = 33000\n', '[ports.categories.ai]\nbase = 34000\n')):
                with open(path, "w", encoding="utf-8") as output:
                    output.write(text)
            data = mios_toml.load_merged(layers=paths)
        seen = []
        self.ns.update(monitor_config=lambda: data, check_port=lambda host, port, listening=None: seen.append(port) or port == 44000,
                       engine_online=lambda: False)
        services = {name: (port, state) for name, port, state in self.ns["get_services"]()}
        self.assertEqual((44000, True), services["llm_light"])
        self.assertEqual((53, False), services["adguard_dns"])
        self.assertEqual([44000, 53], seen)
        self.assertNotIn("categories", services)
        self.assertFalse(services["podman-machine"][1])

    def test_missing_ports_or_windows_host_do_not_fabricate_health(self):
        self.ns.update(IS_WINDOWS=True, monitor_config=lambda: {}, engine_online=lambda: False, running_wsl_distros=lambda: set())
        self.assertEqual([("wsl-engine", 0, False), ("podman-machine", 0, False)], self.ns["get_services"]())

    def test_wsl_listing_requires_a_successful_response(self):
        for code, output, expected in ((0, "MiOS\n".encode("utf-16-le"), {"MiOS"}),
                                       (0, b"MiOS\n", {"MiOS"}), (1, b"ERROR: listing failed", set())):
            with self.subTest(code=code, output=output), self.patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], code, output)):
                self.assertEqual(expected, self.ns["running_wsl_distros"]())

    def test_windows_fragments_preserve_vendor_host_user_precedence(self):
        with tempfile.TemporaryDirectory() as root:
            relative = ("usr/share/mios/mios.toml", "usr/lib/mios/mios.d/10-theme.toml",
                        "etc/mios/mios.toml", "etc/mios/mios.d/10-theme.toml",
                        "user/mios.toml", "user/mios.d/10-theme.toml")
            for index, name in enumerate(relative):
                path = os.path.join(root, name)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w", encoding="utf-8") as output:
                    output.write(f'[colors]\nbg = "#{index:06x}"\n')
            self.ns.update(IS_WINDOWS=True, __file__=os.path.join(root, "usr/libexec/mios/mios-mon.py"),
                           layer_paths=lambda: [os.path.join(root, relative[0]), "/etc/mios/mios.toml", os.path.join(root, relative[4])])
            self.assertEqual("#000005", self.ns["monitor_config"]()["colors"]["bg"])

    def test_engine_requires_successful_host_json(self):
        for code, value, expected in ((0, '{"host":{"arch":"amd64"}}', True), (1, '{"host":{"arch":"amd64"}}', False),
                                      (0, '{}', False), (0, '[]', False), (0, 'invalid', False)):
            with self.subTest(code=code, value=value), self.patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], code, value)):
                # force: each case probes afresh instead of reading the previous case's 30 s cached answer.
                self.assertEqual(expected, self.ns["engine_online"](force=True))
        for error in (FileNotFoundError(), subprocess.TimeoutExpired("podman", 2)):
            with self.patch.object(subprocess, "run", side_effect=error):
                self.assertFalse(self.ns["engine_online"](force=True))

    def test_disabled_invalid_and_closed_ports_are_offline(self):
        from unittest.mock import Mock
        probe = Mock(side_effect=OSError("closed"))
        with self.patch.object(self.ns["socket"], "create_connection", probe):
            for port in (None, 0, -1, True, "42", 65536):
                self.assertFalse(self.ns["check_port"]("127.0.0.1", port))
            probe.assert_not_called()
            self.assertFalse(self.ns["check_port"]("127.0.0.1", 44000))
            self.assertEqual(2, probe.call_count)

    def test_palette_and_transparency_read_the_same_overlay(self):
        self.ns.update(IS_WINDOWS=True, monitor_config=lambda: {"colors":{"bg":"#102030", "surface":"#203040"}, "theme":{"acrylic":True, "opacity":75}})
        palette, transparent = self.ns["load_ssot_colors"]()
        self.assertEqual("#102030", palette["bg"])
        self.assertEqual("#203040", palette["surface"])
        self.assertTrue(transparent)
        # Transparency follows the SSOT on every platform, as the tmux theme's
        # does (mios-service-core tmux_theme.rs): the monitor runs under WSL inside
        # Windows Terminal, where IS_WINDOWS is False and the acrylic is real.
        self.ns["IS_WINDOWS"] = False
        self.assertTrue(self.ns["load_ssot_colors"]()[1])
        for theme in ({"acrylic": False, "opacity": 75}, {"acrylic": True, "opacity": 100}, {}):
            self.ns.update(monitor_config=lambda theme=theme: {"colors": {"bg": "#102030"}, "theme": theme})
            self.assertFalse(self.ns["load_ssot_colors"]()[1], theme)


def _rmtree(path):
    """Git writes packs read-only, which Windows refuses to delete."""
    import stat
    for top, dirs, files in os.walk(path):
        for name in dirs + files:
            try:
                os.chmod(os.path.join(top, name), stat.S_IWRITE | stat.S_IREAD | stat.S_IEXEC)
            except OSError:
                pass
    shutil.rmtree(path, ignore_errors=True)


_ARCHIVE_TOML = """[legibility.archive]
path = ".archive"
ref = "legacy"
object_format = "sha256"
since = "%s"
author = "fixture <fixture@example.invalid>"
exclude = []
"""


class TestLegacyArchive(unittest.TestCase):
    """ADR-0030 Decision 7, planted both ways: every defect fails, the untouched archive passes.

    The fixture: since = the base commit, then gone.txt is deleted and tool.sh (100755) edited,
    then tool.sh is deleted, then `mios-gen archive` builds .archive and it is committed."""

    def setUp(self):
        home = tempfile.mkdtemp(prefix="archive-home-")
        self.addCleanup(_rmtree, home)
        config = os.path.join(home, "gitconfig")
        with open(config, "w") as fh:
            fh.write("")
        # Hermetic git: no operator config (autocrlf, signing, hooks) reaches the fixture or the tool.
        self.env = {**os.environ, "GIT_CONFIG_GLOBAL": config, "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_AUTHOR_NAME": "fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
                    "GIT_COMMITTER_NAME": "fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
                    "GIT_CEILING_DIRECTORIES": os.path.dirname(home)}

    def _archive(self, *args):
        """mios-gen as the gate finds it; a program that is not built exits 127."""
        return subprocess.run([os.path.join(_ROOT, "tools/lib/native.sh"), "mios-gen", "archive", *args],
                              env=self.env, capture_output=True, text=True)

    def _git(self, d, *args, git_dir=None, stdin=None, env=None):
        where = ["--git-dir", git_dir] if git_dir else ["-C", d]
        return subprocess.run(["git", *where, *args], env=env or self.env, input=stdin,
                              capture_output=True, check=True).stdout.decode().strip()

    def _write(self, d, rel, text):
        path = os.path.join(d, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)
        if rel.endswith(".sh"):
            os.chmod(path, 0o755)

    def _repo(self):
        d = tempfile.mkdtemp(prefix="archive-")
        self.addCleanup(_rmtree, d)
        self._git(d, "init", "-q")
        self._write(d, "keep.txt", "kept\n")
        self._write(d, "gone.txt", "dropped at its base content\n")
        self._write(d, "tool.sh", "#!/bin/sh\necho one\n")
        self._write(d, "usr/share/mios/mios.toml", _ARCHIVE_TOML % "0")
        self._git(d, "add", "keep.txt", "gone.txt", "tool.sh", "usr/share/mios/mios.toml")
        self._git(d, "update-index", "--chmod=+x", "tool.sh")
        self._git(d, "commit", "-q", "-m", "base")
        since = self._git(d, "rev-parse", "HEAD")
        self._write(d, "usr/share/mios/mios.toml", _ARCHIVE_TOML % since)
        self._write(d, "tool.sh", "#!/bin/sh\necho two\n")
        self._git(d, "add", "usr/share/mios/mios.toml", "tool.sh")
        self._git(d, "update-index", "--chmod=+x", "tool.sh")  # where core.filemode is off (Windows)
        self._git(d, "rm", "-q", "gone.txt")
        self._git(d, "commit", "-q", "-m", "drop gone.txt, edit tool.sh")
        self._git(d, "rm", "-q", "tool.sh")
        self._git(d, "commit", "-q", "-m", "drop tool.sh")
        built = self._archive("--root", d)
        self.assertEqual(0, built.returncode, built.stdout + built.stderr)
        self._git(d, "add", "--all", "--", ".archive")
        self._git(d, "commit", "-q", "-m", "archive")
        return d

    def _check(self, d):
        return self._archive("--check", "--root", d)

    def _fails(self, d, expect, code=1):
        r = self._check(d)
        self.assertEqual(code, r.returncode, "a planted defect passed:\n" + r.stdout + r.stderr)
        self.assertIn(expect, r.stdout)

    def _plant(self, d, path, content, mode="100644"):
        """Rewrite the branch with `path` set to `content`, repack, and commit the store, so the
        planted entry is the only defect: no loose object, index or unstaged pack is left."""
        store = os.path.join(d, ".archive")
        scratch = tempfile.mkdtemp(prefix="archive-plant-")
        self.addCleanup(_rmtree, scratch)
        env = {**self.env, "GIT_INDEX_FILE": os.path.join(scratch, "index")}
        g = lambda *a, stdin=None: self._git(d, *a, git_dir=store, stdin=stdin, env=env)
        g("read-tree", "legacy")
        oid = g("hash-object", "-w", "--stdin", stdin=content.encode())
        g("update-index", "--add", "--cacheinfo", "%s,%s,%s" % (mode, oid, path))
        g("update-ref", "refs/heads/legacy", g("commit-tree", g("write-tree"), "-m", "planted"))
        g("-c", "repack.writeBitmaps=false", "-c", "pack.writeReverseIndex=false",
          "repack", "-a", "-d", "-q", "-n")
        g("prune-packed")
        self._git(d, "add", "--all", "--", ".archive")
        self._git(d, "commit", "-q", "-m", "plant %s" % path)

    def test_an_unmodified_archive_passes(self):
        d = self._repo()
        r = self._check(d)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("holds every dropped file: 2 dropped paths", r.stdout)
        rebuilt = self._archive("--root", d)
        self.assertEqual(0, rebuilt.returncode, rebuilt.stdout + rebuilt.stderr)
        self.assertIn("is already current", rebuilt.stdout)
        self.assertEqual("", self._git(d, "status", "--porcelain"))
        # The archive restores the last version, mode included.
        out = tempfile.mkdtemp(prefix="archive-restore-")
        self.addCleanup(_rmtree, out)
        self._git(d, "--work-tree", out, "restore", "--source=legacy", "--", "tool.sh", "gone.txt",
                  git_dir=os.path.join(d, ".archive"))
        with open(os.path.join(out, "tool.sh"), encoding="utf-8", newline="") as fh:
            self.assertEqual("#!/bin/sh\necho two\n", fh.read())
        with open(os.path.join(out, "gone.txt"), encoding="utf-8", newline="") as fh:
            self.assertEqual("dropped at its base content\n", fh.read())
        self.assertIn("100755", self._git(d, "ls-tree", "legacy", "tool.sh", git_dir=os.path.join(d, ".archive")))

    def test_a_dropped_file_missing_from_the_archive_fails(self):
        d = self._repo()
        self._git(d, "rm", "-q", "keep.txt")
        self._git(d, "commit", "-q", "-m", "drop keep.txt without re-archiving")
        self._fails(d, "missing: keep.txt")

    def test_retracking_an_archived_file_fails_until_the_archive_is_rebuilt(self):
        """A dropped file restored to the tree (install-mios-agents.sh) leaves the dropped set,
        so the archive must be rebuilt without it; committing the restore alone fails."""
        d = self._repo()
        store = os.path.join(d, ".archive")
        self.assertEqual("gone.txt\ntool.sh", self._git(d, "ls-tree", "--name-only", "legacy", git_dir=store))
        self._write(d, "tool.sh", "#!/bin/sh\necho restored\n")
        self._git(d, "add", "tool.sh")
        self._git(d, "update-index", "--chmod=+x", "tool.sh")
        self._git(d, "commit", "-q", "-m", "re-track tool.sh without rebuilding the archive")
        r = self._check(d)
        self.assertEqual(1, r.returncode, "a re-tracked archived file passed:\n" + r.stdout + r.stderr)
        self.assertEqual(["[archive] extra: tool.sh (archived, but not in the dropped set)"],
                         r.stdout.splitlines())
        rebuilt = self._archive("--root", d)
        self.assertEqual(0, rebuilt.returncode, rebuilt.stdout + rebuilt.stderr)
        self.assertIn("rebuilt at", rebuilt.stdout)
        self._git(d, "add", "--all", "--", ".archive")
        self._git(d, "commit", "-q", "-m", "rebuild the archive")
        self.assertEqual("", self._git(d, "status", "--porcelain"))
        r = self._check(d)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("holds every dropped file: 1 dropped paths", r.stdout)
        self.assertEqual("gone.txt", self._git(d, "ls-tree", "--name-only", "legacy", git_dir=store))
        self.assertEqual(1, len([n for n in os.listdir(os.path.join(store, "objects", "pack"))
                                 if n.endswith(".pack")]))

    def test_an_extra_path_fails(self):
        d = self._repo()
        self._plant(d, "planted.txt", "never tracked\n")
        self._fails(d, "extra: planted.txt")

    def test_changed_content_or_mode_fails(self):
        d = self._repo()
        self._plant(d, "gone.txt", "not its last content\n")
        self._fails(d, "content differs: gone.txt")
        self._plant(d, "tool.sh", "#!/bin/sh\necho two\n", mode="100644")
        self._fails(d, "mode differs: tool.sh")

    def test_a_shallow_clone_fails(self):
        d = self._repo()
        shallow = tempfile.mkdtemp(prefix="archive-shallow-")
        self.addCleanup(_rmtree, shallow)
        url = "file:///" + d.replace(os.sep, "/").lstrip("/")
        subprocess.run(["git", "clone", "-q", "--depth", "1", url, shallow], env=self.env,
                       capture_output=True, check=True)
        self._fails(shallow, "full history required (fetch-depth: 0)")

    def test_a_stray_hook_or_loose_object_fails(self):
        d = self._repo()
        self._write(d, ".archive/hooks/pre-commit", "#!/bin/sh\n")
        self._fails(d, ".archive/hooks/pre-commit is outside the allowed set")
        os.remove(os.path.join(d, ".archive/hooks/pre-commit"))
        self.assertEqual(0, self._check(d).returncode)
        self._git(d, "hash-object", "-w", "--stdin", git_dir=os.path.join(d, ".archive"), stdin=b"loose\n")
        self._fails(d, "is outside the allowed set")

    def test_outside_a_checkout_it_cannot_run(self):
        d = tempfile.mkdtemp(prefix="archive-nogit-")
        self.addCleanup(_rmtree, d)
        self._write(d, "usr/share/mios/mios.toml", _ARCHIVE_TOML % "0")
        self._fails(d, "cannot_run", code=2)


class TestNoResidualPlaceholders(unittest.TestCase):
    """task_2106: check_no_residual_placeholders guards systemd and Quadlet units."""

    def _run_gate(self, root, extra_env=None):
        env = dict(os.environ, MIOS_DRIFT_ROOT=str(root), MIOS_DRIFT_CHECK_ROOT=str(root))
        env.pop("MIOS_DEPLOYED_UNITS", None)
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["bash", os.path.join(_ROOT, "automation/98-drift-checks.sh"),
             "check_no_residual_placeholders"],
            env=env,
            capture_output=True,
            text=True,
        )

    def _fixture(self):
        d = tempfile.mkdtemp(prefix="mios-t2106-")
        self.addCleanup(shutil.rmtree, d, True)
        root = Path(d)
        (root / "usr/share/mios").mkdir(parents=True)
        shutil.copy2(os.path.join(_ROOT, "usr/share/mios/mios.toml"), root / "usr/share/mios/mios.toml")
        (root / "usr/lib").mkdir(parents=True)
        os.symlink(os.path.join(_ROOT, "usr/lib/mios"), root / "usr/lib/mios")
        (root / "usr/lib/systemd/system").mkdir(parents=True)
        (root / "usr/share/containers/systemd").mkdir(parents=True)
        return root

    def test_real_tree_passes(self):
        r = self._run_gate(_ROOT)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("no residual un-allowlisted ${MIOS_*} placeholders", r.stdout)

    def test_unallowlisted_placeholder_in_service_fails(self):
        root = self._fixture()
        (root / "usr/lib/systemd/system/bad.service").write_text(
            "[Service]\nEnvironment=PORT=${MIOS_PORT_FOO}\n", encoding="utf-8"
        )
        r = self._run_gate(root)
        self.assertNotEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("MIOS_PORT_FOO", r.stdout + r.stderr)

    def test_default_syntax_on_execstart_fails_when_not_in_ssot(self):
        root = self._fixture()
        (root / "usr/lib/systemd/system/bad-exec.service").write_text(
            "[Service]\nEnvironmentFile=-/run/x.env\nExecStart=/bin/true ${MIOS_PORT_FOO:-8643}\n",
            encoding="utf-8",
        )
        r = self._run_gate(root)
        self.assertNotEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("MIOS_PORT_FOO", r.stdout + r.stderr)

    def test_residual_placeholder_in_quadlet_fails(self):
        root = self._fixture()
        (root / "usr/share/containers/systemd/bad.container").write_text(
            "[Container]\nPublishPort=127.0.0.1:${MIOS_PORTS_AGENT_PIPE:-8700}:8700\n",
            encoding="utf-8",
        )
        r = self._run_gate(root)
        self.assertNotEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("bad.container", r.stdout + r.stderr)

    def test_generated_quadlet_awaiting_render_passes_until_deployed(self):
        root = self._fixture()
        unit = root / "usr/share/containers/systemd/gen.container"
        head = "# DO NOT EDIT -- regenerate via miosd\n[Container]\n"
        unit.write_text(head + "PublishPort=${MIOS_PORTS_AGENT_PIPE:-8700}:8700\n", encoding="utf-8")
        r = self._run_gate(root)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertNotEqual(0, self._run_gate(root, {"MIOS_DEPLOYED_UNITS": "1"}).returncode)
        unit.write_text(head + "PublishPort=${MIOS_PORT_FOO:-1}:1\n", encoding="utf-8")
        self.assertNotEqual(0, self._run_gate(root).returncode)

    def test_deployed_mode_rejects_even_ssot_placeholder(self):
        root = self._fixture()
        (root / "usr/lib/systemd/system/unrendered.service").write_text(
            "[Service]\nEnvironment=P=${MIOS_PORTS_AGENT_PIPE:-8700}\n", encoding="utf-8"
        )
        self.assertEqual(0, self._run_gate(root).returncode)
        r = self._run_gate(root, {"MIOS_DEPLOYED_UNITS": "1"})
        self.assertNotEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("deployed unit tree", r.stdout + r.stderr)

    def test_shell_escaped_and_bare_runtime_exec_exemptions_pass(self):
        root = self._fixture()
        (root / "usr/lib/systemd/system/ok.service").write_text(
            "# comment mentioning ${MIOS_PORT_FOO}\n"
            "[Service]\n"
            "EnvironmentFile=-/run/ok.env\n"
            "ExecStart=/bin/sh -c 'echo $${MIOS_PORT_FOO}' ${MIOS_RUNTIME_ONLY}\n",
            encoding="utf-8",
        )
        r = self._run_gate(root)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=1)
