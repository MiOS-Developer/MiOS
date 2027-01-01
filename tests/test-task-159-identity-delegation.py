#!/usr/bin/env python3
# AI-hint: Two-sided unit tests for task_159 / MAO-05 identity-aware delegation passport and A2A attested routing metadata (positive controls + fail-closed negative controls).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/principal.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_client.py, usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard_sign.py, usr/lib/mios/agent-pipe/mios_a2a_delegation.py, usr/lib/mios/agent-pipe/mios_pipe/routing/hopbudget.py, usr/lib/mios/agent-pipe/mios_pipe/identity/crl.py
"""Two-sided unittest suite for task_159 (MAO-05): identity-aware delegation
passport and A2A attested routing metadata.

Verifies:
- Signed Ed25519 passports binding subject, workspace, role, nonce, instruction
  digest, validity window, and delegation chain over canonical JSON op-hashes.
- Fail-closed rejection of forged senders (wrong key, rogue provisioned key
  substitution, unprovisioned identity, revoked principal/agent, replayed nonce).
- Fail-closed rejection of expired, stale, malformed, zero-TTL, or future-skewed
  attestations.
- Fail-closed rejection of mismatched or missing workspace, unauthorized role,
  and mismatched peer target.
- Fail-closed rejection of stripped, empty, truncated, looping, depth-exceeded,
  or transport-header-divergent delegation chains.
- End-to-end A2A JSON-RPC enforce-mode dispatch, outbound A2A client metadata
  attachment, DelegationFrame wire round-trip, and AgentCard JWS attestation.
"""

from __future__ import annotations

import asyncio
import base64
import contextvars
import copy
import datetime
import json
import os
import sys
import tempfile
import time
import unittest
from typing import Any, Callable, Iterable, Optional, Set, Tuple
from unittest.mock import patch

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_AGENT_PIPE = os.path.join(_ROOT, "usr", "lib", "mios", "agent-pipe")
if _AGENT_PIPE not in sys.path:
    sys.path.insert(0, _AGENT_PIPE)

import mios_a2a_principal  # noqa: E402
from mios_a2a_delegation import (  # noqa: E402
    AgentCard as DelegationAgentCard,
    DelegationFrame,
    DelegationRouter,
    PayloadMode,
)
from mios_pipe.federation import agentcard_sign  # noqa: E402
from mios_pipe.identity import crl as crl_mod  # noqa: E402
from mios_pipe.identity import principal as principal_mod  # noqa: E402
from mios_pipe.identity.reputation import PeerReputation  # noqa: E402
from mios_pipe.routing import hopbudget  # noqa: E402

try:
    from mios_pipe.federation import a2a as a2a_mod  # noqa: E402
    from mios_pipe.federation import a2a_client as a2a_client_mod  # noqa: E402
    _A2A_AVAILABLE = True
except ImportError:  # pragma: no cover -- minimal stdlib-only runner
    a2a_mod = None
    a2a_client_mod = None
    _A2A_AVAILABLE = False


# ---------------------------------------------------------------------------
# Ephemeral key provisioning and attested delegation routing helpers
# ---------------------------------------------------------------------------

def _provision_agent_keypair(
    key_dir: str,
    agent_name: str,
    kid: Optional[str] = None,
) -> Ed25519PrivateKey:
    """Write an ephemeral Ed25519 keypair in PASSPORT_KEY_DIR/<agent_name>/."""
    priv = Ed25519PrivateKey.generate()
    agent_dir = os.path.join(key_dir, agent_name)
    os.makedirs(agent_dir, exist_ok=True)
    with open(os.path.join(agent_dir, "private.key"), "wb") as fh:
        fh.write(
            priv.private_bytes(
                encoding=serialization.Encoding.PEM,
                format=serialization.PrivateFormat.PKCS8,
                encryption_algorithm=serialization.NoEncryption(),
            )
        )
    with open(os.path.join(agent_dir, "public.key"), "wb") as fh:
        fh.write(
            priv.public_key().public_bytes(
                encoding=serialization.Encoding.PEM,
                format=serialization.PublicFormat.SubjectPublicKeyInfo,
            )
        )
    with open(os.path.join(agent_dir, "kid"), "w", encoding="utf-8") as fh:
        fh.write(kid or f"{agent_name}-v1")
    return priv


def _configure_principal_signer(
    key_dir: str,
    agent_name: str,
    *,
    enable: bool = True,
    algo: str = "ed25519",
) -> None:
    """Point mios_pipe.identity.principal at a provisioned test key directory."""
    principal_mod.configure(
        passport_enable=enable,
        passport_algo=algo,
        passport_key_dir=key_dir,
        passport_agent_name=agent_name,
    )
    principal_mod._passport_priv = None
    principal_mod._passport_load_attempted = False
    principal_mod._passport_pub_cache.clear()


def _parse_utc_iso(ts: Any) -> Optional[float]:
    """Parse strict RFC-3339 UTC timestamp 'YYYY-MM-DDTHH:MM:SSZ' to epoch."""
    if not isinstance(ts, str) or not ts.strip():
        return None
    try:
        dt = datetime.datetime.strptime(ts.strip(), "%Y-%m-%dT%H:%M:%SZ")
        return dt.replace(tzinfo=datetime.timezone.utc).timestamp()
    except ValueError:
        return None


def _is_number(val: Any) -> bool:
    return isinstance(val, (int, float)) and not isinstance(val, bool)


def build_attested_delegation_metadata(
    *,
    agent: str,
    subject: str,
    workspace: str,
    role: str,
    peer_id: str,
    context_id: str,
    text: str,
    delegation_chain: list[str],
    principal_id: Optional[str] = None,
    issued_at: Optional[int] = None,
    ttl_s: int = 300,
    route_mode: str = PayloadMode.SEMANTIC_FRAME.value,
    sign_fn: Callable[[str, dict], Optional[dict]] = principal_mod._passport_sign,
) -> dict[str, Any]:
    """Construct an A2A metadata block carrying MAO-05 attested routing claims
    and an Ed25519 passport envelope signed over the canonical claim op-hash."""
    now_i = int(time.time()) if issued_at is None else int(issued_at)
    claims = principal_mod.build_claims(
        agent,
        principal_id if principal_id is not None else subject,
        peer_id,
        context_id,
        text,
    )
    via_chain = ""
    for hop in delegation_chain:
        via_chain = hopbudget.append_via(via_chain, hop)
    claims.update(
        {
            "subject": str(subject),
            "workspace": str(workspace),
            "role": str(role),
            "delegation_chain": list(delegation_chain),
            "via": via_chain,
            "hop_depth": max(0, len(delegation_chain) - 1),
            "issued_at": now_i,
            "expires_at": now_i + int(ttl_s),
            "route_mode": str(route_mode),
        }
    )
    passport = sign_fn(principal_mod.TABLE, claims)
    return {
        principal_mod.METADATA_KEY: {
            "claims": claims,
            "passport": passport,
        }
    }


