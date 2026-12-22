#!/usr/bin/env python3
"""Ask the installed Python MCP server and the Rust one the same read-only questions and compare them.

usage: python3 mcp-beside.py [--rust ./mios-agent-relay] [--python "/usr/lib/mios/mcp/.venv/bin/python3 /usr/libexec/mios/mios-mcp-server"]
Starts each server as a child over stdin/stdout, so no port, unit or agent config is touched.
"""
import argparse, json, os, re, select, shlex, subprocess, sys, time

ASK = [
    ("tools/list", {}),
    ("resources/list", {}),
    ("resources/templates/list", {}),
    ("prompts/list", {}),
    ("tools/call", {"name": "mios_agent_list", "arguments": {}}),
    ("tools/call", {"name": "mios_agent_status", "arguments": {}}),
    ("tools/call", {"name": "tool_search", "arguments": {"query": "window"}}),
    ("tools/call", {"name": "no_such_tool", "arguments": {}}),
    ("tools/call", {"name": "mios_agent_probe", "arguments": {}}),
    ("no/such/method", {}),
]
NOISE = re.compile(r"\d{4}-\d\d-\d\d[T ][\d:.]+(?:Z|\+00:00)?|\b\d+\.\d+\b|\b[0-9a-f]{8}-[0-9a-f-]{27}\b|\b1[78]\d{8,}\b")


def rss(pid):
    """Memory of the process and its children, in MB (Pss, else Rss)."""
    total, todo = 0, [pid]
    while todo:
        p = todo.pop()
        try:
            todo += [int(c) for c in open(f"/proc/{p}/task/{p}/children").read().split()]
            text = open(f"/proc/{p}/smaps_rollup").read()
        except OSError:
            continue
        total += int(re.search(r"^Pss:\s+(\d+)", text, re.M)[1])
    return round(total / 1024, 1)


class Server:
    def __init__(self, command):
        self.started = time.time()
        self.errors = open(os.path.join(os.getcwd(), "mcp-stderr-%s.txt" % os.path.basename(command[0])), "wb")
        self.child = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.errors)
        self.buffer, self.next = b"", 0

    def send(self, message):
        self.child.stdin.write(json.dumps(dict(message, jsonrpc="2.0")).encode() + b"\n")
        self.child.stdin.flush()

    def ask(self, method, params, limit=60):
        self.next += 1
        self.send({"id": self.next, "method": method, "params": params})
        end = time.time() + limit
        while time.time() < end:
            while b"\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\n", 1)
                try:
                    reply = json.loads(line)
                except ValueError:
                    return {"not JSON on stdout": line.decode(errors="replace")}
                if reply.get("id") == self.next and "method" not in reply:
                    reply.pop("id")
                    return reply
            if select.select([self.child.stdout], [], [], 1)[0]:
                more = os.read(self.child.stdout.fileno(), 1 << 20)
                if not more:
                    return {"server ended": self.child.wait()}
                self.buffer += more
        return {"no answer within seconds": limit}


def run(command):
    server, answers = Server(command), []
    hello = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "beside", "version": "1"}}
    answers.append(server.ask("initialize", hello))
    first = time.time() - server.started
    server.send({"method": "notifications/initialized"})
    for method, params in ASK:
        answers.append(server.ask(method, params))
    memory = rss(server.child.pid)
    ticks = sum(int(x) for x in open(f"/proc/{server.child.pid}/stat").read().rsplit(")", 1)[1].split()[11:15]) if server.child.poll() is None else 0
    server.child.stdin.close()
    try:
        server.child.wait(10)
        ended = "closed by itself"
    except subprocess.TimeoutExpired:
        server.child.terminate()
        ended = "had to be stopped"
    return answers, first, memory, ticks / os.sysconf("SC_CLK_TCK"), ended


def plain(answer):
    return NOISE.sub("#", json.dumps(answer, indent=1, sort_keys=True, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--rust", default="./mios-agent-relay")
    parser.add_argument("--python", default="/usr/lib/mios/mcp/.venv/bin/python3 /usr/libexec/mios/mios-mcp-server")
    args = parser.parse_args()
    sides = {"python": shlex.split(args.python), "rust": [os.path.abspath(args.rust), "run", "mios-mcp-server"]}
    got = {}
    for side, command in sides.items():
        got[side] = run(command)
        _, first, memory, cpu, ended = got[side]
        print(f"{side:7} first answer {first:.2f} s, memory {memory} MB, CPU {cpu:.2f} s, {ended}")
    different = 0
    for i, (method, params) in enumerate([("initialize", {})] + ASK):
        pair = [plain(got[side][0][i]) for side in sides]
        same = pair[0] == pair[1]
        different += not same
        name = method + (" " + params["name"] if "name" in params else "")
        print(("same    " if same else "DIFFERS ") + name)
        if not same:
            for side, text in zip(sides, pair):
                open(f"mcp-{i:02}-{side}.json", "w").write(text)
    print(f"{different} of {len(ASK) + 1} answers differ; see mcp-NN-python.json and mcp-NN-rust.json")
    return 1 if different else 0


if __name__ == "__main__":
    sys.exit(main())
