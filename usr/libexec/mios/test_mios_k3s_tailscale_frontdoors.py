#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-k3s-tailscale-frontdoors -- the vendor SSOT keeps one publisher per svc: name and a disabled operator, an enabled operator renders the HelmChart, HA ProxyGroup and per-name Ingress/Service with no secret, and a name both operator-published and per-node served is refused.
# AI-related: usr/libexec/mios/mios-k3s-tailscale-frontdoors, usr/share/mios/mios.toml, usr/libexec/mios/mios-tailscale-sync, usr/share/mios/k3s-manifests/generated/tailscale/README.md
# AI-functions: load_projector, vendor_doc, enabled_doc, run_cli, TestVendorSsot, TestRender, TestOnePublisher, TestCli, TestCopiedTree
"""WHEN a K-class service gets a svc:<name> front door THE SYSTEM SHALL publish it
from the Tailscale Kubernetes operator's HA ProxyGroup, rendered from
[k3s.tailscale_operator], and SHALL refuse a name that per-node `tailscale serve`
([tailscale.services.<name>].enabled) also publishes (ADR-0031 decision 4).

Negative control: TestVendorSsot.test_one_publisher_per_name fails when a
[k3s.tailscale_operator.services.<name>] is enabled while the same
[tailscale.services.<name>] is enabled; on the base tree (no projector, no
[k3s.tailscale_operator]) the whole module fails. All writes go to scratch dirs.
"""

from __future__ import annotations

import copy
import importlib.machinery
import importlib.util
import os
import subprocess
import sys
import tempfile
import tomllib
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
SCRIPT = os.path.join(HERE, "mios-k3s-tailscale-frontdoors")
VENDOR = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
GENERATED = os.path.join(ROOT, "usr", "share", "mios", "k3s-manifests", "generated", "tailscale")


def load_projector():
    loader = importlib.machinery.SourceFileLoader("mios_k3s_tailscale_frontdoors", SCRIPT)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


P = load_projector()


def vendor_doc():
    with open(VENDOR, "rb") as fh:
        return tomllib.load(fh)


def enabled_doc():
    """The vendor SSOT with the operator on and open-webui moved from per-node serve to it."""
    doc = copy.deepcopy(vendor_doc())
    op = doc["k3s"]["tailscale_operator"]
    op["enabled"] = True
    op["services"]["open-webui"]["enabled"] = True
    doc["tailscale"]["services"]["open-webui"]["enabled"] = False
    return doc


def run_cli(host_toml, *args):
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env.update(
        MIOS_VENDOR_TOML=VENDOR,
        MIOS_VENDOR_TOML_D="/nonexistent",
        MIOS_HOST_TOML=host_toml,
        MIOS_HOST_TOML_D="/nonexistent",
    )
    return subprocess.run([sys.executable, SCRIPT, *args], env=env, capture_output=True, text=True)


class TestVendorSsot(unittest.TestCase):
    def test_one_publisher_per_name(self):
        self.assertEqual(P.check_one_publisher(vendor_doc()), [])

    def test_vendor_defaults(self):
        op = vendor_doc()["k3s"]["tailscale_operator"]
        self.assertIs(op["enabled"], False)
        self.assertEqual(op["replicas"], 2)
        self.assertEqual(op["tags"], ["tag:mios-blade"])
        self.assertRegex(op["version"], r"^[0-9]+\.[0-9]+\.[0-9]+$")
        self.assertTrue(op["oauth_secret_dir"].startswith("/"))
        for key in op:
            self.assertNotIn("secret", key.replace("oauth_secret_dir", ""), key)

    def test_disabled_renders_nothing(self):
        self.assertEqual(P.render(vendor_doc()), {})

    def test_vendor_tree_has_no_drift(self):
        self.assertEqual(P.drift(P.render(vendor_doc()), GENERATED), [])


