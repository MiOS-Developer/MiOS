# AI-hint: Tests of mesh_answer: the strongest engine of the mesh speaks and checks, all lanes make the parts at the same time, the next lane goes on when one fails.
# AI-related: mios_pipe/routing/mesh_answer.py, mios_pipe/routing/fanout.py
"""Runs the real stream code against HTTPX transports in this process. No network, no database."""
import asyncio
import contextvars
import functools
import json
import pathlib
import re
import subprocess
import tempfile
import time
import tomllib
import unittest
from unittest import mock

import httpx

from mios_pipe.routing import fanout, lanes_resolver as lanes, mesh_answer

CARD, OTHER, FLOOR = "http://card.invalid/v1", "http://other.invalid/v1", "http://floor.invalid/v1"


def words(*texts, finish="stop"):
    """One engine's stream. An exception among the texts ends it there."""
    class Body(httpx.AsyncByteStream):
        async def __aiter__(self):
            for text in texts:
                if isinstance(text, Exception):
                    raise text
                yield ("data: " + json.dumps({"model": "m", "choices": [
                    {"index": 0, "delta": {"content": text}, "finish_reason": None}]}) + "\n\n").encode()
            yield ("data: " + json.dumps({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
                                          "usage": {"completion_tokens": len(texts)}}) + "\n\ndata: [DONE]\n\n").encode()
    return httpx.Response(200, stream=Body())


class MeshAnswerTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.requests, self.replies = [], {}
        order = [(CARD, "big"), (OTHER, "big"), (FLOOR, "small")]

        async def first(*_args, **_kwargs):
            return order[0]

        async def after(tried):
            return next((lane for lane in order if lane not in tried), None)

        for patch in (
                mock.patch.multiple(lanes, _pick_inference_backend=first, _pick_tool_backend_alternative=after,
                                    _inference_headers=lambda url: {}, _is_remote_endpoint=lambda url: url != FLOOR,
                                    is_cpu_node_endpoint=lambda url: url == FLOOR, _own_lanes=self.own),
                mock.patch.dict(fanout._TC, {"enabled": False})):
            patch.start()
            self.addCleanup(patch.stop)

    async def own(self):
        return []  # these tests are about the lanes themselves

    async def ask(self, stream=False):
        def respond(request):
            body = json.loads(request.content)
            self.requests.append((request.url.host, body))
            reply = self.replies[request.url.host.split(".")[0]]
            if isinstance(reply, Exception):
                raise reply
            return reply
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            response = await mesh_answer.respond(
                {"messages": [{"role": "user", "content": "q"}], "stream": stream}, client, chat_id="c", model="MiOS AI")
            if stream:
                return b"".join([chunk async for chunk in response.body_iterator]).decode()
            return response.status_code, json.loads(response.body)

    async def test_the_first_lane_answers(self):
        self.replies = {"card": words("Hel", "lo")}
        status, body = await self.ask()
        self.assertEqual((200, "Hello", "stop", {"completion_tokens": 2}), (
            status, body["choices"][0]["message"]["content"], body["choices"][0]["finish_reason"], body["usage"]))
        self.assertEqual(["card.invalid"], [host for host, _ in self.requests])

    async def test_a_machine_that_is_off_shows_only_in_the_speed(self):
        self.replies = {"card": httpx.ConnectTimeout("off"), "other": httpx.ConnectError("off"), "floor": words("Hello")}
        wire = await self.ask(stream=True)
        self.assertIn("Hello", wire)
        self.assertNotIn('"error"', wire)
        self.assertTrue(wire.endswith("data: [DONE]\n\n"))
        self.assertEqual(180, self.requests[-1][1]["max_tokens"], "a processor gets a limit")

    async def test_the_next_lane_goes_on_after_the_last_word(self):
        self.replies = {"card": words("The sea ", httpx.ReadError("gone")), "other": words("is blue.")}
        _, body = await self.ask()
        self.assertEqual("The sea is blue.", body["choices"][0]["message"]["content"])
        self.assertEqual({"role": "assistant", "content": "The sea "}, self.requests[1][1]["messages"][-1])

    async def test_a_machine_of_the_shared_engine_goes_silent(self):
        """llama.cpp waits for a worker whose network is gone, and its port still listens."""
        class Stuck(httpx.AsyncByteStream):
            async def __aiter__(self):
                yield b'data: {"choices": [{"index": 0, "delta": {"content": "The sea "}, "finish_reason": null}]}\n\n'
                await asyncio.sleep(60)
        self.replies = {"card": httpx.Response(200, stream=Stuck()), "other": words("is blue.")}
        probe = {"ok": True, "ts": 0.0}
        drain = functools.partial(mesh_answer.drain_stream_task, keepalive_s=0.1)
        with mock.patch.object(lanes, "_mesh_url", lambda: CARD), mock.patch.object(lanes, "_mesh_probe", probe), \
                mock.patch.object(mesh_answer, "drain_stream_task", drain):
            _, body = await asyncio.wait_for(self.ask(), 30)
            self.assertEqual("The sea is blue.", body["choices"][0]["message"]["content"])
            self.assertFalse(probe["ok"])
            self.assertGreater(probe["ts"], time.monotonic(), "the next question does not wait for it again")

    async def test_an_answer_at_its_length_limit_is_an_answer(self):
        self.replies = {"card": words("cut", finish="length")}
        _, body = await self.ask()
        self.assertEqual("length", body["choices"][0]["finish_reason"])
        self.assertEqual(1, len(self.requests))

    async def test_no_lane_at_all_is_an_error_not_an_empty_answer(self):
        self.replies = dict.fromkeys(("card", "other", "floor"), httpx.ConnectError("off"))
        status, body = await self.ask()
        self.assertEqual((502, "inference_unavailable"), (status, body["error"]["code"]))
        self.replies = dict.fromkeys(("card", "other", "floor"), httpx.ConnectError("off"))
        self.assertIn('"inference_unavailable"', await self.ask(stream=True))

    async def test_only_a_gap_is_added(self):
        for found, expected in (({"gap": False, "addition": "The answer is right."}, ""),
                                ({"gap": True, "addition": " Canberra. "}, "Canberra.")):
            client = httpx.AsyncClient(transport=httpx.MockTransport(lambda request: httpx.Response(
                200, json={"choices": [{"message": {"content": json.dumps(found)}}]})))
            async with client:
                self.assertEqual(expected, await mesh_answer.addition(
                    [{"role": "user", "content": "capital?"}], "Sydney.", ["Canberra"], client))


