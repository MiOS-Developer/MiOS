# AI-hint: Pure A2A signed-delegation-principal helpers (#60 WS-6). Builds + verifies.
# AI-doc: usr/share/doc/mios/manual/identity.md
from __future__ import annotations

import base64
import hashlib
import json
import logging
import math
import os
import re
import time
from typing import Any, Callable, Optional, Tuple

PassportFn = Callable[[str, dict[str, Any]], Optional[dict[str, Any]]]
VerifyFn = Callable[[dict[str, Any], Tuple[str, dict[str, Any]]], Tuple[bool, str]]

log = logging.getLogger("mios-agent-pipe")

TABLE = "a2a_delegation"
METADATA_KEY = "mios_principal"

def text_digest(text: Any) -> str:
    """SHA-256 hex of the delegated instruction text -- binds the signature to the
    exact instruction so a man-in-the-middle cannot swap the task."""
    return hashlib.sha256(str(text or "").encode("utf-8")).hexdigest()

def build_claims(agent: Any, principal: Any, peer_id: Any, context_id: Any,
                 text: Any, routing_attestation: Any = None) -> dict[str, Any]:
    """The signed-over claim set: who is acting (agent), on whose behalf
    (principal; "" = autonomous), to whom (peer), in which context, about what
    (text digest)."""
    claims: dict[str, Any] = {
        "agent": str(agent or ""),
        "principal": str(principal or ""),
        "peer": str(peer_id or ""),
        "context": str(context_id or ""),
        "text_sha256": text_digest(text),
    }
    attestation = _routing_attestation_claim(
        routing_attestation, claims["agent"], claims["peer"])
    if attestation is not None:
        claims["routing_attestation"] = attestation
    return claims


def _routing_attestation_claim(value: Any, agent: str, peer_id: str) -> Optional[dict[str, Any]]:
    if not isinstance(value, dict):
        return None
    if any(isinstance(value.get(key), bool) for key in
           ("version", "observed_successes", "observed_failures", "quality")):
        return None
    try:
        successes = int(value.get("observed_successes"))
        failures = int(value.get("observed_failures"))
        quality = float(value.get("quality"))
    except (TypeError, ValueError):
        return None
    if (value.get("version") != 1 or value.get("peer_id") != peer_id
            or value.get("evaluator") != agent
            or value.get("source") != "local_observed_delegation_outcomes"
            or successes < 0 or failures < 0 or successes + failures < 1
            or not math.isfinite(quality) or not 0.0 <= quality <= 1.0):
        return None
    return {
        "version": 1, "peer_id": peer_id, "evaluator": agent,
        "observed_successes": successes, "observed_failures": failures,
        "quality": quality,
        "source": "local_observed_delegation_outcomes",
    }

def build_metadata(agent: Any, principal: Any, peer_id: Any, context_id: Any,
                   text: Any, sign_fn: PassportFn,
                   routing_attestation: Any = None) -> dict[str, Any]:
    """{'claims':…, 'passport':envelope|None}. The passport is None when no key is
    provisioned -- intentional (unsigned but still attributable)."""
    claims = build_claims(agent, principal, peer_id, context_id, text,
                          routing_attestation)
    return {"claims": claims, "passport": sign_fn(TABLE, claims)}

def verify(metadata: Optional[dict[str, Any]], delivered_text: Any,
           verify_fn: VerifyFn) -> "Tuple[Optional[bool], str, dict[str, Any]]":
    block = metadata.get(METADATA_KEY) if isinstance(metadata, dict) else None
    if not isinstance(block, dict):
        return None, "absent", {}
    raw_claims = block.get("claims")
    claims: dict[str, Any] = raw_claims if isinstance(raw_claims, dict) else {}
    passport = block.get("passport")
    if claims.get("text_sha256") != text_digest(delivered_text):
        return False, "text_digest_mismatch", claims
    if "routing_attestation" in claims:
        attestation = _routing_attestation_claim(
            claims.get("routing_attestation"), str(claims.get("agent") or ""),
            str(claims.get("peer") or ""))
        if attestation is None or attestation != claims["routing_attestation"]:
            return False, "invalid_routing_attestation", claims
    if not isinstance(passport, dict):
        return False, "unsigned", claims
    ok, reason = verify_fn(passport, (TABLE, claims))
    # The signer must be the agent the claims name, or a revoked agent could sign as another.
    if ok and str(passport.get("agent") or "") != str(claims.get("agent") or ""):
        return False, "agent_mismatch", claims
    return ok, reason, claims

