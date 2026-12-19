#!/usr/bin/env python3
# AI-hint: Regression gate for `mios-gen sync-dotfiles`: over hermetic scenarios its exit code, output and the tree it leaves equal the golden the retired Python leg recorded at parity; the real tree checks in sync; a changed input goes red.
# AI-related: tools/native/mios-gen/src/dotfiles_sync.rs, tools/test_sync-dotfiles.py, tests/golden/sync-dotfiles/scenarios.json, tests/golden/README.md, usr/share/mios/mios.toml, mios.toml [dotfiles.vscode] [dotfiles.devcontainer] [workspace] [theme.edge]
# AI-functions: load_fixtures, leg_env, run_leg, snapshot, digest_tree, Scenarios, record, compare, update_golden, TestSyncDotfilesNative
#
# The scenarios are the fixtures of the parity gate this file replaces: stale
# surfaces, [theme.edge] and [keybindings] edits, a planted remoteUser and stale
# build account, a missing workspace, a stale stylesheet copy, HOME profiles and
# the theme extension, and the exit-1/2/3 failures. Their golden
# (tests/golden/sync-dotfiles/scenarios.json) was written by tools/sync-dotfiles.py
# in the commit that retired it, after the native leg matched it byte for byte.
#
# MIOS_GEN_BIN=<path> selects the binary under test (default: see
# tools/test_sync-dotfiles.py native_gen). `--update-golden` rewrites the golden
# from the native leg; that is a deliberate behaviour change, reviewed as a diff.
import hashlib, importlib.util, json, os, shutil, stat, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tools/test_sync-dotfiles.py"
GOLDEN = ROOT / "tests/golden/sync-dotfiles/scenarios.json"
# The settings FILES write mode copies the full profile to, and the retired stylesheet copies.
TARGETS = ("etc/skel/.vscode/settings.json", "etc/skel/.config/Code/User/settings.json", ".vscode/settings.json",
           "etc/skel/.local/share/code-server/User/settings.json",
           "usr/share/mios/agents/code-server-mobile-settings.json")
STALE_CSS_COPIES = (".dotfiles/code-server/code-server-terminal.css",
                    "usr/share/mios/dotfiles/code-server/code-server-terminal.css")
# Fixture files and the files the leg creates carry modes, so both are made under one umask.
UMASK = 0o022
# (scenario, arguments, exit code). The golden holds exactly these cases.
CASES = (
    ("stale", ("--check", "--client-surfaces"), 1),
    ("stale", ("--check",), 1),
    ("stale", ("--client-surfaces",), 0),
    ("full", (), 0),
    ("full", ("--check",), 1),
    ("account", ("--check", "--client-surfaces"), 1),
    ("account", ("--client-surfaces",), 0),
    ("no_workspace", ("--check", "--client-surfaces"), 1),
    ("no_workspace", ("--client-surfaces",), 0),
    ("no_build", ("--check", "--client-surfaces"), 3),
    ("empty", ("--check",), 2),
    ("unregistered_source", (), 1),
)


def case_key(name, args):
    return " ".join((name, *args))


def load_fixtures():
    """tools/test_sync-dotfiles.py as a module (its name carries a hyphen): _fixture and native_gen."""
    spec = importlib.util.spec_from_file_location("test_sync_dotfiles_fixtures", FIXTURES)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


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


def digest_tree(tree, norm):
    """The golden form of a snapshot: a file is its mode, size and SHA-256, a link its normalized target."""
    out = {}
    for rel, what in tree.items():
        if what[0] == "file":
            out[rel] = ["file", what[1], len(what[2]), hashlib.sha256(what[2]).hexdigest()]
        elif what[0] == "link":
            out[rel] = ["link", norm(what[1])]
        else:
            out[rel] = list(what)
    return out


def _write(path, text, mode=None):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="")
    if mode is not None:
        os.chmod(path, mode)