class OneVoiceTests(unittest.IsolatedAsyncioTestCase):
    """The strongest engine of the mesh speaks and checks; every lane of every machine works for it at the same time.
    Here that is the graphics card of another machine; this machine (own) and a third one (far) have processors."""
    OWN, GPU, FAR, MESH = "http://own.invalid/v1", "http://gpu.invalid/v1", "http://far.invalid/v1", "http://mesh.invalid/v1"

    def setUp(self):
        self.asked, self.parts, self.at_once, self.most, self.gone = [], None, 0, 0, set()
        self.processors = {self.OWN, self.FAR}
        self.calls, self.judged, self.doubted, self.serving = {}, [], set(), None
        self.strongest = (self.GPU, "gpu")
        registry = {f"node:{name}": {"lane": lane, "endpoint": url, "model": name, "blade": name}
                    for name, lane, url in (("gpu", "gpu", self.GPU), ("far", "cpu", self.FAR), ("own", "cpu", self.OWN))}
        self.registry = registry

        async def live():
            return set(self.registry)

        async def own():
            return [(self.OWN, "own")]

        async def none(_tried):
            return None

        async def strongest(*_args, **_kwargs):
            return self.strongest

        async def mesh():
            return self.serving

        def settings(name):
            return {"distributed": {"give_way_lanes": ["cpu"]}} if name == "llamacpp" else {}
        for patch in (
                mock.patch.multiple(fanout, _AGENT_REGISTRY=registry, COUNCIL_MAX_DEFAULT=8),
                mock.patch.dict(fanout._TC, {"enabled": True, "live": live, "binding": None, "beside": False}),
                mock.patch.multiple(lanes, _own_lanes=own, _pick_tool_backend_alternative=none,
                                    _pick_inference_backend=strongest, _mesh_engine=mesh, _mesh_url=lambda: self.MESH,
                                    _toml_section=settings, _inference_headers=lambda url: {}, _get_client=object,
                                    _is_remote_endpoint=lambda url: url != self.OWN,
                                    is_cpu_node_endpoint=lambda url: url in self.processors)):
            patch.start()
            self.addCleanup(patch.stop)

    async def respond(self, request):
        body, host = json.loads(request.content), request.url.host.split(".")[0]
        self.asked.append((host, body["messages"]))
        if host in self.gone:
            raise httpx.ConnectError("off")
        if "agreed" in json.dumps(body.get("response_format")):
            data = json.loads(body["messages"][-1]["content"])
            self.judged.append((host, data))
            picked = [next((int(n) for n, text in section["versions"].items()
                            if not any(f"<{doubted}:" in text for doubted in self.doubted)), -1)
                      for section in data["sections"]]
            return httpx.Response(200, json={"choices": [{"message": {"content": json.dumps({"versions": picked})}}]})
        calls = [("web", "{}")] if host in self.calls else []
        if self.parts is not None:
            calls.append(("write_sections", json.dumps({"sections": self.parts})))
        calls = [{"id": str(i), "type": "function", "function": {"name": name, "arguments": text}}
                 for i, (name, text) in enumerate(calls) if name in str(body.get("tools"))]
        if calls:
            return httpx.Response(200, json={"choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": None, "tool_calls": calls}}]})
        self.at_once += 1
        self.most = max(self.most, self.at_once)
        await asyncio.sleep(0.05)
        self.at_once -= 1
        last = str(body["messages"][-1]["content"])
        section = re.search(r"Write only section (\d+)", last)
        if section:  # the name of its section in the outline
            last = re.search(rf"^{section[1]}\. (.*)$", last, re.M)[1]
        return words(f"<{host}:{last}>")

    async def answer(self, question="q", stream=False, **payload):
        self.asked.clear()
        async with httpx.AsyncClient(transport=httpx.MockTransport(self.respond)) as client:
            reply = await mesh_answer.respond(
                {"messages": [{"role": "user", "content": question}], "stream": stream, **payload}, client,
                chat_id="c", model="MiOS AI")
            if stream:
                return b"".join([chunk async for chunk in reply.body_iterator]).decode()
            return json.loads(reply.body)["choices"][0]["message"]["content"]

    def writers(self):
        return {host for host, messages in self.asked if "Write only section" in str(messages)}

    async def test_the_strongest_engine_of_the_mesh_speaks(self):
        """Owner, 5 December: the voice is the mesh's engine, never a lone small processor, also not this machine's."""
        self.assertEqual("<gpu:q>", await self.answer())
        self.assertEqual(["gpu"], [host for host, _ in self.asked], "nobody says it again in other words")
        self.processors = {self.FAR}  # this machine has a graphics card, but a smaller one
        self.assertEqual("<gpu:q>", await self.answer())
        self.strongest = (self.MESH, "mios-distributed")  # the engine that computes on all machines, while it serves
        self.assertEqual("<mesh:q>", await self.answer())

    async def test_all_machines_write_the_parts_at_the_same_time(self):
        self.parts = ["one", "two"]
        said = await self.answer()
        self.assertRegex(said, r"^<\w+:one>\n\n<\w+:two>$", "in the order of the plan")
        self.assertEqual({"gpu", "far", "own"}, self.writers(), "every compute device of every machine")
        self.assertGreaterEqual(self.most, 2)

    async def test_the_processor_lanes_give_way_while_the_rpc_engine_serves(self):
        self.registry = {**self.registry,
                         "node:mesh": {"lane": "cpu", "endpoint": self.MESH, "model": "mesh", "blade": "own"},
                         "node:big": {"lane": "gpu", "endpoint": "http://big.invalid/v1", "model": "big", "blade": "big"}}
        with mock.patch.object(fanout, "_AGENT_REGISTRY", self.registry):
            self.parts = ["one", "two"]
            await self.answer()
            self.assertEqual({"gpu", "big", "far", "own", "mesh"}, self.writers())
            self.strongest = self.serving = (self.MESH, "mesh")
            self.parts = ["one", "two"]
            await self.answer()
            self.assertEqual({"gpu", "big", "mesh"}, self.writers(), "the processors leave their cores and memory to it")
            self.assertEqual({"gpu", "big", "mesh"}, {host for host, _ in self.asked})

    async def test_a_section_that_disagrees_with_the_others_is_left_out(self):
        """The strongest engine checks the sections against each other before they go out."""
        self.parts, self.doubted = ["one", "two", "three"], {"far"}
        said = await self.answer()
        self.assertEqual("gpu", self.judged[0][0])
        self.assertEqual(["one", "two", "three"], [section["heading"] for section in self.judged[0][1]["sections"]])
        self.assertNotIn("<far:", said, "what it alone wrote is left out")
        self.assertRegex(said, r"^<\w+:one>\n\n<\w+:two>\n\n<\w+:three>$", "and written once more by the others")

    async def test_the_strongest_engine_checks_even_when_it_is_a_processor(self):
        """Owner, 5 December: check first. Without a card or the RPC engine, the strongest processor checks."""
        self.strongest = (self.OWN, "own")
        self.parts, self.doubted = ["one", "two"], {"far"}
        self.assertNotIn("<far:", await self.answer())
        self.assertEqual("own", self.judged[0][0])

    async def test_the_person_sees_how_far_a_checked_answer_is(self):
        self.parts = ["one", "two"]
        wire = await self.answer(stream=True)
        first_word = next(wire.index(line) for line in wire.splitlines() if line.startswith("data: {")
                          and ":one>" in str(json.loads(line[6:])["choices"][0]["delta"].get("content")))
        self.assertLess(wire.index("0 of 2 sections are written"), first_word, "at once")
        self.assertLess(wire.index("2 of 2 sections are written"), first_word, "all are written before the first goes out")
        self.assertLess(wire.index("Checking that the sections agree"), first_word, "and checked")
        self.assertNotIn("sections are written", await self.answer(), "a status, never a word of the answer")

    async def test_every_section_that_is_written_reaches_the_person(self):
        """Without a check, the sections go out as they are done; the last one done ends the work of the others."""
        with mock.patch.object(mesh_answer, "CHECKED", False):
            for _ in range(5):
                self.parts = ["one", "two", "three"]
                self.assertRegex(await self.answer(), r"^<\w+:one>\n\n<\w+:two>\n\n<\w+:three>$")
        self.assertEqual([], self.judged)

    async def test_a_conversation_that_may_use_no_tool_is_split_too(self):
        """The chat path allows no tool of the caller (tool_choice "none"); the sections run nothing."""
        self.parts = ["one", "two"]
        self.assertIn(":one>", await self.answer(tool_choice="none"))
        self.assertEqual({"gpu", "far", "own"}, self.writers(), "the engine that speaks, too, while it has nothing to say")

    async def test_a_machine_that_leaves_costs_only_time(self):
        self.parts, self.gone = ["one", "two"], {"far"}
        said = await self.answer()
        self.assertRegex(said, r"^<\w+:one>\n\n<\w+:two>$")
        self.assertNotIn("<far:", said)
        self.gone = {"far", "gpu"}
        self.assertTrue((await self.answer()).startswith("<own:"), "this machine goes on when the strongest is gone")

    async def reply(self, first=None, **payload):
        """The last value of `words`: the whole reply, as the tool loop reads it."""
        self.asked.clear()
        async with httpx.AsyncClient(transport=httpx.MockTransport(self.respond)) as client:
            values = [value async for value in mesh_answer.words(
                {"messages": [{"role": "user", "content": "q"}], **payload}, client, chat_id="c",
                first=first or (self.GPU, "gpu")) if value and value["kind"] != "progress"]
        text = "".join(value["text"] for value in values if value["kind"] == "content")
        return text, values[-1]["choices"][0], values[-1]["lane"]

    async def test_a_weaker_engines_result_is_said_by_the_strongest_unless_that_is_a_processor(self):
        """A small model on a processor changed the facts of short results (own_words_on_processor)."""
        text, _choice, _lane = await self.reply(first=(self.FAR, "far"))
        self.assertTrue(text.startswith("<gpu:"), text)
        self.assertIn("<far:q>", str(self.asked[-1]), "what the weaker one found is in the answer")
        self.strongest = (self.OWN, "own")
        text, _choice, _lane = await self.reply(first=(self.FAR, "far"))
        self.assertEqual("<far:q>", text, "a processor passes it on as it was made")
        with mock.patch.object(mesh_answer, "PROCESSOR_VOICE", True):
            text, _choice, _lane = await self.reply(first=(self.FAR, "far"))
            self.assertTrue(text.startswith("<own:"), text)

    async def test_nobody_waits_for_a_busy_engine_when_the_result_is_ready(self):
        with mock.patch.object(mesh_answer, "VOICE_S", 0.01):
            slow = self.respond

            async def respond(request):
                if request.url.host.startswith("gpu"):
                    await asyncio.sleep(0.3)
                return await slow(request)
            self.respond = respond
            text, _choice, _lane = await self.reply(first=(self.FAR, "far"))
            self.assertEqual("<far:q>", text)

    async def test_the_result_of_a_weaker_engine_is_said_by_the_strongest(self):
        async with httpx.AsyncClient(transport=httpx.MockTransport(self.respond)) as client:
            with mock.patch.object(lanes, "_pick_tool_backend", mock.AsyncMock(return_value=(self.FAR, "far"))):
                self.assertTrue((await mesh_answer.retell("q", "It is open.", client)).startswith("<gpu:"))
            with mock.patch.object(lanes, "_pick_tool_backend", mock.AsyncMock(return_value=(self.GPU, "gpu"))):
                self.assertIsNone(await mesh_answer.retell("q", "It is open.", client), "it said it itself")

    async def test_a_section_that_is_still_being_written_is_not_left_out(self):
        self.parts = ["one", "two"]
        slow = self.respond

        async def respond(request):
            if b"Write only section 1" in request.content:
                await asyncio.sleep(0.3)  # longer than the silence below, but its words come
            return await slow(request)
        self.respond = respond
        with mock.patch.object(mesh_answer, "PART_S", 0.2):
            self.assertIn(":one>", await self.answer())

    async def test_one_other_machine_alone_does_not_split_an_answer(self):
        self.parts = ["one", "two"]
        with mock.patch.object(fanout, "_AGENT_REGISTRY", {key: value for key, value in fanout._AGENT_REGISTRY.items()
                                                          if key != "node:far"}):
            self.assertEqual("<gpu:q>", await self.answer())

    async def test_sections_that_cannot_be_read_still_give_an_answer(self):
        self.parts = []
        self.assertTrue((await self.answer()).startswith("<gpu:"))

    async def test_the_answer_begins_with_tools_at_hand(self):
        tools = [{"type": "function", "function": {"name": "web", "parameters": {"type": "object"}}}]
        self.calls, self.parts = {"gpu": 1}, ["one", "two"]
        text, choice, _lane = await self.reply(tools=tools)
        self.assertEqual(("", ["web"]), (text, [c["function"]["name"] for c in choice["message"]["tool_calls"]]),
                         "the tool loop gets its tools, never the sections")
        self.calls, self.parts = {}, None
        text, choice, _lane = await self.reply(tools=tools)
        self.assertEqual("<gpu:q>", text)

    async def test_the_strongest_engines_own_text_passes_as_it_is(self):
        async def frames(*texts):
            for text in texts:
                yield mesh_answer._sse_chunk(text, chat_id="c", model="m")
            yield mesh_answer._sse_chunk("", chat_id="c", model="m", finish_reason="stop")

        async def said(*texts):
            async with httpx.AsyncClient(transport=httpx.MockTransport(self.respond)) as client:
                return b"".join([chunk async for chunk in mesh_answer.in_own_voice(
                    frames(*texts), [{"role": "user", "content": "q"}], client, chat_id="c", model="m")]).decode()
        short = await said("It is ", "Canberra.")
        self.assertNotIn("<own:", short)
        self.assertIn("Canberra.", short)
        self.assertEqual([], self.asked)
        self.assertIn("```x```", await said("Here: ", "```x```"), "code goes out as it was written")


