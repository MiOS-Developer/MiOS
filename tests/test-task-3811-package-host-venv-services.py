"""Task 3811: every service supplies a host command for the shared OCI image."""
import copy
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WANT = {"agent-pipe", "prefilter", "arbiter", "mcp", "opencode-gateway", "daemon-agent"}


def check(cfg):
    """Return a list of problems; each names the service (the per-service image check)."""
    vi = cfg.get("k3s", {}).get("venv_images")
    if not vi:
        return ["no image: k3s.venv_images missing"]
    ports = cfg.get("ports", {})
    svcs = vi.get("services", {})
    bad = [f"{n}: no image" for n in sorted(WANT - set(svcs))]
    if set(vi.get("required_services", [])) != WANT:
        bad.append("unexpected required service roster")
    image = vi.get("image", "")
    if not (image.startswith(vi["registry"] + "/") and image.endswith(":" + vi["tag"])):
        bad.append("no shared image")
    for n, s in svcs.items():
        if s.get("image", image) != image:
            bad.append(f"{n}: conflicting image")
        if s.get("port_key") not in ports:
            bad.append(f"{n}: port_key {s.get('port_key')} not in [ports]")
        if not s.get("unit") or not (ROOT / "usr/lib/systemd/system" / s["unit"]).is_file():
            bad.append(f"{n}: unit {s.get('unit')} missing")
        if not s.get("exec"):
            bad.append(f"{n}: missing service command")
    return bad


class VenvImages(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            cls.cfg = tomllib.load(f)

    def test_all_services_declared(self):
        self.assertEqual(check(self.cfg), [])
        self.assertEqual(set(self.cfg["k3s"]["venv_images"]["services"]), WANT)

    def test_v1_check_path(self):
        self.assertEqual(self.cfg["k3s"]["venv_images"]["check_path"], "/v1/models")

    def test_dropped_service_named(self):
        c = copy.deepcopy(self.cfg)
        del c["k3s"]["venv_images"]["services"]["mcp"]
        self.assertEqual(check(c), ["mcp: no image"])

    def test_bad_port_and_unit_named(self):
        c = copy.deepcopy(self.cfg)
        s = c["k3s"]["venv_images"]["services"]
        s["arbiter"]["port_key"] = "nope"
        s["mcp"]["unit"] = "mios-nope.service"
        self.assertEqual(len(check(c)), 2)

    def test_missing_table(self):
        self.assertEqual(check({"k3s": {}}), ["no image: k3s.venv_images missing"])


if __name__ == "__main__":
    unittest.main()
