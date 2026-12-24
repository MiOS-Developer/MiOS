#!/usr/bin/env python3
# AI-hint: Rollout preflight must refuse stale artifacts, mixed hashes, wrong architecture, missing signatures, stale health, an active game, and a broken two-voter quorum.
import copy
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location(
    "rollout_preflight", ROOT / "tools/check-rollout-preflight.py")
pre = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pre)
REV = "a" * 40
DIGEST = "sha256:" + ("b" * 64)
SSOT = pre.load_ssot(ROOT)
NOW = "2026-12-23T18:00:00Z"


def facts(**overrides):
    base = {
        "hostname": "mios-ps5",
        "architecture": "x86_64",
        "kernel": "Linux ps5",
        "ps5": True,
        "install_type": "bootc-ps5",
        "now": NOW,
        "running_revision": REV,
        "live_image_digest": DIGEST,
        "rollback": {"available": True},
        "active_game": False,
        "voters": {"ready": 2, "count": 2, "names": ["mios-b550", "mios-ps5"]},
        "health": {"ready": True, "checked_at": "2026-12-23T17:58:00Z"},
        "component_hashes": {"cosign": "c" * 64},
    }
    base.update(overrides)
    return base


def manifest(**overrides):
    base = {
        "kind": "mios.build-manifest.v1",
        "source_revision": REV,
        "architecture": "x86_64",
        "image_ref": "localhost/mios-ps5@" + DIGEST,
        "image_digest": DIGEST,
        "signed": True,
        "signature": {"present": True, "key": "mios-cosign.pub"},
        "compatible_install_types": ["bootc-ps5"],
        "components": {
            "kernel": {"sha256": "d" * 64, "source_revision": REV},
            "cosign": {"sha256": "c" * 64, "source_revision": REV},
        },
        "component_hashes": {"cosign": "c" * 64},
    }
    base.update(overrides)
    return base