class TestRender(unittest.TestCase):
    def setUp(self):
        self.files = P.render(enabled_doc())

    def test_files(self):
        self.assertEqual(
            sorted(self.files),
            [
                "mios-tailscale-operator.yaml",
                "mios-tailscale-proxygroup.yaml",
                "mios-tailscale-svc-open-webui.yaml",
            ],
        )

    def test_helmchart_pins_chart_and_mounts_secret_path(self):
        text = self.files["mios-tailscale-operator.yaml"]
        self.assertIn("kind: HelmChart", text)
        self.assertIn('version: "1.106.4"', text)
        self.assertIn('path: "/etc/rancher/k3s/tailscale-operator-oauth"', text)
        self.assertNotIn("clientSecret", text)
        self.assertNotIn("tskey-", text)

    def test_proxygroup_is_ha_ingress(self):
        text = self.files["mios-tailscale-proxygroup.yaml"]
        self.assertIn("kind: ProxyGroup", text)
        self.assertIn("type: ingress", text)
        self.assertIn("replicas: 2", text)
        self.assertIn('- "tag:mios-blade"', text)

    def test_ingress_names_the_svc_and_proxygroup(self):
        text = self.files["mios-tailscale-svc-open-webui.yaml"]
        self.assertIn("kind: Ingress", text)
        self.assertIn('tailscale.com/proxy-group: "mios-frontdoor"', text)
        self.assertIn('        - "open-webui"', text)
        self.assertIn('name: "open-webui"', text)
        self.assertIn(f"number: {vendor_doc()['ports']['open_webui']}", text)

    def test_l3_service(self):
        doc = enabled_doc()
        entry = doc["k3s"]["tailscale_operator"]["services"]["open-webui"]
        entry.update(kind="service", selector={"app.kubernetes.io/name": "open-webui"})
        del entry["workload"]
        text = P.render(doc)["mios-tailscale-svc-open-webui.yaml"]
        self.assertIn("loadBalancerClass: tailscale", text)
        self.assertIn('tailscale.com/hostname: "open-webui"', text)

    def test_replicas_below_two_refused(self):
        doc = enabled_doc()
        doc["k3s"]["tailscale_operator"]["replicas"] = 1
        with self.assertRaises(P.ConfigError):
            P.render(doc)

    def test_secret_key_refused(self):
        doc = enabled_doc()
        doc["k3s"]["tailscale_operator"]["client_secret"] = "x"
        with self.assertRaises(P.ConfigError):
            P.render(doc)


class TestOnePublisher(unittest.TestCase):
    def test_both_publishers_refused_even_with_operator_off(self):
        doc = copy.deepcopy(vendor_doc())
        doc["k3s"]["tailscale_operator"]["services"]["open-webui"]["enabled"] = True
        errors = P.check_one_publisher(doc)
        self.assertEqual(len(errors), 1)
        self.assertIn("svc:open-webui", errors[0])
        with self.assertRaises(P.ConfigError):
            P.render(doc)

    def test_name_outside_catalogue_refused(self):
        doc = enabled_doc()
        doc["k3s"]["tailscale_operator"]["services"]["not-a-name"] = {
            "enabled": True,
            "workload": "x",
            "port": 80,
        }
        self.assertTrue(
            any("not in the [tailscale.services]" in e for e in P.check_one_publisher(doc))
        )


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
            self.assertEqual(run_cli(host, "--check", "--out", out).returncode, 1)
            r = run_cli(host, "--out", out)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(len(os.listdir(out)), 3)
            self.assertEqual(run_cli(host, "--check", "--out", out).returncode, 0)
            with open(host, "w") as fh:
                fh.write("[k3s.tailscale_operator.services.open-webui]\nenabled = true\n")
            r = run_cli(host, "--out", out)
            self.assertEqual(r.returncode, 2)
            self.assertIn("one publisher per name", r.stderr)


def _set_enabled(text, table, value):
    """`text` with the `enabled` key of [table] set; the table must hold exactly one."""
    import re
    head = re.search(rf"(?m)^\[{re.escape(table)}\]\n", text)
    assert head, f"[{table}] is not in the SSOT"
    body_end = re.search(r"(?m)^\[", text[head.end():])
    end = head.end() + (body_end.start() if body_end else len(text) - head.end())
    body, n = re.subn(r"(?m)^enabled(\s*)=\s*\w+", rf"enabled\1= {str(value).lower()}", text[head.end():end])
    assert n == 1, f"[{table}] has {n} enabled keys"
    return text[:head.end()] + body + text[end:]


