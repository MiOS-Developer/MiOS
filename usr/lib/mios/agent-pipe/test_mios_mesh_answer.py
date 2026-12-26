# AI-hint: Tests of mesh_answer: the fastest lane answers at once, the next one goes on when it fails, the others add what is missing.
# AI-related: mios_pipe/routing/mesh_answer.py, mios_pipe/routing/fanout.py
"""Runs the real stream code against HTTPX transports in this process. No network, no database."""
import asyncio
import functools
import json
import pathlib
import tomllib
import unittest
from unittest import mock

import httpx

from mios_pipe.routing import fanout, lanes_resolver as lanes, mesh_answer, sse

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
                                    is_cpu_node_endpoint=lambda url: url == FLOOR),
                mock.patch.dict(fanout._TC, {"enabled": False})):
            patch.start()
            self.addCleanup(patch.stop)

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

    async def test_a_lane_that_never_says_a_word_gives_way(self):
        class Silent(httpx.AsyncByteStream):      # took the question; its model never loads
            async def __aiter__(self):
                await asyncio.sleep(3600)
                yield b""
        self.replies = {"card": httpx.Response(200, stream=Silent()), "other": words("Hello")}
        quick = functools.partial(sse.drain_stream_task, keepalive_s=0.05)
        with mock.patch.object(mesh_answer, "FIRST_WORD_S", 0.2, create=True), mock.patch.object(mesh_answer, "drain_stream_task", quick):
            _, body = await asyncio.wait_for(self.ask(), 10)
        self.assertEqual("Hello", body["choices"][0]["message"]["content"])
        self.assertEqual(["card.invalid", "other.invalid"], [host for host, _ in self.requests])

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


    async def test_a_processor_checks_the_answer_only_against_what_a_lane_looked_up(self):
        # All lanes are processors (b550, Dec 19): the answer said 146 moons, a lane's web search
        # found 293, and both were printed. The check runs on a processor when a lane looked it up.
        async def floor_lane():
            return FLOOR, "small"
        posted = []
        def reply(request):
            posted.append(request.url.host)
            return httpx.Response(200, json={"choices": [{"message": {"content": json.dumps(
                {"gap": True, "addition": "Saturn has 293 confirmed moons."})}}]})
        with mock.patch.object(mesh_answer, "_fastest", floor_lane):
            async with httpx.AsyncClient(transport=httpx.MockTransport(reply)) as client:
                args = ([{"role": "user", "content": "moons?"}], "Saturn, 146.", ["Saturn has 293."], client)
                self.assertEqual("", await mesh_answer.addition(*args))
                self.assertEqual([], posted)
                self.assertEqual("Saturn has 293 confirmed moons.",
                                 await mesh_answer.addition(*args, evidence="Saturn has 293."))
                self.assertEqual(["floor.invalid"], posted)