class PolishVoiceTests(unittest.IsolatedAsyncioTestCase):
    """This machine's processor says a short result, but never without the evidence it must be checked against."""
    OWN, GPU = "http://own.invalid/v1", "http://gpu.invalid/v1"

    async def polish(self, check: str):
        from mios_pipe.lifecycle import verity
        asked, client = [], httpx.AsyncClient

        def respond(request):
            asked.append((request.url.host.split(".")[0], json.loads(request.content)["messages"]))
            return httpx.Response(200, json={"choices": [{"message": {"content": "Polished."}}]})

        async def nothing(*_args, **_kwargs):
            return []

        async def found(*_args, **_kwargs):
            return check

        async def strongest(*_args, **_kwargs):
            return self.GPU, "gpu"

        async def own(*_args):
            return self.OWN, "own"
        with mock.patch.multiple(verity, _recent_tool_history=nothing, _recent_satisfaction_verdicts=nothing,
                                 _verity_factcheck=found, _pick_inference_backend=strongest, POLISH_ENABLED=True,
                                 _format_tool_history=lambda _rows: "", _format_satisfaction_block=lambda _rows: "",
                                 _proposal_var=contextvars.ContextVar("proposal", default=None),
                                 _store_knowledge=lambda **_kw: None, _write_skill_md_fire=lambda *_a, **_kw: None,
                                 _polish_post=lambda url, model, messages, limit: (
                                     f"{url}/v1/chat/completions", {"model": model, "messages": messages})), \
                mock.patch.object(mesh_answer, "own_voice", own), mock.patch.object(mesh_answer, "PROCESSOR_VOICE", True), \
                mock.patch.object(lanes, "is_cpu_node_endpoint", lambda url: url == self.OWN), \
                mock.patch.object(httpx, "AsyncClient", lambda **kw: client(transport=httpx.MockTransport(respond))):
            self.assertEqual("Polished.", await verity._polish_response(
                "It is 18 degrees in Oslo, and the newest version is 5.3." * 4, {"intended_outcome": "the weather"},
                original_user_text="weather in Oslo?"))
        return asked[-1]

    async def test_a_short_result_is_said_here(self):
        host, messages = await self.polish("")
        self.assertEqual("own", host)

    async def test_the_evidence_is_never_left_out(self):
        host, messages = await self.polish("LIVE FACT-CHECK: the newest version is 5.2")
        self.assertIn("the newest version is 5.2", json.dumps(messages), "the check that was run is read")
        self.assertEqual("gpu", host, "by an engine that can read it in time")