class TestCopiedTree(unittest.TestCase):
    """task_3813: the publisher rules end to end, on a scratch copy of the tree's SSOT and
    rendered workloads. Every name, tag, port and replica count is the vendor SSOT's."""

    def setUp(self):
        self.doc = vendor_doc()
        self.op = self.doc["k3s"]["tailscale_operator"]
        (self.name, self.record), = self.op["services"].items()   # the one record the vendor tier has
        self.manifests = self.doc["k3s"]["manifests"]
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        import shutil
        for rel in ("usr/share/mios/k3s", self.manifests["output_dir"]):
            shutil.copytree(os.path.join(ROOT, rel), os.path.join(self.root, rel))
        self.toml = os.path.join(self.root, "usr", "share", "mios", "mios.toml")
        # the tree's alias for that folder, which an older mios-k3s.container hands to k3s
        alias = os.path.join("usr", "share", "mios", "k3s-manifests")
        os.symlink(os.readlink(os.path.join(ROOT, alias)), os.path.join(self.root, alias))
        self.out = os.path.join(self.root, P.GENERATED_REL)
        self.edit()

    def tearDown(self):
        self.tmp.cleanup()

    def edit(self, operator=False, record=False, serve=True, extra=""):
        with open(VENDOR, encoding="utf-8") as fh:
            text = fh.read()
        text = _set_enabled(text, "k3s.tailscale_operator", operator)
        text = _set_enabled(text, f"k3s.tailscale_operator.services.{self.name}", record)
        text = _set_enabled(text, f"tailscale.services.{self.name}", serve)
        with open(self.toml, "w", encoding="utf-8") as fh:
            fh.write(text + extra)

    def cli(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        return subprocess.run([sys.executable, SCRIPT, "--root", self.root, *args], env=env, capture_output=True, text=True)

    def test_vendor_default_renders_nothing(self):
        r = self.cli("--check")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(P._owned(self.out), [], "k3s applies every manifest it finds: the operator is off")

    def test_two_publishers_refused_naming_the_name(self):
        self.edit(operator=True, record=True, serve=True)
        r = self.cli()
        self.assertEqual(r.returncode, 2)
        self.assertIn(f"svc:{self.name}: more than one publisher", r.stderr)
        self.assertEqual(P._owned(self.out), [])

    def test_operator_takes_the_name_once_serve_is_off(self):
        self.edit(operator=True, record=True, serve=False)
        r = self.cli()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(P._owned(self.out), [f"{P.PREFIX}operator.yaml", f"{P.PREFIX}proxygroup.yaml",
                                              f"{P.PREFIX}svc-{self.name}.yaml"])
        read = lambda n: open(os.path.join(self.out, n), encoding="utf-8").read()
        group = read(f"{P.PREFIX}proxygroup.yaml")
        self.assertIn("kind: ProxyGroup", group)
        self.assertIn(f"replicas: {self.op['replicas']}", group)
        for tag in self.op["tags"]:
            self.assertIn(f'- "{tag}"', group)
        door = read(f"{P.PREFIX}svc-{self.name}.yaml")
        self.assertIn("kind: Ingress", door)
        self.assertIn(f'tailscale.com/proxy-group: "{self.op["proxygroup"]}"', door)
        self.assertIn(f'namespace: "{self.manifests["namespace"]}"', door, "the workload's namespace, stated once")
        self.assertIn(f'name: "{self.record["workload"]}"', door)
        self.assertIn(f"number: {self.doc['ports'][self.record['port_key']]}", door)
        self.assertEqual(self.cli("--check").returncode, 0)
        with open(os.path.join(self.out, f"{P.PREFIX}proxygroup.yaml"), "a", encoding="utf-8") as fh:
            fh.write("# hand edit\n")
        r = self.cli("--check")
        self.assertEqual(r.returncode, 1, "a hand edit must fail the diff check")
        self.assertIn(f"{P.PREFIX}proxygroup.yaml", r.stderr)

    def test_name_without_a_rendered_workload_refused(self):
        self.edit(operator=True, record=True, serve=False)
        os.unlink(os.path.join(self.root, self.manifests["output_dir"], f"{self.record['workload']}.yaml"))
        r = self.cli()
        self.assertEqual(r.returncode, 2)
        self.assertIn(f"svc:{self.name}: workload {self.record['workload']} has no rendered manifest", r.stderr)
        self.assertEqual(P._owned(self.out), [])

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
        rel = os.path.relpath(SCRIPT, ROOT)
        rows = [s for s in self.doc["laws"]["projection_registry"]["surfaces"] if s["generator"] == rel]
        self.assertEqual([r["check"] for r in rows], ["check_tailnet_publishers"])
        steps = [s for s in self.doc["generation"]["sync"]["steps"]
                 if any(c.get("script") == rel for c in s.get("calls", []))]
        self.assertEqual(len(steps), 1)
        self.assertEqual(steps[0]["calls"][0]["args"], ["--root", "{root}"], "the vendor tier alone, never this host's overlay")
        order = [s["id"] for s in self.doc["generation"]["sync"]["steps"]]
        self.assertLess(order.index("k3s.workloads"), order.index(steps[0]["id"]), "workloads render first")


if __name__ == "__main__":
    unittest.main()