PASSPORT_ENABLE: Optional[bool] = None
PASSPORT_ALGO: Optional[str] = None
PASSPORT_KEY_DIR: str = ""
PASSPORT_AGENT_NAME: str = ""

# Keys are cached with the state of their file, so `mios-passport rotate` takes
# effect at once: an old key must stop verifying when its kid is replaced.
_passport_priv: Any = None  # cached private key object
_passport_pub_cache: dict[str, Any] = {}  # agent -> (file state, key)
_passport_load_attempted: Any = False  # False, or the file state of the last attempt

def _file_state(path: str) -> Tuple[int, ...]:
    """Identity of a file's content; () when it cannot be read."""
    try:
        st = os.stat(path)
    except OSError:
        return ()
    return (st.st_dev, st.st_ino, st.st_mtime_ns, st.st_size)

def configure(*, passport_enable: Optional[bool] = None,
              passport_algo: Optional[str] = None,
              passport_key_dir: Optional[str] = None,
              passport_agent_name: Optional[str] = None) -> None:
    """Inject server.py's surface-pinned PASSPORT_* config consts under their EXACT
    original names. An unset keyword leaves the prior binding; the guard is
    ``is not None`` so a real falsey value (PASSPORT_ENABLE=False) still overrides
    the placeholder."""
    global PASSPORT_ENABLE, PASSPORT_ALGO, PASSPORT_KEY_DIR, PASSPORT_AGENT_NAME
    if passport_enable is not None:
        PASSPORT_ENABLE = passport_enable
    if passport_algo is not None:
        PASSPORT_ALGO = passport_algo
    if passport_key_dir is not None:
        PASSPORT_KEY_DIR = passport_key_dir
    if passport_agent_name is not None:
        PASSPORT_AGENT_NAME = passport_agent_name

def _passport_canonical_json(obj: Any) -> str:
    """Deterministic JSON encoding -- matches the mios-passport CLI
    exactly so a signature emitted by one path is verifiable by
    the other."""
    return json.dumps(obj, sort_keys=True, separators=(",", ":"),
                      default=str)

def _passport_op_hash(table: str, fields: dict[str, Any]) -> str:
    """SHA-256 of `table:canonical-json(fields-minus-passport)`.
    Identical algorithm to mios-passport CLI's op_hash so the two
    sides agree on what's being signed."""
    import hashlib
    payload = dict(fields or {})
    payload.pop("passport", None)
    canon = f"{table}:{_passport_canonical_json(payload)}"
    return "sha256:" + hashlib.sha256(canon.encode("utf-8")).hexdigest()

def _passport_load_priv() -> Any:
    """Best-effort load of this service's Ed25519 private key.
    Returns the key object on success; sets _passport_priv to a
    sentinel False on failure so we don't retry until the file changes."""
    global _passport_priv, _passport_load_attempted
    if not PASSPORT_ENABLE:
        return None
    path = os.path.join(PASSPORT_KEY_DIR, PASSPORT_AGENT_NAME, "private.key")
    state = (path, _file_state(path))
    if _passport_load_attempted == state:
        return _passport_priv if _passport_priv else None
    _passport_load_attempted = state
    try:
        from cryptography.hazmat.primitives import serialization
        with open(path, "rb") as f:
            _passport_priv = serialization.load_pem_private_key(
                f.read(), password=None)
        log.info(
            "passport: loaded private key for %s from %s",
            PASSPORT_AGENT_NAME, path)
        return _passport_priv
    except FileNotFoundError:
        log.warning(
            "passport: no private key at %s for agent %s -- "
            "writes will be unsigned until "
            "`mios-passport provision` runs",
            path, PASSPORT_AGENT_NAME)
        _passport_priv = False
        return None
    except Exception as e:
        log.warning("passport: failed to load private key: %s", e)
        _passport_priv = False
        return None

