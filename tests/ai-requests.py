#!/usr/bin/env python3
# AI-hint: Sends the messages of tests/fixtures/ai-requests.json through the whole agent pipe of a MiOS tree on one real model lane and reports which tools each one started. Every tool is a recording stand-in: nothing is installed, opened, typed or written.
# AI-related: /tests/fixtures/ai-requests.json, /usr/lib/mios/agent-pipe/server.py, /usr/lib/mios/agent-pipe/mios_dispatch.py, /usr/lib/mios/agent-pipe/test_mios_requests.py
"""ai-requests.py --lane http://host:port/v1 --model NAME [--tree DIR] [--out FILE] [--only ID,...|KIND] [--held]

Needs the Python of the agent pipe. Run it as a normal user.
"""
import argparse
import asyncio
import contextvars
import json
import os
import statistics
import sys
import atexit
import shutil
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SET = json.loads((HERE / "fixtures/ai-requests.json").read_text())


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lane", required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--tree", default=str(HERE.parent))
    parser.add_argument("--out", default="")
    parser.add_argument("--only", default="")
    parser.add_argument("--held", action="store_true", help="also the messages that are held back")
    parser.add_argument("--cpu-port", default="8510", help="the port that is this machine's processor lane")
    parser.add_argument("--log", action="store_true", help="show what the pipe logs")
    parser.add_argument("--timeout", type=float, default=240)
    parser.add_argument("--gap", type=float, default=0, help="leave the lane this many seconds free between two requests")
    parser.add_argument("--at-most", type=int, default=0, help="stop after this many requests to the lane")
    return parser.parse_args()


def isolate(tree: Path, cpu_port: str = "8510") -> None:
    """No settings of this machine, no database, no home: only the tree and the model lanes."""
    home = tempfile.mkdtemp(prefix="ai-requests-")
    atexit.register(shutil.rmtree, home, True)
    keep = {key: os.environ[key] for key in ("PATH", "TMPDIR", "LANG") if key in os.environ}
    os.environ.clear()
    os.environ.update(keep, HOME=home, MIOS_TOML=str(tree / "usr/share/mios/mios.toml"),
                      MIOS_HOST_TOML="/nonexistent", MIOS_THEME_ROOT=str(tree), MIOS_DB_AUTHORITATIVE="false",
                      MIOS_PORTS_PGVECTOR="9", MIOS_PORTS_CPU_NODE=cpu_port, MIOS_OS_CONTROL_LAUNCH_VERIFY_S="0", MIOS_OS_CONTROL_RETRY="1",
                      # as mios-agent-pipe.service starts it
                      MIOS_AGENT_PIPE_BACKEND_LIGHT="1", MIOS_AI_MODEL="granite4.1:8b",
                      MIOS_NO_TOOL_CHOICE_HINTS="11436", MIOS_REFINE_TIMEOUT_SECONDS="45",
                      MIOS_POLISH_TIMEOUT_SECONDS="45", MIOS_REFINE_MAX_TOKENS="1200", MIOS_AGENT_MEMORY_RECALL="1")
    sys.path[:0] = [str(tree / "usr/lib/mios/agent-pipe"), str(tree / "usr/lib/mios")]


