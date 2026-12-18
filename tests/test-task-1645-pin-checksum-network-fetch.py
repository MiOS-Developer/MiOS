#!/usr/bin/env python3
"""task_1645: network-fetch bakes verify what they fetched and record resolved refs."""
import pathlib, re, subprocess, tempfile, unittest
try:
    import tomllib
except ImportError:  # pragma: no cover
    tomllib = None

ROOT = pathlib.Path(__file__).resolve().parent.parent
A = ROOT / "automation"


def txt(n):
    return (A / n).read_text()


class StaticWiring(unittest.TestCase):
    def test_toml_table(self):
        s = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertIn("[build.fetch_verify]", s)
        if tomllib:
            self.assertTrue(tomllib.loads(s)["build"]["fetch_verify"]["sbom"].endswith("fetch-refs.tsv"))

    def test_git_bakes_compare_and_record(self):
        for n in ("66-bake-quickshell.sh", "69-bake-lookingglass-client.sh"):
            t = txt(n)
            self.assertIn("fetch-verify", t, n)
            self.assertIn("fetch_verify_record", t, n)
        self.assertIn('exit 1', txt("66-bake-quickshell.sh").split("fetch-verify: quickshell")[1][:300])
        self.assertIn("LG_EXPECT", txt("69-bake-lookingglass-client.sh"))

    def test_model_prep_pins_revision_and_checks_sha(self):
        t = txt("73-model-prep.sh")
        self.assertIn("x-repo-commit", t)
        self.assertIn('/resolve/${_rev}/${file}', t)
        self.assertIn("MIOS_BUILD_MODEL_SHA256", t)
        self.assertIn("fetch-refs.tsv", t)

    def test_kvmfr_records(self):
        self.assertIn("fetch-refs.tsv", txt("68-bake-kvmfr.sh"))
        self.assertIn("fetch-verify", txt("68-bake-kvmfr.sh"))


class GitCheckBehaviour(unittest.TestCase):
    """Run the 66 verification block against a scratch repo."""

    def block(self):
        t = txt("66-bake-quickshell.sh")
        m = re.search(r"( +_qs_head=.*?)\n +fetch_verify_record", t, re.S)
        self.assertTrue(m, "verification block missing")
        return m.group(1)

    def run_case(self, move):
        with tempfile.TemporaryDirectory() as d:
            sh = lambda c: subprocess.run(["bash", "-ec", c], cwd=d, capture_output=True, text=True,
                                          env={"PATH": "/usr/bin:/bin", "HOME": d, "GIT_CONFIG_GLOBAL": "/dev/null"})
            sh("git init -q up && cd up && git -c user.name=a -c user.email=a@b commit -q --allow-empty -m 1 && git tag v1")
            sh("git clone -q up c && cd c && git checkout -q v1")
            if move:
                sh("cd up && git -c user.name=a -c user.email=a@b commit -q --allow-empty -m 2 && git tag -f v1")
            script = f'_qs_url={d}/up\nPIN_REF=v1\nmios_err(){{ echo "$@" >&2; }}\ncd {d}/c\nf(){{\n{self.block()}\n}}\nf'
            return subprocess.run(["bash", "-c", script], capture_output=True, text=True,
                                  env={"PATH": "/usr/bin:/bin", "HOME": d, "GIT_CONFIG_GLOBAL": "/dev/null"})

    def test_match_passes(self):
        r = self.run_case(False)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_moved_tag_fails_closed(self):
        r = self.run_case(True)
        self.assertEqual(r.returncode, 1)
        self.assertIn("refusing", r.stderr)


class NativeVerb(unittest.TestCase):
    """`miosd fetch-verify` exists in the crate and the four bakes route through it."""

    def test_module_registered(self):
        src = ROOT / "src/mios-rs/miosd/src"
        self.assertTrue((src / "fetch_verify.rs").is_file())
        m = (src / "main.rs").read_text()
        self.assertIn("mod fetch_verify;", m)
        self.assertIn("FetchVerify {", m)

    def test_bakes_call_verb(self):
        for n, sub in (("66-bake-quickshell.sh", "fetch-verify git"), ("69-bake-lookingglass-client.sh", "fetch-verify git"),
                       ("73-model-prep.sh", "fetch-verify file"), ("68-bake-kvmfr.sh", "fetch-verify record")):
            self.assertIn("miosd " + sub, txt(n), n)

    def test_binary_if_built(self):
        import os
        b = pathlib.Path(os.environ.get("MIOSD_BIN", "/var/tmp/mios-lane-x570-t1645/target/debug/miosd"))
        if not b.is_file():
            self.skipTest("miosd not built")
        with tempfile.TemporaryDirectory() as d:
            f, sb = pathlib.Path(d) / "m.gguf", pathlib.Path(d) / "s.tsv"
            f.write_bytes(b"abc")
            good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            ok = subprocess.run([str(b), "fetch-verify", "file", "--name", "m", "--url", "u", "--path", str(f), "--expect", good, "--sbom", str(sb)], capture_output=True, text=True)
            self.assertEqual(ok.returncode, 0, ok.stderr)
            self.assertIn(good, sb.read_text())
            bad = subprocess.run([str(b), "fetch-verify", "file", "--name", "m", "--url", "u", "--path", str(f), "--expect", "0" * 64, "--sbom", str(sb)], capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertFalse(f.exists())


if __name__ == "__main__":
    unittest.main()
