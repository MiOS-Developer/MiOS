#!/usr/bin/env python3
# AI-hint: Differential gate for the dotfiles.projection stage: `mios-gen sync-dotfiles` must leave the same tree (bytes, modes, links), exit code, stdout and stderr as tools/sync-dotfiles.py -- over the real tree (--check, read-only), over a copy of the real tree's projection inputs in write mode, and over hermetic fixtures (stale surfaces, [theme.edge] and [keybindings] edits, a planted remoteUser and stale build account, a missing workspace, a stale stylesheet copy, HOME profiles and the theme extension, exit-1/2/3 failures); the hermetic suite tools/test_sync-dotfiles.py passes against the native leg; a deliberately mutated Python leg must make it go red.
# AI-related: tools/native/mios-gen/src/dotfiles_sync.rs, tools/native/mios-gen/src/pyfmt.rs, tools/sync-dotfiles.py, tools/test_sync-dotfiles.py, usr/share/mios/mios.toml [dotfiles.vscode] [dotfiles.devcontainer] [workspace] [theme.edge], tests/golden/README.md (sync-dotfiles)
# AI-functions: native_gen, load_module, leg_env, run_leg, snapshot, tree_diff, TestSyncDotfilesNativeParity
#
# MIOS_GEN_BIN=<path> selects the binary under test (default: the tree's own
# tools/native build under $CARGO_TARGET_DIR or tools/native/target, else the
# installed one). Both legs run at the same absolute path, one after the other,
# because the messages carry paths.
import importlib.util, json, os, shutil, stat, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools/sync-dotfiles.py"
FIXTURES = ROOT / "tools/test_sync-dotfiles.py"
MUSL = "x86_64-unknown-linux-musl"
# The one fixture test that drives a Python-internal helper (_write_atomic) rather than the CLI; the native
# leg's own unit test (dotfiles_sync.rs a_new_surface_gets_the_umask_mode_and_a_rewrite_keeps_its_own) covers it.
PYTHON_INTERNAL = {"test_new_surface_gets_umask_mode"}


def native_gen():
    override = os.environ.get("MIOS_GEN_BIN")
    if override:
        return override if os.access(override, os.X_OK) else None
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "tools/native/target")
    for cand in (target / MUSL / "release/mios-gen", target / MUSL / "debug/mios-gen",
                 target / "release/mios-gen", target / "debug/mios-gen",
                 Path("/usr/libexec/mios/mios-gen"), Path("/usr/bin/mios-gen")):
        if os.access(cand, os.X_OK):
            return str(cand)
    return None


def load_module(path, name, mios_root=None):
    """A hyphenated tool or test file as a module; sync-dotfiles.py reads MIOS_ROOT once, at import."""
    saved = os.environ.get("MIOS_ROOT")
    if mios_root is not None:
        os.environ["MIOS_ROOT"] = str(mios_root)
    try:
        spec = importlib.util.spec_from_file_location(name, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod
    finally:
        if saved is None:
            os.environ.pop("MIOS_ROOT", None)
        else:
            os.environ["MIOS_ROOT"] = saved


def leg_env(root, boot, home):
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env.update(MIOS_ROOT=str(root), MIOS_BOOTSTRAP_ROOT=str(boot), HOME=str(home))
    return env


def run_leg(cmd, root, boot, home, args):
    return subprocess.run([*cmd, *args], env=leg_env(root, boot, home), capture_output=True, text=True, timeout=300)


def snapshot(base):
    """{relative path: what is there}: a link's target, a directory's mode, a file's mode and bytes."""
    out = {}
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames.sort()
        for name in sorted(dirnames + filenames):
            p = Path(dirpath, name)
            st = os.lstat(p)
            rel = str(p.relative_to(base))
            if stat.S_ISLNK(st.st_mode):
                out[rel] = ("link", os.readlink(p))
            elif stat.S_ISDIR(st.st_mode):
                out[rel] = ("dir", oct(stat.S_IMODE(st.st_mode)))
            else:
                out[rel] = ("file", oct(stat.S_IMODE(st.st_mode)), p.read_bytes())
    return out


def tree_diff(a, b):
    return sorted(k for k in set(a) | set(b) if a.get(k) != b.get(k))


def _write(path, text, mode=None):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="")
    if mode is not None:
        os.chmod(path, mode)


class TestSyncDotfilesNativeParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.gen = native_gen()
        if not cls.gen:
            raise unittest.SkipTest("cannot run: no mios-gen (build tools/native or set MIOS_GEN_BIN)")
        probe = subprocess.run([cls.gen, "sync-dotfiles", "--help"], capture_output=True)
        if probe.returncode != 0:
            raise unittest.SkipTest("cannot run: %s has no sync-dotfiles verb" % cls.gen)
        cls.fx = load_module(FIXTURES, "test_sync_dotfiles_fixtures")
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-dotfiles-parity-"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    # ---- the comparison --------------------------------------------------------------------------------------

    def legs(self, build, args, python=None):
        """Build the scenario at one path and run a leg there, twice (Python, then native, on a fresh build):
        [(exit code, stdout, stderr, tree)] per leg."""
        out = []
        for cmd in (python or [sys.executable, str(SCRIPT)], [self.gen, "sync-dotfiles"]):
            base = self.tmp / "case"
            shutil.rmtree(base, ignore_errors=True)
            root, boot, home = base / "MiOS", base / "mios-bootstrap", base / "home"
            home.mkdir(parents=True)
            build(root, boot, home)
            res = run_leg(cmd, root, boot, home, args)
            out.append((res.returncode, res.stdout, res.stderr, snapshot(base)))
        shutil.rmtree(self.tmp / "case", ignore_errors=True)
        return out

    def assert_parity(self, build, args, want_rc=None):
        (prc, pout, perr, ptree), (nrc, nout, nerr, ntree) = self.legs(build, args)
        self.assertEqual((nrc, nout, nerr), (prc, pout, perr), f"exit code or output differ for {args}")
        self.assertEqual(tree_diff(ptree, ntree), [], f"the legs left different trees for {args}")
        if want_rc is not None:
            self.assertEqual(prc, want_rc, perr)
        return prc, pout + perr, ptree

    # ---- scenarios -------------------------------------------------------------------------------------------

    def stale(self, root, boot, home):
        """The hermetic fixture: every surface stale, a bootstrap sibling, a surface-only key that must survive."""
        self.assertEqual(Path(self.fx._fixture(str(root))).resolve(), boot.resolve())

    def full(self, root, boot, home):
        """The stale fixture plus everything write mode touches outside the client surfaces."""
        self.stale(root, boot, home)
        # [theme.edge]: one source with a wrong value (in-place substitution), one missing the key (insertion).
        for rel, old, new in ((".dotfiles/code-server/settings.json", '"window.density.layout": "compact"', '"window.density.layout": "comfortable"'),
                              (".dotfiles/vscode/settings.json", '  "workbench.experimental.modernUI": true\n', '  "zenMode.hideTabs": false\n')):
            text = (root / rel).read_text()
            self.assertIn(old, text, "the fixture no longer carries the edge key this scenario edits")
            (root / rel).write_text(text.replace(old, new))
        # [keybindings]: both profiles gain the terminal pass-through keys.
        _write(root / "usr/share/mios/keybindings/vscode-settings.json",
               json.dumps({"terminal.integrated.sendKeybindingsToShell": True, "terminal.integrated.commandsToSkipShell": ["-workbench.action.quickOpen"]}, indent=2) + "\n")
        _write(root / ".dotfiles/code-server/code-server-terminal.css", "/* stale copy */\n")
        _write(root / "etc/skel/.vscode/settings.json", "{}\n", 0o600)
        ext = root / "usr/share/mios/extensions/mios-theme-mobile"
        _write(ext / "package.json", '{"name": "mios-theme-mobile"}\n', 0o644)
        _write(ext / "themes/mios.json", '{"colors": {}}\n', 0o640)
        _write(root / "etc/skel/.vscode/extensions/mios-theme-mobile/stale.txt", "old\n")
        for d in (".config/Code/User", ".vscode-server/data/Machine", ".vscode-server/extensions", ".local/share/code-server/User"):
            (home / d).mkdir(parents=True)
        (home / ".vscode-server/extensions/mios-theme-mobile").symlink_to("/nonexistent-theme")

    def account(self, root, boot, home):
        """A planted literal remoteUser and a stale build account on both repos' devcontainers."""
        self.stale(root, boot, home)
        for repo in (root, boot):
            p = repo / ".devcontainer/devcontainer.json"
            d = json.loads(p.read_text())
            d["remoteUser"] = "mios-dev"
            d["build"]["args"]["MIOS_IDENTITY_USERNAME"] = "stale-user"
            d["hostRequirements"] = {"cpus": 8, "memory": "32gb", "storage": "32gb"}
            p.write_text(json.dumps(d, indent=2) + "\n")
            os.chmod(p, 0o755)

    def no_workspace(self, root, boot, home):
        self.stale(root, boot, home)
        (root / "x.code-workspace").unlink()

    def no_build(self, root, boot, home):
        self.stale(root, boot, home)
        p = root / ".devcontainer/devcontainer.json"
        d = json.loads(p.read_text())
        del d["build"]
        p.write_text(json.dumps(d, indent=2) + "\n")

    def unregistered_source(self, root, boot, home):
        self.stale(root, boot, home)
        p = root / ".dotfiles/vscode/settings.json"
        d = json.loads(p.read_text())
        d["vscode_custom_css.policy"] = True
        p.write_text(json.dumps(d, indent=2) + "\n")

    def empty(self, root, boot, home):
        root.mkdir(parents=True)

    def real_inputs(self, root, boot, home):
        """The real tree's projection inputs and outputs, copied (modes kept), with planted staleness: a missing
        byte copy, a literal remoteUser on every devcontainer surface, every workspace file removed."""
        mod = load_module(SCRIPT, "sync_dotfiles_real", mios_root=ROOT)
        pol = mod.load_policy()
        rels = [".dotfiles/vscode/settings.json", ".dotfiles/code-server/settings.json", "usr/share/mios/mios.toml",
                "usr/share/mios/keybindings/vscode-settings.json", *pol.get("client_portable_surfaces", []),
                *(t for _, t in mod.TARGET_PROJECTIONS), *mod.STALE_CSS_COPIES]
        rels += [str(p.relative_to(ROOT)) for p in sorted((ROOT / "usr/lib/mios/mios.d").glob("*.toml"))]
        for rel in rels:
            if (ROOT / rel).is_file():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / rel, root / rel)
        for rel in ("usr/share/mios/extensions/mios-theme-mobile", "etc/skel/.vscode/extensions/mios-theme-mobile",
                    "etc/skel/.local/share/code-server/extensions/mios-theme-mobile"):
            if (ROOT / rel).is_dir():
                shutil.copytree(ROOT / rel, root / rel, symlinks=True)
        (root / mod.TARGET_PROJECTIONS[0][1]).unlink(missing_ok=True)
        dev = next((r for r in pol.get("client_portable_surfaces", []) if r.endswith("devcontainer.json")), None)
        for rel in pol.get("client_portable_surfaces", []):
            if rel.endswith(".code-workspace"):
                (root / rel).unlink(missing_ok=True)
            elif (root / rel).is_file():
                d = json.loads((root / rel).read_text())
                d["remoteUser"] = "mios-dev"
                (root / rel).write_text(json.dumps(d, indent=2) + "\n")
        for rel in pol.get("bootstrap_client_portable_surfaces", []):
            if dev and rel.endswith("devcontainer.json"):
                (boot / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(root / dev, boot / rel)

    # ---- tests -----------------------------------------------------------------------------------------------

    def test_real_tree_check_is_identical(self):
        """Read-only over the tree itself, as the drift gate runs it (no bootstrap sibling: degrade open)."""
        boot = self.tmp / "no-bootstrap"
        p = run_leg([sys.executable, str(SCRIPT)], ROOT, boot, self.tmp, ["--check"])
        n = run_leg([self.gen, "sync-dotfiles"], ROOT, boot, self.tmp, ["--check"])
        self.assertEqual((n.returncode, n.stdout, n.stderr), (p.returncode, p.stdout, p.stderr))
        p = run_leg([sys.executable, str(SCRIPT)], ROOT, boot, self.tmp, ["--check", "--client-surfaces"])
        n = run_leg([self.gen, "sync-dotfiles"], ROOT, boot, self.tmp, ["--check", "--client-surfaces"])
        self.assertEqual((n.returncode, n.stdout, n.stderr), (p.returncode, p.stdout, p.stderr))

    def test_real_inputs_write_mode_is_identical(self):
        rc, out, tree = self.assert_parity(self.real_inputs, [], want_rc=0)
        self.assertIn("Successfully synchronized", out)
        devs = [json.loads(v[2]) for k, v in tree.items() if k.endswith("devcontainer.json") and v[0] == "file"]
        self.assertTrue(devs and all("remoteUser" not in d for d in devs), "the planted literals were removed")
        self.assert_parity(self.real_inputs, ["--check"], want_rc=1)

    def test_stale_fixture_check_and_write_are_identical(self):
        _, out, _ = self.assert_parity(self.stale, ["--check", "--client-surfaces"], want_rc=1)
        self.assertIn("desktop-only key window.customTitleBarVisibility", out)
        self.assert_parity(self.stale, ["--check"], want_rc=1)
        self.assert_parity(self.stale, ["--client-surfaces"], want_rc=0)

    def test_full_write_mode_is_identical(self):
        """Edge keys, keybindings, the stale stylesheet, byte copies, HOME profiles and the theme extension."""
        _, out, tree = self.assert_parity(self.full, [], want_rc=0)
        self.assertIn("5 targets + the client-portable surfaces", out)
        self.assertNotIn("MiOS/.dotfiles/code-server/code-server-terminal.css", tree)
        self.assertIn("home/.config/Code/User/settings.json", tree)
        self.assertIn("MiOS/etc/skel/.local/share/code-server/extensions/mios-theme-mobile/themes/mios.json", tree)
        self.assertNotIn("MiOS/etc/skel/.vscode/extensions/mios-theme-mobile/stale.txt", tree)
        self.assert_parity(self.full, ["--check"], want_rc=1)

    def test_account_projection_is_identical(self):
        _, out, tree = self.assert_parity(self.account, ["--check", "--client-surfaces"], want_rc=1)
        self.assertIn("remoteUser 'mios-dev' must not be set", out)
        self.assertIn("build.args.MIOS_IDENTITY_USERNAME 'stale-user' differs", out)
        _, _, tree = self.assert_parity(self.account, ["--client-surfaces"], want_rc=0)
        dev = json.loads(tree["MiOS/.devcontainer/devcontainer.json"][2])
        self.assertEqual(("remoteUser" in dev, dev["build"]["args"]), (False, {"KEEP_ME": "preserved", "MIOS_IDENTITY_USERNAME": "fx-user"}))
        self.assertEqual(tree["MiOS/.devcontainer/devcontainer.json"][1], oct(0o755), "a rewrite keeps the surface's mode")

    def test_missing_workspace_is_identical(self):
        self.assert_parity(self.no_workspace, ["--check", "--client-surfaces"], want_rc=1)
        _, _, tree = self.assert_parity(self.no_workspace, ["--client-surfaces"], want_rc=0)
        self.assertEqual(list(json.loads(tree["MiOS/x.code-workspace"][2])), ["folders", "settings"])

    def test_failures_are_identical(self):
        _, out, _ = self.assert_parity(self.no_build, ["--check", "--client-surfaces"], want_rc=3)
        self.assertIn("needs a build object with an args object", out)
        _, out, _ = self.assert_parity(self.empty, ["--check"], want_rc=2)
        self.assertIn("Missing SSOT source", out)
        self.assert_parity(self.unregistered_source, [], want_rc=1)

    def test_hermetic_suite_passes_on_the_native_leg(self):
        """tools/test_sync-dotfiles.py, every CLI fixture test, with the native verb as the tool."""
        fx = load_module(FIXTURES, "test_sync_dotfiles_native_leg")
        gen = self.gen

        def native_run(root, boot, *args):
            env = dict(os.environ, MIOS_ROOT=root, MIOS_BOOTSTRAP_ROOT=boot, HOME=os.path.join(root, "home"))
            os.makedirs(env["HOME"], exist_ok=True)
            res = subprocess.run([gen, "sync-dotfiles", *args], env=env, capture_output=True, text=True)
            return res.returncode, res.stdout + res.stderr

        fx._run = native_run
        tests = sorted(n for n in dir(fx) if n.startswith("test_") and callable(getattr(fx, n)))
        self.assertTrue(PYTHON_INTERNAL <= set(tests), "the Python-internal exclusion names a test that is gone")
        for name in tests:
            if name not in PYTHON_INTERNAL:
                getattr(fx, name)()
        self.assertEqual(fx.FAILED, [])
        self.assertGreater(fx.PASSED, 50)

    def test_a_divergent_leg_goes_red(self):
        """Negative control: a one-message change in the Python leg is caught."""
        mutant = self.tmp / "mutant"
        (mutant / "tools").mkdir(parents=True)
        (mutant / "usr/lib").mkdir(parents=True)
        (mutant / "usr/lib/mios").symlink_to(ROOT / "usr/lib/mios")
        src = SCRIPT.read_text()
        self.assertIn("must not be set: the image's USER", src)
        (mutant / "tools/sync-dotfiles.py").write_text(src.replace("must not be set: the image's USER", "must be unset: the image's USER"))
        (prc, pout, perr, _), (nrc, nout, nerr, _) = self.legs(self.account, ["--check", "--client-surfaces"],
                                                               python=[sys.executable, str(mutant / "tools/sync-dotfiles.py")])
        self.assertEqual(prc, nrc)
        self.assertNotEqual(perr, nerr)


if __name__ == "__main__":
    unittest.main()
