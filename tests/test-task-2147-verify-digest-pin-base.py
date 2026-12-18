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


if __name__ == "__main__":
    unittest.main()
