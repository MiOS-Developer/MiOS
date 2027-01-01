#!/usr/bin/env python3
# AI-hint: Tests of agent-pipe modules that only others import: the A2A messages, calls, card, passport and revocation list, the run history, the wire models, the microphone icon and the audio stream.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation, usr/lib/mios/agent-pipe/mios_pipe/observability/run_history.py, usr/lib/mios/agent-pipe/mios_pipe/schemas/wire.py, usr/lib/mios/agent-pipe/mios_audio_stream.py
import asyncio
import json
import os
import struct
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from pydantic import ValidationError  # noqa: E402

import mios_audio_stream as audio  # noqa: E402
from mios_pipe.federation import a2a, a2a_crl, a2a_msg, a2a_rpc, agentcard, passport  # noqa: E402
from mios_pipe.observability import run_history  # noqa: E402
from mios_pipe.routing import portal_glyphs_generated  # noqa: E402
from mios_pipe.schemas import wire  # noqa: E402


class Revocations(unittest.TestCase):
    def test_a_revoked_key_stays_revoked_when_the_file_breaks(self):
        with tempfile.TemporaryDirectory() as tmp:
            path, cache = os.path.join(tmp, "crl.json"), {"crl": None, "mtime": None}
            self.assertFalse(a2a_crl.caller_key_revoked(path, cache, "token"))
            ids = a2a_crl.revoke_ids_from_body({"token": "token", "kid": " k1 ", "id": "k1"})
            self.assertEqual(ids, [a2a_crl.crl_fingerprint("token"), "k1"])
            self.assertEqual(a2a_crl.crl_persist_revoke(path, cache, ids), 2)
            self.assertEqual(a2a_crl.crl_persist_revoke(path, cache, ids), 0)
            with open(path, "w") as out:
                out.write("{")
            os.utime(path, (1, 1))
            with self.assertLogs("mios-agent-pipe", "ERROR"):
                self.assertTrue(a2a_crl.caller_key_revoked(path, cache, "token"))
            self.assertTrue(a2a_crl.caller_key_revoked(path, cache, None, {"kid": "k1"}))
            self.assertFalse(a2a_crl.caller_key_revoked(path, cache, "other"))


class Messages(unittest.TestCase):
    def test_a_task_keeps_its_context_and_message(self):
        task = a2a_msg._a2a_make_task("c1", {"role": "user", "parts": [{"text": "hi"}]})
        sent = task["history"][0]
        self.assertEqual((task["contextId"], sent["contextId"], sent["taskId"]), ("c1", "c1", task["id"]))
        self.assertEqual((sent["role"], task["status"]["state"]), ("ROLE_USER", "TASK_STATE_SUBMITTED"))
        self.assertEqual(a2a_msg._a2a_text_from_message(sent), "hi")

    def test_bad_calls_get_an_error_with_its_reason(self):
        call = lambda method, **params: asyncio.run(a2a_rpc.jsonrpc_dispatch(
            {"id": 7, "method": method, "params": params}))["error"]
        for method, params, said in (("message/send", {"message": "x"}, "must be an object"),
                                     ("message/send", {"message": {"parts": []}}, "no text Parts"),
                                     ("tasks/get", {}, "missing task id")):
            with self.subTest(said):
                error = call(method, **params)
                self.assertEqual(error["code"], -32602)
                self.assertIn(said, error["message"])
                self.assertTrue(error["data"][0]["reason"])

    def test_an_unsigned_message_is_refused_only_when_a_signature_is_required(self):
        absent = mock.patch.object(a2a, "_a2a_verify_principal", return_value=(None, "", {}))
        mode = lambda need: mock.patch.multiple(a2a, _A2A_PRINCIPAL_MODE="require" if need else "off",
                                                _A2A_PRINCIPAL_REQUIRE=need)
        with absent, mode(True):
            self.assertEqual(a2a_rpc.principal_refusal({}), "signed principal required: absent")
        with absent, mode(False):
            self.assertEqual(a2a_rpc.principal_refusal({}), "")