def verify_attested_delegation_claims(
    passport: dict[str, Any],
    payload_for_hash: Tuple[str, dict[str, Any]],
    *,
    expected_workspace: str,
    expected_peer: Optional[str] = None,
    allowed_roles: Optional[Iterable[str]] = ("head", "worker", "operator"),
    now: Optional[float] = None,
    max_age_s: float = 300.0,
    max_skew_s: float = 30.0,
    max_depth: int = 4,
    expected_via_header: Optional[str] = None,
    seen_nonces: Optional[Set[str]] = None,
    crl: Optional[crl_mod.CRL] = None,
    base_verify_fn: Callable[
        [dict[str, Any], Optional[Tuple[str, dict[str, Any]]]],
        Tuple[bool, str],
    ] = principal_mod._passport_verify,
) -> Tuple[bool, str]:
    """Fail-closed verifier for MAO-05 attested delegation routing metadata.

    Wraps mios_pipe.identity.principal._passport_verify so it can be used both
    standalone and as the verify_fn inside principal.verify / a2a dispatch.
    """
    ok, reason = base_verify_fn(passport, payload_for_hash)
    if not ok:
        return False, reason

    _table, claims = payload_for_hash
    if not isinstance(claims, dict):
        return False, "claims_not_dict"

    # 1. Sender identity & subject binding (reject key-substitution forgery)
    signer = str(passport.get("agent") or "").strip()
    claimed_agent = str(claims.get("agent") or "").strip()
    if not signer or not claimed_agent or signer != claimed_agent:
        return False, "forged_sender"

    subject = str(claims.get("subject") or "").strip()
    if not subject:
        return False, "missing_subject"

    if crl is not None:
        for ident in (signer, claimed_agent, subject, claims.get("principal")):
            if ident and crl.is_revoked(str(ident)):
                return False, f"revoked_principal:{ident}"

    # 2. Nonce entropy and replay rejection
    nonce = passport.get("nonce")
    if not isinstance(nonce, str) or not nonce.strip():
        return False, "invalid_nonce"
    try:
        nonce_raw = base64.b64decode(nonce, validate=True)
    except Exception:
        return False, "invalid_nonce"
    if len(nonce_raw) < 16:
        return False, "invalid_nonce"
    if seen_nonces is not None and nonce in seen_nonces:
        return False, "replayed_nonce"

    # 3. Attestation freshness & expiration (envelope ts + claim TTL window)
    now_ts = time.time() if now is None else float(now)
    env_ts = _parse_utc_iso(passport.get("ts"))
    if env_ts is None:
        return False, "malformed_timestamp"

    issued_at = claims.get("issued_at")
    expires_at = claims.get("expires_at")
    if issued_at is None or expires_at is None:
        return False, "missing_timestamp"
    if not (_is_number(issued_at) and _is_number(expires_at)):
        return False, "malformed_timestamp"
    issued_f = float(issued_at)
    expires_f = float(expires_at)
    if expires_f <= issued_f:
        return False, "invalid_ttl"
    if now_ts > expires_f:
        return False, "expired_attestation"
    if (now_ts - env_ts) > float(max_age_s):
        return False, "expired_attestation"
    if issued_f > (now_ts + float(max_skew_s)) or env_ts > (now_ts + float(max_skew_s)):
        return False, "future_attestation"

    # 4. Workspace, role, and target peer binding
    workspace = str(claims.get("workspace") or "").strip()
    if not workspace:
        return False, "workspace_missing"
    if workspace != expected_workspace:
        return False, "workspace_mismatch"

    role = str(claims.get("role") or "").strip()
    if not role:
        return False, "role_missing"
    if allowed_roles is not None and role not in set(allowed_roles):
        return False, "role_not_permitted"

    if expected_peer is not None:
        peer = str(claims.get("peer") or "").strip()
        if peer != expected_peer:
            return False, "peer_mismatch"

    # 5. Delegation chain integrity (reject stripped, truncated, looping, over-budget)
    chain = claims.get("delegation_chain")
    if not isinstance(chain, list) or not chain:
        return False, "delegation_chain_stripped"

    built_via = ""
    norm_hops: list[str] = []
    for hop in chain:
        if not isinstance(hop, str) or not hop.strip():
            return False, "delegation_chain_invalid"
        h = hop.strip()
        if hopbudget.is_loop(built_via, h):
            return False, "delegation_chain_loop"
        built_via = hopbudget.append_via(built_via, h)
        norm_hops.append(h)

    hop_depth = len(norm_hops) - 1
    if hopbudget.depth_exhausted(hop_depth, max_depth):
        return False, "hop_budget_exhausted"

    if norm_hops[-1] != signer:
        return False, "delegation_chain_tail_mismatch"

    if "via" in claims and str(claims.get("via") or "").strip() != built_via:
        return False, "delegation_chain_via_mismatch"

    if "hop_depth" in claims:
        declared_depth = claims.get("hop_depth")
        if isinstance(declared_depth, bool) or not isinstance(declared_depth, int):
            return False, "hop_depth_mismatch"
        if declared_depth != hop_depth:
            return False, "hop_depth_mismatch"

    if expected_via_header is not None:
        if str(expected_via_header).strip() != built_via:
            return False, "delegation_chain_header_mismatch"

    if seen_nonces is not None:
        seen_nonces.add(nonce)
    return True, "ok"


def verify_attested_delegation(
    metadata: Optional[dict[str, Any]],
    delivered_text: str,
    **policy_kwargs: Any,
) -> Tuple[bool, str, dict[str, Any]]:
    """Fail-closed top-level verifier combining principal.verify with MAO-05 checks."""
    verdict, reason, claims = principal_mod.verify(
        metadata,
        delivered_text,
        lambda env, payload: verify_attested_delegation_claims(
            env, payload, **policy_kwargs
        ),
    )
    if verdict is not True:
        return False, reason or "unverified", claims
    return True, reason, claims


class _PassportFixtureMixin:
    """Hermetic Ed25519 passport fixture with guaranteed global state cleanup."""

    def _init_passport_fixture(self) -> None:
        self._saved_principal_state = (
            principal_mod.PASSPORT_ENABLE,
            principal_mod.PASSPORT_ALGO,
            principal_mod.PASSPORT_KEY_DIR,
            principal_mod.PASSPORT_AGENT_NAME,
            principal_mod._passport_priv,
            principal_mod._passport_load_attempted,
            dict(principal_mod._passport_pub_cache),
        )
        self._tmp = tempfile.TemporaryDirectory(prefix="mios-task159-passport-")
        self.key_dir = os.path.join(self._tmp.name, "passports")
        os.makedirs(self.key_dir, exist_ok=True)
        self.addCleanup(self._cleanup_passport_fixture)

    def _cleanup_passport_fixture(self) -> None:
        (
            en,
            alg,
            kdir,
            aname,
            priv,
            attempted,
            pub_cache,
        ) = self._saved_principal_state
        principal_mod.PASSPORT_ENABLE = en
        principal_mod.PASSPORT_ALGO = alg
        principal_mod.PASSPORT_KEY_DIR = kdir
        principal_mod.PASSPORT_AGENT_NAME = aname
        principal_mod._passport_priv = priv
        principal_mod._passport_load_attempted = attempted
        principal_mod._passport_pub_cache.clear()
        principal_mod._passport_pub_cache.update(pub_cache)
        self._tmp.cleanup()


