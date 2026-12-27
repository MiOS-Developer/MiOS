#!/usr/bin/env python3
# AI-hint: Sibling test for tools/drift-checks.py; asserts each extracted check is importable, dispatchable and agrees with the shell gate.
# AI-related: tools/drift-checks.py, automation/98-drift-checks.sh
"""These three checks used to be heredocs, where a syntax error surfaced only
when the check ran and nothing could lint them. The point of the extraction is
that they are now reachable from a test, so this asserts exactly that.
"""
import ast
import importlib.util
import contextlib
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.dirname(_HERE)
_MOD_PATH = os.path.join(_HERE, "drift-checks.py")

def _load():
    spec = importlib.util.spec_from_file_location("drift_checks", _MOD_PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

MOD = _load()

def strip_shell_comments(text):
    """Drop shell comments (# outside quotes) so commented-out invocations are ignored."""
    out, quote = [], None
    for line in text.split("\n"):
        keep = []
        for i, ch in enumerate(line):
            if quote:
                if ch == quote: quote = None
            elif ch in "\"'": quote = ch
            elif ch == "#" and (i == 0 or line[i - 1] in " \t;&|(" ): break
            keep.append(ch)
        out.append("".join(keep))
    return "\n".join(out)

def gate_invokes(gate, name):
    """True when a dispatched check_*() runs `tools/drift-checks.py <name>` outside comments/if-false."""
    clean = re.sub(r"(?ms)^\s*if\s+false\b.*?^\s*fi\b", "", strip_shell_comments(gate))
    pat = r'tools/drift-checks\.py["\x27]?\s+' + re.escape(name) + r'(?=[\s"\x27);&|]|$)'
    dispatched = set(re.findall(r"(?m)^\s*_run_check\s+(check_\w+)\b", clean))
    return any(m.group(1) in dispatched and re.search(pat, m.group(2))
               for m in re.finditer(r"(?ms)^(check_\w+)\(\)\s*\{([^\n}]*\}|\n.*?^\})", clean))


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


class TestDocPortScheme(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-doc-port-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.write("README.md", "Use the SSOT port keys.\n")
        self.policy()

    def write(self, path, body):
        full = self.root / path
        full.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(body, bytes):
            full.write_bytes(body)
        else:
            full.write_text(body, encoding="utf-8")
        return full

    def policy(self, retired="[11450, 8888, 8640]", paths='["README.md"]',
               exemptions="[]", ceiling=0):
        self.write("usr/share/mios/mios.toml", f"""
[ports]
win_llm_light = 11450
legacy_internal = 8888
[ports.categories.inference.pinned]
win_llm_light = 11450
[ports.categories.webtools.pinned]
legacy_internal = 8888
[docs]
retired_ports = {retired}
retired_port_successors = {{ {", ".join(f'{p} = "win_llm_light"' for p in __import__("json").loads(retired))} }}
port_clean = {paths}
retired_code_exemptions = {exemptions}
max_retired_code_exemptions = {ceiling}
""")

    def check(self):
        output = io.StringIO()
        with mock.patch.dict(os.environ, MIOS_DRIFT_ROOT=str(self.root)):
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                code = MOD.check_doc_port_scheme()
        return code, output.getvalue()

    def test_plain_source_and_current_port_keys_pass(self):
        self.write("usr/libexec/mios/serve", '#!/bin/sh\nexec service "$MIOS_PORT_LLM_LIGHT"\n')
        self.assertEqual((0, ""), self.check())

    def test_real_elf_font_png_and_valid_zipapp_are_not_source(self):
        # Shipped artifacts rather than fake UTF-8 bytes with a binary extension. Embed retired
        # digits to make the control fail under the former lossy text scanner.
        retired = b"\n11450\n8888\n"
        for rel in ("usr/libexec/mios/wayvnc/wayvnc", "usr/share/mios/portal/icon-512.png"):
            source = Path(_ROOT) / rel
            self.write("usr/lib/mios/artifacts/" + source.name, source.read_bytes() + retired)
        # No font is source: the start of a TrueType file stands in for one.
        self.write("usr/lib/mios/artifacts/font.ttf", b"\x00\x01\x00\x00\x00\x0b\x00\x80" + retired)
        # The dashboard entry is now source. Keep the archive decoder control
        # using a real executable ZIP instead of disguising its new shell adapter.
        payload = io.BytesIO()
        with zipfile.ZipFile(payload, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("__main__.py", "print('private archive fixture')\n")
        self.write("usr/lib/mios/artifacts/mios-archive",
                   b"#!/usr/bin/env python3\n" + payload.getvalue() + b"\n11450\n8888\n")
        self.assertEqual((0, ""), self.check())

    def test_binary_extension_cannot_hide_text_port(self):
        self.write("usr/lib/mios/renamed.so", "PORT = 8640\n")
        code, output = self.check()
        self.assertEqual(1, code)
        self.assertIn("retired port 8640 in code file usr/lib/mios/renamed.so:1", output)

    def test_generated_provenance_ranges_are_not_ports(self):
        for first, last in ((8432, 8432), (8640, 8672), (11450, 11450)):
            with self.subTest(first=first):
                self.write("README.md",
                           f"<!-- mios-src:f9c9aeeb4bbd from usr/share/mios/mios.toml:{first}-{last} -->\n")
                self.assertEqual((0, ""), self.check())

    def test_provenance_cannot_hide_adjacent_or_malformed_reference(self):
        for body in (
            "<!-- mios-src:f9c9aeeb4bbd from source.py:8640-8641 --> http://localhost:11450/v1",
            "<!-- mios-src:not-a-hash from source.py:8640-8641 -->",
            "<!-- unrelated comment: 11450 -->",
        ):
            with self.subTest(body=body):
                self.write("README.md", body + "\n")
                code, output = self.check()
                self.assertEqual(1, code)
                self.assertIn("retired port literal in README.md:1", output)

    def test_current_pinned_rows_in_own_generated_blocks_pass(self):
        self.write("README.md", """<!-- MIOS-GEN:ports:inference -->
| inference | win_llm_light (pinned) | 11450 |
<!-- /MIOS-GEN:ports:inference -->
<!-- MIOS-GEN:ports:webtools -->
| webtools | legacy_internal (pinned) | 8888 |
<!-- /MIOS-GEN:ports:webtools -->
""")
        self.assertEqual((0, ""), self.check())

    def test_pinned_numbers_still_fail_outside_exact_current_row(self):
        for body in (
            "| inference | win_llm_light (pinned) | 11450 |",
            "<!-- MIOS-GEN:ports:webtools -->\n| inference | win_llm_light (pinned) | 11450 |",
            "<!-- MIOS-GEN:ports:inference -->\n| inference | win_llm_light (pinned) | 8888 |",
            "<!-- MIOS-GEN:ports:inference -->\n| inference | win_llm_light | 11450 |",
            "<!-- MIOS-GEN:ports:inference -->\nhttp://localhost:11450/v1",
            "<!-- MIOS-GEN:ports:inference -->\n<!-- /MIOS-GEN:ports:inference -->\n| inference | win_llm_light (pinned) | 11450 |",
        ):
            with self.subTest(body=body):
                self.write("README.md", body + "\n")
                code, output = self.check()
                self.assertEqual(1, code)
                self.assertIn("retired port literal", output)

    def test_stale_pinned_allocation_fails(self):
        p = self.root / "usr/share/mios/mios.toml"
        p.write_text(p.read_text().replace("[ports]\nwin_llm_light = 11450",
                                          "[ports]\nwin_llm_light = 8500"))
        self.write("README.md", "<!-- MIOS-GEN:ports:inference -->\n"
                   "| inference | win_llm_light (pinned) | 11450 |\n")
        self.assertEqual(1, self.check()[0])

    def test_live_retired_literals_in_docs_and_code_fail(self):
        for path in ("README.md", "usr/libexec/mios/serve",
                     "usr/lib/mios/renamed-without-extension"):
            for body in ("http://localhost:11450/v1", "LEGACY_PORT = 8640"):
                with self.subTest(path=path, body=body):
                    p = self.write(path, body + "\n")
                    code, output = self.check()
                    self.assertEqual(1, code)
                    self.assertIn(path + ":1", output)
                    p.unlink()
                    self.write("README.md", "Clean again.\n")

    def test_declared_doc_binary_or_invalid_utf8_fails_closed(self):
        for body in (b"\x7fELF\x00\n11450", b"clean\n\xff", b"clean\x00text"):
            with self.subTest(body=body):
                self.write("README.md", body)
                code, output = self.check()
                self.assertEqual(1, code)
                self.assertIn("cannot read text input README.md", output)

    def test_invalid_source_bytes_are_not_silently_ignored(self):
        for body in (b"#!/bin/sh\nPORT=8640\x00", b"PORT=\xff8640"):
            with self.subTest(body=body):
                self.write("usr/libexec/mios/serve", body)
                code, output = self.check()
                self.assertEqual(1, code)
                self.assertIn("cannot read text input usr/libexec/mios/serve", output)

    def test_unreadable_doc_or_source_fails_closed(self):
        original_open = open
        for rel in ("README.md", "usr/libexec/mios/serve"):
            denied = self.write(rel, "clean\n")
            def deny(path, *args, **kwargs):
                if os.fspath(path) == str(denied):
                    raise PermissionError("planted unreadable file")
                return original_open(path, *args, **kwargs)
            with self.subTest(rel=rel), mock.patch("builtins.open", side_effect=deny):
                code, output = self.check()
                self.assertEqual(1, code)
                self.assertIn("planted unreadable file", output)
                self.assertIn(rel, output)

    def test_missing_or_malformed_declared_policy_cannot_pass(self):
        for retired, paths in (("[]", '["README.md"]'), ('["11450"]', '["README.md"]'),
                               ("[true]", '["README.md"]'), ("[65536]", '["README.md"]'),
                               ("[11450]", "[]"), ("[11450]", '"README.md"'),
                               ("[11450]", '[""]'), ("[11450]", '["missing.md"]')):
            with self.subTest(retired=retired, paths=paths):
                self.policy(retired=retired, paths=paths)
                self.assertEqual(1, self.check()[0])
        self.write("usr/share/mios/mios.toml", "not = [valid")
        code, output = self.check()
        self.assertEqual(1, code)
        self.assertIn("cannot read required SSOT", output)
        (self.root / "usr/share/mios/mios.toml").unlink()
        self.assertEqual(1, self.check()[0])

    def test_alias_metadata_is_not_followed_outside_checkout(self):
        alias = self.root / "usr/libexec/mios/alias"
        alias.parent.mkdir(parents=True)
        alias.symlink_to("/nonexistent/mios-runtime-target")
        self.assertEqual((0, ""), self.check())
        self.policy(paths='["usr/libexec/mios/alias"]')
        self.assertEqual(1, self.check()[0])

    def test_exemption_register_remains_shrink_only(self):
        path = "usr/lib/mios/fixture.py"
        self.write(path, "PORT = 8640\n")
        self.policy(exemptions=f'["{path}"]', ceiling=1)
        self.assertEqual((0, ""), self.check())
        self.write(path, "PORT_KEY = 'llm_light'\n")
        code, output = self.check()
        self.assertEqual(1, code)
        self.assertIn("contains clean file", output)
        self.policy(exemptions=f'["{path}"]', ceiling=0)
        self.assertIn("EXCEEDS ceiling", self.check()[1])


class TestExtractedChecks(unittest.TestCase):
    def test_the_module_imports(self):
        """A heredoc could not be imported at all; that was the defect."""
        self.assertTrue(callable(MOD.check_resolver_differential_parity))

    def test_every_subcommand_maps_to_a_callable(self):
        # Not a fixed count: the module grows as more checks leave their
        # heredocs, and asserting the number only breaks the test when the
        # extraction it exists to encourage actually happens.
        self.assertGreaterEqual(len(MOD.SUBCOMMANDS), 3)
        for name, fn in MOD.SUBCOMMANDS.items():
            self.assertTrue(callable(fn), name)
            self.assertNotIn("_", name, "subcommands are hyphenated: %s" % name)

    def test_an_unknown_subcommand_exits_two(self):
        r = subprocess.run([sys.executable, _MOD_PATH, "no-such-check"],
                           capture_output=True, text=True, cwd=_ROOT)
        self.assertEqual(2, r.returncode)

    def test_no_subcommand_exits_two(self):
        r = subprocess.run([sys.executable, _MOD_PATH],
                           capture_output=True, text=True, cwd=_ROOT)
        self.assertEqual(2, r.returncode)

    def test_each_check_runs_against_the_shipped_tree(self):
        env = dict(os.environ, MIOS_DRIFT_ROOT=_ROOT, MIOS_ROOT=_ROOT)
        for name in MOD.SUBCOMMANDS:
            r = subprocess.run([sys.executable, _MOD_PATH, name],
                               capture_output=True, text=True, cwd=_ROOT, env=env)
            if r.returncode == 0:
                continue
            # A check whose input tool cannot execute on THIS host must still
            # report that as a violation rather than crash. Asserting a bare 0
            # made the test depend on the host: mios-env-snapshot's shebang
            # does not resolve on Windows, so the check correctly reports a
            # missing input there while passing on Linux.
            # Non-zero has two legitimate causes and one illegitimate one.
            # Legitimate: the check found a real violation, or its input tool
            # cannot execute on THIS host (mios-env-snapshot's shebang does not
            # resolve on Windows) -- both are the check REPORTING. Illegitimate:
            # it crashed, or it exited non-zero saying nothing at all, which is
            # indistinguishable from a pass to anyone reading the log.
            #
            # Requiring a specific phrase here was wrong: it made a check that
            # correctly reported a real legibility violation look like a broken
            # check, because the violation text does not say "missing".
            out = (r.stdout or "") + (r.stderr or "")
            self.assertNotIn("Traceback", out,
                             "%s crashed instead of reporting" % name)
            self.assertTrue(
                out.strip(),
                "%s exited %d silently -- a non-zero exit with no diagnostic "
                "cannot be acted on" % (name, r.returncode))

    def test_the_shell_gate_calls_the_module_not_a_heredoc(self):
        with open(os.path.join(_ROOT, "automation/98-drift-checks.sh"), encoding="utf-8", errors="replace") as fh:
            gate = fh.read()
        import inspect
        for name in MOD.SUBCOMMANDS:
            if gate_invokes(gate, name):
                continue
            # Ported to native: the entry here must re-enter the gate's own
            # function, and that function must not call back -- one mechanism.
            fn = "check_" + name.replace("-", "_")
            src = inspect.getsource(MOD.SUBCOMMANDS[name])
            self.assertTrue("98-drift-checks.sh" in src and '"%s"' % fn in src,
                            "%s neither dispatches to the module nor re-enters the gate" % fn)
            body = re.search(r"(?ms)^%s\(\) \{\n(.*?)^\}" % re.escape(fn), gate)
            self.assertIsNotNone(body, "%s is not defined in the shell gate" % fn)
            self.assertNotIn("drift-checks.py", body.group(1),
                             "%s and its compatibility entry call each other" % fn)


# A checkout that never had a file is a skip; a TRACKED file that has gone
# missing is the gate's own subject disappearing, and nineteen checks answered
# that with a silent 0.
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

    def test_no_check_still_answers_a_missing_subject_with_a_bare_zero(self):
        with open(_MOD_PATH, encoding="utf-8") as fh:
            tree = ast.parse(fh.read())
        offenders, seen = [], 0
        for fn in ast.walk(tree):
            if not isinstance(fn, ast.FunctionDef) or not fn.name.startswith("check_"):
                continue
            seen += 1
            for node in ast.walk(fn):
                if not isinstance(node, ast.If):
                    continue
                # Any presence test, not just `not isfile(x)`: the multi-subject
                # forms `not A or not B` and `not (A and B)` hid three of these.
                if not any(isinstance(n, ast.Attribute)
                           and n.attr in ("isfile", "isdir", "exists")
                           for n in ast.walk(node.test)):
                    continue
                if len(node.body) != 1:
                    continue
                s = node.body[0]
                bare = (isinstance(s, ast.Return) and isinstance(s.value, ast.Constant)
                        and type(s.value.value) is int and s.value.value == 0)
                if isinstance(s, ast.Expr) and isinstance(s.value, ast.Call):
                    f = s.value.func
                    if isinstance(f, ast.Attribute) and f.attr == "exit" and s.value.args:
                        a = s.value.args[0]
                        bare = (isinstance(a, ast.Constant)
                                and type(a.value) is int and a.value == 0)
                if bare:
                    offenders.append("%s:%d" % (fn.name, node.lineno))
        self.assertGreater(seen, 50, "the module did not parse into checks")
        self.assertEqual([], offenders,
                         "route these through _absent(root, path)")

    def test_no_check_answers_a_failed_import_of_a_repo_module_with_success(self):
        """The sibling shape the isfile guard above cannot see.

        `try: import mios_X / except: return 0` reads as a dependency guard, but
        every mios_* module here is a tracked deliverable importing stdlib only,
        so the only way the import fails is the subject going missing. 4ca3d35
        converted three of these and left check_docs_ratchet's mios_comments.
        """
        repo_mods = set()
        for dirpath, dirnames, filenames in os.walk(_ROOT):
            dirnames[:] = [d for d in dirnames if d not in (".git", "node_modules")]
            for name in filenames:
                if name.endswith(".py"):
                    repo_mods.add(name[:-3])
        stdlib = set(sys.stdlib_module_names)

        with open(_MOD_PATH, encoding="utf-8") as fh:
            tree = ast.parse(fh.read())
        offenders, handlers = [], 0
        for node in ast.walk(tree):
            if not isinstance(node, ast.Try):
                continue
            imported = []
            for sub in ast.walk(node):
                if isinstance(sub, ast.Import):
                    imported += [a.name.split(".")[0] for a in sub.names]
                elif isinstance(sub, ast.ImportFrom) and sub.module:
                    imported.append(sub.module.split(".")[0])
            if not imported:
                continue
            for h in node.handlers:
                handlers += 1
                answered_ok = False
                for sub in ast.walk(h):
                    if (isinstance(sub, ast.Return) and isinstance(sub.value, ast.Constant)
                            and type(sub.value.value) is int and sub.value.value == 0):
                        answered_ok = True
                if not answered_ok:
                    continue
                hit = sorted({m for m in imported
                              if m in repo_mods and m not in stdlib})
                if hit:
                    offenders.append("line %d imports %s" % (node.lineno, ",".join(hit)))
        self.assertGreater(handlers, 0, "no import guard was examined at all")
        self.assertGreater(len(repo_mods), 100, "the repo module index is empty")
        self.assertEqual([], offenders,
                         "a tracked module that will not import is a dropped "
                         "subject -- gate it with _absent(root, path) and fail")


# A check whose corpus is `git ls-files` answers a refusing git with an empty
# list, and every scan of an empty list is clean. _absent covers one named
# file; _tracked covers the listing the walk is built from.
_CORPUS_CHECKS = ("usr-over-etc", "legibility-ratchet", "bake-refs-parity",
                  "no-inert-ssot-tables")

@unittest.skipUnless(os.name == "posix", "the refusing-git shim is a shell script")
class TestUnlistableCorpus(unittest.TestCase):
    def _refusing_git(self):
        d = tempfile.mkdtemp(prefix="nogit-")
        self.addCleanup(shutil.rmtree, d, True)
        shim = os.path.join(d, "git")
        with open(shim, "w") as fh:
            fh.write('#!/bin/sh\necho "fatal: dubious ownership" >&2\nexit 128\n')
        os.chmod(shim, 0o755)
        return d

    def _repo(self, empty=False):
        d = tempfile.mkdtemp(prefix="corpus-")
        self.addCleanup(shutil.rmtree, d, True)
        subprocess.run(["git", "-C", d, "init", "-q"], check=True)
        if not empty:
            with open(os.path.join(d, "kept.txt"), "w") as fh:
                fh.write("x\n")
            subprocess.run(["git", "-C", d, "add", "-A"], check=True,
                           capture_output=True)
        return d

    def test_a_listed_corpus_is_not_a_verdict(self):
        paths, rc = MOD._tracked(self._repo())
        self.assertIsNone(rc)
        self.assertIn("kept.txt", paths)

    def test_a_root_that_is_not_a_checkout_still_skips(self):
        d = tempfile.mkdtemp(prefix="corpus-plain-")
        self.addCleanup(shutil.rmtree, d, True)
        self.assertEqual((None, 0), MOD._tracked(d))

    def test_a_checkout_git_refuses_to_list_fails(self):
        d = self._repo()
        old = os.environ["PATH"]
        os.environ["PATH"] = self._refusing_git() + os.pathsep + old
        self.addCleanup(os.environ.__setitem__, "PATH", old)
        self.assertEqual((None, 1), MOD._tracked(d))

    def test_a_checkout_with_nothing_tracked_fails(self):
        """An empty index is not "no violations" -- nothing was read."""
        self.assertEqual((None, 1), MOD._tracked(self._repo(empty=True)))

    def test_no_corpus_check_reports_success_without_a_corpus(self):
        """The before/after control: all three exited 0 here pre-repair."""
        env = dict(os.environ, MIOS_DRIFT_ROOT=_ROOT, MIOS_ROOT=_ROOT)
        env["PATH"] = self._refusing_git() + os.pathsep + env["PATH"]
        for name in _CORPUS_CHECKS:
            r = subprocess.run([sys.executable, _MOD_PATH, name],
                               capture_output=True, text=True, cwd=_ROOT, env=env)
            out = (r.stdout or "") + (r.stderr or "")
            self.assertNotEqual(
                0, r.returncode,
                "%s reported success on a corpus git never gave it" % name)
            self.assertTrue(out.strip(), "%s failed silently" % name)

class TestBoundImageStore(unittest.TestCase):
    """Exercise the source tree and baked binding directory as separate states."""

    STORE = "/usr/lib/bootc/storage"

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="bound-store-")
        self.addCleanup(shutil.rmtree, self.root, True)
        self.write("usr/share/mios/mios.toml", '[build.bake]\n'
                   f'additional_image_store = "{self.STORE}"\n'
                   'firstboot_tokens = ["floating"]\n')
        self.unit = self.write("usr/share/containers/systemd/core.container",
                               self.container("example/core:stable", self.STORE))
        self.write("usr/lib/bootc/bound-images.d/.gitkeep", "")

    def write(self, relative, content):
        path = os.path.join(self.root, relative)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(content)
        return path

    def container(self, image, store=None):
        return "[Container]\nImage=" + image + "\n" + (
            f"GlobalArgs=--storage-opt=additionalimagestore={store}\n" if store else "")

    def check(self, expected, message=""):
        result = subprocess.run([sys.executable, _MOD_PATH, "bound-image-store"],
                                env=dict(os.environ, MIOS_DRIFT_ROOT=self.root),
                                capture_output=True, text=True)
        self.assertEqual(expected, result.returncode, result.stdout + result.stderr)
        if message:
            self.assertIn(message, result.stderr)

    def test_source_and_commented_global_store_pass(self):
        self.write("etc/containers/storage.conf", '[storage.options]\n'
                   f'# additionalimagestores = ["{self.STORE}"]\n')
        self.check(0)

    def test_missing_ssot_fails(self):
        os.unlink(os.path.join(self.root, "usr/share/mios/mios.toml"))
        self.check(1, "SSOT or generated Quadlet directory is missing")

    def test_missing_unit_store_fails(self):
        self.write("usr/share/containers/systemd/core.container", self.container("example/core:stable"))
        self.check(1, "core.container: expected one additionalimagestore")

    def test_firstboot_store_fails(self):
        self.write("usr/share/containers/systemd/float.container", self.container("example/floating", self.STORE))
        self.check(1, "float.container: firstboot or user-scope")

    def test_user_store_fails(self):
        self.write("usr/share/containers/systemd/users/user.container", self.container("example/user", self.STORE))
        self.check(1, "user.container: firstboot or user-scope")

    def test_empty_baked_directory_fails(self):
        os.unlink(os.path.join(self.root, "usr/lib/bootc/bound-images.d/.gitkeep"))
        self.check(1, "core.container: missing bound Quadlet symlink")

    def test_global_store_fails(self):
        self.write("etc/containers/storage.conf", '[storage.options]\n'
                   f'additionalimagestores = ["{self.STORE}"]\n')
        self.check(1, "bootc store must not be enabled globally")

    def test_host_override_takes_precedence(self):
        self.write("usr/share/containers/systemd/core.container", self.container("example/core"))
        self.write("etc/containers/systemd/core.container", self.container("example/core", self.STORE))
        self.check(0)

    def test_complete_binding_and_wrong_target(self):
        marker = os.path.join(self.root, "usr/lib/bootc/bound-images.d/.gitkeep")
        link = os.path.join(os.path.dirname(marker), "core.container")
        try:
            os.symlink(self.unit, link)
        except OSError as exc:
            self.skipTest(f"host cannot create symlinks: {exc}")
        os.unlink(marker)
        self.check(0)
        os.unlink(link)
        other = self.write("other.container", self.container("example/other", self.STORE))
        os.symlink(other, link)
        self.check(1, "symlink targets wrong Quadlet")


    def test_fhs_absolute_and_relative_binding_match_checkout_target(self):
        marker = Path(self.root) / "usr/lib/bootc/bound-images.d/.gitkeep"
        marker.unlink()
        link = marker.parent / "core.container"
        for target in ("/usr/share/containers/systemd/core.container",
                       "../../../share/containers/systemd/core.container"):
            with self.subTest(target=target):
                link.symlink_to(target)
                self.check(0)
                link.unlink()

    def test_broken_escaped_external_and_cyclic_bindings_fail(self):
        marker = Path(self.root) / "usr/lib/bootc/bound-images.d/.gitkeep"
        marker.unlink()
        link = marker.parent / "core.container"
        for target in ("/etc/passwd", "../../../../../../escape", "core.container",
                       "/usr/share/containers/systemd/missing.container"):
            with self.subTest(target=target):
                link.symlink_to(target)
                self.check(1, "missing or broken symlink")
                link.unlink()

    def test_unreadable_selected_target_does_not_pass(self):
        marker = Path(self.root) / "usr/lib/bootc/bound-images.d/.gitkeep"
        marker.unlink()
        (marker.parent / "core.container").symlink_to("/usr/share/containers/systemd/core.container")
        original = Path.open
        def deny(path, *args, **kwargs):
            if str(path) == self.unit and args and args[0] == "rb":
                raise PermissionError("planted unreadable Quadlet")
            return original(path, *args, **kwargs)
        import contextlib, io
        output = io.StringIO()
        with mock.patch.dict(os.environ, MIOS_DRIFT_ROOT=self.root), mock.patch.object(
                Path, "open", deny), contextlib.redirect_stderr(output):
            self.assertEqual(1, MOD.check_bound_image_store())
        self.assertIn("planted unreadable Quadlet", output.getvalue())


class TestNativeBackendContracts(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-backend-contract-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.policy = self.root / "usr/share/mios/mios.toml"
        self.policy.parent.mkdir(parents=True)
        import mios_tracked
        self.paths = mios_tracked
        patch = mock.patch.dict(os.environ, MIOS_DRIFT_ROOT=str(self.root))
        patch.start()
        self.addCleanup(patch.stop)

    def check(self, command, declarations):
        self.policy.write_text("[verbs.probe]\ncmd = " + repr(command) + "\n")
        output = io.StringIO()
        import contextlib
        with mock.patch.object(self.paths, "native_install_paths", return_value=declarations):
            with contextlib.redirect_stderr(output):
                result = MOD.check_verb_backends()
        return result, output.getvalue()

    def test_exact_native_install_and_exposure_metadata_are_used(self):
        declared = {"/usr/libexec/mios/mios-worker":"mios-worker"}
        for command in ("mios-worker --help", "/usr/libexec/mios/mios-worker --help"):
            with self.subTest(command=command):
                self.assertEqual(0, self.check(command, declared)[0])
        self.assertEqual(1, self.check("/usr/bin/mios-worker --help", declared)[0])
        declared["/usr/bin/mios-worker"] = "mios-worker"
        self.assertEqual(0, self.check("/usr/bin/mios-worker --help", declared)[0])

    def test_arbitrary_path_name_and_unknown_backend_fail(self):
        fake = self.root / "path/mios-unknown"
        fake.parent.mkdir()
        fake.write_text("#!/bin/sh\nexit 0\n")
        fake.chmod(0o755)
        with mock.patch.dict(os.environ, PATH=str(fake.parent) + os.pathsep + os.environ["PATH"]):
            code, output = self.check("mios-unknown", {"/usr/bin/mios-worker":"mios-worker"})
        self.assertEqual(1, code)
        self.assertIn("mios-unknown", output)

    def test_existing_source_backend_is_still_valid(self):
        source = self.root / "usr/libexec/mios/mios-script"
        source.parent.mkdir(parents=True)
        source.write_text("#!/bin/sh\nexit 0\n")
        self.assertEqual(0, self.check("mios-script", {})[0])

    def test_declared_name_does_not_hide_broken_alias_or_directory(self):
        node = self.root / "usr/bin/mios-worker"
        node.parent.mkdir(parents=True)
        declared = {"/usr/bin/mios-worker":"mios-worker"}
        node.symlink_to("/missing/mios-unknown")
        self.assertEqual(1, self.check("/usr/bin/mios-worker", declared)[0])
        node.unlink()
        node.mkdir()
        self.assertEqual(1, self.check("/usr/bin/mios-worker", declared)[0])

    def test_unreadable_source_cannot_fall_back_to_native_declaration(self):
        source = self.root / "usr/bin/mios-worker"
        source.parent.mkdir(parents=True)
        source.write_text("source")
        original = Path.open
        def deny(path, *args, **kwargs):
            if path == source:
                raise PermissionError("planted unreadable backend")
            return original(path, *args, **kwargs)
        with mock.patch.object(Path, "open", deny):
            code, output = self.check("/usr/bin/mios-worker", {"/usr/bin/mios-worker":"mios-worker"})
        self.assertEqual(1, code)
        self.assertIn("planted unreadable backend", output)

    def test_failed_native_metadata_is_a_diagnostic_failure(self):
        self.policy.write_text('[verbs.probe]\ncmd="mios-worker"\n')
        output = io.StringIO()
        import contextlib
        with mock.patch.object(self.paths, "native_install_paths", side_effect=
                               self.paths.NativeCatalogError("planted invalid metadata")):
            with contextlib.redirect_stderr(output):
                self.assertEqual(1, MOD.check_verb_backends())
        self.assertIn("planted invalid metadata", output.getvalue())


# The bound-image-store projection left Python with tools/generate-pod-quadlets.py
# (f22b85ff, ported to `mios-gen pod-quadlets`). Its six cases now run beside the
# implementation as the bound_store_* tests in tools/native/mios-gen/src/pod_quadlets.rs.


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


# The task_940 pair: a priority scale and a ceiling that must equal its register's
# size, both 9 once -- two facts that agreed by accident.
T996_ENV = {"MIOS_SCHED_URGENCY_HIGH": "9", "MIOS_SSOT_TABLES_MAX_UNCONSUMED": "9"}
T996_SOURCES = {"MIOS_SCHED_URGENCY_HIGH": "sched.urgency_high",
                "MIOS_SSOT_TABLES_MAX_UNCONSUMED": "ssot_tables.max_unconsumed"}
T996_ROW = ("MIOS_SCHED_URGENCY_HIGH", "MIOS_SSOT_TABLES_MAX_UNCONSUMED", "keep-distinct",
            "# a priority level vs a ceiling pinned to its register's size; they agree by accident")


def _value_fixture(tmp, emitted, sources):
    """A snapshot tool printing `emitted` and a resolver whose names registry
    carries `sources` -- the two inputs both value gates read."""
    snap = os.path.join(tmp, "snapshot.sh")
    with open(snap, "w", encoding="utf-8") as fh:
        fh.write("#!/usr/bin/env bash\n")
        for k, v in emitted.items():
            fh.write("printf '%%s\\n' '%s=%s'\n" % (k, v))
    resolver = os.path.join(tmp, "mios-resolver")
    with open(resolver, "w", encoding="utf-8") as fh:
        fh.write("#!%s\nimport json\nprint(json.dumps(%r))\n"
                 % (sys.executable, {"entries": [], "sources": sources}))
    os.chmod(resolver, 0o755)
    return snap, resolver


class TestValueDupCoincidence(unittest.TestCase):
    """check_no_duplicate_value_key over declarations, and task_942's one exit."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-value-dup-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def _run(self, emitted, sources, rows=(), ledger=()):
        snap, resolver = _value_fixture(self.tmp, emitted, sources)
        with open(os.path.join(self.tmp, "value-aliases.tsv"), "w", encoding="utf-8") as fh:
            fh.write("# canonical\talias\tdisposition\n")
            for row in rows:
                fh.write("\t".join(row) + "\n")
        base = os.path.join(self.tmp, "value-dup-baseline.tsv")
        with open(base, "w", encoding="utf-8") as fh:
            fh.write("#!ceiling\t%d\n" % len(ledger))
            for val, keys in ledger:
                fh.write("%s\t%d\t%s\n" % (val, len(keys), ",".join(keys)))
        env = dict(os.environ, MIOS_RESOLVER_BIN=resolver, MIOS_TOML_ROOT=self.tmp)
        return subprocess.run([sys.executable, _MOD_PATH, "no-duplicate-value-key", snap, base],
                              capture_output=True, text=True, cwd=_ROOT, env=env)

    def test_the_t996_pair_is_a_new_group_until_it_is_classified(self):
        r = self._run(T996_ENV, T996_SOURCES)
        self.assertEqual(1, r.returncode)
        self.assertIn("NEW duplicate-value group", r.stderr)

    def test_the_t996_pair_passes_through_its_keep_distinct_row(self):
        r = self._run(T996_ENV, T996_SOURCES, [T996_ROW])
        self.assertEqual(0, r.returncode, r.stderr)
        self.assertIn("0 groups at ceiling 0; 1 coincidental", r.stdout)

    def test_a_row_without_its_reason_explains_nothing(self):
        # Both gates honour the same rows: check_value_aliases rejects this
        # one, so the ratchet must not count it as a classification either.
        r = self._run(T996_ENV, T996_SOURCES, [T996_ROW[:3]])
        self.assertEqual(1, r.returncode)
        self.assertIn("NEW duplicate-value group", r.stderr)

    def test_spellings_of_one_declaration_are_not_a_group(self):
        env = {"MIOS_PORTS_X": "8470", "MIOS_PORT_X": "8470", "MIOS_X_PORT": "8470"}
        r = self._run(env, {k: "ports.x" for k in env})
        self.assertEqual(0, r.returncode, r.stderr)

    def test_two_declarations_spelled_alike_still_are_a_group(self):
        # Name shape alone used to fold these; provenance does not.
        env = {"MIOS_CODE_MODE_X": "v", "MIOS_CODEMODE_X": "v"}
        r = self._run(env, {"MIOS_CODE_MODE_X": "code_mode.x", "MIOS_CODEMODE_X": "codemode.x"})
        self.assertEqual(1, r.returncode)
        self.assertIn("NEW duplicate-value group", r.stderr)

    def test_a_row_explains_only_a_group_its_canonical_side_is_in(self):
        env = dict(T996_ENV, MIOS_OTHER="7")
        src = dict(T996_SOURCES, MIOS_OTHER="other.k")
        row = ("MIOS_OTHER",) + T996_ROW[1:]
        r = self._run(env, src, [row])
        self.assertEqual(1, r.returncode)

    def test_growth_needs_its_own_row(self):
        env = {"MIOS_A": "20", "MIOS_B": "20", "MIOS_NEW": "20"}
        src = {"MIOS_A": "a.k", "MIOS_B": "b.k", "MIOS_NEW": "n.k"}
        ledger = [("20", ["MIOS_A", "MIOS_B"])]
        r = self._run(env, src, ledger=ledger)
        self.assertEqual(1, r.returncode)
        self.assertIn("GREW: MIOS_NEW", r.stderr)
        row = ("MIOS_A", "MIOS_NEW", "keep-distinct", "# an unrelated tunable that is also twenty")
        r = self._run(env, src, [row], ledger=ledger)
        self.assertEqual(0, r.returncode, r.stderr)

    def test_no_provenance_map_is_not_a_pass(self):
        r = self._run(T996_ENV, {}, [T996_ROW])
        self.assertEqual(1, r.returncode)
        self.assertIn("cannot tell aliases from duplicates", r.stderr)


class TestValueAliasRegistry(unittest.TestCase):
    """value-aliases.tsv vouches for names the resolver emits.

    A row whose names were not emitted used to be skipped as informational.
    A lost table header stranded fifteen [pgvector] keys under [offline].
    Fourteen had rows here, every one was skipped, and each consumer quietly
    took its inline default; the fifteenth, rls_enable, had no row at all.
    """

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-value-aliases-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def _run(self, emitted, rows, sources=None):
        snap, resolver = _value_fixture(self.tmp, emitted, sources or {})
        tsv = os.path.join(self.tmp, "value-aliases.tsv")
        with open(tsv, "w", encoding="utf-8") as fh:
            fh.write("# canonical\talias\tdisposition\n")
            for row in rows:
                fh.write("\t".join(row) + "\n")
        env = dict(os.environ, MIOS_DRIFT_ROOT=self.tmp, MIOS_RESOLVER_BIN=resolver)
        return subprocess.run([sys.executable, _MOD_PATH, "value-aliases", snap, tsv],
                              capture_output=True, text=True, cwd=_ROOT, env=env)

    def test_an_emitted_derive_pair_with_equal_values_passes(self):
        r = self._run({"T_A": "1", "T_B": "1"},
                      [("T_A", "T_B", "derive")])
        self.assertEqual(0, r.returncode, r.stderr)

    def test_a_divergent_derive_pair_fails(self):
        r = self._run({"T_A": "1", "T_B": "2"},
                      [("T_A", "T_B", "derive")])
        self.assertEqual(1, r.returncode)
        self.assertIn("MUST be equal", r.stderr)

    # task_942. keep-distinct means two declarations whose values may coincide;
    # it used to mean "must differ", which left a real coincidence no exit.
    def test_the_t996_coincidence_passes_as_two_declarations(self):
        r = self._run(T996_ENV, [T996_ROW], T996_SOURCES)
        self.assertEqual(0, r.returncode, r.stderr)

    def test_keep_distinct_without_a_reason_fails(self):
        r = self._run(T996_ENV, [T996_ROW[:3]], T996_SOURCES)
        self.assertEqual(1, r.returncode)
        self.assertIn("without a reason", r.stderr)

    def test_one_declaration_under_two_names_is_never_keep_distinct(self):
        # An alias the resolver emits beside its walked name, mislabelled.
        one = {k: "sched.urgency_high" for k in T996_ENV}
        r = self._run(T996_ENV, [T996_ROW], one)
        self.assertEqual(1, r.returncode)
        self.assertIn("one declaration under two names", r.stderr)

    def test_equal_values_with_no_declaration_to_tell_apart_fail(self):
        r = self._run(T996_ENV, [T996_ROW], {"MIOS_SCHED_URGENCY_HIGH": "sched.urgency_high"})
        self.assertEqual(1, r.returncode)
        self.assertIn("traces to no SSOT declaration", r.stderr)

    def test_a_pair_registered_twice_fails(self):
        reverse = (T996_ROW[1], T996_ROW[0]) + T996_ROW[2:]
        r = self._run(T996_ENV, [T996_ROW, reverse], T996_SOURCES)
        self.assertEqual(1, r.returncode)
        self.assertIn("already registered", r.stderr)

    def test_a_provenance_less_resolver_is_not_a_pass(self):
        r = self._run(T996_ENV, [T996_ROW], {})
        self.assertEqual(1, r.returncode)
        self.assertIn("cannot be verified", r.stdout + r.stderr)

    def test_a_stranded_family_fails_naming_both_variables(self):
        # The lost-header shape: the key now parses under another table, so
        # the resolver emits neither spelling the registry vouches for.
        r = self._run({"OFFLINE_HNSW_ITERATIVE_SCAN": "strict_order"},
                      [("PGVECTOR_HNSW_ITERATIVE_SCAN",
                        "PG_HNSW_ITERATIVE_SCAN", "derive")])
        self.assertEqual(1, r.returncode)
        self.assertIn("PG_HNSW_ITERATIVE_SCAN is registered", r.stderr)
        self.assertIn("PGVECTOR_HNSW_ITERATIVE_SCAN is registered", r.stderr)

    def test_only_the_unemitted_side_is_named(self):
        r = self._run({"T_A": "1"}, [("T_A", "T_B", "derive")])
        self.assertEqual(1, r.returncode)
        self.assertIn("T_B is registered", r.stderr)
        self.assertNotIn("T_A is registered", r.stderr)

    def test_a_family_prefix_row_names_no_variable(self):
        r = self._run({}, [("T_", "U_", "derive")])
        self.assertEqual(0, r.returncode, r.stderr)

    def _gate_over(self, toml_text):
        """The real gate, snapshot tool and registry over a copy of the SSOT."""
        root = os.path.join(self.tmp, "root")
        os.makedirs(os.path.join(root, "usr/share/mios"), exist_ok=True)
        with open(os.path.join(root, "usr/share/mios/mios.toml"), "w", encoding="utf-8") as fh:
            fh.write(toml_text)
        return subprocess.run(
            [sys.executable, _MOD_PATH, "value-aliases",
             os.path.join(_ROOT, "usr/libexec/mios/mios-env-snapshot"),
             os.path.join(_ROOT, "usr/share/mios/reference/value-aliases.tsv")],
            capture_output=True, text=True, cwd=_ROOT,
            env=dict(os.environ, MIOS_DRIFT_ROOT=root))

    def test_the_lost_pgvector_header_is_named_by_variable(self):
        # Replays the defect on the shipped SSOT: [lsfs] and [offline] opened
        # mid-[pgvector], so rls_enable..listen_loopback parsed into [offline].
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), encoding="utf-8") as fh:
            shipped = fh.read()
        m = re.search(r"^rls_enable\s*=.*?^listen_loopback\s*=[^\n]*\n", shipped, re.S | re.M)
        anchor = "\nfallback_to_online = true\n"
        self.assertTrue(m and shipped.count(anchor) == 1,
                        "[pgvector]/[offline] shape changed; this fixture is stale")
        stranded = (shipped[:m.start()] + shipped[m.end():]).replace(anchor, anchor + m.group(0), 1)

        control = self._gate_over(shipped)
        self.assertEqual(0, control.returncode, control.stderr)

        r = self._gate_over(stranded)
        self.assertEqual(1, r.returncode, r.stderr)
        # The names the pgvector Quadlet, agent-pipe pg.py and mios-pg-query read.
        for name in ("MIOS_PGVECTOR_HNSW_ITERATIVE_SCAN", "MIOS_PGVECTOR_POOL_ENABLE", "MIOS_PGVECTOR_RLS_ENABLE"):
            self.assertIn(name + " is registered", r.stderr)


# ADR-0030's budget must fail closed. peer-lane planted a missing and a string
# target (then target_tracked_files) and a string and a negative target_files against af498021,
# and all four passed, because the comparison simply skipped what it could not read.
_BUDGET_TOML = """\
[legibility]
max_automation_phases = 10
max_tracked_files = 2
max_bootstrap_files = 1
max_tracked_mb = 1
max_shell_lines = 100
max_ps_lines = 100
max_libexec_verbs = 10
max_tooling_python_lines = 100

[legibility.file_budget]
target_tracked_files = 5
target_bootstrap_files = 5
order = ["ssot", "misc"]

[legibility.file_budget.domains.ssot]
max_files = 1
target_files = 1
globs = ["usr/share/mios/*"]

[legibility.file_budget.domains.misc]
max_files = 1
target_files = 1
globs = ["*"]
"""


class TestFileBudgetFailsClosed(unittest.TestCase):
    def _run(self, toml, boot=True, extra=None):
        d = tempfile.mkdtemp(prefix="budget-")
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        with open(os.path.join(d, "usr/share/mios/mios.toml"), "w", encoding="utf-8", newline="\n") as fh:
            fh.write(toml)
        with open(os.path.join(d, "README"), "w") as fh:
            fh.write("x\n")
        for rel, body in (extra or {}).items():
            with open(os.path.join(d, rel), "w") as fh:
                fh.write(body)
        subprocess.run(["git", "-C", d, "init", "-q"], check=True)
        subprocess.run(["git", "-C", d, "add", "-A"], check=True, capture_output=True)
        # The sister repo has its own budget (ADR-0030: 500 EACH per repo).
        b = tempfile.mkdtemp(prefix="budget-boot-")
        self.addCleanup(shutil.rmtree, b, True)
        with open(os.path.join(b, "build-mios.sh"), "w") as fh:
            fh.write("x\n")
        subprocess.run(["git", "-C", b, "init", "-q"], check=True)
        subprocess.run(["git", "-C", b, "add", "-A"], check=True, capture_output=True)
        env = {**os.environ, "MIOS_DRIFT_ROOT": d, "MIOS_BOOTSTRAP_ROOT": b if boot else os.path.join(b, "absent")}
        return subprocess.run([sys.executable, _MOD_PATH, "legibility-ratchet"], capture_output=True,
                              text=True, env=env)

    def test_a_well_formed_budget_passes(self):
        r = self._run(_BUDGET_TOML)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)

    def test_missing_measured_ceilings_fail_naming_each_key(self):
        keys = ("max_tracked_files", "max_bootstrap_files", "max_tracked_mb",
                "max_shell_lines", "max_ps_lines", "max_libexec_verbs",
                "max_tooling_python_lines")
        for missing in (*((key,) for key in keys), keys):
            with self.subTest(missing=missing):
                toml = re.sub(r"^(?:" + "|".join(missing) + r") = .*\n", "",
                              _BUDGET_TOML, flags=re.MULTILINE)
                r = self._run(toml)
                self.assertEqual(1, r.returncode, r.stdout + r.stderr)
                self.assertCountEqual(
                    [f"[legibility].{key} is absent" for key in missing],
                    re.findall(r"^\[legibility\]\.\w+ is absent", r.stdout, flags=re.MULTILINE))

    def test_phase_ceiling_requires_the_legibility_key(self):
        toml = _BUDGET_TOML.replace("max_automation_phases = 10\n", "")
        r = self._run(toml)
        self.assertEqual(1, r.returncode, r.stdout + r.stderr)
        self.assertIn("[legibility].max_automation_phases must be a nonnegative integer", r.stdout)

    # Headroom (operator ruling, 12-12 census): fail only past ceiling + allowance.
    @staticmethod
    def _with(toml, **keys):
        add = "".join("%s = %s\n" % kv for kv in keys.items())
        return toml.replace("[legibility]\n", "[legibility]\n" + add, 1)

    def test_file_headroom_admits_growth_within_the_allowance(self):
        toml = self._with(_BUDGET_TOML.replace("max_files = 1\ntarget_files = 1\nglobs = [\"usr", "max_files = 0\ntarget_files = 1\nglobs = [\"usr"),
                          ratchet_headroom_files=1)
        r = self._run(toml)
        self.assertEqual(0, r.returncode, "a domain one file over a ceiling with headroom 1 failed:\n" + r.stdout + r.stderr)
        self.assertIn("headroom files=+1 lines=+0%", r.stderr)

    def test_file_headroom_is_exceeded_past_the_allowance(self):
        toml = self._with(_BUDGET_TOML.replace("max_tracked_files = 2", "max_tracked_files = 9"), ratchet_headroom_files=1)
        r = self._run(toml, extra={"a": "x\n", "b": "x\n"})
        self.assertEqual(1, r.returncode, r.stdout + r.stderr)
        self.assertIn("files.misc = 3, over the floor of 1 (+1 headroom)", r.stdout)

    def test_line_headroom_is_a_percentage_of_the_ceiling(self):
        toml = self._with(_BUDGET_TOML.replace("max_tracked_files = 2", "max_tracked_files = 9")
                          .replace("[legibility.file_budget.domains.misc]\nmax_files = 1", "[legibility.file_budget.domains.misc]\nmax_files = 2"),
                          ratchet_headroom_lines_pct=1)
        r = self._run(toml, extra={"x.sh": "#\n" * 101})
        self.assertEqual(0, r.returncode, "101 shell lines over a ceiling of 100 with 1% headroom failed:\n" + r.stdout + r.stderr)
        r = self._run(toml, extra={"x.sh": "#\n" * 102})
        self.assertEqual(1, r.returncode, r.stdout + r.stderr)
        self.assertIn("shell_lines = 102, over the floor of 100 (+1 headroom)", r.stdout)

    def test_headroom_does_not_reach_the_exact_budgets(self):
        toml = self._with(_BUDGET_TOML.replace("max_bootstrap_files = 1", "max_bootstrap_files = 0"),
                          ratchet_headroom_files=5, ratchet_headroom_lines_pct=50)
        r = self._run(toml)
        self.assertEqual(1, r.returncode, r.stdout + r.stderr)
        self.assertIn("bootstrap_files = 1, over the floor of 0.", r.stdout)

    def test_malformed_headroom_fails_naming_the_key(self):
        for key, val in (("ratchet_headroom_files", "-1"), ("ratchet_headroom_files", '"5"'),
                         ("ratchet_headroom_lines_pct", "1.5")):
            with self.subTest(key=key, val=val):
                r = self._run(self._with(_BUDGET_TOML, **{key: val}))
                self.assertEqual(1, r.returncode, r.stdout + r.stderr)
                self.assertIn("[legibility].%s must be a non-negative integer" % key, r.stdout)

    def test_malformed_budgets_fail_naming_the_fault(self):
        ssot = "[legibility.file_budget.domains.ssot]\nmax_files = 1\ntarget_files = 1\n"
        cases = {
            "target_tracked_files missing": (_BUDGET_TOML.replace("target_tracked_files = 5\n", ""),
                                             "target_tracked_files must be a positive integer"),
            "target_tracked_files a string": (_BUDGET_TOML.replace("target_tracked_files = 5", 'target_tracked_files = "5"'),
                                              "target_tracked_files must be a positive integer"),
            "target_bootstrap_files missing": (_BUDGET_TOML.replace("target_bootstrap_files = 5\n", ""),
                                               "target_bootstrap_files must be a positive integer"),
            "bootstrap ceiling absent": (_BUDGET_TOML.replace("max_bootstrap_files = 1\n", ""),
                                         "max_bootstrap_files is absent"),
            "bootstrap over its floor": (_BUDGET_TOML.replace("max_bootstrap_files = 1", "max_bootstrap_files = 0"),
                                         "bootstrap_files = 1, over the floor of 0"),
            "target_files a string": (_BUDGET_TOML.replace(ssot, ssot.replace("target_files = 1", 'target_files = "1"')),
                                      "domains.ssot].target_files must be a non-negative integer"),
            "target_files negative": (_BUDGET_TOML.replace(ssot, ssot.replace("target_files = 1", "target_files = -1")),
                                      "domains.ssot].target_files must be a non-negative integer"),
            "max_files a string": (_BUDGET_TOML.replace(ssot, ssot.replace("max_files = 1", 'max_files = "1"')),
                                   "domains.ssot].max_files must be a non-negative integer"),
            "globs empty": (_BUDGET_TOML.replace('globs = ["usr/share/mios/*"]', "globs = []"),
                            "domains.ssot].globs must be a non-empty list"),
            "budget table absent": (_BUDGET_TOML.split("[legibility.file_budget]")[0],
                                    "[legibility.file_budget] is absent"),
            "targets over the cap": (_BUDGET_TOML.replace("target_tracked_files = 5", "target_tracked_files = 1"),
                                     "domain targets sum to 2, over target_tracked_files = 1"),
            "a domain over its floor": (_BUDGET_TOML.replace(ssot, ssot.replace("max_files = 1", "max_files = 0")),
                                        "files.ssot = 1, over the floor of 0"),
        }
        r = self._run(_BUDGET_TOML, boot=False)
        self.assertEqual(1, r.returncode, "an absent mios-bootstrap passed:\n" + r.stdout + r.stderr)
        self.assertIn("mios-bootstrap is not a checkout", r.stdout)
        for name, (toml, expect) in cases.items():
            with self.subTest(name):
                r = self._run(toml)
                self.assertEqual(1, r.returncode, "%s passed:\n%s%s" % (name, r.stdout, r.stderr))
                self.assertIn(expect, r.stdout)


class TestDocsRatchetCeilings(unittest.TestCase):
    def test_each_docs_ceiling_is_required(self):
        ceilings = {
            "max_unmigrated_narrative": 0,
            "max_overlong_hints": 0,
            "max_stale_refs": 0,
            "max_undocumented_components": 0,
        }
        with tempfile.TemporaryDirectory(prefix="mios-docs-ceilings-") as directory:
            root = Path(directory)
            config = root / "usr/share/mios/mios.toml"
            config.parent.mkdir(parents=True)
            config.write_text("[docs]\n", encoding="utf-8")
            classifier = root / "usr/lib/mios/mios_comments.py"
            classifier.parent.mkdir(parents=True)
            shutil.copyfile(Path(_ROOT) / "usr/lib/mios/mios_comments.py", classifier)
            (root / "README.md").write_text("# Fixture\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q", directory], check=True)
            subprocess.run(
                ["git", "-C", directory, "add", "README.md", "usr/share/mios/mios.toml"],
                check=True,
            )
            env = dict(os.environ, MIOS_DRIFT_ROOT=directory)
            for omitted in ((), *((key,) for key in ceilings), tuple(ceilings)):
                with self.subTest(omitted=omitted):
                    values = "".join(f"{key} = {value}\n" for key, value in ceilings.items()
                                     if key not in omitted)
                    config.write_text("[docs]\n" + values, encoding="utf-8")
                    result = subprocess.run(
                        [sys.executable, "-B", _MOD_PATH, "docs-ratchet"],
                        env=env, capture_output=True, text=True,
                    )
                    self.assertEqual(1 if omitted else 0, result.returncode,
                                     result.stdout + result.stderr)
                    for key in omitted:
                        self.assertIn(f"[docs].{key} is absent", result.stdout)


class TestRatchetCeilingsPresent(unittest.TestCase):
    EXPECTED = (
        ("legibility", ("max_tracked_files", "max_tracked_mb", "max_shell_lines", "max_ps_lines",
                        "max_tooling_python_lines", "max_libexec_verbs", "max_top_level_entries",
                        "max_directories", "max_tree_depth", "max_automation_phases",
                        "max_bootstrap_files")),
        ("docs", ("max_unmigrated_narrative", "max_overlong_hints", "max_stale_refs",
                  "max_undocumented_components", "max_stub_verb_pages", "max_retired_code_exemptions")),
        ("docs.harvest", ("max_files", "max_words")),
        ("resolver", ("max_key_divergence", "max_value_divergence")),
        ("testing.negative_coverage_exempt", ("max_exempt",)),
        ("langx", ("libexec_bash_ceiling",)),
        ("ci", ("max_unclaimed_suites", "max_tool_skips", "max_exempt_suites")),
        ("tests", ("max_leaked_fixtures", "max_failure_path_leaks",
                    "max_checks_without_negative")),
    )

    @staticmethod
    def _fixture(missing=None, include_rust_floor=True):
        missing = missing or set()
        lines = []
        for section, keys in MOD._RATCHET_CEILINGS:
            lines.append(f"[{section}]")
            lines.extend(f"{key} = 0" for key in keys if (section, key) not in missing)
            lines.append("")
        lines.extend(("[testing.rust_coverage.crates.fixture]",
                      *(["floor = 1"] if include_rust_floor else []), ""))
        return "\n".join(lines)

    @staticmethod
    def _run(toml):
        with tempfile.TemporaryDirectory(prefix="mios-ratchet-ceilings-") as directory:
            config = Path(directory) / "usr/share/mios/mios.toml"
            config.parent.mkdir(parents=True)
            config.write_text(toml, encoding="utf-8")
            result = subprocess.run(
                [sys.executable, "-B", _MOD_PATH, "ratchet-ceilings-present"],
                env=dict(os.environ, MIOS_DRIFT_ROOT=directory),
                capture_output=True, text=True,
            )
        return result

    def test_all_registered_ceilings_pass_and_each_missing_key_fails_by_name(self):
        self.assertEqual(self.EXPECTED, MOD._RATCHET_CEILINGS)
        complete = self._run(self._fixture())
        self.assertEqual(0, complete.returncode, complete.stdout + complete.stderr)

        keys = [(section, key) for section, names in self.EXPECTED for key in names]
        rust_floor = ("testing.rust_coverage.crates.fixture", "floor")
        keys.append(rust_floor)
        for key in keys:
            with self.subTest(missing=key):
                if key == rust_floor:
                    result = self._run(self._fixture(include_rust_floor=False))
                else:
                    result = self._run(self._fixture(missing={key}))
                self.assertEqual(1, result.returncode, result.stdout + result.stderr)
                self.assertIn(f"[{key[0]}].{key[1]}", result.stdout + result.stderr)


def _native(name):
    """The mios-gen this tree builds (the newest of release and debug), else the installed one."""
    exe = ".exe" if sys.platform == "win32" else ""
    catalog = os.environ.get("MIOS_NATIVE_BIN_DIR")
    if catalog:
        path = os.path.join(catalog, name + exe)
        return path if os.path.isfile(path) else None
    built = [p for p in (os.path.join(_ROOT, "tools/native/target", t, name + exe)
                         for t in ("release", "debug")) if os.path.isfile(p)]
    if built:
        return max(built, key=os.path.getmtime)
    return next((p for p in ("/usr/libexec/mios/" + name, "/usr/bin/" + name) if os.path.isfile(p)), None)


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
        gen = _native("mios-gen")
        if not gen:
            self.fail("mios-gen is not built, so the legacy archive cannot be exercised -- "
                      "build it: cd tools/native && cargo build -p mios-gen")
        self.gen = gen
        home = tempfile.mkdtemp(prefix="archive-home-")
        self.addCleanup(_rmtree, home)
        config = os.path.join(home, "gitconfig")
        with open(config, "w") as fh:
            fh.write("")
        # Hermetic git: no operator config (autocrlf, signing, hooks) reaches the fixture or the tool.
        self.env = {**os.environ, "GIT_CONFIG_GLOBAL": config, "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_AUTHOR_NAME": "fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
                    "GIT_COMMITTER_NAME": "fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
                    "GIT_CEILING_DIRECTORIES": os.path.dirname(home),
                    "MIOS_NATIVE_BIN_DIR": os.path.dirname(gen)}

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
        built = subprocess.run([self.gen, "archive", "--root", d], env=self.env, capture_output=True, text=True)
        self.assertEqual(0, built.returncode, built.stdout + built.stderr)
        self._git(d, "add", "--all", "--", ".archive")
        self._git(d, "commit", "-q", "-m", "archive")
        return d

    def _check(self, d):
        return subprocess.run([sys.executable, _MOD_PATH, "legacy-archive"], capture_output=True,
                              text=True, env={**self.env, "MIOS_DRIFT_ROOT": d})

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
        rebuilt = subprocess.run([self.gen, "archive", "--root", d], env=self.env, capture_output=True, text=True)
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
        rebuilt = subprocess.run([self.gen, "archive", "--root", d], env=self.env, capture_output=True, text=True)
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


class TestStructuredCheck(unittest.TestCase):
    def test_empty_directory_skips_and_populated_without_ssot_violates(self):
        """task_2390: an empty directory still skips, and a directory that has usr/ but no mios.toml reports a violation."""
        with tempfile.TemporaryDirectory(prefix="structured-empty-") as empty_dir:
            env = dict(os.environ, MIOS_DRIFT_ROOT=empty_dir)
            r_empty = subprocess.run([sys.executable, _MOD_PATH, "structured"],
                                     capture_output=True, text=True, env=env)
            self.assertEqual(0, r_empty.returncode, "empty directory must skip (exit 0): %s" % (r_empty.stdout + r_empty.stderr))

        with tempfile.TemporaryDirectory(prefix="structured-populated-") as pop_dir:
            os.makedirs(os.path.join(pop_dir, "usr", "share"), exist_ok=True)
            env = dict(os.environ, MIOS_DRIFT_ROOT=pop_dir)
            r_pop = subprocess.run([sys.executable, _MOD_PATH, "structured"],
                                   capture_output=True, text=True, env=env)
            self.assertEqual(1, r_pop.returncode, "populated directory without mios.toml must fail (exit 1)")
            self.assertIn("missing from populated tree", r_pop.stderr)

    def test_missing_tracked_ssot_fails_even_without_usr_directory(self):
        with tempfile.TemporaryDirectory(prefix="mios-structured-tracked-") as directory:
            root = Path(directory)
            relative = "usr/share/mios/mios.toml"
            config = root / relative
            config.parent.mkdir(parents=True)
            config.write_text("# Fixture SSOT\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q", directory], check=True)
            subprocess.run(["git", "-C", directory, "add", relative], check=True)
            config.unlink()
            for parent in (config.parent, root / "usr/share", root / "usr"):
                parent.rmdir()

            result = subprocess.run(
                [sys.executable, "-B", _MOD_PATH, "structured"],
                env=dict(os.environ, MIOS_DRIFT_ROOT=directory),
                capture_output=True,
                text=True,
            )
            self.assertEqual(1, result.returncode, result.stdout + result.stderr)
            self.assertIn(f"{relative} is tracked but missing", result.stderr)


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


class TestTreeWalkEnumerationContract(unittest.TestCase):
    """task_2434: every enumeration in drift-checks.py declares git-index vs filesystem-walk,
    and walk-based checks consistently skip .git, vendored, build caches, and nested repos."""

    def test_contract_covers_every_enumerating_check_and_matches_implementation(self):
        src = Path(_MOD_PATH).read_text(encoding="utf-8")
        tree = ast.parse(src)
        lines = src.splitlines()
        contract = MOD.ENUMERATION_CONTRACT
        self.assertTrue(contract, "ENUMERATION_CONTRACT must be non-empty")

        discovered = {}
        raw_walks = []
        for node in tree.body:
            if not isinstance(node, ast.FunctionDef) or not node.name.startswith("check_"):
                continue
            seg = "\n".join(lines[node.lineno - 1:node.end_lineno])
            if "os.walk(" in seg or ".rglob(" in seg:
                raw_walks.append(node.name)
            uses_walk = ("_walk_tree(" in seg) or ("_walk_files(" in seg)
            uses_git = ("ls-files" in seg) or ("_tracked(" in seg) or ("mios_tracked" in seg)
            if uses_walk or uses_git:
                self.assertFalse(
                    uses_walk and uses_git,
                    f"{node.name} mixes git-index and filesystem-walk without splitting",
                )
                discovered[node.name] = "filesystem-walk" if uses_walk else "git-index"

        self.assertEqual(raw_walks, [], f"checks bypassing _walk_tree: {raw_walks}")
        self.assertEqual(set(contract.keys()), set(discovered.keys()))
        for name, (mode, why) in contract.items():
            self.assertIn(mode, ("git-index", "filesystem-walk"), name)
            self.assertTrue(why and len(why.strip()) >= 15, f"{name}: rationale too terse")
            self.assertEqual(mode, discovered[name], f"{name}: declared {mode} != actual {discovered[name]}")

    def test_untracked_file_seen_only_by_walk_checks_not_git_index_checks(self):
        with tempfile.TemporaryDirectory(prefix="mios-t2434-untracked-") as td:
            root = Path(td)
            subprocess.run(["git", "init", "-q", td], check=True)
            subprocess.run(["git", "-C", td, "config", "user.email", "t@mios.test"], check=True)
            subprocess.run(["git", "-C", td, "config", "user.name", "T"], check=True)

            # Tracked clean files (>= 5 Containerfiles to satisfy corpus floor)
            (root / "ok.sh").write_text("#!/usr/bin/env bash\n# AI-hint: ok\necho ok\n", encoding="utf-8")
            cfs = [f"Containerfile.ok{i}" for i in range(5)]
            for cf in cfs:
                (root / cf).write_text("FROM scratch\n", encoding="utf-8")
            subprocess.run(["git", "-C", td, "add", "ok.sh", *cfs], check=True)
            subprocess.run(["git", "-C", td, "commit", "-q", "-m", "init"], check=True)

            # Untracked defective files matching BOTH a git-index check (header-integrity)
            # and filesystem-walk checks (containerfile-pinned-clones, ps-encoding-and-bom).
            (root / "untracked_bad.sh").write_text("# AI-hint: stolen line 1\n#!/usr/bin/env bash\n", encoding="utf-8")
            (root / "Containerfile.untracked").write_text("RUN git clone https://example.com/repo.git\n", encoding="utf-8")
            (root / "untracked.ps1").write_bytes("Write-Host 'café'\n".encode("utf-8"))  # non-ASCII without UTF-8 BOM

            env = dict(os.environ, MIOS_DRIFT_ROOT=td)

            # git-index check ignores the untracked defective .sh file
            r_git = subprocess.run([sys.executable, _MOD_PATH, "header-integrity"],
                                   env=env, capture_output=True, text=True)
            self.assertEqual(0, r_git.returncode, r_git.stdout + r_git.stderr)
            self.assertNotIn("untracked_bad.sh", r_git.stdout + r_git.stderr)

            # filesystem-walk checks see the untracked defective files on disk as documented
            r_cf = subprocess.run([sys.executable, _MOD_PATH, "containerfile-pinned-clones"],
                                  env=env, capture_output=True, text=True)
            self.assertEqual(1, r_cf.returncode, r_cf.stdout + r_cf.stderr)
            self.assertIn("Containerfile.untracked", r_cf.stdout + r_cf.stderr)

            r_ps = subprocess.run([sys.executable, _MOD_PATH, "ps-encoding-and-bom"],
                                  env=env, capture_output=True, text=True)
            self.assertEqual(1, r_ps.returncode, r_ps.stdout + r_ps.stderr)
            self.assertIn("untracked.ps1", r_ps.stdout + r_ps.stderr)

    def test_vendored_cache_and_nested_repo_files_are_skipped_consistently(self):
        with tempfile.TemporaryDirectory(prefix="mios-t2434-skip-") as td:
            root = Path(td)
            # Clean tracked-style baseline (>= 5 Containerfiles for corpus floor)
            for i in range(5):
                (root / f"Containerfile.ok{i}").write_text("FROM scratch\n", encoding="utf-8")
            # Plant defective files inside every skipped subtree (vendored toolchain,
            # cargo/target caches, .devloop, nested git repo) -- walk checks must ignore them.
            skipped_dirs = [
                root / "usr/share/mios/vendored/tool",
                root / ".cargo/registry/src/crate",
                root / "target/debug",
                root / ".devloop/scratch",
                root / "nested-repo",
            ]
            for d in skipped_dirs:
                d.mkdir(parents=True, exist_ok=True)
                (d / "Containerfile.bad").write_text("RUN git clone https://example.com/x.git\n", encoding="utf-8")
                (d / "bad.ps1").write_bytes("Write-Host 'café'\n$x -match '^\\[(.+)\\]'\n".encode("utf-8"))
            (root / "nested-repo/.git").mkdir()

            env = dict(os.environ, MIOS_DRIFT_ROOT=td)
            for subcmd in ("containerfile-pinned-clones", "ps-encoding-and-bom", "adhoc-toml-parsers"):
                r = subprocess.run([sys.executable, _MOD_PATH, subcmd],
                                   env=env, capture_output=True, text=True)
                self.assertEqual(0, r.returncode, f"{subcmd} failed on skipped dirs: {r.stdout}{r.stderr}")

            # Negative control: placing the exact same defective files in an active
            # directory immediately turns each walk check RED.
            active = root / "tools/active"
            active.mkdir(parents=True)
            (active / "Containerfile.bad").write_text("RUN git clone https://example.com/x.git\n", encoding="utf-8")
            (active / "bad.ps1").write_bytes("Write-Host 'café'\n$x -match '^\\[(.+)\\]'\n".encode("utf-8"))
            for subcmd in ("containerfile-pinned-clones", "ps-encoding-and-bom", "adhoc-toml-parsers"):
                r = subprocess.run([sys.executable, _MOD_PATH, subcmd],
                                   env=env, capture_output=True, text=True)
                self.assertEqual(1, r.returncode, f"{subcmd} failed to flag active defect")


if __name__ == "__main__":
    unittest.main(verbosity=1)
