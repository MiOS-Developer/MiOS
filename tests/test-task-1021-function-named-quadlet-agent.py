# AI-hint: Two-sided test that the agent-harness translation bridge Quadlet is declared in the SSOT (task_1021).
# AI-related: /usr/share/mios/mios.toml
# AI-functions: load, check, BridgeQuadletTests
import copy
import os
import tomllib
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NAME = "mios-agent-bridge"


def load(root=REPO):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)


def check(t):
    """Return a list of problems with the bridge unit declaration."""
    bad = []
    c = t.get("containers", {}).get(NAME)
    if not c:
        return [f"no [containers.{NAME}]"]
    ct = c.get("Container", {})
    if not str(ct.get("Image", "")).startswith("localhost/"):
        bad.append("image is not a local bound image")
    if ct.get("Image") not in t["build"]["bake"]["core"]:
        bad.append("image not in [build.bake].core (Law 3)")
    if not ct.get("User") or not ct.get("Group"):
        bad.append("User=/Group= missing")
    if c.get("Service", {}).get("Delegate") != "yes":
        bad.append("Delegate=yes missing")
    vols = ct.get("Volume", [])
    vols = [vols] if isinstance(vols, str) else vols
    cred = [v for v in vols if "credentials" in v]
    if not cred or not all(v.endswith(":ro,Z") for v in cred):
        bad.append("credential dir not bound read-only")
    if "agent_bridge" not in t["ports"]:
        bad.append("[ports].agent_bridge missing")
    elif "MIOS_PORTS_AGENT_BRIDGE" not in ct.get("Exec", ""):
        bad.append("Exec does not use the [ports] key")
    if "PublishPort" in ct or "0.0.0.0" in ct.get("Exec", ""):
        bad.append("listens beyond loopback directly")
    if "MIOS_PORTS_AGENT_BRIDGE" not in t["mcp"]["gateway"]["backends"].get("bridge", ""):
        bad.append("no authorizing MCP gateway backend")
    if t["quadlets"]["enable"].get(NAME) is not True:
        bad.append("not in [quadlets.enable]")
    return bad


class BridgeQuadletTests(unittest.TestCase):
    def setUp(self):
        self.t = load()

    def test_declared(self):
        self.assertEqual(check(self.t), [])

    def test_negatives(self):
        def mut(fn):
            t = copy.deepcopy(self.t)
            fn(t)
            return check(t)
        c = lambda t: t["containers"][NAME]
        self.assertTrue(mut(lambda t: c(t)["Container"].update(Volume="/x/credentials:/credentials")))
        self.assertTrue(mut(lambda t: c(t)["Service"].pop("Delegate")))
        self.assertTrue(mut(lambda t: t["ports"].pop("agent_bridge")))
        self.assertTrue(mut(lambda t: t["mcp"]["gateway"]["backends"].pop("bridge")))
        self.assertTrue(mut(lambda t: t["build"]["bake"]["core"].remove("localhost/mios-agent-bridge:latest")))
        self.assertTrue(mut(lambda t: c(t)["Container"].update(PublishPort="0.0.0.0:1:1")))

    def test_port_unique(self):
        v = self.t["ports"]["agent_bridge"]
        self.assertEqual([k for k, x in self.t["ports"].items() if x == v], ["agent_bridge"])


if __name__ == "__main__":
    unittest.main()
