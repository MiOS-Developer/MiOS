#!/usr/bin/python3
"""MiOS monitor build activity. Only structured milestones may cross the peer link."""
import datetime, json, os, re, socket, subprocess, time
from pathlib import Path

ROOT = Path(os.environ.get("XDG_STATE_HOME") or Path.home()/".local/state")/"mios/agent-relay"
UNIT = re.compile(r"mios-ps5-([0-9a-f]{7,40})-([0-9]{9,12})\.service")
EVENTS = (
    (r"^\[(RUN|PASS|FAIL)\] +(\d{1,4}/\d{1,4}) ", "{}  {} stages"),
    (r"^\[57-mios-sys-build\] Attempt (\d+/\d+): Building localhost/([\w.-]+)", "Attempt {}  {}"),
    (r"^npm warn deprecated", "npm  dependency deprecation warning"),
    (r"^Successfully installed uv-([0-9.]+)", "Installed uv {}"),
    (r"^Progress: resolved (\d+), reused (\d+), downloaded (\d+), added (\d+)", "Packages {} resolved {} reused {} downloaded {} added"),
    (r"^\[(\d+/\d+)\] STEP (\d+/\d+): ([A-Z]+)(?: |$)", "Image {}  step {}  {}"),
    (r"^STEP (\d+/\d+): (RUN|COPY|FROM|ADD|ENV) ", "Container {}  {}"),
    (r"^\[zcode\] pnpm --filter @zcode/(cli|server|web)", "ZCode  {} build"),
    (r"^\[zcode\] sha256: ([a-f0-9]{12})", "ZCode  archive {}"),
    (r"^RuntimeError: Agent installer did not produce executable .*/([\w.-]+)$", "ERROR  missing executable {}"),
    (r"^\[57-mios-sys-build\] WARNING: Build .* failed on attempt (\d+/\d+)", "FAILED  image attempt {}"),
    (r"^\[57-mios-sys-build\] ERROR: Persistent build failure", "FAILED  image retries exhausted"),
    (r"^VERIFIED-LOCAL-IMAGE$", "Image verified"),
)
def event(line):
    for pattern, template in EVENTS:
        match = re.match(pattern, line)
        if match:
            return template.format(*match.groups())[:90]

def run(*args):
    return subprocess.check_output(args, timeout=4, text=True, errors="replace", stderr=subprocess.DEVNULL)

def journal(unit, pattern, count):
    # With --grep and -n, journalctl returns newest first and exits 1 on no matches.
    try:
        data = run("journalctl", "-b", "-u", unit, "-n", str(count), "-o", "short-unix",
                   "--no-pager", "--grep", pattern)
    except subprocess.CalledProcessError as exc:
        if exc.returncode == 1:
            return []
        raise
    events = []
    for line in reversed(data.splitlines()):
        part = line.split(": ", 1)
        if len(part) != 2 or not (msg := event(part[1])):
            continue
        try:
            events.append([int(float(part[0].split()[0])), msg])
        except (IndexError, ValueError, OverflowError):
            continue
    return events


def local():
    try:
        units = run("systemctl","list-units","--all","--type=service","--plain","--no-legend","--no-pager","mios-ps5-*")
        names = [s.split()[0] for s in units.splitlines() if s.split() and UNIT.fullmatch(s.split()[0])]
        if not names:
            return {}
        unit = max(names,key=lambda s:int(UNIT.fullmatch(s)[2]))
        status = run("systemctl","show",unit,"-p","ActiveState","--value").strip()
        # Retain stage and retry context independently of noisy package logs.
        stage = journal(unit, r"^\[(RUN|PASS|FAIL)\] +\d+/\d+ ", 1)
        attempts = journal(unit, r"^(\[57-mios-sys-build\] (Attempt |WARNING: Build |ERROR: Persistent)|RuntimeError: Agent installer)", 6)
        tail = journal(unit, r"^(\[zcode\]|\[\d+/\d+\] STEP |STEP |npm warn deprecated|Successfully installed uv-|Progress: resolved )", 24)
        events = sorted(stage + attempts + tail, key=lambda e:e[0])
        return dict(unit=unit, status=status, events=events[-32:],node=socket.gethostname(), sampled=int(time.time()))
    except (ValueError, OSError, subprocess.SubprocessError):
        return {}

def samples(root=ROOT):
    data = local()
    if data:
        yield data
    for path in root.glob("peer-*-members.json"):
        try:
            st=path.lstat()
            if path.is_symlink() or st.st_uid!=os.getuid() or st.st_mode & 0o077 or st.st_size>1048576:
                continue
            peer=json.loads(path.read_text())
            item=peer.get("build")
            if (isinstance(item,dict) and UNIT.fullmatch(str(item.get("unit","")))
                    and 0 <= time.time()-peer["sampled"] < 25 and peer["members"].get(peer["peer"])=="head"
                    and item.get("node")==peer.get("node") and re.fullmatch(r"[\w.-]{1,64}",str(item["node"]))
                    and item.get("status") in ("active","failed","inactive","deactivating","activating")
                    and isinstance(item["events"],list) and len(item["events"])<=32
                    and all(type(t) is int and 0<t<4102444800 and re.fullmatch(r"[\w ./-]{1,90}",m) for t,m in item["events"])):
                yield item
        except (KeyError, ValueError, TypeError, AttributeError, OSError):
            continue

def rows(item):
    return [datetime.datetime.fromtimestamp(t).strftime("%H:%M:%S")+"  "+m for t,m in item["events"]]

def tab_snapshot(item, previous, offset):
    path = "PS5-" + item["node"] + "-" + UNIT.fullmatch(item["unit"])[1] + ".journal"
    history = rows(item)
    stage = next((msg for _, msg in item["events"] if msg.startswith(("RUN ", "PASS ", "FAIL "))), "")
    if stage and history:
        history[-1] = history[-1][:10] + stage + " / " + history[-1][10:] if not history[-1].endswith(stage) else history[-1]
    identity = (item["unit"], item["node"], item["status"])
    replaced = previous != identity
    cursor = tuple(history)
    if not replaced and cursor == offset:
        return None
    lines = [line[:10] + "step: " + line[10:] for line in history]
    if item["status"] != "active":
        lines.append("step: unit " + item["status"])
    modified = item["events"][-1][0] if history else 0
    return path, identity, cursor, modified, True, True, lines