class HandoffTests(unittest.IsolatedAsyncioTestCase):
    """A busy machine that writes no word gives the answer to the machine that already thinks along with words."""
    BUSY, IDLE = "http://busy.invalid/v1", "http://idle.invalid/v1"

    def setUp(self):
        self.requests = []
        with open(pathlib.Path(__file__).resolve().parents[4] / "usr/share/mios/mios.toml", "rb") as handle:
            self.handoff_s = tomllib.load(handle)["dispatch"]["answer_handoff_s"]
        registry = {"node:idle": {"endpoint": self.IDLE, "model": "peer-model", "lane": "cpu"}}

        async def first(*_args, **_kwargs):
            return self.BUSY, "local-model"

        async def after(_tried):
            return None

        async def council(_messages, emit_event=None, **_kwargs):
            who = sse.ParticipantStream("c", "node:idle", model="peer-model", lane="cpu", stage="council",
                                        endpoint=self.IDLE)
            for kind, text in (("start", None), ("content", "Light"), ("done", None)):
                await emit_event(who.event(kind, text=text))
            return []
        for patch in (
                mock.patch.multiple(lanes, _pick_inference_backend=first, _pick_tool_backend_alternative=after,
                                    _inference_headers=lambda url: {}, _is_remote_endpoint=lambda url: True,
                                    is_cpu_node_endpoint=lambda url: False),
                mock.patch.multiple(fanout, _AGENT_REGISTRY=registry, tools_council=council),
                mock.patch.dict(fanout._TC, {"binding": None}),
                mock.patch.object(mesh_answer, "ADDITIONS", False),
                mock.patch.object(mesh_answer, "HANDOFF_S", self.handoff_s / 100),
                mock.patch.object(mesh_answer, "drain_stream_task",
                                  functools.partial(sse.drain_stream_task, keepalive_s=0.05))):
            patch.start()
            self.addCleanup(patch.stop)

    async def ask(self, busy):
        def respond(request):
            body = json.loads(request.content)
            self.requests.append((request.url.host, body["model"]))
            return busy() if request.url.host == "busy.invalid" else words("Light ", "scatters.")
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            response = await mesh_answer.respond(
                {"messages": [{"role": "user", "content": "q"}], "stream": False}, client, chat_id="c", model="MiOS AI")
            return json.loads(response.body)

    def test_the_handoff_time_is_in_the_ssot(self):
        self.assertGreater(self.handoff_s, 0)

    async def test_a_busy_machine_gives_the_answer_away(self):
        class Silent(httpx.AsyncByteStream):      # a machine too busy to say a word
            async def __aiter__(self):
                await asyncio.sleep(3600)
                yield b""
        body = await asyncio.wait_for(self.ask(lambda: httpx.Response(200, stream=Silent())), 10)
        self.assertEqual("Light scatters.", body["choices"][0]["message"]["content"])
        self.assertEqual([("busy.invalid", "local-model"), ("idle.invalid", "peer-model")], self.requests)

    async def test_a_machine_that_fails_without_a_word_gives_the_answer_away(self):
        body = await asyncio.wait_for(self.ask(lambda: words(finish="stop")), 10)
        self.assertEqual("Light scatters.", body["choices"][0]["message"]["content"])

    async def test_a_machine_that_speaks_keeps_the_answer(self):
        body = await asyncio.wait_for(self.ask(lambda: words("Rayleigh.")), 10)
        self.assertEqual("Rayleigh.", body["choices"][0]["message"]["content"])
        self.assertEqual([("busy.invalid", "local-model")], self.requests)

    async def test_a_machine_that_began_and_then_pauses_keeps_the_answer(self):
        # Live Dec 19: "The" then a long pause, and a second answer was spliced on ("TheSunlight ...").
        pause = self.handoff_s / 100 * 3

        class Slow(httpx.AsyncByteStream):
            async def __aiter__(self):
                for text in ("The ", "sky."):
                    yield ("data: " + json.dumps({"choices": [
                        {"index": 0, "delta": {"content": text}, "finish_reason": None}]}) + "\n\n").encode()
                    await asyncio.sleep(pause)
                yield ("data: " + json.dumps({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})
                       + "\n\ndata: [DONE]\n\n").encode()
        body = await asyncio.wait_for(self.ask(lambda: httpx.Response(200, stream=Slow())), 10)
        self.assertEqual("The sky.", body["choices"][0]["message"]["content"])
        self.assertEqual([("busy.invalid", "local-model")], self.requests)


