#!/usr/bin/env python3
"""task 3580: gce-ignition refuses an image ref the first-boot rebase could never pull."""
import base64, json, os, shutil, subprocess, tempfile, tomllib, unittest, urllib.parse

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SSOT = os.path.join(ROOT, "usr/share/mios/mios.toml")
BOOT = os.path.join(ROOT, ".devcontainer/cloud-shell/bootstrap.sh")
DIGEST = "ghcr.io/mios-developer/mios@sha256:" + "ab" * 32


class T(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="t3580-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def render(self, ref, key=None):
        text = open(SSOT, encoding="utf-8").read()
        with open(SSOT, "rb") as fh:
            cur = tomllib.load(fh)["image"]["ref"]
        path = os.path.join(self.tmp, "vendor.toml")
        open(path, "w", encoding="utf-8").write(text.replace(f'ref            = "{cur}"', f'ref            = "{ref}"', 1))
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        env.update(MIOS_VENDOR_TOML=path, MIOS_VENDOR_TOML_D=self.tmp + "/n.d",
                   MIOS_HOST_TOML=self.tmp + "/h.toml", MIOS_HOST_TOML_D=self.tmp + "/h.d",
                   MIOS_USER_TOML=self.tmp + "/u.toml", MIOS_USER_TOML_D=self.tmp + "/u.d",
                   MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=self.tmp + "/s")
        if key is not None:
            path = os.path.join(self.tmp, "tskey")
            with open(os.open(path, os.O_WRONLY | os.O_CREAT, 0o600), "w") as fh:
                fh.write(key)
            env["MIOS_DEPLOYMENT_CLOUD_GCE_TAILSCALE_AUTH_KEY_FILE"] = path
        return subprocess.run(["bash", BOOT, "gce-ignition"], capture_output=True, text=True, env=env)

    def test_pattern_in_ssot(self):
        with open(SSOT, "rb") as fh:
            self.assertTrue(tomllib.load(fh)["deployment"]["cloud"]["gce"]["image_ref_pattern"])

    def test_published_ref_and_digest_render(self):
        for ref in ("ghcr.io/mios-developer/mios:latest", DIGEST):
            r = self.render(ref)
            self.assertEqual(0, r.returncode, r.stderr)
            self.assertIn("ignition", json.loads(r.stdout))

    def test_unknown_ref_refused(self):
        for ref in ("not a ref", "UPPER/Case:x", "ghcr.io/x/y@sha256:zz", "nohost"):
            r = self.render(ref)
            self.assertNotEqual(0, r.returncode, ref)
            self.assertRegex(r.stderr, r"(?i)ignition|rebase")
            self.assertEqual("", r.stdout)

    def file_text(self, doc, path):
        for entry in doc["storage"]["files"]:
            if entry["path"] == path:
                src = entry["contents"]["source"]
                head, _, body = src.partition(",")
                return base64.b64decode(body).decode() if head.endswith(";base64") \
                    else urllib.parse.unquote(body)
        self.fail(f"{path} not in the Ignition config")

    def test_keyed_gce_dropin_is_valid_toml(self):
        # A one-use key must land inside the drop-in's [tailscale] table; a second
        # [tailscale] header made the whole drop-in unparsable and the node never enrolled.
        with open(SSOT, "rb") as fh:
            gce = tomllib.load(fh)["deployment"]["cloud"]["gce"]
        r = self.render("ghcr.io/mios-developer/mios:latest", key="tskey-auth-test0000-placeholder")
        self.assertEqual(0, r.returncode, r.stderr)
        dropin = tomllib.loads(self.file_text(json.loads(r.stdout), gce["dropin"]))
        self.assertEqual(gce["node_auth_key_file"], dropin["tailscale"]["auth_key_file"])
        self.assertEqual(gce["overlay"]["tailscale"]["hostname"], dropin["tailscale"]["hostname"])


    def test_gce_node_keeps_its_assigned_mac(self):
        # A cloud VPC drops frames from any MAC but the one it assigned.
        with open(SSOT, "rb") as fh:
            gce = tomllib.load(fh)["deployment"]["cloud"]["gce"]
        r = self.render("ghcr.io/mios-developer/mios:latest")
        self.assertEqual(0, r.returncode, r.stderr)
        text = self.file_text(json.loads(r.stdout), gce["nm_mac_dropin"])
        self.assertIn("[connection]", text.splitlines())
        self.assertIn("ethernet.cloned-mac-address=permanent", text.splitlines())
        # NetworkManager merges /usr/lib and /etc conf.d in one name order: the last one wins.
        self.assertGreater(os.path.basename(gce["nm_mac_dropin"]), "rand_mac.conf")

    def test_gce_node_boots_the_edge_profile(self):
        # MiOS-Edge on a GCE voter: the [edge] masks (VM set included) and mask_extra are masked by
        # Ignition, the firewall-port prerequisites never are, and nothing on the keep list is.
        with open(SSOT, "rb") as fh:
            doc = tomllib.load(fh)
        gce, edge = doc["deployment"]["cloud"]["gce"], doc["edge"]
        self.assertEqual("edge", gce["profile"])
        r = self.render("ghcr.io/mios-developer/mios:latest", key="tskey-auth-test0000-placeholder")
        self.assertEqual(0, r.returncode, r.stderr)
        units = json.loads(r.stdout)["systemd"]["units"]
        masked = {u["name"] for u in units if u.get("mask")}
        want = set(edge["masked"]) | set(edge["masked_vm"]) | set(gce["mask_extra"]) | {"zincati.service"}
        self.assertEqual(want, masked)
        for keep in ("mios-libexec-perms.service", "mios-additionalimagestores-perms.service",
                     "mios-operator-identity.service", "mios-firewall-ports.service", "firewalld.service",
                     "sshd.service", "tailscaled.service", "mios-tailscale-sync.service", "k3s.service",
                     "mios-k3s.service", "mios-node.service", "mios-account-sync.service"):
            self.assertNotIn(keep, masked)
        # the spent one-use key is removed once the node is Running, not only if it already was
        cleanup = next(u for u in units if u["name"] == "mios-cloud-authkey-cleanup.service")["contents"]
        self.assertIn("seq 60", cleanup)
        self.assertIn("sleep 10", cleanup)

    def test_an_unknown_profile_is_refused(self):
        text = open(SSOT, encoding="utf-8").read()
        bad = text.replace('profile        = "edge"', 'profile        = "edgy"', 1)
        self.assertNotEqual(text, bad)
        path = os.path.join(self.tmp, "bad.toml")
        open(path, "w", encoding="utf-8").write(bad)
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        env.update(MIOS_VENDOR_TOML=path, MIOS_VENDOR_TOML_D=self.tmp + "/n.d",
                   MIOS_HOST_TOML=self.tmp + "/h.toml", MIOS_HOST_TOML_D=self.tmp + "/h.d",
                   MIOS_USER_TOML=self.tmp + "/u.toml", MIOS_USER_TOML_D=self.tmp + "/u.d",
                   MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=self.tmp + "/s")
        r = subprocess.run(["bash", BOOT, "gce-ignition"], capture_output=True, text=True, env=env)
        self.assertNotEqual(0, r.returncode)
        self.assertIn("edgy", r.stderr)
        self.assertEqual("", r.stdout)

if __name__ == "__main__":
    unittest.main()
