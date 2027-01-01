# AI-hint: Open Agent Passport builder, extracted from federation/a2a.py.
# AI-related: mios_pipe/federation/a2a.py, mios_pipe/federation/agentcard.py
"""Pure document builder: SSOT values in, JSON document out. a2a.py injects the
canonicaliser and keeps the route handlers."""

from __future__ import annotations

import logging
import os
from mios_pipe.kernel.config import env_str
import time
from typing import Any

from mios_config import PORT, _toml_section
from mios_pipe.federation import payload_negotiation as _pn

log = logging.getLogger("mios-agent-pipe")

AGENT_PASSPORT_VERSION = "0.1.0"
AGNTCY_OASF_SCHEMA_VERSION = "0.7.0"


def build_agent_identity_profile() -> dict:
    """Return the signed, non-secret routing and trust profile shared by the
    AgentCard and Open Agent Passport. Quality is deliberately absent: peers
    cannot self-publish the score used to route work to them."""
    ap = _toml_section("agent_passport") or {}
    a2a = _toml_section("a2a") or {}
    domain = str(env_str("MIOS_PUBLIC_DOMAIN") or ap.get("domain")
                 or a2a.get("public_domain") or "localhost")
    scopes = ap.get("scope") or ["assist.local", "tools.invoke", "web.search"]
    regions = ap.get("regions") or ["US"]
    subprocessors = ap.get("subprocessors") or []
    def clean_list(value: Any) -> list[str]:
        if not isinstance(value, (list, tuple)):
            return []
        return [v.strip() for v in value
                if isinstance(v, str) and v.strip()][:64]
    reasoning = _pn.build_reasoning_profile({
        "effort": a2a.get("reasoning_effort"),
        "style": a2a.get("reasoning_style"),
        "max_output_tokens": a2a.get("reasoning_max_output_tokens"),
        "context_window": a2a.get("reasoning_context_window"),
        "model_tier": a2a.get("reasoning_model_tier"),
        "cost_hint": a2a.get("reasoning_cost_hint"),
        "capabilities": a2a.get("reasoning_capabilities"),
    })
    return {
        "trust_domain": str(ap.get("trust_domain") or domain),
        "max_permission": str(ap.get("max_permission") or "interactive"),
        "capability_scopes": clean_list(scopes),
        "reasoning_profile": reasoning,
        "data_handling": {
            "classification": str(ap.get("data_classification") or "local-only"),
            "regions": clean_list(regions),
            "subprocessors": clean_list(subprocessors),
            "human_review_log": bool(ap.get("human_review_log", True)),
        },
    }