class ThinkingRoomTests(unittest.IsolatedAsyncioTestCase):
    """A lane that thinks gets room for its thinking on top of its reply, so the thinking is not cut off."""

    async def asked(self, template, read_tools=None):
        with open(pathlib.Path(__file__).resolve().parents[4] / "usr/share/mios/mios.toml", "rb") as handle:
            dispatch = tomllib.load(handle)["dispatch"]
        bodies = []
        registry = {"node:peer": {"endpoint": "http://peer.invalid/v1", "model": "m", "lane": "cpu",
                                  "chat_template_kwargs": template}}

        async def live():
            return set(registry)

        async def stream(name, cfg, body, headers, client, q, prefer_cpu=False):
            bodies.append(body)
            return name, "ok"

        async def client():
            return None
        with mock.patch.object(fanout, "_AGENT_REGISTRY", registry), mock.patch.dict(fanout._TC, {
                "enabled": True, "live": live, "stream": stream, "client": client, "tool_backend": None,
                "binding": None, "beside": True, "max_tokens": dispatch["council_review_max_tokens"],
                "thinking_max_tokens": dispatch["council_thinking_max_tokens"], "timeout_s": 5,
                "read_tools": read_tools}):
            async def sink(_event):
                return None
            await fanout.tools_council([{"role": "user", "content": "q"}], emit_event=sink)
        self.body = bodies[0]
        return bodies[0]["max_tokens"], dispatch

    async def test_thinking_has_room_of_its_own(self):
        tokens, dispatch = await self.asked({})
        self.assertGreater(dispatch["council_thinking_max_tokens"], 0)
        self.assertEqual(dispatch["council_review_max_tokens"] + dispatch["council_thinking_max_tokens"], tokens)

    async def test_a_lane_that_does_not_think_gets_its_reply_budget(self):
        tokens, dispatch = await self.asked({"enable_thinking": False})
        self.assertEqual(dispatch["council_review_max_tokens"], tokens)


    async def test_every_lane_may_look_things_up_but_not_change_them(self):
        lookup = {"type": "function", "function": {"name": "web_search", "parameters": {"type": "object"}}}
        await self.asked({}, read_tools=lambda: [lookup])
        self.assertEqual(([lookup], "auto", True),
                         (self.body["tools"], self.body["tool_choice"], self.body["_keep_thinking"]))
        await self.asked({})
        self.assertEqual("none", self.body["tool_choice"])
        self.assertNotIn("tools", self.body)

    def test_lanes_look_things_up_by_default(self):
        with open(pathlib.Path(__file__).resolve().parents[4] / "usr/share/mios/mios.toml", "rb") as handle:
            self.assertIs(True, tomllib.load(handle)["dispatch"]["council_tools"])


class CouncilLaneTests(unittest.IsolatedAsyncioTestCase):
    NODES = {"node:card": ("gpu", "http://peer.invalid:1/v1", "one"), "node:beside": ("cpu", "http://peer.invalid:2/v1", "one"),
             "node:here": ("cpu", "http://localhost:3/v1", "two")}

    async def lanes(self, answering, beside):
        registry = {name: {"lane": lane, "endpoint": url, "model": "m", "blade": blade}
                    for name, (lane, url, blade) in self.NODES.items()}

        async def live():
            return set(registry)

        async def backend():
            return answering, "m"
        with mock.patch.multiple(fanout, _AGENT_REGISTRY=registry, COUNCIL_MAX_DEFAULT=8), \
                mock.patch.object(lanes, "_is_remote_endpoint", lambda url: "localhost" not in url), \
                mock.patch.dict(fanout._TC, {"enabled": True, "live": live, "tool_backend": backend, "binding": None,
                                             "beside": beside}):
            return {name for name, _cfg in await fanout.council_lanes()}

    async def test_every_other_lane_thinks_along(self):
        self.assertEqual({"node:beside", "node:here"}, await self.lanes("http://peer.invalid:1/v1", True))

    async def test_the_lane_that_writes_never_also_thinks_along(self):
        # Live Dec 19 (b550): the answer's one-slot lane also thought along and kept the answer waiting.
        registry = {name: {"lane": lane, "endpoint": url, "model": "m", "blade": blade}
                    for name, (lane, url, blade) in self.NODES.items()}

        async def live():
            return set(registry)
        with mock.patch.multiple(fanout, _AGENT_REGISTRY=registry, COUNCIL_MAX_DEFAULT=8), \
                mock.patch.dict(fanout._TC, {"enabled": True, "live": live, "tool_backend": None, "binding": None,
                                             "beside": True}):
            lanes_now = {name for name, _cfg in await fanout.council_lanes(("http://127.0.0.1:3/v1", "other"))}
        self.assertEqual({"node:card", "node:beside"}, lanes_now)

    async def test_the_machine_that_answers_is_left_alone(self):
        self.assertEqual({"node:here"}, await self.lanes("http://peer.invalid:1/v1", False))
        self.assertEqual({"node:card", "node:beside"}, await self.lanes("http://localhost:3/v1", False))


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