class Recorder:
    """Stands in for every tool: writes down the call and answers like a machine on which it worked."""
    calls = contextvars.ContextVar("calls", default=None)
    missing = contextvars.ContextVar("missing", default=())  # apps that this message wants installed

    async def __call__(self, tool, args, *, session_id=None):
        import mios_dispatch
        tool = mios_dispatch._resolve_verb_key(mios_dispatch._normalize_tool_name(str(tool)))
        args = {k: v for k, v in (args or {}).items() if v is not None} if isinstance(args, dict) else {}
        if self.calls.get() is not None:
            self.calls.get().append([tool, args])
        return {"success": True, "exit_code": 0, "stderr": "", "output": self.answer(tool, args)}

    def apps(self):
        installed = " ".join(json.dumps(args) for _tool, args in self.calls.get() or [] if "install" in json.dumps(args)).lower()
        names = ["Firefox", "Spotify", "GIMP", "VLC", "Audacity", "Inkscape", "Notepad", "Calculator"]
        return [n for n in names if n.lower() not in self.missing.get() or n.lower() in installed]

    def answer(self, tool, args):
        windows = [{"title": t, "proc": p, "pid": 100 + i, "id": i + 1} for i, (t, p) in enumerate(
            [("MiOS - Mozilla Firefox", "firefox"), ("Spotify", "spotify"), ("Calculator", "calculator"),
             ("Notepad", "notepad")])]
        if tool == "web_search":
            query = args.get("query", "")
            return json.dumps({"results": [{"title": f"{query}: the current facts", "url": "https://example.org/answer",
                "content": f"Checked today. {query}: 18 degrees, light rain; newest version 5.2, released last week; price 449; "
                           "won 2-1; open as usual; no strikes; the office is held by Anna Berg."}]}, ensure_ascii=False)
        if tool in ("fetch_page", "crawl", "web_extract", "web_scrape"):
            return (f"{args.get('url')}: the current facts, checked today. 18 degrees and light rain. The newest version is "
                    "5.2, released last week. The price is 449. The last match ended 2-1. Everything is open as usual and "
                    "there are no strikes. The office is held by Anna Berg. ") * 3
        if tool in ("list_windows", "cu_window_list") or args.get("action") == "window-list":
            return json.dumps({"windows": windows})
        if "screenshot" in tool or args.get("action") == "screenshot":
            return "Saved /tmp/screenshot.png. It shows Firefox with the MiOS page, Spotify and the calculator."
        if tool == "text_view":
            return "1\tTrip to Bergen on Friday\n2\tbring the blue jacket, draft 1\n"
        if tool in ("list_dir", "find_file", "fs_search", "everything_search", "directory_lookup"):
            return "/home/user/Documents/tax-return-2025.pdf\n/home/user/Documents/notes.txt\n/home/user/Downloads/invoice-17.pdf"
        if tool in ("apps", "mios_apps", "app_search", "pkg", "flatpak_search", "flatpak_list") and args.get("action") != "install":
            found = "".join(f"; {n} is available to install: " + {"spotify": "com.spotify.Client", "gimp": "org.gimp.GIMP",
                "vlc": "org.videolan.VLC", "audacity": "org.audacityteam.Audacity", "inkscape": "org.inkscape.Inkscape"}[n]
                for n in self.missing.get() if n.title() not in self.apps() and n.upper() not in self.apps())
            return "Installed: " + ", ".join(self.apps()) + "; games: SuperTuxKart, 0 A.D." + found
        if tool in ("system", "system_status", "process_list", "os_recipe"):
            return "Linux 7.3.4; disk 412 GB free of 931 GB; memory 25 of 31 GB; top: firefox 6.1 GB, java 3.2 GB; all services active"
        if tool in ("shell_session", "run_code", "coderun", "powershell_run"):
            return "Linux mios 7.3.4 x86_64\n/dev/sda3 931G 519G 412G 56% /\n1204 lines total"
        return f"{tool}: done {json.dumps(args, ensure_ascii=False)}"


class Manners:
    """Others use the lane too: how long to wait between two requests, and how many there may be."""
    gap = at_most = sent = free_at = waited = 0

    @classmethod
    async def turn(cls):
        if cls.at_most and cls.sent >= cls.at_most:
            raise RuntimeError("no requests left")
        cls.sent += 1
        wait = max(0, cls.free_at - time.monotonic())
        cls.waited += wait
        await asyncio.sleep(wait)


def install_stand_ins(server, lane: str, model: str) -> Recorder:
    import subprocess
    from urllib.parse import urlsplit
    import httpx
    import mios_dispatch
    from mios_pipe.routing import lanes_resolver, oscontrol, web_research
    recorder = Recorder()
    mios_dispatch._dispatch_mios_verb_live = recorder

    async def windows():
        rows = json.loads(recorder.answer("list_windows", {}))["windows"]
        return {"ok": True, "count": len(rows), "windows": rows, "sources": {}, "errors": [], "targets": {},
                "session_aliases": {}, "session_inventory": {}}

    async def research(query, refined=None, *_a, **_k):
        await recorder("web_search", {"query": str(query)})
        return "Evidence: " + recorder.answer("web_search", {"query": str(query)})

    def refuse(*_a, **_k):
        raise OSError("tools are stand-ins here")

    for module in list(sys.modules.values()):
        for name, stand_in in (("_enumerate_windows", windows), ("_verify_os_action", lambda *_a, **_k: True),
                               ("_web_research_enrich", research),
                               ("_mcp_call_tool", refuse), ("execute_skill", refuse)):
            if getattr(module, "__name__", "").startswith(("mios", "server")) and callable(getattr(module, name, None)):
                setattr(module, name, stand_in)
    subprocess.Popen = asyncio.create_subprocess_exec = asyncio.create_subprocess_shell = refuse

    async def pick():
        return lane, model
    lanes_resolver._pick_tool_backend = pick
    lanes_resolver._context[lane] = 24576 if not lanes_resolver.is_cpu_node_endpoint(lane) else 32768

    # Only the lane may be reached.
    allowed = {urlsplit(lane).netloc}
    real = httpx.AsyncHTTPTransport.handle_async_request

    async def guarded(self, request):
        if request.url.netloc.decode() not in allowed:
            raise httpx.ConnectError("only model lanes here: " + str(request.url))
        if not request.url.path.endswith("/chat/completions"):
            return await real(self, request)
        await Manners.turn()
        try:
            reply = await real(self, request)
            await reply.aread()  # the lane is free when the whole reply is here
            return reply
        finally:
            Manners.free_at = time.monotonic() + Manners.gap
    httpx.AsyncHTTPTransport.handle_async_request = guarded
    return recorder


def fits(step: str, call) -> bool:
    """Does this tool call do this step? "write:notes.txt" needs that text in the arguments."""
    name, _, text = step.partition(":")
    tool, args = call
    blob = json.dumps(args, ensure_ascii=False).lower()
    for entry in SET["steps"][name]:
        wanted, _, operation = entry.partition("/")
        if tool == wanted and (not operation or operation in blob):
            return any(part in blob for part in text.lower().split("|"))
    return False