class Scenarios:
    """Scenario builders: each lays out a MiOS root, its mios-bootstrap sibling and a HOME."""

    def __init__(self, fx):
        self.fx = fx

    def stale(self, root, boot, home):
        """The hermetic fixture: every surface stale, a bootstrap sibling, a surface-only key that must survive."""
        if Path(self.fx._fixture(str(root))).resolve() != boot.resolve():
            raise AssertionError("the fixture no longer puts mios-bootstrap beside the MiOS root")

    def full(self, root, boot, home):
        """The stale fixture plus everything write mode touches outside the client surfaces."""
        self.stale(root, boot, home)
        # [theme.edge]: one source with a wrong value (in-place substitution), one missing the key (insertion).
        for rel, old, new in ((".dotfiles/code-server/settings.json", '"window.density.layout": "compact"', '"window.density.layout": "comfortable"'),
                              (".dotfiles/vscode/settings.json", '  "workbench.experimental.modernUI": true\n', '  "zenMode.hideTabs": false\n')):
            text = (root / rel).read_text()
            if old not in text:
                raise AssertionError("the fixture no longer carries the edge key this scenario edits")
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

    def account(self, root, boot, home, user="mios-dev"):
        """A planted literal remoteUser and a stale build account on both repos' devcontainers."""
        self.stale(root, boot, home)
        for repo in (root, boot):
            p = repo / ".devcontainer/devcontainer.json"
            d = json.loads(p.read_text())
            d["remoteUser"] = user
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


def record(cmd, build, args, tmp):
    """Build one scenario under tmp/case, run the leg there: (the golden form, the raw tree)."""
    base = tmp / "case"
    shutil.rmtree(base, ignore_errors=True)
    old = os.umask(UMASK)
    try:
        root, boot, home = base / "MiOS", base / "mios-bootstrap", base / "home"
        home.mkdir(parents=True)
        build(root, boot, home)
        res = run_leg(cmd, root, boot, home, list(args))
        tree = snapshot(base)
    finally:
        os.umask(old)
        shutil.rmtree(base, ignore_errors=True)

    def norm(text):
        return text.replace(str(base), "[CASE]")

    return {"rc": res.returncode, "stdout": norm(res.stdout), "stderr": norm(res.stderr),
            "tree": digest_tree(tree, norm)}, tree


def compare(want, got):
    """What differs between a golden case and a run, one line each; [] when they agree."""
    diffs = [f"{k}: want {want.get(k)!r}, got {got.get(k)!r}" for k in ("rc", "stdout", "stderr")
             if want.get(k) != got.get(k)]
    wt, gt = want.get("tree", {}), got.get("tree", {})
    diffs += [f"tree {rel}: want {wt.get(rel)}, got {gt.get(rel)}" for rel in sorted(set(wt) | set(gt))
              if wt.get(rel) != gt.get(rel)]
    return diffs