class Identity(unittest.TestCase):
    def test_the_card_names_every_agent(self):
        card = agentcard.build_agent_card(
            base="http://h", protocol_version="1.0", name="n", description="d", version="1", provider_url="http://p",
            registry={"a": {"role": "coder", "default": True}}, agent_lane=lambda _: "light",
            agent_skill_tags=lambda _: ["t"], verb_catalog_size=3, security_schemes={"k": {}}, require_auth=True)
        self.assertEqual(card["skills"][0]["description"],
                         "coder agent on the light inference lane; primary/default orchestrator")
        self.assertEqual(card["security"], [{"k": []}])
        with self.assertRaises(ValidationError):
            agentcard.AgentProvider(organization="MiOS", url="u", extra=1)

    def test_a_passport_without_a_key_says_so(self):
        rows = {"agent_passport": {"domain": "d.example", "scope": ["a", " ", 3], "validity_days": 1}}
        with mock.patch.object(passport, "_toml_section", rows.get), \
                mock.patch.object(passport, "env_str", lambda *_: ""):
            made = passport.build_agent_passport(lambda doc: json.dumps(doc).encode())
        self.assertEqual((made["issuer"]["domain"], made["authority"]["scope"]), ("d.example", ["a"]))
        self.assertEqual(made["signature"]["value"], "")
        self.assertIn("UNSIGNED", made["x-mios-unsigned"])


class History(unittest.TestCase):
    def test_events_continue_after_the_last_saved_one(self):
        rows = [dict(run_id="r", run_seq=2, payload='{"event": "b"}'), dict(run_id="r", run_seq=1, payload="{")]
        saved = []

        async def read(*_, **__):
            return rows

        async def persist(fields):
            saved.append(fields)
            return len(saved) == 1

        async def steps():
            history = run_history.RunHistory("r", read=read, persist=persist, resume=True)
            self.assertEqual([event.sequence for event in await history.load()], [1, 2])
            self.assertEqual((await history.append("node.done")).sequence, 3)
            with self.assertLogs("mios-agent-pipe", "WARNING"):
                self.assertIsNone(await history.append("node.done"))
            with self.assertRaises(ValueError):
                await history.append("No Spaces")

        asyncio.run(steps())
        self.assertEqual(saved[0]["payload"], {"run_id": "r", "run_seq": 3, "event": "node.done"})
        self.assertRaises(ValueError, run_history.RunHistory, "a b")


class Wire(unittest.TestCase):
    def test_unknown_fields_pass_and_needed_ones_are_needed(self):
        asked = wire.ChatCompletionRequest(messages=[{"role": "user", "content": "x"}], seed=4)
        self.assertEqual(asked.model_dump()["seed"], 4)
        self.assertFalse(asked.stream)
        self.assertRaises(ValidationError, wire.LoraLoadRequest, lora_name="a")
        self.assertTrue(portal_glyphs_generated.MIC_ACTIVE_GLYPH.startswith("<svg "))


class Audio(unittest.TestCase):
    def test_the_newest_audio_is_kept(self):
        ring = audio.AudioRingBuffer(0)
        first, rest = b"a" * 100, b"b" * ring.capacity
        ring.write(first)
        ring.write(rest)
        self.assertEqual((ring.overflow_bytes, ring.peek(3), ring.read(ring.capacity)), (100, b"bbb", rest))
        self.assertEqual((ring.available(), ring.read(1)), (0, b""))

    def test_speech_ends_after_the_pause(self):
        loud = struct.pack("<h", 20000) * audio.SAMPLES_PER_FRAME
        quiet = bytes(audio.BYTES_PER_FRAME)
        voice = audio.VADDetector(hangover_frames=1)
        said = [voice.evaluate_frame(frame)[2] for frame in (quiet, loud, loud, quiet, quiet, quiet)]
        self.assertEqual(said, ["silence", "speech_start", "speech_continue", "speech_continue", "speech_end", "silence"])


if __name__ == "__main__":
    unittest.main()