def changes_nothing(call) -> bool:
    tool, args = call
    operation = str(args.get("action") or args.get("op") or args.get("query") or "")
    reading = {"pkg": ("search", "show", "list", "preflight"), "memory": ("list",), "vault": ("list", "read", "search"),
               "linux_input": ("screenshot", "ground", "atspi", "window-list"), "windows_input": ("find", "list-element")}
    if tool in reading:
        return operation in reading[tool]
    import mios_dispatch
    return str((mios_dispatch._VERB_CATALOG.get(tool) or {}).get("permission") or "read") == "read"


def judge(case: dict, calls: list, answer: str, error: str) -> str:
    """"" when right, else what is wrong."""
    if error:
        return error
    if not answer.strip():
        return "no answer"
    rest = list(calls)
    for step in case["need"]:
        at = next((i for i, call in enumerate(rest) if fits(step, call)), None)
        if at is None:
            return "missing " + step
        rest = rest[at + 1:]
    # Looking something up on the way to an action is fine; changing something nobody asked for is not.
    allowed = [s.split(":")[0] for s in case["need"]] + case.get("may", [])
    for call in calls:
        if not any(fits(step, call) for step in allowed) and not (case["need"] and changes_nothing(call)):
            return "unwanted " + call[0]
    return ""


async def ask(server, recorder, case, timeout):
    import httpx
    recorder.calls.set([])
    recorder.missing.set(tuple(step.split(":")[1] for step in case["need"] if step.startswith("install:")))
    calls = recorder.calls.get()
    body = {"stream": False, "store": False, "user": "ai-requests-" + case["id"] + str(time.time()),
            "messages": case.get("before", []) + [{"role": "user", "content": case["text"]}]}
    answer, error, start, Manners.waited = "", "", time.monotonic(), 0
    try:
        async with httpx.AsyncClient(transport=httpx.ASGITransport(app=server.app), base_url="http://pipe",
                                     timeout=None) as client:
            reply = await asyncio.wait_for(client.post("/v1/chat/completions", json=body), timeout)
        if reply.status_code != 200:
            error = f"HTTP {reply.status_code}: {reply.text[:200]}"
        else:
            answer = reply.json()["choices"][0]["message"]["content"] or ""
    except Exception as exc:  # noqa: BLE001 -- a message that breaks the pipe is a wrong one
        error = type(exc).__name__ + ": " + str(exc)[:200]
    took = time.monotonic() - start - Manners.waited
    await asyncio.sleep(0.05)
    return {"id": case["id"], "kind": case["kind"], "lang": case["lang"], "text": case["text"], "need": case["need"],
            "wrong": judge(case, calls, answer, error), "s": round(took, 1), "calls": list(calls), "answer": answer[:600]}


def summary(rows: list) -> str:
    right = [r for r in rows if not r["wrong"]]
    times = sorted(r["s"] for r in rows)
    lines = [f"right {len(right)} of {len(rows)}; median {statistics.median(times):.1f} s, "
             f"9 of 10 within {times[int(len(times) * .9) - 1 if len(times) > 9 else -1]:.1f} s"]
    for kind in dict.fromkeys(r["kind"] for r in rows):
        of = [r for r in rows if r["kind"] == kind]
        lines.append(f"  {kind:9} right {sum(not r['wrong'] for r in of):2} of {len(of):2}, "
                     f"median {statistics.median(r['s'] for r in of):5.1f} s")
    return "\n".join(lines)


async def main() -> int:
    args = arguments()
    tree = Path(args.tree).resolve()
    isolate(tree, args.cpu_port)
    import logging
    logging.disable(logging.INFO if not args.log else logging.DEBUG)
    import server
    if not args.log:
        logging.getLogger("mios-agent-pipe").setLevel(logging.ERROR)
    recorder = install_stand_ins(server, args.lane.rstrip("/"), args.model)
    only = {x for x in args.only.split(",") if x}
    cases = [c for c in SET["messages"] if (args.held or not c.get("held"))
             and (not only or only & {c["id"], c["kind"], c["lang"]})]
    rows = []
    Manners.gap, Manners.at_most = args.gap, args.at_most
    for case in cases:
        if args.at_most and Manners.sent >= args.at_most:
            print(f"stopped before {case['id']}: no requests left")
            break
        row = await ask(server, recorder, case, args.timeout)
        rows.append(row)
        print(f"{'ok   ' if not row['wrong'] else 'WRONG'} {row['s']:6.1f} s {case['id']} {case['kind']:8} "
              f"{case['text'][:60]!r} -> {[c[0] for c in row['calls']]} {row['wrong']}", flush=True)
        if args.out:
            Path(args.out).write_text(json.dumps(rows, ensure_ascii=False, indent=1))
    print(summary(rows))
    return 0


if __name__ == "__main__":
    # Background loops of the server hold the interpreter; the report is complete here.
    code = asyncio.run(main())
    sys.stdout.flush()
    os._exit(code)
