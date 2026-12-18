#!/usr/bin/env python3
# AI-hint: Task 191 - the iGPU inference lane is an in-VM quadlet, not a Windows-host listener.
# AI-related: usr/share/mios/mios.toml
import os, re, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load(text=None):
    if text is None:
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            return tomllib.load(f)
    return tomllib.loads(text)


def problems(d):
    out = []
    node = d.get("nodes", {}).get("local-igpu", {})
    if "host_served" in node:
        out.append("lane still served from the Windows host")
    unit = d.get("containers", {}).get("mios-llm-igpu")
    if not unit:
        return out + ["no mios-llm-igpu quadlet"]
    c = unit.get("Container", {})
    if "${MIOS_PORTS_LLM_IGPU}" not in c.get("Exec", ""):
        out.append("quadlet does not listen on the lane port")
    if not str(c.get("AddDevice", "")).strip():
        out.append("quadlet has no render device")
    if "Vulkan" not in c.get("Exec", ""):
        out.append("quadlet does not use the Vulkan device")
    if "${MIOS_PORTS_LLM_IGPU}" not in node.get("endpoint", ""):
        out.append("node endpoint is not the lane port")
    return out


class IgpuInVm(unittest.TestCase):
    def test_tree(self):
        self.assertEqual(problems(load()), [])

    def test_igpu_settings_present(self):
        g = load()["llamacpp"]["igpu"]
        for k in ("model_file", "gpu_layers", "context", "threads", "device", "device_gid"):
            self.assertIn(k, g)

    def test_negative_host_served(self):
        d = load()
        d["nodes"]["local-igpu"]["host_served"] = "usr/share/mios/windows/MiOS-iGPU-Server.cfg"
        self.assertIn("lane still served from the Windows host", problems(d))

    def test_negative_missing_quadlet(self):
        d = load()
        del d["containers"]["mios-llm-igpu"]
        self.assertIn("no mios-llm-igpu quadlet", problems(d))

    def test_negative_no_device(self):
        d = load()
        d["containers"]["mios-llm-igpu"]["Container"]["AddDevice"] = ""
        self.assertIn("quadlet has no render device", problems(d))


if __name__ == "__main__":
    unittest.main()