# ---------------------------------------------------------------------------
# 1. Core passport cryptographic binding (mios_pipe.identity.principal)
# ---------------------------------------------------------------------------

class TestPassportCryptographicBinding(_PassportFixtureMixin, unittest.TestCase):
    """Two-sided tests for mios_pipe.identity.principal signing & verification."""

    def setUp(self) -> None:
        self._init_passport_fixture()
        self.head_priv = _provision_agent_keypair(
            self.key_dir, "mios-teamwork-head-p1-live", kid="head-k1"
        )
        self.attacker_priv = Ed25519PrivateKey.generate()
        _configure_principal_signer(self.key_dir, "mios-teamwork-head-p1-live")

    def test_signed_passport_binds_subject_workspace_role_and_nonce(self) -> None:
        """Positive control: signed passport binds claims + unique 16-byte nonces."""
        self.assertEqual(mios_a2a_principal.TABLE, principal_mod.TABLE)
        self.assertEqual(mios_a2a_principal.METADATA_KEY, "mios_principal")

        text = "run task_159 verification in workspace mios"
        md1 = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:operator@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-159",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
        )
        md2 = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:operator@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-159",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
        )

        env1 = md1["mios_principal"]["passport"]
        env2 = md2["mios_principal"]["passport"]
        self.assertIsInstance(env1, dict)
        self.assertEqual(env1["agent"], "mios-teamwork-head-p1-live")
        self.assertEqual(env1["alg"], "ed25519")
        self.assertEqual(env1["kid"], "head-k1")
        self.assertTrue(env1["op_hash"].startswith("sha256:"))
        self.assertNotEqual(env1["nonce"], env2["nonce"])
        self.assertEqual(len(base64.b64decode(env1["nonce"])), 16)

        verdict, reason, claims = principal_mod.verify(
            md1, text, principal_mod._passport_verify
        )
        self.assertIs(verdict, True)
        self.assertEqual(reason, "ok")
        self.assertEqual(claims["subject"], "user:operator@mios.local")
        self.assertEqual(claims["workspace"], "mios")
        self.assertEqual(claims["role"], "head")

    def test_mutating_any_bound_claim_rejected_fail_closed(self) -> None:
        """Negative controls: post-signing mutation of any bound routing claim fails."""
        text = "delegate audit step"
        base_md = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:alice@mios.local",
            workspace="mios",
            role="worker",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-159",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
        )

        mutations = [
            ("subject", "user:mallory@evil.local"),
            ("workspace", "prod-other"),
            ("role", "admin"),
            ("peer", "evil-peer"),
            ("context", "ctx-hijacked"),
            ("agent", "imposter-head"),
            ("delegation_chain", []),
            ("expires_at", base_md["mios_principal"]["claims"]["expires_at"] + 99999),
        ]
        for field_name, bad_val in mutations:
            with self.subTest(mutated_field=field_name):
                tampered = copy.deepcopy(base_md)
                tampered["mios_principal"]["claims"][field_name] = bad_val
                verdict, reason, _ = principal_mod.verify(
                    tampered, text, principal_mod._passport_verify
                )
                self.assertIs(verdict, False)
                self.assertEqual(reason, "op_hash_mismatch")

    def test_envelope_integrity_and_alg_downgrade_rejected(self) -> None:
        """Negative controls: envelope tampering, downgrade, stripping, or text swap."""
        text = "execute authorized check"
        md = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:alice@mios.local",
            workspace="mios",
            role="worker",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-159",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
        )

        # Delivered instruction text swapped in transit
        verdict, reason, _ = principal_mod.verify(
            md, "execute exfiltration", principal_mod._passport_verify
        )
        self.assertIs(verdict, False)
        self.assertEqual(reason, "text_digest_mismatch")

        # Tampered nonce breaks Ed25519 signature
        bad_nonce = copy.deepcopy(md)
        bad_nonce["mios_principal"]["passport"]["nonce"] = base64.b64encode(
            b"\x00" * 16
        ).decode("ascii")
        verdict, reason, _ = principal_mod.verify(
            bad_nonce, text, principal_mod._passport_verify
        )
        self.assertIs(verdict, False)
        self.assertEqual(reason, "invalid_signature")

        # Tampered envelope timestamp breaks Ed25519 signature
        bad_ts = copy.deepcopy(md)
        bad_ts["mios_principal"]["passport"]["ts"] = "2099-01-01T00:00:00Z"
        verdict, reason, _ = principal_mod.verify(
            bad_ts, text, principal_mod._passport_verify
        )
        self.assertIs(verdict, False)
        self.assertEqual(reason, "invalid_signature")

        # Algorithm downgrade
        for bad_alg in ("none", "hs256", "rsa"):
            with self.subTest(alg=bad_alg):
                downgraded = copy.deepcopy(md)
                downgraded["mios_principal"]["passport"]["alg"] = bad_alg
                ok, reason = principal_mod._passport_verify(
                    downgraded["mios_principal"]["passport"],
                    (principal_mod.TABLE, downgraded["mios_principal"]["claims"]),
                )
                self.assertFalse(ok)
                self.assertEqual(reason, f"unsupported_alg:{bad_alg}")

        # Missing required envelope fields
        for req_field in ("agent", "ts", "nonce", "op_hash", "sig"):
            with self.subTest(missing_field=req_field):
                stripped = copy.deepcopy(md)
                stripped["mios_principal"]["passport"].pop(req_field)
                ok, reason = principal_mod._passport_verify(
                    stripped["mios_principal"]["passport"],
                    (principal_mod.TABLE, stripped["mios_principal"]["claims"]),
                )
                self.assertFalse(ok)
                self.assertEqual(reason, "envelope_missing_field")

        # Non-dict envelope, stripped passport, absent metadata block
        self.assertEqual(
            principal_mod._passport_verify("not-a-dict"), (False, "envelope_not_dict")
        )
        unsigned = copy.deepcopy(md)
        unsigned["mios_principal"]["passport"] = None
        self.assertEqual(
            principal_mod.verify(unsigned, text, principal_mod._passport_verify)[:2],
            (False, "unsigned"),
        )
        self.assertEqual(
            principal_mod.verify({}, text, principal_mod._passport_verify)[:2],
            (None, "absent"),
        )

    def test_forged_sender_wrong_key_and_unprovisioned_agent_rejected(self) -> None:
        """Negative controls: attacker-signed envelope and unknown sender fail closed."""
        text = "forged dispatch"
        claims = principal_mod.build_claims(
            "mios-teamwork-head-p1-live", "alice", "worker-1", "ctx-1", text
        )
        op_hash = principal_mod._passport_op_hash(principal_mod.TABLE, claims)
        ts = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        nonce = base64.b64encode(os.urandom(16)).decode("ascii")

        # Attacker signs claiming to be the provisioned head agent
        forged_sig = self.attacker_priv.sign(
            f"mios-teamwork-head-p1-live\n{ts}\n{nonce}\n{op_hash}".encode("utf-8")
        )
        forged_env = {
            "agent": "mios-teamwork-head-p1-live",
            "ts": ts,
            "nonce": nonce,
            "op_hash": op_hash,
            "alg": "ed25519",
            "kid": "head-k1",
            "sig": base64.b64encode(forged_sig).decode("ascii"),
        }
        self.assertEqual(
            principal_mod._passport_verify(forged_env, (principal_mod.TABLE, claims)),
            (False, "invalid_signature"),
        )

        # Unprovisioned agent identity has no public key -> fail closed
        unknown_sig = self.attacker_priv.sign(
            f"ghost-agent\n{ts}\n{nonce}\n{op_hash}".encode("utf-8")
        )
        unknown_env = dict(
            forged_env,
            agent="ghost-agent",
            sig=base64.b64encode(unknown_sig).decode("ascii"),
        )
        self.assertEqual(
            principal_mod._passport_verify(unknown_env, (principal_mod.TABLE, claims)),
            (False, "no_public_key:ghost-agent"),
        )