def _passport_kid(agent: str = "") -> str:
    """The current kid of this service, or of another agent whose key is here.
    Defaults to <agent>-v1."""
    agent = agent or PASSPORT_AGENT_NAME
    try:
        with open(os.path.join(PASSPORT_KEY_DIR, agent, "kid")) as f:
            return f.read().strip() or f"{agent}-v1"
    except Exception:
        return f"{agent}-v1"

# The names `mios-passport provision` accepts. A name becomes a directory under
# PASSPORT_KEY_DIR, and callers send it, so "/" and "." must never reach the path.
_AGENT_NAME_RE = re.compile(r"[a-z0-9][a-z0-9_-]{0,62}")

def _passport_load_public(agent: str) -> Any:
    """Resolve an agent's public key. Filesystem first; the
    agent_keypair row as the offline fallback so a verifier
    without filesystem access can still validate."""
    if not _AGENT_NAME_RE.fullmatch(agent):
        return None
    path = os.path.join(PASSPORT_KEY_DIR, agent, "public.key")
    state = (path, _file_state(path))
    cached = _passport_pub_cache.get(agent)
    if cached and cached[0] == state:
        return cached[1]
    try:
        from cryptography.hazmat.primitives import serialization
        with open(path, "rb") as f:
            key = serialization.load_pem_public_key(f.read())
        _passport_pub_cache[agent] = (state, key)
        return key
    except FileNotFoundError:
        pass
    except Exception as e:
        log.warning("passport: pub key load failed for %s: %s", agent, e)
    return None

def _passport_sign(table: str, fields: dict[str, Any]) -> Optional[dict[str, Any]]:
    """Return a passport envelope for a (table, fields) write, or
    None if signing is disabled / no key available. The envelope is
    safe to attach as `fields["passport"]` -- the op_hash is
    computed over `fields` WITHOUT the passport key (which would be
    circular), so the recipient re-derives the same hash."""
    if not PASSPORT_ENABLE:
        return None
    priv = _passport_load_priv()
    if not priv:
        return None
    try:
        h = _passport_op_hash(table, fields)
        nonce = base64.b64encode(os.urandom(16)).decode("ascii")
        ts = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        msg = f"{PASSPORT_AGENT_NAME}\n{ts}\n{nonce}\n{h}".encode("utf-8")
        sig = priv.sign(msg)
        return {
            "agent": PASSPORT_AGENT_NAME,
            "ts": ts,
            "nonce": nonce,
            "op_hash": h,
            "alg": PASSPORT_ALGO,
            "kid": _passport_kid(),
            "sig": base64.b64encode(sig).decode("ascii"),
        }
    except Exception as e:
        log.warning("passport: sign failed for %s: %s", table, e)
        return None

def _passport_verify(envelope: dict[str, Any],
                     payload_for_hash: Optional[Tuple[str, dict[str, Any]]] = None
                     ) -> tuple[bool, str]:
    """Verify a passport envelope. (table, fields) tuple in
    payload_for_hash binds the op_hash check. Same algorithm as
    mios-passport's verify_envelope."""
    if not isinstance(envelope, dict):
        return False, "envelope_not_dict"
    agent = envelope.get("agent")
    ts = envelope.get("ts")
    nonce = envelope.get("nonce")
    declared_hash = envelope.get("op_hash")
    sig_b64 = envelope.get("sig")
    alg = envelope.get("alg", "ed25519")
    if not all([agent, ts, nonce, declared_hash, sig_b64]):
        return False, "envelope_missing_field"
    if alg != "ed25519":
        return False, f"unsupported_alg:{alg}"
    if payload_for_hash is not None:
        table, fields = payload_for_hash
        recomputed = _passport_op_hash(table, fields)
        if recomputed != declared_hash:
            return False, "op_hash_mismatch"
    pub = _passport_load_public(str(agent))
    if pub is None:
        return False, f"no_public_key:{agent}"
    try:
        from cryptography.exceptions import InvalidSignature
        pub.verify(
            base64.b64decode(str(sig_b64)),
            f"{agent}\n{ts}\n{nonce}\n{declared_hash}".encode("utf-8"),
        )
    except InvalidSignature:
        return False, "invalid_signature"
    except Exception as e:
        return False, f"verify_error:{e}"
    return True, "ok"
