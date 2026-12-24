#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-k3s-tailscale-frontdoors -- the vendor SSOT keeps one publisher per svc: name and a disabled operator, an enabled operator writes the HelmChart, HA ProxyGroup and per-name Ingress with no secret, and a name both operator-published and per-node served is refused.
# AI-related: usr/libexec/mios/mios-k3s-tailscale-frontdoors, tools/lib/miosd.sh, src/mios-rs/mios-runtime/src/port/mios_k3s_tailscale_frontdoors.rs, usr/share/mios/mios.toml, usr/libexec/mios/mios-tailscale-sync, usr/share/mios/k3s/generated/tailscale/README.md
# AI-functions: vendor_doc, run_cli, owned, TestVendorSsot, TestCli, TestCopiedTree
"""WHEN a K-class service gets a svc:<name> front door THE SYSTEM SHALL publish it
from the Tailscale Kubernetes operator's HA ProxyGroup, rendered from
[k3s.tailscale_operator], and SHALL refuse a name that per-node `tailscale serve`
([tailscale.services.<name>].enabled) also publishes (ADR-0031 decision 4).

The exact manifests and the refusal of each unsafe setting are unit-tested in
mios_k3s_tailscale_frontdoors.rs. All writes go to scratch dirs.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
LAUNCHER = os.path.join(ROOT, "tools", "lib", "miosd.sh")
VENDOR = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
GENERATED_REL = os.path.join("usr", "share", "mios", "k3s-manifests", "generated", "tailscale")
PREFIX = "mios-tailscale-"


def vendor_doc():
    with open(VENDOR, "rb") as fh:
        return tomllib.load(fh)


def run_cli(*args, **tiers):
    """The tool with none of this host's MIOS_* settings but where its binary is."""
    env = {k: v for k, v in os.environ.items()
           if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
    r = subprocess.run(["bash", LAUNCHER, "mios-k3s-tailscale-frontdoors", *args],
                       env=env | tiers, capture_output=True, text=True)
    if r.returncode == 127:  # no miosd is built; the message names the build command
        raise unittest.SkipTest(r.stderr.strip())
    return r


def owned(out):
    """The manifests the tool wrote below `out`."""
    names = os.listdir(out) if os.path.isdir(out) else []
    return sorted(n for n in names if n.startswith(PREFIX) and n.endswith(".yaml"))


class TestVendorSsot(unittest.TestCase):
    def test_vendor_defaults(self):
        op = vendor_doc()["k3s"]["tailscale_operator"]
        self.assertIs(op["enabled"], False)
        self.assertEqual(op["replicas"], 2)
        self.assertEqual(op["tags"], ["tag:mios-blade"])
        self.assertEqual(op["proxygroup"], "mios-frontdoor")
        self.assertRegex(op["version"], r"^[0-9]+\.[0-9]+\.[0-9]+$")
        self.assertTrue(op["oauth_secret_dir"].startswith("/"))
        for key in op:
            self.assertNotIn("secret", key.replace("oauth_secret_dir", ""), key)

    def test_one_publisher_per_name_and_no_drift(self):
        r = run_cli("--root", ROOT, "--check")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_disabled_renders_nothing(self):
        with tempfile.TemporaryDirectory() as out:
            r = run_cli("--root", ROOT, "--out", out)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn(": 0 manifest(s) in ", r.stdout)
            self.assertEqual(os.listdir(out), [])


class TestCli(unittest.TestCase):
    def test_check_and_write(self):
        with tempfile.TemporaryDirectory() as tmp:
            host = os.path.join(tmp, "host.toml")
            with open(host, "w") as fh:
                fh.write(
                    "[k3s.tailscale_operator]\nenabled = true\n"
                    "[k3s.tailscale_operator.services.open-webui]\nenabled = true\n"
                    "[tailscale.services.open-webui]\nenabled = false\n"
                )
            out = os.path.join(tmp, "out")
            tiers = dict(MIOS_VENDOR_TOML=VENDOR, MIOS_VENDOR_TOML_D="/nonexistent",
                         MIOS_HOST_TOML=host, MIOS_HOST_TOML_D="/nonexistent")
            self.assertEqual(run_cli("--check", "--out", out, **tiers).returncode, 1)
            r = run_cli("--out", out, **tiers)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(len(os.listdir(out)), 3)
            self.assertEqual(run_cli("--check", "--out", out, **tiers).returncode, 0)
            with open(host, "w") as fh:
                fh.write("[k3s.tailscale_operator.services.open-webui]\nenabled = true\n")
            r = run_cli("--out", out, **tiers)
            self.assertEqual(r.returncode, 2)
            self.assertIn("one publisher per name", r.stderr)


def _set_enabled(text, table, value):
    """`text` with the `enabled` key of [table] set; the table must hold exactly one."""
    head = re.search(rf"(?m)^\[{re.escape(table)}\]\n", text)
    assert head, f"[{table}] is not in the SSOT"
    body_end = re.search(r"(?m)^\[", text[head.end():])
    end = head.end() + (body_end.start() if body_end else len(text) - head.end())
    body, n = re.subn(r"(?m)^enabled(\s*)=\s*\w+", rf"enabled\1= {str(value).lower()}", text[head.end():end])
    assert n == 1, f"[{table}] has {n} enabled keys"
    return text[:head.end()] + body + text[end:]


class TestCopiedTree(unittest.TestCase):
    """The publisher rules end to end, on a scratch copy of the tree's SSOT and
    rendered workloads. Every name, tag, port and replica count is the vendor SSOT's."""

    def setUp(self):
        self.doc = vendor_doc()
        self.op = self.doc["k3s"]["tailscale_operator"]
        (self.name, self.record), = self.op["services"].items()   # the one record the vendor tier has
        self.manifests = self.doc["k3s"]["manifests"]
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        for rel in ("usr/share/mios/k3s", self.manifests["output_dir"]):
            shutil.copytree(os.path.join(ROOT, rel), os.path.join(self.root, rel))
        self.toml = os.path.join(self.root, "usr", "share", "mios", "mios.toml")
        # the tree's alias for that folder, which an older mios-k3s.container hands to k3s
        alias = os.path.join("usr", "share", "mios", "k3s-manifests")
        os.symlink(os.readlink(os.path.join(ROOT, alias)), os.path.join(self.root, alias))
        self.out = os.path.join(self.root, GENERATED_REL)
        self.edit()

    def tearDown(self):
        self.tmp.cleanup()

    def edit(self, operator=False, record=False, serve=True):
        with open(VENDOR, encoding="utf-8") as fh:
            text = fh.read()
        text = _set_enabled(text, "k3s.tailscale_operator", operator)
        text = _set_enabled(text, f"k3s.tailscale_operator.services.{self.name}", record)
        text = _set_enabled(text, f"tailscale.services.{self.name}", serve)
        with open(self.toml, "w", encoding="utf-8") as fh:
            fh.write(text)

    def cli(self, *args):
        return run_cli("--root", self.root, *args)

    def test_vendor_default_renders_nothing(self):
        r = self.cli("--check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(owned(self.out), [], "k3s applies every manifest it finds: the operator is off")

    def test_two_publishers_refused_naming_the_name(self):
        for operator in (False, True):
            with self.subTest(operator=operator):
                self.edit(operator=operator, record=True, serve=True)
                r = self.cli()
                self.assertEqual(r.returncode, 2)
                self.assertIn(f"svc:{self.name}: more than one publisher", r.stderr)
                self.assertEqual(r.stderr.count("svc:"), 1, r.stderr)
                self.assertEqual(owned(self.out), [])

    def test_operator_takes_the_name_once_serve_is_off(self):
        self.edit(operator=True, record=True, serve=False)
        r = self.cli()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(owned(self.out), [f"{PREFIX}operator.yaml", f"{PREFIX}proxygroup.yaml",
                                           f"{PREFIX}svc-{self.name}.yaml"])

        def read(name):
            with open(os.path.join(self.out, name), encoding="utf-8") as fh:
                return fh.read()

        chart = read(f"{PREFIX}operator.yaml")
        self.assertIn("kind: HelmChart", chart)
        self.assertIn('version: "1.106.4"', chart)
        self.assertIn('path: "/etc/rancher/k3s/tailscale-operator-oauth"', chart)
        self.assertNotIn("clientSecret", chart)
        self.assertNotIn("tskey-", chart)
        group = read(f"{PREFIX}proxygroup.yaml")
        self.assertIn("kind: ProxyGroup", group)
        self.assertIn("type: ingress", group)
        self.assertIn(f"replicas: {self.op['replicas']}", group)
        for tag in self.op["tags"]:
            self.assertIn(f'- "{tag}"', group)
        door = read(f"{PREFIX}svc-{self.name}.yaml")
        self.assertIn("kind: Ingress", door)
        self.assertIn(f'        - "{self.name}"', door)
        self.assertIn(f'tailscale.com/proxy-group: "{self.op["proxygroup"]}"', door)
        self.assertIn(f'namespace: "{self.manifests["namespace"]}"', door, "the workload's namespace, stated once")
        self.assertIn(f'name: "{self.record["workload"]}"', door)
        self.assertIn(f"number: {self.doc['ports'][self.record['port_key']]}", door)
        self.assertEqual(self.cli("--check").returncode, 0)
        with open(os.path.join(self.out, f"{PREFIX}proxygroup.yaml"), "a", encoding="utf-8") as fh:
            fh.write("# hand edit\n")
        r = self.cli("--check")
        self.assertEqual(r.returncode, 1, "a hand edit must fail the diff check")
        self.assertIn(f"{PREFIX}proxygroup.yaml", r.stderr)

    def test_name_without_a_rendered_workload_refused(self):
        self.edit(operator=True, record=True, serve=False)
        os.unlink(os.path.join(self.root, self.manifests["output_dir"], f"{self.record['workload']}.yaml"))
        r = self.cli()
        self.assertEqual(r.returncode, 2)
        self.assertIn(f"svc:{self.name}: workload {self.record['workload']} has no rendered manifest", r.stderr)
        self.assertEqual(owned(self.out), [])

    def test_record_in_another_namespace_refused_even_when_off(self):
        other = self.manifests["namespace"] + "-other"
        table = f"[k3s.tailscale_operator.services.{self.name}]\n"
        with open(self.toml, encoding="utf-8") as fh:
            text = fh.read()
        self.assertEqual(text.count(table), 1)
        with open(self.toml, "w", encoding="utf-8") as fh:
            fh.write(text.replace(table, table + f'namespace = "{other}"\n'))
        r = self.cli("--check")
        self.assertEqual(r.returncode, 2)
        self.assertIn(f"[k3s.tailscale_operator.services.{self.name}].namespace is '{other}'", r.stderr)

    def test_projection_is_registered_and_synced(self):
        name = "mios-k3s-tailscale-frontdoors"
        rel = f"usr/libexec/mios/{name}"
        rows = [s for s in self.doc["laws"]["projection_registry"]["surfaces"] if s["generator"] == rel]
        self.assertEqual([r["check"] for r in rows], ["check_tailnet_publishers"])
        steps = [s for s in self.doc["generation"]["sync"]["steps"]
                 if any(name in c.get("args", []) for c in s.get("calls", []))]
        self.assertEqual(len(steps), 1)
        self.assertEqual(steps[0]["calls"], [{"tool": "miosd", "args": ["run", name, "--root", "{root}"]}], "the vendor tier alone, never this host's overlay")
        order = [s["id"] for s in self.doc["generation"]["sync"]["steps"]]
        self.assertLess(order.index("k3s.workloads"), order.index(steps[0]["id"]), "workloads render first")


if __name__ == "__main__":
    unittest.main()