def build_agent_passport(canonical_json) -> dict:
    """Render the Open Agent Passport (v0.1.0) from MiOS SSOT, Ed25519-signed when
    a private key is configured ([agent_passport].signing_key_path or
    MIOS_AGENT_PASSPORT_KEY); otherwise unsigned + flagged. No hardcoded identity
    -- every value flows from [agent_passport]/[identity] with MiOS defaults."""
    ap = _toml_section("agent_passport") or {}
    ident = _toml_section("identity") or {}
    base = f"http://localhost:{PORT}"
    domain = str(env_str("MIOS_PUBLIC_DOMAIN") or ap.get("domain") or (_toml_section("a2a") or {}).get("public_domain") or "localhost")
    agent_id = str((_toml_section("ai") or {}).get("agent_model") or "MiOS AI")
    identity_profile = build_agent_identity_profile()
    reasoning_profile = identity_profile["reasoning_profile"]
    cur = str(ap.get("spend_currency") or "USD")
    now = int(time.time())
    ttl_days = int(ap.get("validity_days", 90))
    doc = {
        "version": AGENT_PASSPORT_VERSION,
        "issuer": {
            "domain": domain,
            "legalName": str(ap.get("legal_name") or ident.get("org") or "MiOS"),
            "displayName": str(ap.get("display_name") or "MiOS AI"),
            "logo": str(ap.get("logo") or f"https://{domain}/favicon.svg"),
            "signingKeyDns": str(ap.get("signing_key_dns") or f"_agent-passport.{domain}"),
            "contact": {
                "email": str(ap.get("contact_email") or ident.get("email") or f"admin@{domain}"),
                "url": str(ap.get("contact_url") or f"https://{domain}"),
            },
        },
        "agent": {
            "id": f"{domain}:{agent_id}",
            "displayName": agent_id,
            "purpose": str(ap.get("purpose")
                           or "Local agentic operating-system assistant (MiOS)."),
            "model": agent_id,
            "endpoints": {"rest": f"{base}/v1", "a2a": f"{base}/a2a"},
            "reasoningProfile": reasoning_profile,
            "capabilities": reasoning_profile.get("capabilities", []),
        },
        "authority": {
            "scope": identity_profile["capability_scopes"],
            "max_permission": identity_profile["max_permission"],
            "trust_domain": identity_profile["trust_domain"],
            "spendCeiling": {
                "amount": float(ap.get("spend_ceiling_amount", 0)),
                "currency": cur,
                "perEngagement": bool(ap.get("spend_per_engagement", True)),
            },
            "humanInLoop": {
                "above": {"amount": float(ap.get("hitl_above_amount", 0)), "currency": cur},
                "escalation": str(ap.get("escalation") or ident.get("email")
                                  or f"admin@{domain}"),
                "slaHours": int(ap.get("sla_hours", 24)),
            },
            "decisionAudit": str(ap.get("decision_audit") or f"{base}/a2a/contexts/{{id}}"),
            "termsUrl": str(ap.get("terms_url") or f"https://{domain}/terms"),
        },
        "counterparties": {"openTo": str(ap.get("open_to") or "allowlist")},
        "compliance": {
            "dataClassification": identity_profile["data_handling"]["classification"],
            "regions": identity_profile["data_handling"]["regions"],
            "subprocessors": identity_profile["data_handling"]["subprocessors"],
            "humanReviewLog": identity_profile["data_handling"]["human_review_log"],
            "dataHandling": identity_profile["data_handling"],
        },
        "issuedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now)),
        "expiresAt": time.strftime("%Y-%m-%dT%H:%M:%SZ",
                                   time.gmtime(now + ttl_days * 86400)),
        "signature": {"alg": "ed25519",
                      "keyId": str(ap.get("key_id") or "mios-ap-1"), "value": ""},
    }
    revurl = ap.get("revocation_list_url")
    if revurl:
        doc["revocationListUrl"] = str(revurl)
    keypath = (env_str("MIOS_AGENT_PASSPORT_KEY")
               or str(ap.get("signing_key_path") or ""))
    signed = False
    if keypath and os.path.isfile(keypath):
        try:
            import base64
            from cryptography.hazmat.primitives.asymmetric.ed25519 import (
                Ed25519PrivateKey)
            from cryptography.hazmat.primitives import serialization
            raw = open(keypath, "rb").read()
            try:
                key = serialization.load_pem_private_key(raw, password=None)
            except Exception:
                key = Ed25519PrivateKey.from_private_bytes(raw[-32:])
            sig = key.sign(canonical_json(doc))
            doc["signature"]["value"] = base64.urlsafe_b64encode(sig).decode().rstrip("=")
            signed = True
        except Exception as e:
            log.warning("agent-passport signing failed: %s", e)
    if not signed:
        doc["x-mios-unsigned"] = (
            "UNSIGNED: provision an Ed25519 key via [agent_passport].signing_key_path "
            "(or MIOS_AGENT_PASSPORT_KEY) and publish the DNS TXT at signingKeyDns "
            "(v=ap1; kid=<keyId>; alg=ed25519; pk=<base64url-public-key>) to make this "
            "passport verifiable. The document is schema-valid as-is.")
    return doc