class RolloutPreflight(unittest.TestCase):
    def ok(self, host=None, art=None):
        return pre.evaluate(host or facts(), art or manifest(), SSOT, REV)

    def refuse(self, needle, host=None, art=None, rev=REV):
        receipt = pre.evaluate(host or facts(), art or manifest(), SSOT, rev)
        self.assertFalse(receipt["eligible"], receipt)
        self.assertTrue(any(needle in item for item in receipt["refusals"]), receipt["refusals"])
        self.assertFalse(receipt["apply"])
        return receipt

    def test_maps_install_types_to_build_manifests(self):
        self.assertEqual(pre.detect_install_type(facts(), SSOT), "bootc-ps5")
        self.assertEqual(pre.detect_install_type(
            {"hostname": "mios-4ae60", "mutable": True, "overlay_git": True, "kernel": "fc45"},
            SSOT), "mutable-overlay")
        self.assertEqual(pre.detect_install_type(
            {"hostname": "mios-08249", "kernel": "microsoft-standard-WSL2"}, SSOT),
            "wsl-devcontainer")
        self.assertEqual(pre.manifest_for("bootc-ps5", SSOT)["image_ref"], SSOT["ps5"]["image"])
        self.assertEqual(pre.manifest_for("wsl-devcontainer", SSOT)["image_ref"],
                         SSOT["image"]["dev_local_tag"])
        self.assertEqual(pre.manifest_for("optional-node", SSOT)["image_ref"],
                         SSOT["image"]["core_ref"])
        self.assertEqual(pre.manifest_for("mutable-overlay", SSOT)["source"], "overlay")

    def test_clean_signed_receipt_is_eligible_and_never_applies(self):
        receipt = self.ok()
        self.assertTrue(receipt["eligible"], receipt["refusals"])
        self.assertTrue(receipt["dry_run"])
        self.assertFalse(receipt["apply"])
        self.assertEqual(receipt["activation"], "deferred-to-coordination")

    def test_stale_or_incompatible_artifact(self):
        self.refuse("stale or incompatible artifact", art=manifest(source_revision="b" * 40))
        self.refuse("stale or incompatible artifact",
                    art=manifest(compatible_install_types=["wsl-devcontainer"]))
        self.refuse("unverified Full candidate",
                    art=manifest(source_revision=SSOT["preflight"]["rollout"]
                                 ["unverified_full_revisions"][0]),
                    rev=SSOT["preflight"]["rollout"]["unverified_full_revisions"][0])

    def test_mixed_source_hashes(self):
        mixed = manifest()
        mixed["components"]["kernel"]["source_revision"] = "b" * 40
        self.refuse("mixed source hashes", art=mixed)
        self.refuse("mixed source hashes",
                    host=facts(component_hashes={"cosign": "e" * 64}))

    def test_wrong_host_architecture(self):
        self.refuse("wrong host architecture", host=facts(architecture="aarch64"))
        self.refuse("does not match host", art=manifest(architecture="aarch64"))

    def test_missing_signatures(self):
        self.refuse("missing signatures", art=manifest(signed=False, signature=None))
        self.refuse("missing signed digest", art=manifest(image_digest=""))

    def test_stale_health(self):
        self.refuse("stale health",
                    host=facts(health={"ready": True, "checked_at": "2026-12-23T16:00:00Z"}))
        self.refuse("stale health", host=facts(health={"ready": False,
                                                       "checked_at": "2026-12-23T17:59:00Z"}))

    def test_active_game(self):
        self.refuse("active game", host=facts(active_game=True))
        self.refuse("probe unavailable", host=facts(active_game=None))

    def test_two_voter_quorum(self):
        self.refuse("two-voter quorum",
                    host=facts(voters={"ready": 1, "count": 2, "names": ["mios-b550"]}))
        self.refuse("membership must not change",
                    host=facts(voters={"ready": 2, "count": 2, "membership_change": True}))
        self.refuse("voter restart is not eligible",
                    host=facts(would_restart_voter=True))
        receipt = self.ok()
        self.assertEqual(receipt["voters"]["ready"], 2)

    def test_workload_voter_label_does_not_count_x570(self):
        nodes = [
            {"metadata": {"name": "mios-b550", "labels": {"node-role.kubernetes.io/etcd": "true"}},
             "status": {"conditions": [{"type": "Ready", "status": "True"}]}},
            {"metadata": {"name": "mios-ps5", "labels": {"node-role.kubernetes.io/etcd": "true"}},
             "status": {"conditions": [{"type": "Ready", "status": "True"}]}},
            {"metadata": {"name": "mios-x570", "labels": {"mios.dev/voter": "true"}},
             "status": {"conditions": [{"type": "Ready", "status": "True"}]}},
        ]
        counted = pre.count_voters(nodes)
        self.assertEqual(counted["ready"], 2)
        self.assertEqual(counted["names"], ["mios-b550", "mios-ps5"])
        self.assertEqual(pre.normalize_arch("amd64"), "x86_64")

    def test_apply_flag_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            facts_path = Path(tmp) / "facts.json"
            man_path = Path(tmp) / "manifest.json"
            facts_path.write_text(json.dumps(facts()), encoding="utf-8")
            man_path.write_text(json.dumps(manifest()), encoding="utf-8")
            rc = pre.main(["--root", str(ROOT), "--expect-revision", REV,
                           "--facts", str(facts_path), "--manifest", str(man_path), "--apply"])
            self.assertEqual(rc, 2)

    def test_version_manifest_parser_matches_build_tsv(self):
        rows = pre.parse_version_manifest(
            "component\tversion\tresolved_to\trecorded_at\nkernel\t6.1\tbase\tnow\n")
        self.assertEqual(rows[0]["component"], "kernel")
        with self.assertRaises(pre.Refused):
            pre.parse_version_manifest("name,version\n")

    def test_collect_binds_mutable_overlay_running_revision(self):
        host = facts(
            hostname="mios-4ae60",
            ps5=False,
            install_type="mutable-overlay",
            overlay_git=True,
            mutable=True,
            running_revision="b018d1dce15d187f67d182f0665f2cfdda927fcb",
            previous_revision="c" * 40,
        )
        empty = {
            "kind": "mios.build-manifest.v1",
            "source_revision": "",
            "architecture": "",
            "image_digest": "",
            "signed": False,
            "signature": None,
            "components": {},
            "component_hashes": {},
        }
        receipt = pre.evaluate(host, empty, SSOT, REV)
        self.assertEqual(receipt["source_revision"],
                         "b018d1dce15d187f67d182f0665f2cfdda927fcb")
        self.assertEqual(receipt["running_revision"],
                         "b018d1dce15d187f67d182f0665f2cfdda927fcb")
        self.assertFalse(receipt["eligible"])
        self.assertTrue(any("source revision mismatch" in item
                            for item in receipt["refusals"]), receipt["refusals"])
        self.assertFalse(receipt["apply"])

    def test_bootc_gitfile_is_not_deployment_rollback(self):
        bootc = {"booted": {"imageDigest": DIGEST}, "rollback": None}
        rolled = pre.rollback_from_probe(bootc, "", "")
        self.assertFalse(rolled["available"], rolled)
        self.assertEqual(rolled["source"], "bootc")
        host = facts(rollback=rolled, install_type="bootc-ps5")
        self.refuse("deployment rollback is unavailable", host=host)
        overlay = pre.rollback_from_probe({}, "b" * 40, "c" * 40)
        self.assertTrue(overlay["available"], overlay)
        leftover = pre.rollback_from_probe({}, "", "")
        self.assertFalse(leftover["available"], leftover)

    def test_kubectl_probe_uses_k3s_kubeconfig(self):
        kubeconfig = pre.kubeconfig_path(SSOT)
        self.assertEqual(kubeconfig, "/etc/rancher/k3s/k3s.yaml")
        commands = pre.kubectl_commands(["get", "nodes", "-o", "json"], kubeconfig)
        self.assertTrue(commands)
        self.assertEqual(commands[0][:4],
                         ["sudo", "-n", "kubectl", "--kubeconfig"])
        self.assertEqual(commands[0][4], kubeconfig)
        self.assertIn(["sudo", "-n", "k3s", "kubectl", "get", "nodes", "-o", "json"],
                      commands)
        agent = pre.kubectl_commands(["get", "nodes", "-o", "json"], kubeconfig,
                                     "https://100.118.113.43:8450")
        self.assertEqual(agent[0][:6],
                         ["sudo", "-n", "kubectl", "--kubeconfig", kubeconfig, "--server"])
        self.assertEqual(agent[0][6], "https://100.118.113.43:8450")

    def test_bootc_status_parser_requires_json_object(self):
        self.assertEqual(pre.parse_bootc_status("error: must be root"), {})
        self.assertEqual(pre.parse_bootc_status('["not", "an", "object"]'), {})
        self.assertEqual(pre.parse_bootc_status('{"status":"booted"}'), {})
        parsed = pre.parse_bootc_status(
            '{"status":{"booted":{"image":{"imageDigest":"%s"}},"rollback":null}}' % DIGEST)
        self.assertEqual(parsed["booted"]["image"]["imageDigest"], DIGEST)
        self.assertIsNone(parsed["rollback"])
        self.assertEqual(pre.bootc_image_digest(parsed), DIGEST)

    def test_staged_candidate_matches_staged_not_old_booted(self):
        old = "sha256:" + "d" * 64
        staged = {"booted": {"image": {"imageDigest": old}},
                  "staged": {"image": {"imageDigest": DIGEST}}}
        receipt = self.ok(facts(bootc=staged, live_image_digest=old,
                                component_hashes={"cosign": "f" * 64}))
        self.assertTrue(receipt["eligible"], receipt["refusals"])
        self.assertEqual(receipt["image_receipt_phase"], "staged-candidate")
        self.assertEqual(receipt["live_image_digest"], old)
        self.assertEqual(receipt["staged_image_digest"], DIGEST)
        self.assertTrue(receipt["signature_declared"])
        self.assertFalse(receipt["release_authority_verified"])
        self.assertFalse(receipt["activation_authorized"])
        self.refuse("mixed source hashes", host=facts(bootc=staged, live_image_digest=old,
                    staged_component_hashes={"cosign": "f" * 64}))
        self.refuse("voter restart is not eligible", host=facts(bootc=staged,
                    live_image_digest=old, would_restart_voter=True))
        self.refuse("rollback is unavailable", host=facts(bootc=staged,
                    live_image_digest=old, rollback={"available": False}))

    def test_staged_wrong_or_malformed_refuses_even_if_booted_matches(self):
        wrong = "sha256:" + "f" * 64
        booted = {"image": {"imageDigest": DIGEST}}
        self.refuse("staged digest differs", host=facts(bootc={"booted": booted,
                    "staged": {"image": {"imageDigest": wrong}}}))
        self.refuse("malformed staged digest", host=facts(bootc={"booted": booted,
                    "staged": {"image": {"imageDigest": "latest"}}}))
        self.refuse("inconsistent", host=facts(bootc={"booted": booted}, live_image_digest=wrong))

    def test_postboot_matches_and_missing_booted_receipt_refuses(self):
        receipt = self.ok(facts(bootc={"booted": {"image": {"imageDigest": DIGEST}}, "staged": None}))
        self.assertEqual(receipt["image_receipt_phase"], "postboot-live")
        self.assertEqual(receipt["staged_image_digest"], "")
        self.refuse("missing booted digest", host=facts(live_image_digest=""))

    def test_overlay_requires_distinct_confirmed_previous_revision(self):
        self.assertFalse(pre.rollback_from_probe({}, REV, "")["available"])
        self.assertFalse(pre.rollback_from_probe({}, REV, REV)["available"])
        self.assertFalse(pre.rollback_from_probe({}, "", "c" * 40)["available"])
        art = manifest(image_ref="", image_digest="", compatible_install_types=["mutable-overlay"])
        host = facts(install_type="mutable-overlay", live_image_digest="", rollback={"available": True})
        self.refuse("distinct previous revision not confirmed", host=host, art=art)
        host["rollback"] = pre.rollback_from_probe({}, REV, "c" * 40)
        self.assertTrue(self.ok(host, art)["eligible"])

    def test_live_digest_must_match_proposed_artifact(self):
        other = "sha256:" + ("f" * 64)
        self.refuse("live digest differs", host=facts(live_image_digest=other))


if __name__ == "__main__":
    unittest.main()
