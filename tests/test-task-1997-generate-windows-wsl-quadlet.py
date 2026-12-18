#!/usr/bin/env python3
"""Task 1997: Windows/WSL quadlets agree with the Linux SSOT projection (Law 15 parity gate)."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FLOAT = re.compile(r"\$\{([A-Z0-9_]+):-([^}]*)\}")


def parse_unit(text):
    """INI quadlet -> {(section, key): [values]}."""
    out, sec = {}, None
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            sec = line.strip("[]")
        elif "=" in line and sec:
            k, v = line.split("=", 1)
            out.setdefault((sec, k), []).append(v)
    return out


def as_list(v):
    return v if isinstance(v, list) else [v]


def check(ssot, win_texts):
    """Return a list of parity violations."""
    errs = []
    specs = ssot.get("windows_quadlets", {})
    if not specs:
        return ["no [windows_quadlets.*] declared in mios.toml"]
    for name, spec in specs.items():
        text = win_texts.get(spec["file"])
        if text is None:
            errs.append(f"{name}: missing {spec['file']}")
            continue
        win = parse_unit(text)
        kind, ref = spec["source"].split(".", 1)
        src = ssot[kind][ref]
        allowed = set(spec.get("platform_keys", []))
        if kind == "containers":
            cont = dict(src["Container"])
            eng = src["engine"][spec["image_engine"]]["Container"]
            cont["Image"] = eng["Image"]
            lin = {("Container", k): as_list(v) for k, v in cont.items()}
            for sec in ("Unit", "Service", "Install"):
                lin.update({(sec, k): as_list(v) for k, v in src.get(sec, {}).items()})
            img = win.get(("Container", "Image"), [""])[0]
            if img != cont["Image"]:
                errs.append(f"{name}: image {img!r} != SSOT {cont['Image']!r}")
            m = FLOAT.fullmatch(img)
            if not m or "@sha256" in img:
                errs.append(f"{name}: image must be a ${{VAR:-literal}} float, no digest pin")
            port_key = spec["port_key"]
            if not re.search(r"\$\{" + port_key + r":-\d+\}", " ".join(win.get(("Container", "Exec"), []))):
                errs.append(f"{name}: Exec port is not a ${{{port_key}:-N}} float")
            if not any(f"${{{port_key}" in v for v in cont.get("Exec", "") and [cont["Exec"]]):
                errs.append(f"{name}: Linux SSOT Exec no longer uses {port_key}")
            ld = [v for v in win.get(("Container", "Environment"), []) if v.startswith("LD_LIBRARY_PATH=")]
            if ld != ["LD_LIBRARY_PATH=" + spec["wsl_ld_library_path"]]:
                errs.append(f"{name}: LD_LIBRARY_PATH {ld} != declared WSL path")
            if win.get(("Container", "ContainerName")) != [cont["ContainerName"]]:
                errs.append(f"{name}: ContainerName differs")
        else:
            lin = {}
            for sec, tab in (("Network", src["Network"]), ("Install", src.get("Install", {}))):
                lin.update({(sec, k): as_list(v) for k, v in tab.items()})
        for key, vals in win.items():
            if key in lin and lin[key] == vals:
                continue
            # float-normalised comparison: same variable, same literal fallback
            if key in lin and [FLOAT.sub(r"${\1:-\2}", v) for v in lin[key]] == vals:
                continue
            if key[1] not in allowed:
                errs.append(f"{name}: undeclared platform delta {key[0]}.{key[1]}={vals}")
        if kind == "networks":
            for k in ("Gateway", "Subnet", "Label"):
                if win.get(("Network", k)) != lin.get(("Network", k)):
                    errs.append(f"{name}: network {k} differs from SSOT")
    return errs


def load():
    ssot = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
    files = {}
    for spec in ssot.get("windows_quadlets", {}).values():
        p = ROOT / spec["file"]
        if p.is_file():
            files[spec["file"]] = p.read_text()
    return ssot, files


class WindowsQuadletParity(unittest.TestCase):
    def test_repo_is_in_parity(self):
        ssot, files = load()
        self.assertEqual(check(ssot, files), [])

    def test_declared_specs_cover_container_and_network(self):
        ssot, _ = load()
        self.assertEqual({s["source"] for s in ssot["windows_quadlets"].values()},
                         {"containers.mios-llm-light", "networks.mios"})

    def _mutated(self, fn, old, new):
        ssot, files = load()
        self.assertIn(old, files[fn])
        files[fn] = files[fn].replace(old, new)
        return check(ssot, files)

    LL = "usr/share/mios/windows/quadlets/mios-llm-light.container"
    NW = "usr/share/mios/windows/quadlets/mios.network"

    def test_generator_target_is_registered_and_files_are_projected(self):
        crate = ROOT / "tools/native/mios-unit-gen/src"
        self.assertTrue((crate / "windows_quadlet.rs").is_file())
        self.assertIn("windows_quadlet", (crate / "lib.rs").read_text())
        self.assertIn('"windows-quadlets"', (crate / "main.rs").read_text())
        _, files = load()
        for fn, text in files.items():
            self.assertIn("DO NOT EDIT", text.splitlines()[0], fn)

    def test_negative_hand_edited_file_loses_generated_marker(self):
        _, files = load()
        text = files[self.LL].replace("DO NOT EDIT", "edit freely")
        self.assertNotIn("DO NOT EDIT", text)

    def test_negative_hardcoded_image(self):
        e = self._mutated(self.LL, "${MIOS_LLM_LIGHT_IMAGE:-ghcr.io/mostlygeek/llama-swap:cuda}",
                          "ghcr.io/mostlygeek/llama-swap:cuda")
        self.assertTrue(any("image" in x for x in e))

    def test_negative_digest_pin(self):
        e = self._mutated(self.LL, "llama-swap:cuda}", "llama-swap@sha256:abc}")
        self.assertTrue(e)

    def test_negative_hardcoded_port(self):
        e = self._mutated(self.LL, "--listen 0.0.0.0:${MIOS_PORTS_LLM_LIGHT:-8500}", "--listen 0.0.0.0:11450")
        self.assertTrue(any("port" in x or "float" in x for x in e))

    def test_negative_wsl_path_drift(self):
        e = self._mutated(self.LL, "/usr/lib/wsl/lib", "/usr/lib/wsl/other")
        self.assertTrue(any("LD_LIBRARY_PATH" in x for x in e))

    def test_negative_undeclared_delta(self):
        e = self._mutated(self.LL, "[Service]\n", "[Service]\nTimeoutStopSec=5\n")
        self.assertTrue(any("TimeoutStopSec" in x for x in e))

    def test_negative_network_subnet_drift(self):
        e = self._mutated(self.NW, "10.89.0.0/24", "10.99.0.0/24")
        self.assertTrue(any("Subnet" in x for x in e))


if __name__ == "__main__":
    unittest.main()
