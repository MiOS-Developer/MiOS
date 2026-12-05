#!/usr/bin/env python3
# AI-hint: Checks without a model that no word of a message decides what it needs: every message reaches the model the same way, only the model's tool calls run, and an answer that only pretends is made true.
# AI-related: /tests/ai-requests.py, /tests/fixtures/ai-requests.json, /usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py
import asyncio
import importlib.util
import json
import os
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
try:
    import fastapi  # noqa: F401
    import httpx
except ImportError as missing:
    print(f"SKIP: {missing} (the agent pipe's Python has it)")
    sys.exit(0)

spec = importlib.util.spec_from_file_location("ai_requests", ROOT / "tests/ai-requests.py")
requests = importlib.util.module_from_spec(spec)
spec.loader.exec_module(requests)
requests.isolate(ROOT)
import logging  # noqa: E402
logging.disable(logging.CRITICAL)
import server  # noqa: E402

PORT = os.environ["MIOS_PORTS_CPU_NODE"]
LANE = f"http://localhost:{PORT}/v1"
CASES = {case["id"]: case for case in requests.SET["messages"]}


class Lane:
    """Stands in for a model: gives the scripted replies in turn and keeps what it was asked."""

    def __init__(self, replies):
        self.replies, self.asked = list(replies), []

    async def __call__(self, _transport, request):
        if not request.url.path.endswith("/chat/completions"):
            return httpx.Response(200, json={"data": [{"id": "model"}]}, request=request)
        body = json.loads(request.content)
        self.asked.append(body)
        reply = self.replies.pop(0) if self.replies else "Nothing to do."
        message = {"role": "assistant", "content": reply if isinstance(reply, str) else ""}
        if not isinstance(reply, str):
            message["tool_calls"] = [{"id": f"call-{len(self.asked)}", "type": "function", "index": 0, "function": {
                "name": reply[0], "arguments": json.dumps(reply[1])}}]
        choice = {"index": 0, "finish_reason": "stop" if isinstance(reply, str) else "tool_calls"}
        if body.get("stream"):
            text = "".join(f"data: {json.dumps(part)}\n\n" for part in (
                {"choices": [{"index": 0, "delta": message}]}, {"choices": [{**choice, "delta": {}}]}))
            return httpx.Response(200, text=text + "data: [DONE]\n\n", request=request,
                                  headers={"content-type": "text/event-stream"})
        return httpx.Response(200, json={"choices": [{**choice, "message": message}]}, request=request)


class Requests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.recorder = requests.install_stand_ins(server, LANE, "model")
        cls.loop = asyncio.new_event_loop()

    def ask(self, case, *replies):
        lane = Lane(replies)
        httpx.AsyncHTTPTransport.handle_async_request = lambda transport, request: lane(transport, request)
        row = self.loop.run_until_complete(requests.ask(server, self.recorder, case, 60))
        return row, lane.asked

    def test_every_message_reaches_the_model_the_same_way(self):
        before = None
        for case in requests.SET["messages"]:
            row, asked = self.ask(case, "An answer.")
            self.assertEqual(row["calls"], [], case["text"])
            self.assertTrue(asked[0]["messages"][-1]["content"].endswith(case["text"]), case["text"])
            same = [asked[0]["messages"][0], asked[0]["tools"], asked[0].get("tool_choice")]
            self.assertEqual(same, before or same, case["text"])
            before = same

    def test_the_tools_that_the_model_calls_run_in_its_order(self):
        row, asked = self.ask(CASES["054"], ("manage_packages", {"action": "install", "id": "com.spotify.Client"}),
                              ("open_app", {"name": "spotify"}), "Spotify is installed and open.")
        self.assertEqual([call[0] for call in row["calls"]], ["pkg", "open_app"])
        self.assertEqual(row["wrong"], "")
        self.assertIn("Spotify is installed and open.", row["answer"])

    def test_an_answer_that_only_pretends_is_made_true(self):
        for case, call, name in (("029", ("open_app", {"name": "spotify"}), "open_app"),
                                 ("094", ("open_app", {"name": "spotify"}), "open_app"),
                                 ("097", ("linux_input", {"action": "screenshot"}), "linux_input")):
            row, _asked = self.ask(CASES[case], "Done!", call, "It is done.")
            self.assertEqual([c[0] for c in row["calls"]], [name], case)
            self.assertIn("It is done.", row["answer"])

    def test_an_answer_stays_when_the_model_only_repeats_its_last_tool(self):
        again = ("shell_session", {"command": "ps aux"})
        row, asked = self.ask(CASES["052"], ("system", {"query": "processes"}), "Firefox uses the most.", again, again)
        self.assertEqual([call[0] for call in row["calls"]], ["system", "shell_session"])
        self.assertIn("Firefox uses the most.", row["answer"])
        self.assertEqual(len(asked), 4)

    def test_talk_runs_no_tool_and_costs_one_short_check(self):
        row, asked = self.ask(CASES["001"], "Hello! How can I help?", "Nothing to do.")
        self.assertEqual((row["calls"], row["answer"]), ([], "Hello! How can I help?"))
        self.assertEqual(len(asked), 2)
        self.assertEqual(asked[1]["messages"][:len(asked[0]["messages"])], asked[0]["messages"])

    def test_the_settings_hold_no_words_that_people_say(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as file:
            settings = tomllib.load(file)
        words = [key for key in settings["routing"] if key.endswith(("_phrases", "_conjunctions", "_connectives", "_triggers"))]
        for table in settings["ai"]["tool_catalogue"].values():
            words += [key for key in table if key in ("leading", "anywhere")] if isinstance(table, dict) else []
        self.assertEqual(words, [])


if __name__ == "__main__":
    result = unittest.main(exit=False, verbosity=2).result
    sys.stdout.flush()
    os._exit(not result.wasSuccessful())  # background loops of the server hold the interpreter
