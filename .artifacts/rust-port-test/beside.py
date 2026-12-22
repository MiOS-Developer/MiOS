#!/usr/bin/env python3
"""Run a MiOS Python tool and its Rust version side by side and compare them. Replaces nothing, installs nothing.

  beside.py [--seconds N] [--set NAME=VALUE]... TOOL [ARGS...]

{dir} in an argument or value becomes a private scratch folder, one for each program; {root} is such a folder
whose sys/ is the real /sys, for tools with --sysfs-root; {n} is 0 for Python and 1 for Rust, for ports.
Without --seconds each program runs to its end and stdout and exit code are compared.
With --seconds N both run at the same time for N seconds, for a service that never ends.
CPU seconds are printed for both, and for a service the memory only it uses (Private_Dirty, in RAM and swap); everything is kept in the folder named at the end."""
import argparse, os, re, resource, signal, subprocess, sys, tempfile, time

p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
p.add_argument("--seconds", type=float, default=0)
p.add_argument("--set", action="append", default=[], metavar="NAME=VALUE")
p.add_argument("--python", default="", help="the Python file (default: found under /usr/libexec/mios)")
p.add_argument("--interpreter", default="/usr/bin/python3")
p.add_argument("tool")
p.add_argument("args", nargs=argparse.REMAINDER)
a = p.parse_args()
here = os.path.dirname(os.path.abspath(__file__))
rust = os.path.join(here, "miosd")
source = a.python
if not source:
    found = [os.path.join(d, a.tool) for d, _, files in os.walk("/usr/libexec/mios") if a.tool in files]
    source = found[0] if found else sys.exit(f"{a.tool}: no such file under /usr/libexec/mios")
if os.path.islink(source) or b"python" not in open(source, "rb").readline():
    if not source.endswith(".py") or os.path.islink(source):
        sys.exit(f"{source} is not the Python version")
out = tempfile.mkdtemp(prefix=f"{a.tool}-", dir=os.environ.get("BESIDE_DIR") or None)

def start(name, command, index):
    folder = os.path.join(out, name)
    os.mkdir(folder)
    root = os.path.join(folder, "root")
    os.makedirs(os.path.join(root, "run/mios"))
    os.symlink("/sys", os.path.join(root, "sys"))
    fill = lambda s: s.replace("{dir}", folder).replace("{root}", root).replace("{n}", str(index))
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    env.update(fill(s).split("=", 1) for s in a.set)
    files = [open(os.path.join(out, f"{name}.{s}"), "wb") for s in ("out", "err")]
    return subprocess.Popen(command + [fill(x) for x in a.args], stdin=subprocess.DEVNULL, stdout=files[0],
                            stderr=files[1], env=env, start_new_session=True)

def own_memory(pid):
    text = open(f"/proc/{pid}/smaps_rollup").read()
    return sum(int(n) for n in re.findall(r"^(?:Private_Dirty|SwapPss): +(\d+)", text, re.M)) / 1024

def finish(child):
    _, status, use = os.wait4(child.pid, 0)
    child.returncode = os.waitstatus_to_exitcode(status)
    return child.returncode, use.ru_utime + use.ru_stime, 0

commands = {"python": [a.interpreter, source], "rust": [rust, "run", a.tool]}
result = {}
if a.seconds:
    children = {n: start(n, c, i) for i, (n, c) in enumerate(commands.items())}
    time.sleep(a.seconds)
    early = {n: c.poll() is not None for n, c in children.items()}
    for n, c in children.items():
        if early[n]:
            result[n] = (f"ended early with exit {c.returncode}", 0, 0)
            continue
        memory = own_memory(c.pid)
        os.killpg(c.pid, signal.SIGTERM)
        result[n] = finish(c)[:2] + (memory,)
else:
    for i, (n, c) in enumerate(commands.items()):
        result[n] = finish(start(n, c, i))
for n, (code, cpu, rss) in result.items():
    share = f" ({100 * cpu / a.seconds:.2f}% of one core)" if a.seconds else ""
    print(f"{n:7} exit {code}  cpu {cpu:.3f}s{share}" + (f"  own memory {rss:.1f} MB" if rss else ""))
mask = lambda n: open(os.path.join(out, f"{n}.out"), "rb").read().replace(os.path.join(out, n).encode(), b"{dir}")
same = mask("python") == mask("rust")
print("stdout", "same" if same else f"DIFFERS: diff {out}/python.out {out}/rust.out")
print("kept in", out)
if not a.seconds:
    sys.exit(0 if same and result["python"][0] == result["rust"][0] else 1)
