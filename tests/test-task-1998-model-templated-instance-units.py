#!/usr/bin/env python3
# AI-hint: Guards task_1998: templated `@` units are declared in the SSOT, keep every systemd %-specifier verbatim, and declared instances are enabled by the preset.
# AI-related: usr/share/mios/mios.toml, usr/share/containers/systemd/mios-llm-worker@.container, usr/lib/systemd/system-preset/90-mios.preset
"""Stdlib unittest: `python3 tests/test-task-1998-model-templated-instance-units.py`."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = re.compile(r"%[a-zA-Z%]")


def load():
    return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def strings(v):
    if isinstance(v, str):
        yield v
    elif isinstance(v, list):
        for i in v:
            yield from strings(i)
    elif isinstance(v, dict):
        for i in v.values():
            yield from strings(i)


def specifiers(texts):
    out = []
    for t in texts:
        out += SPEC.findall(t)
    return sorted(out)


def check_templates(doc, preset):
    """Return a list of problems."""
    errs = []
    tpls = doc.get("unit_templates")
    if not tpls:
        return ["no [unit_templates] declared"]
    for name, spec in tpls.items():
        stem, _, typ = name.partition("@.")
        if not typ or spec.get("template") is not True:
            errs.append(f"{name}: not a template=true @ unit")
            continue
        for inst in spec.get("instances", []):
            line = f"enable {stem}@{inst}.{typ}"
            if spec.get("enable") and line not in preset.splitlines():
                errs.append(f"{name}: preset lacks '{line}'")
    return errs


class TemplatedUnits(unittest.TestCase):
    def test_container_template_keeps_specifiers_verbatim(self):
        spec = load()["containers"]["mios-llm-worker@"]
        self.assertIs(spec.get("template"), True)
        self.assertEqual(spec.get("instances"), [])
        want = specifiers(strings({k: v for k, v in spec.items() if isinstance(v, dict)}))
        self.assertIn("%i", want)
        unit = (ROOT / "usr/share/containers/systemd/mios-llm-worker@.container").read_text()
        body = "\n".join(l for l in unit.splitlines() if not l.startswith("#"))
        self.assertEqual(specifiers([body]), want)
        # no frozen instance: the resolved form of the swarm path must not appear
        self.assertNotRegex(body, r"/swarm/[0-9a-z-]+\.env(?<!%i\.env)")

    def test_declared_instances_are_enabled_by_preset(self):
        preset = (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text()
        doc = load()
        self.assertEqual(check_templates(doc, preset), [])
        self.assertEqual(doc["unit_templates"]["user@.service"]["instances"], ["1000"])

    def test_negative_cases(self):
        preset = "enable foo.service\n"
        good = {"unit_templates": {"user@.service": {"template": True, "instances": ["1000"], "enable": True}}}
        self.assertIn("preset lacks", check_templates(good, preset)[0])
        flat = {"unit_templates": {"user@.service": {"instances": ["1000"]}}}
        self.assertIn("not a template", check_templates(flat, preset)[0])
        self.assertEqual(check_templates({}, preset), ["no [unit_templates] declared"])
        # a resolved specifier changes the specifier multiset
        self.assertNotEqual(specifiers(["/run/swarm/%i.env"]), specifiers(["/run/swarm/w1.env"]))


if __name__ == "__main__":
    unittest.main()
