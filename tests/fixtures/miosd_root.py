"""A machine in a temporary folder: miosd starts with that folder as its root (chroot), so a tool finds stand-ins and
files at the absolute paths it uses on a real machine and reaches nothing else. Root needs no namespace; anyone else
gets one of their own."""
# AI-hint: Test helper: runs a tool compiled into miosd with a temporary folder as its root, with shell stand-ins for the programs it starts.
# AI-related: tools/lib/miosd.sh, usr/lib/mios/test_mios_people.py, usr/lib/mios/test_mios_owui_accounts.py, tests/test-database-signin.py
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
# miosd.sh ends with exec: naming its choice instead keeps the one place that knows which build to use.
FIND = 'exec() { echo "$1"; builtin exit 0; }; launcher=$1; shift; . "$launcher"'


def miosd(tool):
    """The build that tools/lib/miosd.sh starts for this tool; the test is skipped where there is none."""
    found = subprocess.run(["bash", "-c", FIND, "find", str(REPO / "tools/lib/miosd.sh"), tool], capture_output=True, text=True)
    if found.returncode == 127:
        raise unittest.SkipTest(found.stderr.strip())
    if found.returncode:
        raise RuntimeError(found.stderr)
    return found.stdout.strip()


class Root:
    def __init__(self, tool):
        self.path = Path(tempfile.mkdtemp(prefix="miosd-root-", dir=os.environ.get("TMPDIR")))
        self.path.chmod(0o755)
        self.install(miosd(tool), "/usr/bin/miosd")
        for name in ("sh", "cat", "env"):
            self.install(shutil.which(name), f"/bin/{name}")
        self.write("/etc/passwd", "root:x:0:0::/:/bin/sh\n")
        (self.path / "tmp").mkdir()
        # Only root may make a device; as files they read the same.
        self.write("/dev/null", "")
        self.at("/dev/urandom").write_bytes(os.urandom(4096))

    def at(self, name):
        return self.path / name.lstrip("/")

    def write(self, name, text, mode=0o644):
        to = self.at(name)
        to.parent.mkdir(parents=True, exist_ok=True)
        to.write_text(text, encoding="utf-8")
        to.chmod(mode)

    def install(self, program, name):
        """The program and the libraries it loads."""
        listed = subprocess.run(["ldd", program], capture_output=True, text=True).stdout
        libraries = {word for word in listed.split() if word.startswith("/")}
        for source, to in [(program, name), *((library, library) for library in libraries)]:
            if not self.at(to).exists():
                self.at(to).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(source, self.at(to))

    def program(self, name, body):
        """A stand-in: a shell script that has only `cat` besides the shell's own words."""
        self.write(name, "#!/bin/sh\n" + body + "\n", 0o755)

    def remove(self, *names):
        for name in names:
            to = self.at(name)
            shutil.rmtree(to) if to.is_dir() else to.unlink(missing_ok=True)

    def lines(self, name):
        return self.at(name).read_text(encoding="utf-8").splitlines() if self.at(name).exists() else []

    def command(self, tool, *args):
        enter = ["chroot"] if os.geteuid() == 0 else ["unshare", "--map-root-user", "--root"]
        return [shutil.which(enter[0], path=os.environ["PATH"] + ":/usr/sbin"), *enter[1:], str(self.path),
                "/usr/bin/miosd", "run", tool, *args]

    def run(self, tool, *args, env=(), timeout=60, **more):
        return subprocess.run(self.command(tool, *args), env={"PATH": "/usr/bin:/bin", **dict(env)}, text=True,
                              timeout=timeout, **{"stdin": subprocess.DEVNULL, "stdout": subprocess.PIPE,
                                                  "stderr": subprocess.PIPE, **more})

    def close(self):
        shutil.rmtree(self.path, ignore_errors=True)


def toml(tables):
    """{table: {key: value}} as TOML; JSON writes text, whole numbers, truth values and lists of them the same way."""
    return "".join(f"[{name}]\n" + "".join(f"{key} = {json.dumps(value, ensure_ascii=False)}\n" for key, value in rows.items())
                   for name, rows in tables.items())
