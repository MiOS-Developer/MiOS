#!/usr/bin/env python3
# AI-hint: Two-sided controls for mios-k3s-tailscale-frontdoors -- the vendor SSOT keeps one publisher per svc: name and a disabled operator, an enabled operator renders the HelmChart, HA ProxyGroup and per-name Ingress/Service with no secret, and a name both operator-published and per-node served is refused.
# AI-related: usr/libexec/mios/mios-k3s-tailscale-frontdoors, usr/share/mios/mios.toml, usr/libexec/mios/mios-tailscale-sync, usr/share/mios/k3s-manifests/generated/tailscale/README.md
# AI-functions: load_projector, vendor_doc, enabled_doc, run_cli, TestVendorSsot, TestRender, TestOnePublisher, TestCli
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


if __name__ == "__main__":
    unittest.main()