class CouncilLaneTests(unittest.IsolatedAsyncioTestCase):
    NODES = {"node:card": ("gpu", "http://peer.invalid:1/v1", "one"), "node:beside": ("cpu", "http://peer.invalid:2/v1", "one"),
             "node:here": ("cpu", "http://localhost:3/v1", "two")}

    async def lanes(self, answering, beside, serving=None):
        registry = {name: {"lane": lane, "endpoint": url, "model": "m", "blade": blade}
                    for name, (lane, url, blade) in self.NODES.items()}

        async def live():
            return set(registry)

        async def backend():
            return answering, "m"

        async def mesh():
            return serving
        with mock.patch.multiple(fanout, _AGENT_REGISTRY=registry, COUNCIL_MAX_DEFAULT=8), \
                mock.patch.multiple(lanes, _mesh_engine=mesh, _toml_section=lambda name: {
                    "distributed": {"give_way_lanes": ["cpu"]}} if name == "llamacpp" else {}), \
                mock.patch.object(lanes, "_is_remote_endpoint", lambda url: "localhost" not in url), \
                mock.patch.dict(fanout._TC, {"enabled": True, "live": live, "tool_backend": backend, "binding": None,
                                             "beside": beside}):
            return {name for name, _cfg in await fanout.council_lanes()}

    async def test_every_other_lane_thinks_along(self):
        self.assertEqual({"node:beside", "node:here"}, await self.lanes("http://peer.invalid:1/v1", True))

    async def test_the_machine_that_answers_is_left_alone(self):
        self.assertEqual({"node:here"}, await self.lanes("http://peer.invalid:1/v1", False))
        self.assertEqual({"node:card", "node:beside"}, await self.lanes("http://localhost:3/v1", False))

    async def test_the_processors_give_way_while_the_rpc_engine_serves(self):
        serving = ("http://127.0.0.1:4/v1", "mios-distributed")
        self.assertEqual({"node:card"}, await self.lanes("http://localhost:3/v1", True, serving))


