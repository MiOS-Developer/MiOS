#!/usr/bin/env python3
# AI-hint: Tests of the two edge-node modules the mios-node daemon has no counterpart for: buffered log forwarding and the discovery registry with its shared-key challenge.
# AI-related: usr/libexec/mios/node/mesh_logs.py, usr/libexec/mios/node/discovery.py, src/mios-rs/mios-node/src/heartbeat.rs
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "usr", "libexec", "mios", "node"))

import discovery
from mesh_logs import MeshLogForwarder


class TestMeshLogs(unittest.TestCase):
    def setUp(self):
        self.fwd = MeshLogForwarder(node_id="test_node_01", dry_run=True)

    def test_live_log_streaming_when_connected(self):
        """Test logs stream directly to coordinator when mesh network is active."""
        self.fwd.ingest_journal_entry("mios-llm-light.service", "INFO", "Model swapped to qwen-32b")
        self.assertEqual(len(self.fwd.flushed_records), 1)
        self.assertEqual(len(self.fwd.local_buffer), 0)

    def test_partition_buffering_and_reconnection_flush(self):
        """Test network drop buffers 1,000 logs and flushes on reconnection with 0 loss."""
        self.fwd.set_network_state(False)
        for i in range(1000):
            self.fwd.ingest_journal_entry("systemd", "INFO", f"Heartbeat {i}")

        self.assertEqual(len(self.fwd.local_buffer), 1000)
        flushed = self.fwd.set_network_state(True)
        self.assertEqual(flushed, 1000)
        self.assertEqual(len(self.fwd.local_buffer), 0)
        self.assertEqual(len(self.fwd.flushed_records), 1000)


class TestNodeDiscovery(unittest.TestCase):
    """Validates mDNS advertisement parsing, challenge-response authentication, and active registry."""

    def test_node_advertisement_serialization(self):
        adv = discovery.NodeAdvertisement(
            node_id=202,
            hostname="mios-edge-blade01",
            port=8640,
            capabilities=["tier1_wasm", "tier2_native", "fp16_inference"],
            public_key_hex="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        d = adv.to_dict()
        self.assertEqual(d["node_id"], 202)
        self.assertEqual(d["hostname"], "mios-edge-blade01")
        self.assertIn("tier1_wasm", d["capabilities"])

        restored = discovery.NodeAdvertisement.from_dict(d)
        self.assertEqual(restored.node_id, 202)
        self.assertEqual(restored.public_key_hex, adv.public_key_hex)

    def test_cryptographic_challenge_handshake_success(self):
        cluster_secret = b"mios-mesh-cluster-secret-key-32b"
        challenge = discovery.NodeHandshake.generate_challenge()
        self.assertEqual(len(challenge), 32)

        response = discovery.NodeHandshake.sign_challenge(challenge, cluster_secret)
        self.assertTrue(discovery.NodeHandshake.verify_response(challenge, response, cluster_secret))

    def test_challenge_handshake_tamper_rejection(self):
        cluster_secret = b"mios-mesh-cluster-secret-key-32b"
        wrong_secret = b"attacker-invalid-cluster-secret-"
        challenge = discovery.NodeHandshake.generate_challenge()

        bad_response = discovery.NodeHandshake.sign_challenge(challenge, wrong_secret)
        self.assertFalse(discovery.NodeHandshake.verify_response(challenge, bad_response, cluster_secret))

    def test_registry_discovery_and_authentication_lifecycle(self):
        cluster_secret = b"mios-mesh-cluster-secret-key-32b"
        registry = discovery.MeshDiscoveryRegistry(local_node_id=100, shared_cluster_key=cluster_secret)

        peer_adv = discovery.NodeAdvertisement(
            node_id=205,
            hostname="mios-blade-worker",
            port=9090,
            capabilities=["cuda_tensor_cores", "crdt_sync"],
            public_key_hex="abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
        )

        # Register peer
        self.assertTrue(registry.register_advertisement(peer_adv))
        self.assertEqual(len(registry.active_mesh_nodes()), 0)  # Not authenticated yet

        # Authenticate peer
        challenge = discovery.NodeHandshake.generate_challenge()
        response = discovery.NodeHandshake.sign_challenge(challenge, cluster_secret)
        self.assertTrue(registry.authenticate_peer(205, response, challenge))

        # Check active nodes
        active = registry.active_mesh_nodes()
        self.assertEqual(len(active), 1)
        self.assertEqual(active[0]["node_id"], 205)
        self.assertTrue(active[0]["authenticated"])


if __name__ == "__main__":
    unittest.main()