def update_golden(cmd):
    """Record every case with `cmd` and rewrite the golden."""
    scen = Scenarios(load_fixtures())
    tmp = Path(tempfile.mkdtemp(prefix="mios-dotfiles-golden-"))
    try:
        golden = {case_key(n, a): record(cmd, getattr(scen, n), a, tmp)[0] for n, a, _ in CASES}
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    for (n, a, rc) in CASES:
        if golden[case_key(n, a)]["rc"] != rc:
            raise SystemExit(f"{case_key(n, a)}: exit {golden[case_key(n, a)]['rc']}, the case expects {rc}")
    GOLDEN.parent.mkdir(parents=True, exist_ok=True)
    GOLDEN.write_text(json.dumps(golden, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return golden


class TestSyncDotfilesNative(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fx = load_fixtures()
        cls.gen = cls.fx.native_gen()
        if not cls.gen:
            raise unittest.SkipTest("cannot run: no mios-gen (build tools/native or set MIOS_GEN_BIN)")
        probe = subprocess.run([cls.gen, "sync-dotfiles", "--help"], capture_output=True)
        if probe.returncode != 0:
            raise unittest.SkipTest("cannot run: %s has no sync-dotfiles verb" % cls.gen)
        cls.scen = Scenarios(cls.fx)
        cls.golden = json.loads(GOLDEN.read_text(encoding="utf-8"))
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-dotfiles-native-"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def native(self, build, args):
        return record([self.gen, "sync-dotfiles"], build, args, self.tmp)

    def assert_golden(self, name, args):
        """One case against its golden: (exit code, stdout + stderr, raw tree)."""
        want_rc = {(n, a): rc for n, a, rc in CASES}[(name, tuple(args))]
        got, tree = self.native(getattr(self.scen, name), tuple(args))
        self.assertEqual(compare(self.golden[case_key(name, args)], got), [], f"{case_key(name, args)} left the golden")
        self.assertEqual(got["rc"], want_rc, got["stderr"])
        return got["rc"], got["stdout"] + got["stderr"], tree

    # ---- the golden cases ------------------------------------------------------------------------------------

    def test_the_golden_holds_exactly_the_cases(self):
        self.assertEqual(sorted(self.golden), sorted(case_key(n, a) for n, a, _ in CASES))

    def test_stale_fixture_check_and_write(self):
        _, out, _ = self.assert_golden("stale", ("--check", "--client-surfaces"))
        self.assertIn("desktop-only key window.customTitleBarVisibility", out)
        self.assert_golden("stale", ("--check",))
        self.assert_golden("stale", ("--client-surfaces",))

    def test_full_write_mode(self):
        """Edge keys, keybindings, the stale stylesheet, byte copies, HOME profiles and the theme extension."""
        _, out, tree = self.assert_golden("full", ())
        self.assertIn("5 targets + the client-portable surfaces", out)
        self.assertNotIn("MiOS/.dotfiles/code-server/code-server-terminal.css", tree)
        self.assertIn("home/.config/Code/User/settings.json", tree)
        self.assertIn("MiOS/etc/skel/.local/share/code-server/extensions/mios-theme-mobile/themes/mios.json", tree)
        self.assertNotIn("MiOS/etc/skel/.vscode/extensions/mios-theme-mobile/stale.txt", tree)
        self.assert_golden("full", ("--check",))

    def test_account_projection(self):
        _, out, _ = self.assert_golden("account", ("--check", "--client-surfaces"))
        self.assertIn("remoteUser 'mios-dev' must not be set", out)
        self.assertIn("build.args.MIOS_IDENTITY_USERNAME 'stale-user' differs", out)
        _, _, tree = self.assert_golden("account", ("--client-surfaces",))
        dev = json.loads(tree["MiOS/.devcontainer/devcontainer.json"][2])
        self.assertEqual(("remoteUser" in dev, dev["build"]["args"]), (False, {"KEEP_ME": "preserved", "MIOS_IDENTITY_USERNAME": "fx-user"}))
        self.assertEqual(tree["MiOS/.devcontainer/devcontainer.json"][1], oct(0o755), "a rewrite keeps the surface's mode")

    def test_missing_workspace(self):
        self.assert_golden("no_workspace", ("--check", "--client-surfaces"))
        _, _, tree = self.assert_golden("no_workspace", ("--client-surfaces",))
        self.assertEqual(list(json.loads(tree["MiOS/x.code-workspace"][2])), ["folders", "settings"])

    def test_failures(self):
        _, out, _ = self.assert_golden("no_build", ("--check", "--client-surfaces"))
        self.assertIn("needs a build object with an args object", out)
        _, out, _ = self.assert_golden("empty", ("--check",))
        self.assertIn("Missing SSOT source", out)
        self.assert_golden("unregistered_source", ())

    def test_a_changed_input_goes_red(self):
        """Negative control: the comparison sees a one-value change in a planted input."""
        key = case_key("account", ("--check", "--client-surfaces"))
        got, _ = self.native(lambda r, b, h: self.scen.account(r, b, h, user="mios-dev-changed"),
                             ("--check", "--client-surfaces"))
        self.assertEqual(got["rc"], self.golden[key]["rc"])
        diffs = compare(self.golden[key], got)
        self.assertTrue(diffs and all(d.startswith(("stderr", "tree ")) for d in diffs), diffs)
        self.assertIn("mios-dev-changed", got["stderr"])

    # ---- the image reference -------------------------------------------------------------------------------

    IMAGE_REF = "registry.example/mios:core"
    IMAGE_SURFACE = ".devcontainer/codespaces/devcontainer.json"

    def image_scenario(self, key='image_key = "image.core_ref"', surface=None):
        """The stale fixture whose SSOT names the image every devcontainer.json runs, plus an image surface."""
        def build(root, boot, home):
            self.scen.stale(root, boot, home)
            toml = root / "usr/share/mios/mios.toml"
            text = toml.read_text()
            head = "[dotfiles.devcontainer]\n"
            if text.count(head) != 1:
                raise AssertionError("the fixture no longer has one [dotfiles.devcontainer] table")
            lines = key + "\n" + f'image_surfaces = ["{self.IMAGE_SURFACE}"]\n'
            # A literal endpoint: these cases are about the image reference, not the port references.
            text = text.replace("${MIOS_PORT_API}", "9200")
            toml.write_text(text.replace(head, head + lines) + f'\n[image]\ncore_ref = "{self.IMAGE_REF}"\n')
            doc = {"name": "fx-codespace", "image": "registry.example/other@sha256:" + "0" * 64, "KEEP_ME": "preserved"}
            _write(root / self.IMAGE_SURFACE, json.dumps(surface if surface is not None else doc, indent=2) + "\n")
        return build

    def test_image_reference_is_projected_into_every_devcontainer(self):
        """build.args.MIOS_IMAGE_REF and an image surface's `image` are [dotfiles.devcontainer].image_key."""
        got, _ = self.native(self.image_scenario(), ("--check", "--client-surfaces"))
        self.assertEqual(got["rc"], 1, got["stderr"])
        self.assertIn(f"build.args.MIOS_IMAGE_REF None differs from the [dotfiles.devcontainer].image_key projection '{self.IMAGE_REF}'", got["stderr"])
        self.assertIn(f"MiOS/{self.IMAGE_SURFACE}: image 'registry.example/other@sha256:", got["stderr"])
        got, tree = self.native(self.image_scenario(), ("--client-surfaces",))
        self.assertEqual(got["rc"], 0, got["stderr"])
        for repo in ("MiOS", "mios-bootstrap"):
            dev = json.loads(tree[f"{repo}/.devcontainer/devcontainer.json"][2])
            self.assertEqual(dev["build"]["args"], {"KEEP_ME": "preserved", "MIOS_IDENTITY_USERNAME": "fx-user", "MIOS_IMAGE_REF": self.IMAGE_REF})
        space = json.loads(tree[f"MiOS/{self.IMAGE_SURFACE}"][2])
        self.assertEqual((space["image"], space["KEEP_ME"], "build" in space), (self.IMAGE_REF, "preserved", False))

    def test_image_reference_refusals(self):
        """A key that resolves to nothing, and an image surface that builds, each stop with exit 3."""
        got, _ = self.native(self.image_scenario(key='image_key = "image.absent"'), ("--check", "--client-surfaces"))
        self.assertEqual(got["rc"], 3, got["stderr"])
        self.assertIn("image_key 'image.absent' does not name a non-empty string key", got["stderr"])
        got, _ = self.native(self.image_scenario(surface={"build": {"dockerfile": "Containerfile"}}), ("--check", "--client-surfaces"))
        self.assertEqual(got["rc"], 3, got["stderr"])
        self.assertIn("has a build object: an image surface runs the image unchanged", got["stderr"])

    def test_without_an_image_key_no_reference_is_owned(self):
        """Negative control: the same tree without the key leaves build.args and the surface alone."""
        def build(root, boot, home):
            self.image_scenario()(root, boot, home)
            toml = root / "usr/share/mios/mios.toml"
            lines = [ln for ln in toml.read_text().splitlines() if not ln.startswith(("image_key", "image_surfaces"))]
            toml.write_text("\n".join(lines) + "\n")
        got, tree = self.native(build, ("--client-surfaces",))
        self.assertEqual(got["rc"], 0, got["stderr"])
        self.assertNotIn("MIOS_IMAGE_REF", json.loads(tree["MiOS/.devcontainer/devcontainer.json"][2])["build"]["args"])
        self.assertTrue(json.loads(tree[f"MiOS/{self.IMAGE_SURFACE}"][2])["image"].startswith("registry.example/other@"))

    # ---- the real tree ---------------------------------------------------------------------------------------

    def test_real_tree_checks_in_sync(self):
        """Read-only over the tree itself, as the drift gate runs it (no bootstrap sibling: degrade open)."""
        boot = self.tmp / "no-bootstrap"
        for args in (["--check"], ["--check", "--client-surfaces"]):
            res = run_leg([self.gen, "sync-dotfiles"], ROOT, boot, self.tmp, args)
            self.assertEqual((res.returncode, res.stdout, res.stderr),
                             (0, "[sync-dotfiles] All .dotfiles projections in sync.\n", ""), args)

    def real_inputs(self, root, boot, home):
        """The real tree's projection inputs and outputs, copied (modes kept), with planted staleness: a missing
        byte copy, a literal remoteUser on every devcontainer surface, every workspace file removed."""
        sys.path.insert(0, str(ROOT / "usr/lib/mios"))
        try:
            import mios_toml
        finally:
            sys.path.pop(0)
        frags = sorted((ROOT / "usr/lib/mios/mios.d").glob("*.toml"))
        merged = mios_toml.load_merged(layers=[str(ROOT / "usr/share/mios/mios.toml"), *map(str, frags)])
        pol = merged["dotfiles"]["vscode"]
        rels = [".dotfiles/vscode/settings.json", ".dotfiles/code-server/settings.json", "usr/share/mios/mios.toml",
                "usr/share/mios/keybindings/vscode-settings.json", *pol.get("client_portable_surfaces", []),
                *merged["dotfiles"]["devcontainer"].get("image_surfaces", []), *TARGETS, *STALE_CSS_COPIES]
        rels += [str(p.relative_to(ROOT)) for p in frags]
        for rel in rels:
            if (ROOT / rel).is_file():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / rel, root / rel)
        for rel in ("usr/share/mios/extensions/mios-theme-mobile", "etc/skel/.vscode/extensions/mios-theme-mobile",
                    "etc/skel/.local/share/code-server/extensions/mios-theme-mobile"):
            if (ROOT / rel).is_dir():
                shutil.copytree(ROOT / rel, root / rel, symlinks=True)
        (root / TARGETS[0]).unlink(missing_ok=True)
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
        return pol

    def test_real_inputs_write_mode_repairs_planted_staleness(self):
        base = self.tmp / "real"
        shutil.rmtree(base, ignore_errors=True)
        root, boot, home = base / "MiOS", base / "mios-bootstrap", base / "home"
        home.mkdir(parents=True)
        pol = self.real_inputs(root, boot, home)
        cmd = [self.gen, "sync-dotfiles"]
        res = run_leg(cmd, root, boot, home, ["--check"])
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("remoteUser 'mios-dev' must not be set", res.stderr)
        res = run_leg(cmd, root, boot, home, [])
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn("Successfully synchronized", res.stdout)
        tree = snapshot(base)
        devs = [json.loads(v[2]) for k, v in tree.items() if k.endswith("devcontainer.json") and v[0] == "file"]
        self.assertTrue(devs and all("remoteUser" not in d for d in devs), "the planted literals were removed")
        self.assertEqual((root / TARGETS[0]).read_bytes(), (ROOT / ".dotfiles/vscode/settings.json").read_bytes())
        for rel in pol.get("client_portable_surfaces", []):
            if rel.endswith(".code-workspace"):
                self.assertTrue((root / rel).is_file(), f"write mode recreates {rel}")
        res = run_leg(cmd, root, boot, home, ["--check"])
        self.assertEqual((res.returncode, res.stderr), (0, ""), "write mode is idempotent: its own result checks green")
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    if "--update-golden" in sys.argv[1:]:
        gen = load_fixtures().native_gen()
        if not gen:
            raise SystemExit("cannot run: no mios-gen (build tools/native or set MIOS_GEN_BIN)")
        update_golden([gen, "sync-dotfiles"])
        print(f"[test-sync-dotfiles-native] wrote {GOLDEN.relative_to(ROOT)}")
        sys.exit(0)
    unittest.main()