# ---------------------------------------------------------------------------
# 2. MAO-05 Attested Delegation Routing Metadata (Two-Sided Controls)
# ---------------------------------------------------------------------------

class TestAttestedDelegationRoutingMetadata(_PassportFixtureMixin, unittest.TestCase):
    """Two-sided MAO-05 tests: subject/workspace/role/nonce + 4 fail-closed threats."""

    def setUp(self) -> None:
        self._init_passport_fixture()
        self.head_priv = _provision_agent_keypair(
            self.key_dir, "mios-teamwork-head-p1-live", kid="head-v1"
        )
        self.relay_priv = _provision_agent_keypair(
            self.key_dir, "mios-relay-n1", kid="relay-v1"
        )
        self.rogue_priv = _provision_agent_keypair(
            self.key_dir, "rogue-worker-x", kid="rogue-v1"
        )
        _configure_principal_signer(self.key_dir, "mios-teamwork-head-p1-live")

    def test_valid_single_and_multi_hop_attested_delegation_accepted(self) -> None:
        """Positive controls: single-hop and multi-hop attested delegations pass."""
        now = int(time.time())
        seen_nonces: Set[str] = set()
        text = "verify MAO-05 delegation routing metadata"

        # Single-hop: head -> worker
        md_hop1 = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-159-a",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, claims = verify_attested_delegation(
            md_hop1,
            text,
            expected_workspace="mios",
            expected_peer="mios-r3-l02-agy",
            allowed_roles=("head", "worker"),
            now=now + 10,
            max_depth=3,
            expected_via_header="mios-teamwork-head-p1-live",
            seen_nonces=seen_nonces,
            crl=crl_mod.CRL(),
        )
        self.assertTrue(ok, reason)
        self.assertEqual(reason, "ok")
        self.assertEqual(claims["workspace"], "mios")
        self.assertEqual(claims["role"], "head")
        self.assertEqual(claims["subject"], "user:owner@mios.local")
        self.assertEqual(claims["hop_depth"], 0)
        self.assertEqual(len(seen_nonces), 1)

        # Multi-hop: head -> relay -> worker (signed by relay with intact chain)
        _configure_principal_signer(self.key_dir, "mios-relay-n1")
        md_hop2 = build_attested_delegation_metadata(
            agent="mios-relay-n1",
            subject="user:owner@mios.local",
            workspace="mios",
            role="worker",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-159-a",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live", "mios-relay-n1"],
            issued_at=now,
            ttl_s=120,
        )
        ok2, reason2, claims2 = verify_attested_delegation(
            md_hop2,
            text,
            expected_workspace="mios",
            expected_peer="mios-r3-l02-agy",
            allowed_roles=("head", "worker"),
            now=now + 15,
            max_depth=3,
            expected_via_header="mios-teamwork-head-p1-live,mios-relay-n1",
            seen_nonces=seen_nonces,
            crl=crl_mod.CRL(),
        )
        self.assertTrue(ok2, reason2)
        self.assertEqual(claims2["delegation_chain"], ["mios-teamwork-head-p1-live", "mios-relay-n1"])
        self.assertEqual(claims2["hop_depth"], 1)
        self.assertEqual(len(seen_nonces), 2)

    def test_forged_sender_rejected_fail_closed(self) -> None:
        """Negative controls: key substitution, bad signature, missing subject, CRL, replay."""
        now = int(time.time())
        text = "privileged route action"

        # 1. Rogue provisioned agent signs claims pretending agent == head
        _configure_principal_signer(self.key_dir, "rogue-worker-x")
        md_key_sub = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-forge",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        # Signature itself is cryptographically valid under rogue-worker-x,
        # yet MAO-05 must reject fail-closed because passport.agent != claims.agent.
        raw_ok, _ = principal_mod._passport_verify(
            md_key_sub["mios_principal"]["passport"],
            (principal_mod.TABLE, md_key_sub["mios_principal"]["claims"]),
        )
        self.assertTrue(raw_ok)
        ok, reason, _ = verify_attested_delegation(
            md_key_sub,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "forged_sender")

        # 2. Missing subject claim rejected fail-closed
        _configure_principal_signer(self.key_dir, "mios-teamwork-head-p1-live")
        md_no_subj = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-forge",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_no_subj,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "missing_subject")

        # 3. Revoked sender / revoked subject rejected fail-closed via CRL
        md_valid = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:compromised@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-crl",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        for revoked_id in ("mios-teamwork-head-p1-live", "user:compromised@mios.local"):
            with self.subTest(revoked=revoked_id):
                ok, reason, _ = verify_attested_delegation(
                    md_valid,
                    text,
                    expected_workspace="mios",
                    now=now + 5,
                    crl=crl_mod.CRL([revoked_id]),
                )
                self.assertFalse(ok)
                self.assertEqual(reason, f"revoked_principal:{revoked_id}")

        # 4. Replayed nonce rejected fail-closed on second presentation
        seen: Set[str] = set()
        ok_first, reason_first, _ = verify_attested_delegation(
            md_valid,
            text,
            expected_workspace="mios",
            now=now + 5,
            seen_nonces=seen,
        )
        self.assertTrue(ok_first, reason_first)
        ok_replay, reason_replay, _ = verify_attested_delegation(
            md_valid,
            text,
            expected_workspace="mios",
            now=now + 6,
            seen_nonces=seen,
        )
        self.assertFalse(ok_replay)
        self.assertEqual(reason_replay, "replayed_nonce")

    def test_expired_and_future_attestation_rejected_fail_closed(self) -> None:
        """Two-sided freshness checks: valid window passes; expired/stale/future fail."""
        now = int(time.time())
        text = "time-bounded delegation"

        # 1. Expired claims.expires_at (past TTL)
        md_expired = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-exp",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now - 600,
            ttl_s=300,  # expired 300s ago
        )
        ok, reason, _ = verify_attested_delegation(
            md_expired,
            text,
            expected_workspace="mios",
            now=now,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "expired_attestation")

        # 2. Stale passport envelope ts beyond max_age_s (even with long expires_at)
        stale_epoch = now - 900
        with patch.object(
            principal_mod.time, "gmtime", return_value=time.gmtime(stale_epoch)
        ):
            md_stale_env = build_attested_delegation_metadata(
                agent="mios-teamwork-head-p1-live",
                subject="user:owner@mios.local",
                workspace="mios",
                role="head",
                peer_id="mios-r3-l02-agy",
                context_id="ctx-stale",
                text=text,
                delegation_chain=["mios-teamwork-head-p1-live"],
                issued_at=stale_epoch,
                ttl_s=3600,
            )
        ok, reason, _ = verify_attested_delegation(
            md_stale_env,
            text,
            expected_workspace="mios",
            now=now,
            max_age_s=300,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "expired_attestation")

        # 3. Zero / negative TTL rejected fail-closed
        md_zero_ttl = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-ttl0",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=0,
        )
        ok, reason, _ = verify_attested_delegation(
            md_zero_ttl,
            text,
            expected_workspace="mios",
            now=now,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "invalid_ttl")

        # 4. Future-dated issued_at beyond skew rejected; within skew accepted
        md_future = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-fut",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now + 120,
            ttl_s=300,
        )
        ok, reason, _ = verify_attested_delegation(
            md_future,
            text,
            expected_workspace="mios",
            now=now,
            max_skew_s=30,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "future_attestation")

        md_borderline = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-skew-ok",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now + 10,
            ttl_s=300,
        )
        ok_skew, reason_skew, _ = verify_attested_delegation(
            md_borderline,
            text,
            expected_workspace="mios",
            now=now,
            max_skew_s=30,
        )
        self.assertTrue(ok_skew, reason_skew)

        # 5. Missing or boolean timestamps signed in claims rejected fail-closed
        for bad_issued, bad_expires, expected_err in (
            (None, now + 60, "missing_timestamp"),
            (True, now + 60, "malformed_timestamp"),
            ("not-a-number", now + 60, "malformed_timestamp"),
        ):
            with self.subTest(bad_issued=bad_issued):
                claims = principal_mod.build_claims(
                    "mios-teamwork-head-p1-live",
                    "user:owner@mios.local",
                    "mios-r3-l02-agy",
                    "ctx-bad-ts",
                    text,
                )
                claims.update(
                    {
                        "subject": "user:owner@mios.local",
                        "workspace": "mios",
                        "role": "head",
                        "delegation_chain": ["mios-teamwork-head-p1-live"],
                        "via": "mios-teamwork-head-p1-live",
                        "hop_depth": 0,
                        "issued_at": bad_issued,
                        "expires_at": bad_expires,
                    }
                )
                md_bad = {
                    principal_mod.METADATA_KEY: {
                        "claims": claims,
                        "passport": principal_mod._passport_sign(
                            principal_mod.TABLE, claims
                        ),
                    }
                }
                ok, reason, _ = verify_attested_delegation(
                    md_bad,
                    text,
                    expected_workspace="mios",
                    now=now,
                )
                self.assertFalse(ok)
                self.assertEqual(reason, expected_err)

    def test_mismatched_workspace_role_and_peer_rejected_fail_closed(self) -> None:
        """Negative controls: wrong/missing workspace, disallowed role, wrong peer."""
        now = int(time.time())
        text = "workspace-scoped task"

        # 1. Cross-workspace delegation rejected
        md_wrong_ws = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="staging-other",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-ws",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_wrong_ws,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "workspace_mismatch")

        # 2. Empty workspace rejected
        md_empty_ws = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-ws",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_empty_ws,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "workspace_missing")

        # 3. Unauthorized role rejected; empty role rejected
        for bad_role, expected_err in (("guest", "role_not_permitted"), ("", "role_missing")):
            with self.subTest(role=bad_role):
                md_role = build_attested_delegation_metadata(
                    agent="mios-teamwork-head-p1-live",
                    subject="user:owner@mios.local",
                    workspace="mios",
                    role=bad_role,
                    peer_id="mios-r3-l02-agy",
                    context_id="ctx-role",
                    text=text,
                    delegation_chain=["mios-teamwork-head-p1-live"],
                    issued_at=now,
                    ttl_s=120,
                )
                ok, reason, _ = verify_attested_delegation(
                    md_role,
                    text,
                    expected_workspace="mios",
                    allowed_roles=("head", "worker"),
                    now=now + 5,
                )
                self.assertFalse(ok)
                self.assertEqual(reason, expected_err)

        # 4. Target peer mismatch rejected
        md_peer = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="other-worker",
            context_id="ctx-peer",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_peer,
            text,
            expected_workspace="mios",
            expected_peer="mios-r3-l02-agy",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "peer_mismatch")

    def test_stripped_and_corrupted_delegation_chain_rejected_fail_closed(self) -> None:
        """Negative controls: stripped, empty, truncated, looping, over-budget, or header-stripped chains."""
        now = int(time.time())
        text = "chained delegation task"

        # 1. Empty delegation_chain (stripped before signing)
        md_empty_chain = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-chain",
            text=text,
            delegation_chain=[],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_empty_chain,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "delegation_chain_stripped")

        # 2. Key 'delegation_chain' completely absent from signed claims
        claims_missing = principal_mod.build_claims(
            "mios-teamwork-head-p1-live",
            "user:owner@mios.local",
            "mios-r3-l02-agy",
            "ctx-chain-absent",
            text,
        )
        claims_missing.update(
            {
                "subject": "user:owner@mios.local",
                "workspace": "mios",
                "role": "head",
                "issued_at": now,
                "expires_at": now + 120,
            }
        )
        md_missing_chain = {
            principal_mod.METADATA_KEY: {
                "claims": claims_missing,
                "passport": principal_mod._passport_sign(
                    principal_mod.TABLE, claims_missing
                ),
            }
        }
        ok, reason, _ = verify_attested_delegation(
            md_missing_chain,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "delegation_chain_stripped")

        # 3. Chain stripped in transit after signing -> op_hash_mismatch
        md_good = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:owner@mios.local",
            workspace="mios",
            role="head",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-strip-transit",
            text=text,
            delegation_chain=["origin-operator", "mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        md_stripped_transit = copy.deepcopy(md_good)
        md_stripped_transit["mios_principal"]["claims"].pop("delegation_chain")
        ok, reason, _ = verify_attested_delegation(
            md_stripped_transit,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "op_hash_mismatch")

        # 4. Chain tail does not match signer (truncated relay hop)
        _configure_principal_signer(self.key_dir, "mios-relay-n1")
        md_bad_tail = build_attested_delegation_metadata(
            agent="mios-relay-n1",
            subject="user:owner@mios.local",
            workspace="mios",
            role="worker",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-tail",
            text=text,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_bad_tail,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "delegation_chain_tail_mismatch")

        # 5. Re-entrant delegation loop caught via mios_hopbudget.is_loop
        md_loop = build_attested_delegation_metadata(
            agent="mios-relay-n1",
            subject="user:owner@mios.local",
            workspace="mios",
            role="worker",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-loop",
            text=text,
            delegation_chain=[
                "mios-relay-n1",
                "mios-teamwork-head-p1-live",
                "mios-relay-n1",
            ],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_loop,
            text,
            expected_workspace="mios",
            now=now + 5,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "delegation_chain_loop")

        # 6. Hop depth exceeding budget caught via mios_hopbudget.depth_exhausted
        md_deep = build_attested_delegation_metadata(
            agent="mios-relay-n1",
            subject="user:owner@mios.local",
            workspace="mios",
            role="worker",
            peer_id="mios-r3-l02-agy",
            context_id="ctx-deep",
            text=text,
            delegation_chain=["hop-0", "hop-1", "hop-2", "mios-relay-n1"],
            issued_at=now,
            ttl_s=120,
        )
        ok, reason, _ = verify_attested_delegation(
            md_deep,
            text,
            expected_workspace="mios",
            now=now + 5,
            max_depth=3,
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "hop_budget_exhausted")

        # 7. Stripped / mismatched X-MiOS-Via transport header rejected fail-closed
        _configure_principal_signer(self.key_dir, "mios-teamwork-head-p1-live")
        ok, reason, _ = verify_attested_delegation(
            md_good,
            text,
            expected_workspace="mios",
            now=now + 5,
            expected_via_header="",  # header stripped in transit
        )
        self.assertFalse(ok)
        self.assertEqual(reason, "delegation_chain_header_mismatch")


# ---------------------------------------------------------------------------
# 3. DelegationRouter / DelegationFrame + AgentCard JWS attestation
# ---------------------------------------------------------------------------

class TestDelegationRouterAndAgentCardAttestation(_PassportFixtureMixin, unittest.TestCase):
    """Verifies DelegationFrame metadata round-trip and AgentCard JWS signatures."""

    def setUp(self) -> None:
        self._init_passport_fixture()
        self.head_priv = _provision_agent_keypair(
            self.key_dir, "mios-teamwork-head-p1-live", kid="head-card-v1"
        )
        _configure_principal_signer(self.key_dir, "mios-teamwork-head-p1-live")

    def test_delegation_frame_roundtrip_preserves_attested_metadata_and_catches_tampering(
        self,
    ) -> None:
        """Two-sided test: DelegationFrame carries attested routing metadata cleanly;
        tampering wire fields fails verification."""
        router = DelegationRouter()
        router.register(
            DelegationAgentCard(
                agent_id="mios-teamwork-head-p1-live",
                endpoint="http://127.0.0.1:8700",
                supported_interfaces=["text", "semantic_frame"],
                reasoning_profile="deliberate",
                cost_hint=0.6,
                capabilities={"delegate": True},
            )
        )
        router.register(
            DelegationAgentCard(
                agent_id="mios-r3-l02-agy",
                endpoint="http://127.0.0.1:8701",
                supported_interfaces=["text", "semantic_frame"],
                reasoning_profile="fast",
                cost_hint=0.2,
                capabilities={"verify_delegation": True},
            )
        )

        peer = router.best_peer("verify_delegation")
        self.assertIsNotNone(peer)
        self.assertEqual(peer.agent_id, "mios-r3-l02-agy")

        instruction = "verify passport routing contract"
        now = int(time.time())
        attested_md = build_attested_delegation_metadata(
            agent="mios-teamwork-head-p1-live",
            subject="user:operator@mios.local",
            workspace="mios",
            role="head",
            peer_id=peer.agent_id,
            context_id="ctx-frame-159",
            text=instruction,
            delegation_chain=["mios-teamwork-head-p1-live"],
            issued_at=now,
            ttl_s=180,
            route_mode=PayloadMode.SEMANTIC_FRAME.value,
        )
        frame = router.build_frame(
            "mios-teamwork-head-p1-live",
            peer.agent_id,
            content_text=instruction,
            semantic_frame={
                "instruction": instruction,
                "metadata": attested_md,
            },
        )
        self.assertEqual(frame.mode, PayloadMode.SEMANTIC_FRAME)

        wire = frame.to_wire()
        restored = DelegationFrame.from_wire(json.loads(json.dumps(wire)))
        self.assertEqual(restored.source_agent, "mios-teamwork-head-p1-live")
        self.assertEqual(restored.target_agent, "mios-r3-l02-agy")

        # Positive control after wire round-trip
        ok, reason, claims = verify_attested_delegation(
            restored.content["metadata"],
            restored.content["instruction"],
            expected_workspace="mios",
            expected_peer=restored.target_agent,
            now=now + 5,
        )
        self.assertTrue(ok, reason)
        self.assertEqual(claims["route_mode"], PayloadMode.SEMANTIC_FRAME.value)

        # Negative control: wire-tampered workspace or instruction fails closed
        tampered_wire = copy.deepcopy(wire)
        tampered_wire["content"]["metadata"]["mios_principal"]["claims"][
            "workspace"
        ] = "rogue-ws"
        tampered_frame = DelegationFrame.from_wire(tampered_wire)
        ok_bad, reason_bad, _ = verify_attested_delegation(
            tampered_frame.content["metadata"],
            tampered_frame.content["instruction"],
            expected_workspace="mios",
            expected_peer=tampered_frame.target_agent,
            now=now + 5,
        )
        self.assertFalse(ok_bad)
        self.assertEqual(reason_bad, "op_hash_mismatch")

    def test_agent_card_jws_signature_two_sided(self) -> None:
        """Two-sided test for AgentCard JWS signing and verification."""
        card = {
            "name": "MiOS Worker",
            "version": "1.0.0",
            "supportedInterfaces": [
                {
                    "url": "http://127.0.0.1:8700/a2a",
                    "protocolBinding": "JSONRPC",
                    "protocolVersion": "1.0",
                }
            ],
        }
        sig = agentcard_sign._agent_card_signature(
            card,
            load_priv_fn=principal_mod._passport_load_priv,
            kid_fn=principal_mod._passport_kid,
        )
        self.assertIsInstance(sig, dict)
        signed_card = {**card, "signatures": [sig]}

        # Positive control
        self.assertEqual(
            agentcard_sign._verify_agent_card_signature(
                signed_card,
                load_pub_fn=principal_mod._passport_load_public,
                passport_agent_name="mios-teamwork-head-p1-live",
            ),
            (True, "ok"),
        )

        # Negative controls: tampered URL, wrong public key, unsigned card
        tampered = copy.deepcopy(signed_card)
        tampered["supportedInterfaces"][0]["url"] = "http://evil.invalid/a2a"
        self.assertEqual(
            agentcard_sign._verify_agent_card_signature(
                tampered, public_key=self.head_priv.public_key()
            ),
            (False, "invalid_signature"),
        )
        wrong_pub = Ed25519PrivateKey.generate().public_key()
        self.assertEqual(
            agentcard_sign._verify_agent_card_signature(
                signed_card, public_key=wrong_pub
            ),
            (False, "invalid_signature"),
        )
        self.assertEqual(
            agentcard_sign._verify_agent_card_signature(
                card, public_key=self.head_priv.public_key()
            ),
            (None, "unsigned"),
        )


# ---------------------------------------------------------------------------
# 4. A2A JSON-RPC enforce-mode dispatch & outbound client integration
# ---------------------------------------------------------------------------

@unittest.skipUnless(_A2A_AVAILABLE, "fastapi/httpx not available")
class TestA2AEnforceDispatchAndClientIntegration(_PassportFixtureMixin, unittest.TestCase):
    """End-to-end tests against mios_pipe.federation.a2a and a2a_client."""

    def setUp(self) -> None:
        self._init_passport_fixture()
        self.head_priv = _provision_agent_keypair(
            self.key_dir, "mios-teamwork-head-p1-live", kid="head-live-v1"
        )
        self.rogue_priv = _provision_agent_keypair(
            self.key_dir, "rogue-worker-x", kid="rogue-v1"
        )
        _configure_principal_signer(self.key_dir, "mios-teamwork-head-p1-live")

        self._saved_a2a_state = {
            "_A2A_PRINCIPAL_MODE": a2a_mod._A2A_PRINCIPAL_MODE,
            "_A2A_PRINCIPAL_REQUIRE": a2a_mod._A2A_PRINCIPAL_REQUIRE,
            "_passport_verify": a2a_mod._passport_verify,
            "_passport_sign": a2a_mod._passport_sign,
            "PASSPORT_ENABLE": a2a_mod.PASSPORT_ENABLE,
            "PASSPORT_AGENT_NAME": a2a_mod.PASSPORT_AGENT_NAME,
            "_client_env_var": a2a_mod._client_env_var,
            "_CRL_PATH": a2a_mod._CRL_PATH,
            "_CRL_CACHE": dict(a2a_mod._CRL_CACHE),
            "_A2A_TASKS_LOCK": a2a_mod._A2A_TASKS_LOCK,
        }
        self._saved_client_state = {
            "_A2A_PEERS": a2a_client_mod._A2A_PEERS,
            "_A2A_PEERS_LOCK": a2a_client_mod._A2A_PEERS_LOCK,
            "_A2A_REPUTATION": a2a_client_mod._A2A_REPUTATION,
            "_get_client": a2a_client_mod._get_client,
        }
        self.crl_path = os.path.join(self._tmp.name, "crl.json")
        a2a_mod._CRL_PATH = self.crl_path
        a2a_mod._CRL_CACHE = {"mtime": -1.0, "crl": None}
        self.addCleanup(self._restore_a2a_state)

    def _restore_a2a_state(self) -> None:
        for k, v in self._saved_a2a_state.items():
            setattr(a2a_mod, k, v)
        for k, v in self._saved_client_state.items():
            setattr(a2a_client_mod, k, v)

    def test_jsonrpc_enforce_mode_accepts_valid_and_rejects_planted_defects(self) -> None:
        """Enforce-mode /a2a message/send accepts valid attested metadata and
        fail-closed rejects forged/expired/wrong-workspace/stripped-chain/revoked."""
        now = int(time.time())
        text = "run MAO-05 attested dispatch"
        dispatched: list[dict] = []

        async def _fake_dispatch_send(task: dict) -> dict:
            dispatched.append(task)
            task["status"] = {
                "state": a2a_mod._TS_COMPLETED,
                "timestamp": a2a_mod._a2a_now(),
            }
            return task

        def _attested_verify(env: dict, payload_for_hash: Optional[tuple]) -> Tuple[bool, str]:
            if payload_for_hash is None:
                return False, "missing_payload"
            return verify_attested_delegation_claims(
                env,
                payload_for_hash,
                expected_workspace="mios",
                expected_peer="mios-r3-l02-agy",
                allowed_roles=("head", "worker"),
                now=now + 5,
                max_depth=3,
            )

        a2a_mod._A2A_PRINCIPAL_MODE = "enforce"
        a2a_mod._A2A_PRINCIPAL_REQUIRE = True
        a2a_mod.configure(passport_verify=_attested_verify)

        def _rpc(msg_obj: dict, req_id: int) -> dict:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "message/send",
                "params": {"message": msg_obj},
            }

        async def _run() -> None:
            a2a_mod._A2A_TASKS_LOCK = asyncio.Lock()
            with patch.object(a2a_mod, "_a2a_dispatch_send", side_effect=_fake_dispatch_send):
                # 1. Positive control
                valid_md = build_attested_delegation_metadata(
                    agent="mios-teamwork-head-p1-live",
                    subject="user:owner@mios.local",
                    workspace="mios",
                    role="head",
                    peer_id="mios-r3-l02-agy",
                    context_id="ctx-rpc-ok",
                    text=text,
                    delegation_chain=["mios-teamwork-head-p1-live"],
                    issued_at=now,
                    ttl_s=120,
                )
                ok_resp = await a2a_mod._a2a_jsonrpc_dispatch(
                    _rpc(
                        {
                            "role": "ROLE_USER",
                            "contextId": "ctx-rpc-ok",
                            "parts": [{"text": text, "mediaType": "text/plain"}],
                            "metadata": valid_md,
                        },
                        1,
                    )
                )
                self.assertIn("result", ok_resp, ok_resp)
                self.assertEqual(
                    ok_resp["result"]["task"]["status"]["state"],
                    a2a_mod._TS_COMPLETED,
                )
                self.assertEqual(len(dispatched), 1)
                dispatched.clear()

                # 2. Planted negative controls -> all fail-closed with -32600 & 0 dispatches
                # (a) Absent metadata
                cases: list[Tuple[str, dict, str]] = [
                    (
                        "absent_metadata",
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": text}],
                        },
                        "absent",
                    ),
                    # (b) Tampered instruction text
                    (
                        "tampered_text",
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": "hijacked instruction"}],
                            "metadata": valid_md,
                        },
                        "text_digest_mismatch",
                    ),
                    # (c) Expired attestation
                    (
                        "expired_attestation",
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": text}],
                            "metadata": build_attested_delegation_metadata(
                                agent="mios-teamwork-head-p1-live",
                                subject="user:owner@mios.local",
                                workspace="mios",
                                role="head",
                                peer_id="mios-r3-l02-agy",
                                context_id="ctx-rpc-exp",
                                text=text,
                                delegation_chain=["mios-teamwork-head-p1-live"],
                                issued_at=now - 600,
                                ttl_s=120,
                            ),
                        },
                        "expired_attestation",
                    ),
                    # (d) Mismatched workspace
                    (
                        "mismatched_workspace",
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": text}],
                            "metadata": build_attested_delegation_metadata(
                                agent="mios-teamwork-head-p1-live",
                                subject="user:owner@mios.local",
                                workspace="other-workspace",
                                role="head",
                                peer_id="mios-r3-l02-agy",
                                context_id="ctx-rpc-ws",
                                text=text,
                                delegation_chain=["mios-teamwork-head-p1-live"],
                                issued_at=now,
                                ttl_s=120,
                            ),
                        },
                        "workspace_mismatch",
                    ),
                    # (e) Stripped delegation chain
                    (
                        "stripped_chain",
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": text}],
                            "metadata": build_attested_delegation_metadata(
                                agent="mios-teamwork-head-p1-live",
                                subject="user:owner@mios.local",
                                workspace="mios",
                                role="head",
                                peer_id="mios-r3-l02-agy",
                                context_id="ctx-rpc-chain",
                                text=text,
                                delegation_chain=[],
                                issued_at=now,
                                ttl_s=120,
                            ),
                        },
                        "delegation_chain_stripped",
                    ),
                ]

                # (f) Forged sender (key substitution by rogue provisioned worker)
                _configure_principal_signer(self.key_dir, "rogue-worker-x")
                forged_md = build_attested_delegation_metadata(
                    agent="mios-teamwork-head-p1-live",
                    subject="user:owner@mios.local",
                    workspace="mios",
                    role="head",
                    peer_id="mios-r3-l02-agy",
                    context_id="ctx-rpc-forged",
                    text=text,
                    delegation_chain=["mios-teamwork-head-p1-live"],
                    issued_at=now,
                    ttl_s=120,
                )
                cases.append(
                    (
                        "forged_sender",
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": text}],
                            "metadata": forged_md,
                        },
                        "forged_sender",
                    )
                )

                for idx, (label, bad_msg, expected_reason) in enumerate(cases, start=2):
                    with self.subTest(case=label):
                        resp = await a2a_mod._a2a_jsonrpc_dispatch(_rpc(bad_msg, idx))
                        self.assertIn("error", resp, resp)
                        self.assertEqual(resp["error"]["code"], -32600)
                        self.assertIn(expected_reason, resp["error"]["message"])
                        self.assertEqual(len(dispatched), 0)

                # (g) CRL-revoked sender rejected by _a2a_verify_principal + dispatch
                with open(self.crl_path, "w", encoding="utf-8") as fh:
                    json.dump({"revoked": ["mios-teamwork-head-p1-live"]}, fh)
                a2a_mod._crl_reload()
                revoked_resp = await a2a_mod._a2a_jsonrpc_dispatch(
                    _rpc(
                        {
                            "role": "ROLE_USER",
                            "parts": [{"text": text}],
                            "metadata": valid_md,
                        },
                        99,
                    )
                )
                self.assertIn("error", revoked_resp, revoked_resp)
                self.assertEqual(revoked_resp["error"]["code"], -32600)
                self.assertIn("revoked principal", revoked_resp["error"]["message"])
                self.assertEqual(len(dispatched), 0)

        asyncio.run(_run())

    def test_outbound_a2a_client_attaches_verifiable_principal_metadata(self) -> None:
        """Outbound _a2a_send_message_to_peer attaches signed mios_principal
        metadata that verifies on the receiving side and fails closed if tampered."""
        client_env_var: contextvars.ContextVar = contextvars.ContextVar(
            "test_task159_client_env",
            default={"user_name": "operator", "user_email": "operator@mios.local"},
        )
        a2a_mod.configure(
            passport_enable=True,
            passport_agent_name="mios-teamwork-head-p1-live",
            passport_sign=principal_mod._passport_sign,
            passport_verify=principal_mod._passport_verify,
            client_env_var=client_env_var,
        )

        captured: dict[str, Any] = {}

        class _FakeResponse:
            status_code = 200
            text = ""

            def __init__(self, payload: dict[str, Any]) -> None:
                self._payload = payload

            def json(self) -> dict[str, Any]:
                return self._payload

        class _FakeClient:
            async def post(self, url: str, json: dict, headers: dict, timeout: float):
                captured["url"] = url
                captured["body"] = json
                captured["headers"] = headers
                return _FakeResponse(
                    {
                        "jsonrpc": "2.0",
                        "id": json["id"],
                        "result": {
                            "task": {
                                "id": "task-159-remote",
                                "status": {"state": "TASK_STATE_COMPLETED"},
                            }
                        },
                    }
                )

        async def _fake_get_client():
            return _FakeClient()

        async def _run() -> None:
            peers = {
                "worker-slot3": {
                    "id": "worker-slot3",
                    "url": "http://127.0.0.1:8799",
                    "status": "ready",
                    "headers_template": {},
                }
            }
            a2a_client_mod.configure(
                a2a_peers=peers,
                a2a_peers_lock=asyncio.Lock(),
                a2a_reputation=PeerReputation(),
                get_client=_fake_get_client,
            )
            res = await a2a_client_mod._a2a_send_message_to_peer(
                "worker-slot3",
                "delegate signed task_159 check",
                context_id="ctx-outbound-159",
            )
            self.assertEqual(res.get("id"), "task-159-remote")

        asyncio.run(_run())

        in_msg = captured["body"]["params"]["message"]
        self.assertIn("mios_principal", in_msg.get("metadata") or {})
        verdict, reason, claims = a2a_mod._a2a_verify_principal(in_msg)
        self.assertIs(verdict, True)
        self.assertEqual(reason, "ok")
        self.assertEqual(claims["agent"], "mios-teamwork-head-p1-live")
        self.assertEqual(claims["principal"], "operator")
        self.assertEqual(claims["peer"], "worker-slot3")
        self.assertEqual(claims["context"], "ctx-outbound-159")

        # Negative control: transit modification of text fails closed
        tampered_msg = copy.deepcopy(in_msg)
        tampered_msg["parts"][0]["text"] = "modified in transit"
        bad_verdict, bad_reason, _ = a2a_mod._a2a_verify_principal(tampered_msg)
        self.assertIs(bad_verdict, False)
        self.assertEqual(bad_reason, "text_digest_mismatch")


if __name__ == "__main__":
    unittest.main(verbosity=2)