class GiveWayUnitTests(unittest.TestCase):
    """Owner, 5 December: the processor lanes give way while the RPC engine runs (it needs their 9 GB)."""

    def test_the_rpc_engine_and_every_worker_stop_the_processor_lane_and_start_it_again(self):
        usr = pathlib.Path(__file__).resolve().parents[3]
        settings = tomllib.loads((usr / "share/mios/mios.toml").read_text(encoding="utf-8"))
        self.assertEqual(["cpu"], settings["llamacpp"]["distributed"]["give_way_lanes"])
        for unit in ("mios-llm-distributed.service", "llama-rpc-server.service"):
            with self.subTest(unit=unit):
                lines = (usr / "lib/systemd/system" / unit).read_text(encoding="utf-8").splitlines()
                starts = [line for line in lines if line.startswith("ExecStartPre=")]
                self.assertIn("exec systemctl stop mios-cpu-node.service", starts[0], "before the engine takes the memory")
                self.assertTrue(starts[0].startswith("ExecStartPre=-+"), "as root, and a failure does not stop the engine")
                self.assertEqual(1, sum(line.startswith("ExecStopPost=-+") for line in lines))

    def test_the_processor_lane_comes_back_only_when_it_ran_and_the_last_rpc_unit_stops_for_good(self):
        usr = pathlib.Path(__file__).resolve().parents[3]
        lines = (usr / "lib/systemd/system/llama-rpc-server.service").read_text(encoding="utf-8").splitlines()

        def command(prefix):
            line = next(line for line in lines if line.startswith(prefix + "-+/bin/sh -c '"))
            return line[len(prefix + "-+/bin/sh -c '"):-1].replace("$$", "$")

        with tempfile.TemporaryDirectory() as folder:
            root = pathlib.Path(folder)
            (root / "bin").mkdir()
            stub = root / "bin/systemctl"
            stub.write_text(
                "#!/bin/sh\ncase \"$1\" in\n"
                " is-active) if [ \"$2\" = -q ]; then shift 2; for u; do grep -qx \"$u\" \"$GW/active\" && exit 0; done;"
                " exit 3; fi; grep -qx \"$2\" \"$GW/active\" && echo active || echo inactive;;\n"
                " list-jobs) cat \"$GW/jobs\";;\n"
                " *) echo \"$*\" >> \"$GW/calls\";;\nesac\n", encoding="utf-8")
            stub.chmod(0o755)
            give, back = (command(prefix).replace("/run/mios", str(root / "run")) for prefix in ("ExecStartPre=", "ExecStopPost="))

            def run(active, jobs="", result="success", stamp=False):
                for name, text in (("active", "\n".join(active) + "\n"), ("jobs", jobs), ("calls", "")):
                    (root / name).write_text(text, encoding="utf-8")
                (root / "run").mkdir(exist_ok=True)
                (root / "run/cpu-node-gave-way").unlink(missing_ok=True)
                if stamp:
                    (root / "run/cpu-node-gave-way").touch()
                env = {"PATH": f"{root / 'bin'}:/usr/bin:/bin", "GW": folder, "SERVICE_RESULT": result}
                calls = []
                for script in (give, back):
                    subprocess.run(["/bin/sh", "-c", script], env=env, check=False)
                    calls.append((root / "calls").read_text(encoding="utf-8").strip())
                    (root / "calls").write_text("", encoding="utf-8")
                return calls

            lane, start = "mios-cpu-node.service", "start --no-block mios-cpu-node.service"
            self.assertEqual([f"stop {lane}", start], run([lane]))
            self.assertEqual(["", ""], run([]), "a lane that was stopped before stays stopped")
            self.assertEqual([f"stop {lane}", start], run([], jobs=f"1 {lane} start waiting"), "starting at boot")
            self.assertEqual(["", ""], run([], result="exit-code", stamp=True), "no start and stop between restarts")
            self.assertEqual([f"stop {lane}", ""], run([lane, "mios-llm-distributed.service"]),
                             "the engine of this machine still serves")


class HeavyLaneTests(unittest.TestCase):
    def test_every_engine_logs_its_gpu_layers_and_serves_its_signed_proof(self):
        usr = pathlib.Path(__file__).resolve().parents[3]
        settings = tomllib.loads((usr / "share/mios/mios.toml").read_text(encoding="utf-8"))
        folder = settings["llamacpp"]["heavy_proof_dir"]
        self.assertGreaterEqual(settings["llamacpp"]["heavy_log_verbosity"], 4)
        self.assertIn(f"d {folder} 0755 root root -", (usr / "lib/tmpfiles.d/50-mios.conf").read_text(encoding="utf-8"))
        for engine in ("llamacpp", "llamacpp-vulkan", "auto"):
            unit = settings["containers"]["mios-llm-heavy"]["engine"][engine]["Container"]
            self.assertIn("--path /proof --log-verbosity ${MIOS_LLAMACPP_HEAVY_LOG_VERBOSITY}", unit["Exec"])
            self.assertIn("${MIOS_LLAMACPP_HEAVY_PROOF_DIR}:/proof:ro,z", unit["Volume"])


if __name__ == "__main__":
    unittest.main()
