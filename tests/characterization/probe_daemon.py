#!/usr/bin/env python3
# AI-hint: Characterization probe for mios-daemon: starts the program with no model, broker or window checker and prints its answers to fixed requests as JSON.
# AI-related: tests/characterization/run.py, usr/libexec/mios/mios-daemon
"""Prints what the daemon's endpoint answers when nothing behind it works."""
import http.client, json, os, socket, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DAEMON = ["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-daemon"]
CHAT, LAUNCH = "/v1/chat/completions", "/os_control"
REQUESTS = [
    ("GET", "/v1/models", None), ("GET", "/v1/models/", None), ("GET", "/nope", None), ("GET", "/verify_launch?app=", None),
    ("GET", "/verify_launch?app=Two%20Words", None), ("POST", "/nope", "{}"), ("POST", CHAT, "{"), ("POST", CHAT, "{}"),
    ("POST", CHAT, '{"messages": [{"role": "user", "content": "hello"}]}'), ("POST", LAUNCH, "{"), ("POST", LAUNCH, "{}"),
    ("POST", LAUNCH, '{"action": "close", "app": "x"}'), ("POST", LAUNCH, '{"name": "x", "node": "nope"}'),
]


def ask(port, method, path, body):
    link = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
    link.request(method, path, body)
    reply = link.getresponse()
    answer = json.loads(reply.read())
    return [reply.status, {key: value for key, value in answer.items() if key not in ("ts", "created")}]


def main():
    with socket.create_server(("127.0.0.1", 0)) as free, socket.create_server(("127.0.0.1", 0)) as dead:
        port, closed = free.getsockname()[1], dead.getsockname()[1]
    with tempfile.TemporaryDirectory() as work:
        none, model = os.path.join(work, "none"), f"http://127.0.0.1:{closed}"
        env = dict(os.environ, MIOS_DAEMON_AGENT_PORT=str(port), MIOS_DAEMON_STATE_DIR=os.path.join(work, "state"),
                   MIOS_DAEMON_ENDPOINT=model, MIOS_DAEMON_AGENT_ENDPOINT=model, MIOS_LAUNCHER_SOCK=none,
                   MIOS_DAEMON_CRON_TOML=none, MIOS_TOML=none, MIOS_HOST_TOML=none, MIOS_USER_TOML=none)
        with open(os.path.join(work, "log"), "w+") as log:
            daemon = subprocess.Popen(DAEMON, env=env, stderr=log)
            try:
                end = time.monotonic() + 20
                while daemon.poll() is None and time.monotonic() < end:
                    try:
                        socket.create_connection(("127.0.0.1", port), 1).close()
                        break
                    except OSError:
                        time.sleep(0.05)
                else:
                    log.seek(0)
                    sys.stderr.write(log.read())
                    return daemon.poll() or 1
                out = {" ".join(filter(None, request)): ask(port, *request) for request in REQUESTS}
            finally:
                daemon.terminate()
                daemon.wait(20)
    json.dump(out, sys.stdout, indent=2, sort_keys=True)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main())
