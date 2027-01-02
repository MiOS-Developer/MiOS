#!/usr/bin/env python3
# AI-hint: Unit test suite for the signed A2A (Agent-to-Agent) AgentCard that `mios agents --card` prints: schema, Ed25519 signature and tampering (task_198, task_3353).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard_sign.py, tools/native/mios-agent-relay
"""A2A domain test suite: the signed AgentCard that `mios agents --card` prints."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest

from cryptography.hazmat.primitives import serialization

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_AGENT_PIPE = os.path.join(_ROOT, "usr", "lib", "mios", "agent-pipe")
if _AGENT_PIPE not in sys.path:
    sys.path.insert(0, _AGENT_PIPE)

from mios_pipe.federation.agentcard_sign import (
    _verify_agent_card_signature,
    _b64u,
    _b64u_decode,
)
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from pathlib import Path
import tomllib

_NATIVE = os.path.join(_ROOT, "tools", "lib", "native.sh")
_VENDOR_TOML = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")

# The AgentCard closure of the official A2A v1 JSON Schema (a2a-protocol.org
# spec/a2a.json, "version": "v1"), pinned so the suite stays hermetic. Every
# validation keyword is verbatim; only description/title annotations are removed.
# MIOS_A2A_SCHEMA_PATH validates against a full downloaded copy instead.
_A2A_AGENT_CARD_SCHEMA = (
    '{"$defs":{"APIKeySecurityScheme":{"additionalProperties":false,"properties":{"description":{'
    '"default":"","type":"string"},"location":{"default":"","type":"string"},"name":{"default":""'
    ',"type":"string"}},"type":"object"},"AgentCapabilities":{"additionalProperties":false,"patte'
    'rnProperties":{"^(extended_agent_card)$":{"type":"boolean"},"^(push_notifications)$":{"type"'
    ':"boolean"}},"properties":{"extendedAgentCard":{"type":"boolean"},"extensions":{"items":{"$r'
    'ef":"#/$defs/AgentExtension"},"type":"array"},"pushNotifications":{"type":"boolean"},"stream'
    'ing":{"type":"boolean"}},"type":"object"},"AgentCard":{"additionalProperties":false,"pattern'
    'Properties":{"^(default_input_modes)$":{"items":{"type":"string"},"type":"array"},"^(default'
    '_output_modes)$":{"items":{"type":"string"},"type":"array"},"^(documentation_url)$":{"type":'
    '"string"},"^(icon_url)$":{"type":"string"},"^(security_requirements)$":{"items":{"$ref":"#/$'
    'defs/SecurityRequirement"},"type":"array"},"^(security_schemes)$":{"additionalProperties":{"'
    '$ref":"#/$defs/SecurityScheme"},"propertyNames":{"type":"string"},"type":"object"},"^(suppor'
    'ted_interfaces)$":{"items":{"$ref":"#/$defs/AgentInterface"},"type":"array"}},"properties":{'
    '"capabilities":{"$ref":"#/$defs/AgentCapabilities"},"defaultInputModes":{"items":{"type":"st'
    'ring"},"type":"array"},"defaultOutputModes":{"items":{"type":"string"},"type":"array"},"desc'
    'ription":{"default":"","type":"string"},"documentationUrl":{"type":"string"},"iconUrl":{"typ'
    'e":"string"},"name":{"default":"","type":"string"},"provider":{"$ref":"#/$defs/AgentProvider'
    '"},"securityRequirements":{"items":{"$ref":"#/$defs/SecurityRequirement"},"type":"array"},"s'
    'ecuritySchemes":{"additionalProperties":{"$ref":"#/$defs/SecurityScheme"},"propertyNames":{"'
    'type":"string"},"type":"object"},"signatures":{"items":{"$ref":"#/$defs/AgentCardSignature"}'
    ',"type":"array"},"skills":{"items":{"$ref":"#/$defs/AgentSkill"},"type":"array"},"supportedI'
    'nterfaces":{"items":{"$ref":"#/$defs/AgentInterface"},"type":"array"},"version":{"default":"'
    '","type":"string"}},"type":"object"},"AgentCardSignature":{"additionalProperties":false,"pro'
    'perties":{"header":{"$ref":"#/$defs/Struct"},"protected":{"default":"","type":"string"},"sig'
    'nature":{"default":"","type":"string"}},"type":"object"},"AgentExtension":{"additionalProper'
    'ties":false,"properties":{"description":{"default":"","type":"string"},"params":{"$ref":"#/$'
    'defs/Struct"},"required":{"default":false,"type":"boolean"},"uri":{"default":"","type":"stri'
    'ng"}},"type":"object"},"AgentInterface":{"additionalProperties":false,"patternProperties":{"'
    '^(protocol_binding)$":{"default":"","type":"string"},"^(protocol_version)$":{"default":"","t'
    'ype":"string"}},"properties":{"protocolBinding":{"default":"","type":"string"},"protocolVers'
    'ion":{"default":"","type":"string"},"tenant":{"default":"","type":"string"},"url":{"default"'
    ':"","type":"string"}},"type":"object"},"AgentProvider":{"additionalProperties":false,"proper'
    'ties":{"organization":{"default":"","type":"string"},"url":{"default":"","type":"string"}},"'
    'type":"object"},"AgentSkill":{"additionalProperties":false,"patternProperties":{"^(input_mod'
    'es)$":{"items":{"type":"string"},"type":"array"},"^(output_modes)$":{"items":{"type":"string'
    '"},"type":"array"},"^(security_requirements)$":{"items":{"$ref":"#/$defs/SecurityRequirement'
    '"},"type":"array"}},"properties":{"description":{"default":"","type":"string"},"examples":{"'
    'items":{"type":"string"},"type":"array"},"id":{"default":"","type":"string"},"inputModes":{"'
    'items":{"type":"string"},"type":"array"},"name":{"default":"","type":"string"},"outputModes"'
    ':{"items":{"type":"string"},"type":"array"},"securityRequirements":{"items":{"$ref":"#/$defs'
    '/SecurityRequirement"},"type":"array"},"tags":{"items":{"type":"string"},"type":"array"}},"t'
    'ype":"object"},"AuthorizationCodeOAuthFlow":{"additionalProperties":false,"patternProperties'
    '":{"^(authorization_url)$":{"default":"","type":"string"},"^(pkce_required)$":{"default":fal'
    'se,"type":"boolean"},"^(refresh_url)$":{"default":"","type":"string"},"^(token_url)$":{"defa'
    'ult":"","type":"string"}},"properties":{"authorizationUrl":{"default":"","type":"string"},"p'
    'kceRequired":{"default":false,"type":"boolean"},"refreshUrl":{"default":"","type":"string"},'
    '"scopes":{"additionalProperties":{"type":"string"},"propertyNames":{"type":"string"},"type":'
    '"object"},"tokenUrl":{"default":"","type":"string"}},"type":"object"},"ClientCredentialsOAut'
    'hFlow":{"additionalProperties":false,"patternProperties":{"^(refresh_url)$":{"default":"","t'
    'ype":"string"},"^(token_url)$":{"default":"","type":"string"}},"properties":{"refreshUrl":{"'
    'default":"","type":"string"},"scopes":{"additionalProperties":{"type":"string"},"propertyNam'
    'es":{"type":"string"},"type":"object"},"tokenUrl":{"default":"","type":"string"}},"type":"ob'
    'ject"},"DeviceCodeOAuthFlow":{"additionalProperties":false,"patternProperties":{"^(device_au'
    'thorization_url)$":{"default":"","type":"string"},"^(refresh_url)$":{"default":"","type":"st'
    'ring"},"^(token_url)$":{"default":"","type":"string"}},"properties":{"deviceAuthorizationUrl'
    '":{"default":"","type":"string"},"refreshUrl":{"default":"","type":"string"},"scopes":{"addi'
    'tionalProperties":{"type":"string"},"propertyNames":{"type":"string"},"type":"object"},"toke'
    'nUrl":{"default":"","type":"string"}},"type":"object"},"HTTPAuthSecurityScheme":{"additional'
    'Properties":false,"patternProperties":{"^(bearer_format)$":{"default":"","type":"string"}},"'
    'properties":{"bearerFormat":{"default":"","type":"string"},"description":{"default":"","type'
    '":"string"},"scheme":{"default":"","type":"string"}},"type":"object"},"ImplicitOAuthFlow":{"'
    'additionalProperties":false,"patternProperties":{"^(authorization_url)$":{"default":"","type'
    '":"string"},"^(refresh_url)$":{"default":"","type":"string"}},"properties":{"authorizationUr'
    'l":{"default":"","type":"string"},"refreshUrl":{"default":"","type":"string"},"scopes":{"add'
    'itionalProperties":{"type":"string"},"propertyNames":{"type":"string"},"type":"object"}},"ty'
    'pe":"object"},"MutualTlsSecurityScheme":{"additionalProperties":false,"properties":{"descrip'
    'tion":{"default":"","type":"string"}},"type":"object"},"OAuth2SecurityScheme":{"additionalPr'
    'operties":false,"patternProperties":{"^(oauth2_metadata_url)$":{"default":"","type":"string"'
    '}},"properties":{"description":{"default":"","type":"string"},"flows":{"$ref":"#/$defs/OAuth'
    'Flows"},"oauth2MetadataUrl":{"default":"","type":"string"}},"type":"object"},"OAuthFlows":{"'
    'additionalProperties":false,"patternProperties":{"^(authorization_code)$":{"$ref":"#/$defs/A'
    'uthorizationCodeOAuthFlow"},"^(client_credentials)$":{"$ref":"#/$defs/ClientCredentialsOAuth'
    'Flow"},"^(device_code)$":{"$ref":"#/$defs/DeviceCodeOAuthFlow"}},"properties":{"authorizatio'
    'nCode":{"$ref":"#/$defs/AuthorizationCodeOAuthFlow"},"clientCredentials":{"$ref":"#/$defs/Cl'
    'ientCredentialsOAuthFlow"},"deviceCode":{"$ref":"#/$defs/DeviceCodeOAuthFlow"},"implicit":{"'
    '$ref":"#/$defs/ImplicitOAuthFlow"},"password":{"$ref":"#/$defs/PasswordOAuthFlow"}},"type":"'
    'object"},"OpenIdConnectSecurityScheme":{"additionalProperties":false,"patternProperties":{"^'
    '(open_id_connect_url)$":{"default":"","type":"string"}},"properties":{"description":{"defaul'
    't":"","type":"string"},"openIdConnectUrl":{"default":"","type":"string"}},"type":"object"},"'
    'PasswordOAuthFlow":{"additionalProperties":false,"patternProperties":{"^(refresh_url)$":{"de'
    'fault":"","type":"string"},"^(token_url)$":{"default":"","type":"string"}},"properties":{"re'
    'freshUrl":{"default":"","type":"string"},"scopes":{"additionalProperties":{"type":"string"},'
    '"propertyNames":{"type":"string"},"type":"object"},"tokenUrl":{"default":"","type":"string"}'
    '},"type":"object"},"SecurityRequirement":{"additionalProperties":false,"properties":{"scheme'
    's":{"additionalProperties":{"$ref":"#/$defs/StringList"},"propertyNames":{"type":"string"},"'
    'type":"object"}},"type":"object"},"SecurityScheme":{"additionalProperties":false,"patternPro'
    'perties":{"^(api_key_security_scheme)$":{"$ref":"#/$defs/APIKeySecurityScheme"},"^(http_auth'
    '_security_scheme)$":{"$ref":"#/$defs/HTTPAuthSecurityScheme"},"^(mtls_security_scheme)$":{"$'
    'ref":"#/$defs/MutualTlsSecurityScheme"},"^(oauth2_security_scheme)$":{"$ref":"#/$defs/OAuth2'
    'SecurityScheme"},"^(open_id_connect_security_scheme)$":{"$ref":"#/$defs/OpenIdConnectSecurit'
    'yScheme"}},"properties":{"apiKeySecurityScheme":{"$ref":"#/$defs/APIKeySecurityScheme"},"htt'
    'pAuthSecurityScheme":{"$ref":"#/$defs/HTTPAuthSecurityScheme"},"mtlsSecurityScheme":{"$ref":'
    '"#/$defs/MutualTlsSecurityScheme"},"oauth2SecurityScheme":{"$ref":"#/$defs/OAuth2SecuritySch'
    'eme"},"openIdConnectSecurityScheme":{"$ref":"#/$defs/OpenIdConnectSecurityScheme"}},"type":"'
    'object"},"StringList":{"additionalProperties":false,"properties":{"list":{"items":{"type":"s'
    'tring"},"type":"array"}},"type":"object"},"Struct":{"type":"object"}},"$ref":"#/$defs/AgentC'
    'ard"}'
)


class TestRefreshWritesOnlyChanges(unittest.TestCase):
    """The 15-minute refresh of the peer list and the role prompts: a run that changes nothing writes nothing, or it
    fills the record of settings changes ([security.config_watch]) with changes nobody made."""

    def test_a_second_run_leaves_every_file_alone(self):
        with tempfile.TemporaryDirectory() as folder:
            env = {**os.environ, "MIOS_AGENT_PIPE": "http://127.0.0.1:9", "MIOS_A2A_SELF": "http://127.0.0.1:9",
                   "MIOS_ROLE_SYSTEMS_DIR": os.path.join(folder, "roles"), "MIOS_A2A_PEERS": os.path.join(folder, "peers.json")}

            def refresh():
                for tool in ("mios-gen-role-system", "mios-a2a-discover"):
                    subprocess.run([os.path.join(_ROOT, "tools", "lib", "miosd.sh"), tool], env=env, check=True,
                                   capture_output=True, timeout=120)
                return {path: (os.stat(path).st_ino, os.stat(path).st_mtime_ns)
                        for base, _, names in os.walk(folder) for path in (os.path.join(base, n) for n in names)}

            first = refresh()
            self.assertGreater(len(first), 1)
            self.assertEqual(refresh(), first)
            peers = env["MIOS_A2A_PEERS"]
            with open(peers, "w", encoding="utf-8") as f:
                f.write("{")
            refresh()
            with open(peers, encoding="utf-8") as f:
                self.assertEqual(json.load(f), {"peers": []})


class TestA2AProjectedCard(unittest.TestCase):
    """The card the installed command prints: trust, provisioned keys, relay identity and official card schema."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.key = Ed25519PrivateKey.generate()
        self.keys = self.root / "keys"
        with open(_VENDOR_TOML, "rb") as stream:
            self.vendor = tomllib.load(stream)
        # [mcp.agents].binary names one file, so a wrapper starts the built program.
        relay = self.root / "relay"
        relay.write_text(f'#!/bin/sh\nexec "{_NATIVE}" mios-agent-relay "$@"\n', encoding="utf-8")
        relay.chmod(0o755)
        (self.root / "user.toml").write_text(
            '[ports.categories.zz-fixture.pinned]\nagent_pipe = 32123\n[meta]\nmios_version = "fixture-version"\n'
            f'[passport]\nenable = true\nkey_dir = "{self.keys}"\n[mcp.agents]\nbinary = "{relay}"\n',
            encoding="utf-8")
        self.env = {
            "PATH": os.environ["PATH"], "HOME": str(self.root), "MIOS_TOML": _VENDOR_TOML,
            "MIOS_USER_TOML": str(self.root / "user.toml"), "XDG_STATE_HOME": str(self.root / "state"),
            "MIOS_AGENT_RELAY_STATE": str(self.root / "agents"),
        }
        if "MIOS_NATIVE_BIN_DIR" in os.environ:
            self.env["MIOS_NATIVE_BIN_DIR"] = os.environ["MIOS_NATIVE_BIN_DIR"]
        registered = self._run([str(relay), "--state", self.env["MIOS_AGENT_RELAY_STATE"]], json.dumps(
            {"action": "register", "agent_id": "proof-head", "kind": "generic", "label": "Proof head",
             "token": "a" * 64, "config": self.vendor["mcp"]["agents"]}))
        self.assertEqual(registered.returncode, 0, registered.stdout + registered.stderr)

    def _run(self, command, text=None):
        return subprocess.run(command, input=text, env=self.env, capture_output=True, text=True, timeout=60)

    def _card(self, agent="proof-head"):
        return self._run([_NATIVE, "mios-agent-relay", "run", "mios-mcp-server", "--agent-cli", "--card", agent])

    def _write_public(self, key):
        (self.keys / "proof-head" / "public.key").write_bytes(key.public_key().public_bytes(
            serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo))

    def _provision(self):
        directory = self.keys / "proof-head"
        directory.mkdir(parents=True, exist_ok=True)
        private = directory / "private.key"
        private.write_bytes(self.key.private_bytes(
            serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
        private.chmod(0o600)
        (directory / "kid").write_text("fixture-kid", encoding="utf-8")
        self._write_public(self.key)

    def _signed_card(self):
        self._provision()
        done = self._card()
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def _refused(self, reason, agent="proof-head"):
        done = self._card(agent)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(done.stdout, "")
        self.assertIn(reason, done.stderr)

    def test_projected_card_official_schema_and_trusted_signature(self):
        import jsonschema
        schema_path = os.environ.get("MIOS_A2A_SCHEMA_PATH")
        if schema_path:
            with open(schema_path, encoding="utf-8") as stream:
                schema = json.load(stream)
            schema["$ref"] = "#/$defs/AgentCard"
        else:
            schema = json.loads(_A2A_AGENT_CARD_SCHEMA)
        card = self._signed_card()
        jsonschema.Draft202012Validator(schema).validate(card)
        self.assertEqual(card["name"], "Proof head")
        self.assertEqual(card["version"], "fixture-version")
        self.assertIn(":32123/a2a", card["supportedInterfaces"][0]["url"])
        self.assertNotIn("provider", card)
        self.assertNotIn("x-mios", card)
        self.assertNotIn("tools", card["capabilities"])
        self.assertIn("securityRequirements", card)
        self.assertEqual(_verify_agent_card_signature(card, public_key=self.key.public_key()), (True, "ok"))
        # Plant the old fields; strict stock schema must catch a real schema defect.
        bad = json.loads(json.dumps(card))
        for key, value in (("version", {"protocol": "1.0"}), ("security", [{"bearer": []}]),
                           ("x-mios", {"kind": "fixture"}), ("capabilities", {"tools": True})):
            bad = {**card, key: value}
            with self.subTest(key=key), self.assertRaises(jsonschema.ValidationError):
                jsonschema.Draft202012Validator(schema).validate(bad)

    def test_attacker_replaces_embedded_key_and_resigns(self):
        from mios_pipe.federation.agentcard_sign import _agent_card_signature
        attacker = Ed25519PrivateKey.generate()
        card = self._signed_card()
        card["supportedInterfaces"][0]["url"] = "http://evil.example/a2a"
        card["x-mios"] = {"publicKey": _b64u(attacker.public_key().public_bytes_raw())}
        card["signatures"] = [_agent_card_signature(card, load_priv_fn=lambda: attacker, kid_fn=lambda: "attacker")]
        self.assertEqual(_verify_agent_card_signature(card, public_key=self.key.public_key()), (False, "invalid_signature"))
        self.assertEqual(_verify_agent_card_signature(card, load_pub_fn=lambda _: None), (False, "no_public_key"))

    def test_tampered_card_rejected(self):
        card = self._signed_card()
        card["name"] = "imposter"
        self.assertEqual(_verify_agent_card_signature(card, public_key=self.key.public_key()), (False, "invalid_signature"))

    def test_card_verifies_only_under_the_registered_identity(self):
        # A verifier that resolves the trusted key by registered identity accepts it.
        card = self._signed_card()
        trusted = {"proof-head": self.key.public_key()}.get
        self.assertEqual(_verify_agent_card_signature(card, load_pub_fn=trusted, passport_agent_name="proof-head"),
                         (True, "ok"))

    def test_unknown_registration_rejected_even_if_cli_catalogued(self):
        catalogued = self.vendor["agent_cli"]["tools"][0]["name"]
        for agent in (catalogued, "catalogue-only"):
            with self.subTest(agent=agent):
                self._refused(f"Unknown agent: {agent}", agent)

    def test_missing_passport_has_no_derivable_fallback(self):
        self._refused("0600 passport")
        key_path = self.keys / "proof-head"
        key_path.mkdir(parents=True)
        (key_path / "private.key").write_bytes(b"invalid key")
        (key_path / "private.key").chmod(0o644)
        self._refused("0600 passport")
        self._provision()
        (key_path / "public.key").unlink()
        self._refused("provisioned passport public key")
        self._write_public(Ed25519PrivateKey.generate())
        self._refused("does not match")
        card = self._signed_card()
        self.assertEqual(json.loads(_b64u_decode(card["signatures"][0]["protected"]))["kid"], "fixture-kid")
        self.assertEqual(_verify_agent_card_signature(card, public_key=self.key.public_key()), (True, "ok"))


if __name__ == "__main__":
    unittest.main()
