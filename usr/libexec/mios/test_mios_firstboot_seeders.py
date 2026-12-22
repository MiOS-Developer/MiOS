#!/usr/bin/env python3
# AI-hint: Two-sided verification test suite for firstboot seeder ordering and degradation reporting (task_3434).
# AI-related: usr/lib/systemd/system/mios-ai-firstboot.service, usr/lib/systemd/system/mios-forgejo-runner-firstboot.service, usr/libexec/mios/seed-db-config.py, tests/fixtures/miosd_root.py, usr/libexec/mios/mios-ai-firstboot, usr/libexec/mios/mios-forgejo-runner-firstboot.sh
# AI-functions: check_ordering, check_seed_db_config, check_seed_rows_secret_free, check_runner, check_ai_firstboot, check_no_dev_fallbacks, check_missing_venv, TestFirstbootSeedersTwoSided, TestAiFirstbootBakeNotFetch
"""Two-sided verification controls for Task task_3434.

WHEN forgejo/pgvector are unavailable THE SYSTEM SHALL order firstboot
seeders after them and surface the degradation instead of silently skipping.

Each check_* function RUNS the code under test against a scratch fixture and
returns the violations it observed. The positive controls require an empty
list from the shipped files; every negative control plants the pre-fix defect
in a scratch copy and requires the SAME function to name it. Nothing reads the
host: scripts run with their host paths rewritten into the scratch directory,
an empty PATH where they would otherwise find host tools, ambient MIOS_*
scrubbed, and pgvector pointed at a port nobody listens on or at a server that
only writes down the rows it is given.
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, "..", "..", ".."))
_UNITS = os.path.join(_ROOT, "usr", "lib", "systemd", "system")
_LIB = os.path.join(_ROOT, "usr", "lib", "mios")
_TOML = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
_RUNNER = os.path.join(_HERE, "mios-forgejo-runner-firstboot.sh")
_AI_FIRSTBOOT = os.path.join(_HERE, "mios-ai-firstboot")
_GIT_ROOT_INIT = os.path.join(_HERE, "git-root-init.sh")
_ORDERING = {
    "mios-ai-firstboot.service": "mios-pgvector.service",
    "mios-forgejo-runner-firstboot.service": "mios-forge-firstboot.service",
}


sys.path[:0] = [_LIB, os.path.join(_ROOT, "tests", "fixtures")]
import mios_toml  # noqa: E402
import miosd_root  # noqa: E402


def _read(path: str) -> str:
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _write(path: str, text: str) -> str:
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    return path


def _clean_env(**extra: str) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") and k != "PYTHONPATH"}
    env.update(extra)
    return env


def _unit_list(unit_text: str, key: str) -> list[str]:
    out: list[str] = []
    in_unit = False
    for line in unit_text.splitlines():
        s = line.strip()
        if s.startswith("["):
            in_unit = s == "[Unit]"
        elif in_unit and s.startswith(key + "="):
            out += s.split("=", 1)[1].split()
    return out


def check_ordering(units: dict[str, str], toml_units: dict) -> list[str]:
    """Each seeder is ordered After= and Wants= its dependency, in unit AND SSOT."""
    errors: list[str] = []
    for unit, dep in _ORDERING.items():
        for key in ("After", "Wants"):
            if dep not in _unit_list(units[unit], key):
                errors.append(f"{unit}: {key}= lacks {dep}")
            if dep not in str(toml_units.get(unit, {}).get("Unit", {}).get(key, "")).split():
                errors.append(f'[units."{unit}".Unit] {key} lacks {dep}')
    return errors


def _seeder(scratch: str, after: str = "") -> str:
    """The installed seed-db-config.py as a script: the program in this checkout's miosd, then `after`."""
    miosd = miosd_root.miosd("seed-db-config.py")
    path = _write(os.path.join(scratch, "seed-db-config.py"),
                  f'#!/bin/sh\n: "${{MIOS_TOML:={_TOML}}}"\nexport MIOS_TOML\n"{miosd}" run seed-db-config.py "$@"\n{after}')
    os.chmod(path, 0o755)
    return path


def check_seed_db_config(script: str) -> list[str]:
    """Without a database, seed-db-config must fail and say DEGRADED."""
    r = subprocess.run([script], capture_output=True, text=True, timeout=60,
                       env=_clean_env(MIOS_PGVECTOR_HOST="127.0.0.1", MIOS_PORTS_PGVECTOR=str(_closed_port())))
    errors = []
    if r.returncode != 1:
        errors.append(f"seed-db-config exited {r.returncode} without a database, want 1")
    if "DEGRADED: database seeding failed (pgvector unavailable)" not in r.stdout + r.stderr:
        errors.append(f"seed-db-config did not report DEGRADED without a database: {r.stderr}")
    return errors


def _run_runner(script: str, scratch: str, token: str | None, sentinel: bool) -> subprocess.CompletedProcess:
    root = os.path.join(scratch, "runner-root")
    shutil.rmtree(root, ignore_errors=True)
    os.makedirs(os.path.join(root, "forge-runner"))
    os.makedirs(os.path.join(root, "bin"))
    token_file = os.path.join(root, "runner-token")
    if token is not None:
        _write(token_file, token)
    if sentinel:
        _write(os.path.join(root, "forge-runner", ".runner"), "{}\n")
    text = (_read(script)
            .replace("/srv/mios/forge-runner", os.path.join(root, "forge-runner"))
            .replace("/etc/mios/forge/runner-token", token_file))
    # An empty PATH: no host miosd, podman or forgejo-runner can be reached.
    return subprocess.run(["/bin/bash", "-c", text], capture_output=True, text=True, timeout=60,
                          env=_clean_env(PATH=os.path.join(root, "bin")))


def check_runner(script: str, scratch: str) -> list[str]:
    """No token -> exit non-zero and say DEGRADED; registered -> exit 0, no-op."""
    errors = []
    for label, token in (("missing token", None), ("empty token", "FORGEJO_RUNNER_REGISTRATION_TOKEN=\n")):
        r = _run_runner(script, scratch, token, sentinel=False)
        if r.returncode == 0:
            errors.append(f"runner-firstboot exited 0 with {label}")
        if "DEGRADED" not in r.stderr:
            errors.append(f"runner-firstboot did not report DEGRADED with {label}")
    r = _run_runner(script, scratch, None, sentinel=True)
    if r.returncode != 0 or "nothing to do" not in r.stdout:
        errors.append(f"runner-firstboot did not no-op on an existing sentinel (exit {r.returncode})")
    return errors


def _closed_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def _ai_fixture(script: str, scratch: str, db_block: bool) -> str:
    """The DB-seed block (optional) + the sentinel decision of mios-ai-firstboot."""
    text = _read(script)
    seed = text[text.index("_db_seed_ok=1\n"):text.index('FBLIST="')]
    decide = text[text.index("_db_ok=1\n"):]
    seed = (seed.replace('"$(cd "$(dirname "$0")" && pwd)/../../lib/mios"', '"' + _LIB + '"')
                .replace("/usr/libexec/mios/seed-db-config.py", _seeder(scratch)))
    venv = os.path.join(scratch, "venv")
    os.makedirs(os.path.join(venv, "bin"), exist_ok=True)
    hermes = _write(os.path.join(venv, "bin", "hermes"), "#!/bin/sh\n")
    os.chmod(hermes, 0o755)
    head = "log(){ echo \"[mios-ai-firstboot] $*\"; }\n"
    if not db_block:
        seed = "_db_seed_ok=1\n_db_config_ok=1\n"
    body = (head + seed + f'VENV="{venv}"\n_ggufs_ok=1\n_vllm_ok=1\n'
            + decide.replace("/var/lib/mios/.ai-firstboot-done", os.path.join(scratch, ".ai-firstboot-done")))
    return body


def check_ai_firstboot(script: str, scratch: str) -> list[str]:
    """pgvector down -> DEGRADED, exit 0 (degrade open), and NO sentinel."""
    errors = []
    sentinel = os.path.join(scratch, ".ai-firstboot-done")
    env = _clean_env(MIOS_PORTS_PGVECTOR=str(_closed_port()), MIOS_PG_WAIT_RETRIES="1")

    # Fixture sanity: with the DB healthy the same decision block DOES write it.
    if os.path.exists(sentinel):
        os.remove(sentinel)
    r = subprocess.run(["bash", "-c", _ai_fixture(script, scratch, db_block=False)],
                       capture_output=True, text=True, timeout=60, env=env)
    if not os.path.exists(sentinel):
        errors.append(f"fixture vacuous: a healthy run wrote no sentinel (exit {r.returncode}) {r.stdout}")
        return errors
    os.remove(sentinel)

    r = subprocess.run(["bash", "-c", _ai_fixture(script, scratch, db_block=True)],
                       capture_output=True, text=True, timeout=120, env=env)
    out = r.stdout + r.stderr
    if r.returncode != 0:
        errors.append(f"ai-firstboot exited {r.returncode} with pgvector down; it must degrade open")
    if "DEGRADED: pgvector port not ready" not in out:
        errors.append("ai-firstboot did not report pgvector DEGRADED")
    if "db=skipped/degraded" not in out:
        errors.append("ai-firstboot's summary did not name the degraded database")
    if os.path.exists(sentinel):
        errors.append("ai-firstboot wrote its done-sentinel although database seeding was skipped")
    return errors


# Law 12: what a booted bootc host must never do at first boot, by name.
_DEV_FALLBACKS = (
    (re.compile(r"\b(?:dnf5?|yum|microdnf|rpm-ostree)\b[^\n]*\binstall\b"), "package install"),
    (re.compile(r"/mnt/"), "developer /mnt/ path"),
    (re.compile(r"\bpip3?\b[^\n]*\binstall\b(?![^\n]*--no-index)"), "network pip install"),
    (re.compile(r"72-hermes-agent\.sh"), "build stage run at first boot"),
    (re.compile(r"\bpodman\s+run\b[^\n]*\btar\b"), "venv copied out of an image"),
)


def check_no_dev_fallbacks(script: str) -> list[str]:
    """Static: no line of the script outside a comment carries a developer fallback."""
    errors = []
    for n, line in enumerate(_read(script).splitlines(), 1):
        if line.lstrip().startswith("#"):
            continue
        for rx, what in _DEV_FALLBACKS:
            if rx.search(line):
                errors.append(f"line {n}: {what}: {line.strip()}")
    return errors


def check_missing_venv(script: str, scratch: str) -> list[str]:
    """Missing venv -> logged as missing, no installer or image tool runs, exit 0, no sentinel."""
    text = _read(script)
    venv_block = text[text.index("_models_new=0\n"):text.index('if [ "$PULLS" != false ] && [ ! -f "${MODELS}/.ready" ]')]
    decide = text[text.index("_db_ok=1\n"):]
    sentinel = os.path.join(scratch, ".ai-firstboot-done")
    calls = os.path.join(scratch, "installer-calls")
    stubs = os.path.join(scratch, "stub-bin")
    os.makedirs(stubs, exist_ok=True)
    for tool in ("dnf", "dnf5", "yum", "microdnf", "rpm-ostree", "pip", "pip3", "podman", "python3.13"):
        os.chmod(_write(os.path.join(stubs, tool), f'#!/bin/sh\necho "{tool} $*" >> "{calls}"\n'), 0o755)
    body = ('log(){ echo "[mios-ai-firstboot] $*"; }\n'
            f'VENV="{os.path.join(scratch, "absent-venv")}"\n' + venv_block
            + "_db_seed_ok=1\n_db_config_ok=1\n_ggufs_ok=1\n_vllm_ok=1\nVLLM_MODEL=\n"
            + decide.replace("/var/lib/mios/.ai-firstboot-done", sentinel))
    env = _clean_env(PATH=stubs + os.pathsep + os.environ.get("PATH", "/usr/bin:/bin"))
    r = subprocess.run(["bash", "-c", body], capture_output=True, text=True, timeout=60, env=env)
    out = r.stdout + r.stderr
    errors = []
    if r.returncode != 0:
        errors.append(f"ai-firstboot exited {r.returncode} with the venv missing; it must degrade open")
    if "agent venv missing" not in out:
        errors.append("ai-firstboot did not log the missing agent venv")
    if "venv=missing" not in out:
        errors.append("ai-firstboot's summary did not name the missing venv")
    if os.path.exists(calls):
        errors.extend(f"ai-firstboot ran {c}" for c in _read(calls).splitlines())
    if os.path.exists(sentinel):
        errors.append("ai-firstboot wrote its done-sentinel without a venv")
    return errors


def _digest(paths: list[str]) -> str:
    h = hashlib.sha256()
    for p in paths:
        with open(p, "rb") as f:
            h.update(p.encode() + b"\0" + f.read())
    return h.hexdigest()


class TestFirstbootSeedersTwoSided(unittest.TestCase):
    def setUp(self) -> None:
        self.unit_paths = {u: os.path.join(_UNITS, u) for u in _ORDERING}
        self.watched = list(self.unit_paths.values()) + [_TOML, _RUNNER, _AI_FIRSTBOOT]
        self.before = _digest(self.watched)
        with open(_TOML, "rb") as f:
            self.toml_units = tomllib.load(f)["units"]
        self.units = {u: _read(p) for u, p in self.unit_paths.items()}
        self.scratch = tempfile.mkdtemp(prefix="t1141_")

    def tearDown(self) -> None:
        shutil.rmtree(self.scratch, ignore_errors=True)
        self.assertEqual(_digest(self.watched), self.before, "real tree mutated during test")

    def _plant(self, src: str, old: str, new: str, count: int = -1) -> str:
        text = _read(src)
        self.assertIn(old, text, f"plant anchor missing from {os.path.basename(src)}")
        path = _write(os.path.join(self.scratch, "planted-" + os.path.basename(src)), text.replace(old, new, count))
        os.chmod(path, 0o755)
        return path

    # -- positive controls: the shipped files --------------------------------
    def test_positive_ordering(self) -> None:
        self.assertEqual(check_ordering(self.units, self.toml_units), [])

    def test_positive_seed_db_config(self) -> None:
        self.assertEqual(check_seed_db_config(_seeder(self.scratch)), [])

    def test_positive_runner(self) -> None:
        self.assertEqual(check_runner(_RUNNER, self.scratch), [])

    def test_positive_ai_firstboot(self) -> None:
        self.assertEqual(check_ai_firstboot(_AI_FIRSTBOOT, self.scratch), [])

    # -- negative controls: each pre-fix defect, named by the same check -----
    def test_negative_ordering(self) -> None:
        units = dict(self.units)
        units["mios-ai-firstboot.service"] = re.sub(r"\s*mios-pgvector\.service", "", units["mios-ai-firstboot.service"])
        self.assertEqual(check_ordering(units, self.toml_units),
                         ["mios-ai-firstboot.service: After= lacks mios-pgvector.service",
                          "mios-ai-firstboot.service: Wants= lacks mios-pgvector.service"])

    def test_negative_seed_db_config_silent(self) -> None:
        self.assertIn("seed-db-config exited 0 without a database, want 1",
                      check_seed_db_config(_seeder(self.scratch, after="exit 0\n")))

    def test_negative_runner_silent(self) -> None:
        text = _read(_RUNNER)
        planted_text, n = re.subn(r"(DEGRADED[^\n]*\n\s*)exit 1", r"\1exit 0", text)
        self.assertEqual(n, 2, "plant must silence both DEGRADED branches")
        planted = _write(os.path.join(self.scratch, "planted-runner.sh"), planted_text)
        errs = check_runner(planted, self.scratch)
        self.assertIn("runner-firstboot exited 0 with missing token", errs)
        self.assertIn("runner-firstboot exited 0 with empty token", errs)

    def test_negative_ai_firstboot_sentinel_ungated(self) -> None:
        planted = self._plant(_AI_FIRSTBOOT, ' && [ "$_db_ok" -eq 1 ]', "", 1)
        self.assertIn("ai-firstboot wrote its done-sentinel although database seeding was skipped",
                      check_ai_firstboot(planted, self.scratch))

    def test_negative_ai_firstboot_silent_skip(self) -> None:
        # Both DB seeders swallow their failure: the pre-fix "silently skip".
        planted = self._plant(_AI_FIRSTBOOT, "then\n    _db_seed_ok=0", "then\n    _db_seed_ok=1")
        planted = self._plant(planted, "        _db_config_ok=0\n", "        _db_config_ok=1\n")
        errs = check_ai_firstboot(planted, self.scratch)
        self.assertIn("ai-firstboot wrote its done-sentinel although database seeding was skipped", errs)



class TestAiFirstbootBakeNotFetch(unittest.TestCase):
    """mios-ai-firstboot carried developer fallbacks a booted image cannot run (Day-0 audit 3.1)."""

    def setUp(self) -> None:
        self.before = _digest([_AI_FIRSTBOOT])
        self.scratch = tempfile.mkdtemp(prefix="aifb_")

    def tearDown(self) -> None:
        shutil.rmtree(self.scratch, ignore_errors=True)
        self.assertEqual(_digest([_AI_FIRSTBOOT]), self.before, "real tree mutated during test")

    def _plant(self, old: str, new: str) -> str:
        text = _read(_AI_FIRSTBOOT)
        self.assertIn(old, text, "plant anchor missing from mios-ai-firstboot")
        return _write(os.path.join(self.scratch, "planted-mios-ai-firstboot"), text.replace(old, new, 1))

    def test_positive_no_dev_fallbacks(self) -> None:
        self.assertEqual(check_no_dev_fallbacks(_AI_FIRSTBOOT), [])

    def test_positive_missing_venv_degrades_open(self) -> None:
        self.assertEqual(check_missing_venv(_AI_FIRSTBOOT, self.scratch), [])

    def test_negative_each_fallback_is_named(self) -> None:
        anchor = 'if [ ! -x "${VENV}/bin/hermes" ]; then\n'
        for line, what in (
                ("dnf install -y python3.13 python3.13-devel", "package install"),
                ("bash /mnt/c/MiOS/automation/72-hermes-agent.sh", "developer /mnt/ path"),
                ("pip install hermes-agent", "network pip install"),
                ('podman run --rm "$_img" tar -C /usr/lib/mios/agents -cf - .venv', "venv copied out of an image")):
            with self.subTest(what=what):
                planted = self._plant(anchor, anchor + "    " + line + "\n")
                errs = check_no_dev_fallbacks(planted)
                self.assertTrue(any(what in e and line in e for e in errs), errs)

    def test_negative_dnf_install_runs_and_is_named(self) -> None:
        planted = self._plant('if [ ! -x "${VENV}/bin/hermes" ]; then\n',
                              'if [ ! -x "${VENV}/bin/hermes" ]; then\n'
                              '    dnf install -y python3.13 python3.13-devel >/dev/null 2>&1\n')
        self.assertIn("ai-firstboot ran dnf install -y python3.13 python3.13-devel",
                      check_missing_venv(planted, self.scratch))


def _seeded(toml: str) -> dict[tuple[str, str], object]:
    """{(scope, key): value}: the config_kv rows that seed-db-config.py gives a server for this file. The server
    speaks as much of the PostgreSQL protocol as that takes, and hangs up when the next table begins."""
    rows: dict[tuple[str, str], object] = {}
    types = {"system_config": (25, 3802, 25), "config_kv": (25, 25, 3802, 25)}      # 25 is text, 3802 is jsonb

    def answer(server: socket.socket) -> None:
        conn = server.accept()[0]
        with conn, conn.makefile("rb") as sent, conn.makefile("wb") as out:
            def say(kind: bytes, body: bytes = b"") -> None:
                out.write(kind + struct.pack("!I", len(body) + 4) + body)

            def ready() -> None:
                say(b"Z", b"I")
                out.flush()
            sent.read(struct.unpack("!I", sent.read(4))[0] - 4)
            say(b"R", struct.pack("!I", 0))
            ready()
            tables: dict[bytes, str] = {}
            while kind := sent.read(1):
                body = sent.read(struct.unpack("!I", sent.read(4))[0] - 4)
                if kind == b"Q":
                    say(b"C", b"BEGIN\0")
                    ready()
                elif kind == b"P":
                    name, sql = body.split(b"\0")[:2]
                    table = re.match(rb"INSERT INTO (\w+)", sql)[1].decode()
                    if table not in types:
                        return
                    tables[name] = table
                    say(b"1")
                elif kind == b"D":
                    oids = types[tables[body[1:].split(b"\0")[0]]]
                    say(b"t", struct.pack(f"!H{len(oids)}I", len(oids), *oids))
                    say(b"n")
                elif kind == b"B":
                    name, rest = body.split(b"\0", 2)[1:]
                    at = 2 + 2 * struct.unpack_from("!H", rest)[0] + 2
                    values = []
                    for _ in range(struct.unpack_from("!H", rest, at - 2)[0]):
                        size, at = struct.unpack_from("!i", rest, at)[0], at + 4
                        values.append(rest[at:at + size])
                        at += size
                    if tables[name] == "config_kv":
                        rows[values[0].decode(), values[1].decode()] = json.loads(values[2][1:])    # the first byte is jsonb's version
                    say(b"2")
                elif kind == b"E":
                    say(b"C", b"INSERT 0 1\0")
                elif kind == b"C":
                    say(b"3")
                elif kind == b"S":
                    ready()

    with tempfile.TemporaryDirectory() as d, socket.create_server(("127.0.0.1", 0)) as server:
        server.settimeout(60)
        worker = threading.Thread(target=answer, args=(server,), daemon=True)
        worker.start()
        r = subprocess.run([_seeder(d)], capture_output=True, text=True, timeout=60, env=_clean_env(
            MIOS_TOML=toml, MIOS_PGVECTOR_HOST="127.0.0.1", MIOS_PORTS_PGVECTOR=str(server.getsockname()[1])))
        worker.join(5)
    if "INFO: config_kv seeded." not in r.stderr:
        raise AssertionError(f"seed-db-config stored no config_kv (exit {r.returncode}): {r.stderr}")
    return rows


def _ssot() -> tuple[dict, set[str]]:
    """mios.toml and the paths in it that [security.secret_keys] names."""
    with open(_TOML, "rb") as fh:
        data = tomllib.load(fh)
    return data, set(mios_toml.secret_projection(data)[0])


def _get(value: object, path: list[str]) -> object:
    for part in path:
        value = value.get(part) if isinstance(value, dict) else None
    return value


def check_seed_rows_secret_free(rows: dict) -> list[str]:
    """Every SSOT path that projects to a [security.secret_keys] name must be absent from the config_kv rows."""
    errors = []
    for dotted in sorted(_ssot()[1]):
        scope, key, *rest = dotted.split(".")
        if (scope, key) in rows and (not rest or _get(rows[scope, key], rest) is not None):
            errors.append(f"config_kv seeds the secret {dotted}")
    return errors


class TestSeedNoSecret(unittest.TestCase):
    """[security.secret_keys] credentials never become config_kv rows."""

    def test_positive_repo_ssot(self) -> None:
        rows = _seeded(_TOML)
        self.assertEqual(check_seed_rows_secret_free(rows), [])
        data, paths = _ssot()
        self.assertIn("identity.default_password", paths, "the check would be vacuous")

        def kept(value: object, path: str) -> object:
            if not isinstance(value, dict):
                return value
            return {k: kept(v, f"{path}.{k}") for k, v in value.items() if f"{path}.{k}" not in paths}
        # The seeder withholds exactly the resolver's paths: everything else is stored as written.
        for (scope, key), value in rows.items():
            self.assertEqual(value, kept(data[scope], scope)[key], (scope, key))
        for scope in {scope for scope, _ in rows} - {"verbs"}:
            self.assertEqual({k for s, k in rows if s == scope}, set(kept(data[scope], scope)), scope)

    def test_negative_filter_dropped(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            # Without its names in the list the program takes the password for an ordinary setting.
            text = _read(_TOML)
            start = text.index("\n[security.secret_keys]\n")
            end = text.index("\n[", start + 1)
            names, n = re.subn(r'"MIOS_(IDENTITY_)?DEFAULT_PASSWORD"', '"MIOS_NO_SUCH_KEY"', text[start:end])
            self.assertGreater(n, 0, "the list does not name the password")
            planted = _write(os.path.join(d, "mios.toml"), text[:start] + names + text[end:])
            self.assertIn("config_kv seeds the secret identity.default_password",
                          check_seed_rows_secret_free(_seeded(planted)))


def check_seed_section_coverage(toml: str = _TOML) -> list[str]:
    """Every top-level SSOT section must reach the database: seeded into config_kv, or seeded by name by a
    dedicated path (verbs, packages)."""
    seeded = {scope for scope, _ in _seeded(toml)} | {"verbs", "packages"}
    with open(toml, "rb") as fh:
        data = tomllib.load(fh)
    return [f"Section '{s}' is not handled by seed-db-config.py" for s in data if s not in seeded]


class TestSeedSectionCoverage(unittest.TestCase):
    """[shared_login], [k3s] and [ide] were SSOT sections the seeder never reached."""

    def test_positive_repo_ssot(self) -> None:
        self.assertEqual(check_seed_section_coverage(), [])

    def test_negative_unlisted_section(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            planted = _write(os.path.join(d, "mios.toml"), _read(_TOML) + "\n[no_such_section]\na = 1\n")
            errors = check_seed_section_coverage(planted)
            self.assertIn("Section 'no_such_section' is not handled by seed-db-config.py", errors)
            for section in ("shared_login", "k3s", "ide"):
                self.assertNotIn(f"Section '{section}' is not handled by seed-db-config.py", errors)


class TestPeopleSeed(unittest.TestCase):
    """At every start mios.toml wrote its people over the ones in PostgreSQL."""

    def seed(self, owners: str) -> dict[str, str]:
        """{first parameter: its SQL} of one run, with `owners` rows of the owner in PostgreSQL."""
        program = _read(_AI_FIRSTBOOT).split("<<'PY_SEED'\n", 1)[1].split("\nPY_SEED", 1)[0]
        with tempfile.TemporaryDirectory() as d, socket.create_server(("127.0.0.1", 0)) as server:
            sent, image = os.path.join(d, "sent"), _write(os.path.join(d, "people.json"), "[]")
            client = _write(os.path.join(d, "client"), "import sys\nif '--exec-json' in sys.argv:\n"
                            f"    open({sent!r}, 'w').write(sys.stdin.read())\nelse:\n    print({owners!r})\n")
            # The vendor SSOT bakes no credential (default_password = ""); a host layer supplies it.
            host = _write(os.path.join(d, "host.toml"), '[identity]\ndefault_password = "fixture"\n[autounattend]\nautologon_enable = false\n[[autounattend.accounts]]\nname = "guest"\npassword = "fixture"\n')
            program = program.replace("/usr/libexec/mios/mios-pg-query", client).replace(
                "import mios_access\n", f"import mios_access; mios_access.IMAGE_LIST = {image!r}\n")
            done = subprocess.run([sys.executable, "-c", program, _LIB], capture_output=True, text=True, timeout=120, env=_clean_env(
                MIOS_VENDOR_TOML=_TOML, MIOS_HOST_TOML=host, MIOS_PORTS_PGVECTOR=str(server.getsockname()[1])))
            self.assertEqual(done.returncode, 0, done.stderr)
            return {s["params"][0]: s["sql"] for s in json.loads(_read(sent))["statements"] if "INTO account " in s["sql"]}

    def test_after_the_first_start_the_database_decides(self) -> None:
        new, known = self.seed("0"), self.seed("1")
        # Only the image's people list ('[]' here) is new: [[autounattend.accounts]] are Windows setup accounts, never
        # rows of the login database (#239: people come from [users.<name>], which mios-people renders).
        self.assertEqual(set(new) - set(known), {"[]"})
        self.assertNotIn("guest", new, "an unattended-Windows-setup account became a login database row")
        for name, sql in known.items():
            for column in ("groups", "is_admin", "enabled"):
                self.assertEqual(f"{column} = COALESCE(account.{column}," in sql, not name.startswith("agent-"), (name, column))


class TestHermesFirstboot(unittest.TestCase):
    def test_a_graphics_driver_that_does_not_answer_counts_as_no_graphics_memory(self) -> None:
        with open(os.path.join(_HERE, "mios-hermes-firstboot")) as source:
            text = source.read()
        detect = text[text.index("_vram_gb=0\n"):text.index('_AI_MODEL_RESOLVED="$_AI_MODEL_DEFAULT"')]
        script = f"set -euo pipefail; nvidia-smi() {{ return 9; }}\n{detect}\necho $_vram_gb"
        run = subprocess.run(["/bin/bash", "-c", script], env={"PATH": "/usr/bin"}, capture_output=True, text=True)
        self.assertEqual((run.returncode, run.stdout), (0, "0\n"), run.stderr)


class TestScopedStartupMigrations(unittest.TestCase):
    # The code-server last-folder repair left with code-server: mios-agents serves no editor, and
    # the IDE opens [ide].open explicitly (src/mios-rs/miosd/src/ide.rs).

    def test_wsl_marker_never_follows_a_link_or_truncates_existing_data(self):
        text=_read(os.path.join(_HERE,"wsl-early"));body=text.split("_mark_wsl() {",1)[1].split("\nif [[ ! -f /proc/",1)[0]
        with tempfile.TemporaryDirectory(prefix="mios-wsl-marker-") as root:
            marker=os.path.join(root,"marker");target=os.path.join(root,"target")
            def run():return subprocess.run(["bash","-c","_mark_wsl() {"+body+'\n_mark_wsl "$1"',"fixture",marker],capture_output=True,text=True)
            self.assertEqual(run().returncode,0);_write(marker,"keep")
            self.assertEqual(run().returncode,0);self.assertEqual(_read(marker),"keep")
            os.unlink(marker);_write(target,"untouched");os.symlink(target,marker)
            self.assertNotEqual(run().returncode,0);self.assertEqual(_read(target),"untouched")


class TestRootGitImageActivation(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory(prefix="mios-root-git-fixture-")
        self.base=Path(self.temp.name);self.root=self.base/"root";self.root.mkdir()
        self.store=self.base/"persistent"/"root-git";self.source=self.base/"source";self.source.mkdir()
        self.repo=self.base/"repo";self.repo.mkdir()
        self.git(self.repo,"init","-q","--initial-branch=main")
        (self.repo/"tracked").write_text("source\n")
        self.git(self.repo,"add","tracked")
        self.git(self.repo,"-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","-qm","seed")
        self.commit=self.git(self.repo,"rev-parse","HEAD").stdout.strip()
        self.tree=self.git(self.repo,"rev-parse","HEAD^{tree}").stdout.strip()
        self.seed=self.source/"git-seed";(self.seed/"objects/pack").mkdir(parents=True);(self.seed/"refs/heads").mkdir(parents=True)
        result=self.git(self.repo,"-c","pack.writeReverseIndex=false","pack-objects",str(self.seed/"objects/pack/pack"),"--revs",input=self.commit+"\n")
        name="pack-"+result.stdout.strip()
        (self.seed/"HEAD").write_text("ref: refs/heads/main\n")
        for rel in ("refs/heads/main","shallow"):(self.seed/rel).write_text(self.commit+"\n")
        for path in self.seed.rglob("*"):path.chmod(0o755 if path.is_dir() else 0o644)
        self.marker="gitdir: "+str(self.store)+"\n"
        self.receipt={"schema":1,"commit":self.commit,"tree":self.tree,"pack_sha256":{name+ext:hashlib.sha256((self.seed/"objects/pack"/(name+ext)).read_bytes()).hexdigest() for ext in (".pack",".idx")},"root_git":{"metadata_path":str(self.store),"gitfile_sha256":hashlib.sha256(self.marker.encode()).hexdigest(),"gitfile_installed":True}}
        self.write_receipt();(self.root/".git").write_text(self.marker)
        (self.root/"tracked").write_text("installed binary preserved\n");(self.root/"local").write_text("local state\n")
        self.program=_read(os.path.join(_HERE,"git-root-init.sh")).split("<<'PYROOT'\n",1)[1].split("\nPYROOT",1)[0]

    def tearDown(self):self.temp.cleanup()
    def git(self, root, *args, **kwargs):
        return subprocess.run(["git","-c","safe.directory="+str(root),"-C",str(root),*args],capture_output=True,text=True,check=True,timeout=20,**kwargs)
    def write_receipt(self):(self.source/"revision.json").write_text(json.dumps(self.receipt))
    def run_helper(self, forge_url="http://127.0.0.1:8317"):
        return subprocess.run([sys.executable,"-c",self.program,str(self.root),str(self.store),str(self.source),"forge","fixture","mios",forge_url],capture_output=True,text=True,timeout=30)
    def assert_failed_preserved(self, forge_url="http://127.0.0.1:8317"):
        before={p.name:p.read_bytes() for p in self.root.iterdir() if p.is_file()}
        result=self.run_helper(forge_url);self.assertNotEqual(result.returncode,0,result.stdout)
        self.assertEqual(before,{p.name:p.read_bytes() for p in self.root.iterdir() if p.is_file()})
        self.assertFalse(self.store.exists());self.assertFalse(list(self.store.parent.glob(".mios-root-git-*")))

    def test_exact_image_pointer_activates_without_checkout_and_is_idempotent(self):
        before=(self.root/"tracked").read_bytes();result=self.run_helper();self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(self.git(self.root,"rev-parse","HEAD").stdout.strip(),self.commit)
        self.assertEqual(self.git(self.root,"show","HEAD:tracked").stdout,"source\n")
        self.assertEqual((self.root/"tracked").read_bytes(),before);self.assertEqual((self.root/"local").read_text(),"local state\n")
        index=(self.store/"index").read_bytes();config=(self.store/"config").read_bytes()
        self.assertEqual(self.run_helper().returncode,0);self.assertEqual((self.store/"index").read_bytes(),index);self.assertEqual((self.store/"config").read_bytes(),config)
        self.assertEqual(self.git(self.root,"remote","get-url","forge").stdout.strip(),"http://127.0.0.1:8317/fixture/mios.git")

    def test_mutable_root_missing_pointer_uses_same_verified_seed(self):
        (self.root/".git").unlink();result=self.run_helper();self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual((self.root/".git").read_text(),self.marker)

    def test_existing_dirty_repository_origin_index_and_history_survive(self):
        (self.root/".git").unlink();shutil.copytree(self.repo/".git",self.root/".git")
        self.git(self.root,"remote","add","origin","https://example.invalid/operator/original.git")
        self.git(self.root,"add","tracked")
        before=(self.root/".git/index").read_bytes();head=self.git(self.root,"rev-parse","HEAD").stdout
        shutil.rmtree(self.source)
        result=self.run_helper();self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual((self.root/".git/index").read_bytes(),before);self.assertEqual(self.git(self.root,"rev-parse","HEAD").stdout,head)
        self.assertEqual(self.git(self.root,"remote","get-url","origin").stdout.strip(),"https://example.invalid/operator/original.git")
        self.assertFalse(self.store.exists())

    def test_existing_arbitrary_gitfile_and_remote_conflict_are_preserved(self):
        (self.root/".git").write_text("gitdir: "+str(self.repo/".git")+"\n")
        self.git(self.root,"remote","add","forge","https://example.invalid/existing.git")
        before=(self.repo/".git/config").read_bytes();result=self.run_helper()
        self.assertNotEqual(result.returncode,0);self.assertEqual((self.repo/".git/config").read_bytes(),before)
        self.assertFalse(self.store.exists())

    def test_unrelated_push_url_is_never_replaced(self):
        self.assertEqual(self.run_helper().returncode,0)
        self.git(self.root,"config","remote.forge.pushurl","https://example.invalid/preserve.git")
        before=(self.store/"config").read_bytes();self.assertNotEqual(self.run_helper().returncode,0)
        self.assertEqual((self.store/"config").read_bytes(),before)

    def test_corrupt_pack_and_forged_provenance_fail_before_publication(self):
        for defect in ("digest","commit","tree","marker","installed","extra-dir","link"):
            with self.subTest(defect=defect):
                original=json.loads(json.dumps(self.receipt))
                extra=None
                if defect=="digest":self.receipt["pack_sha256"][next(iter(self.receipt["pack_sha256"]))]="0"*64
                elif defect in ("commit","tree"):self.receipt[defect]="0"*40
                elif defect=="marker":self.receipt["root_git"]["gitfile_sha256"]="0"*64
                elif defect=="installed":self.receipt["root_git"]["gitfile_installed"]=False
                elif defect=="extra-dir":extra=self.seed/"hooks";extra.mkdir()
                else:extra=self.seed/"config";extra.symlink_to(self.repo/".git/config")
                self.write_receipt();self.assert_failed_preserved()
                if extra is not None:extra.unlink() if extra.is_symlink() else extra.rmdir()
                self.receipt=original;self.write_receipt()

    def test_unprotected_source_ancestor_is_rejected(self):
        self.base.chmod(0o777)
        try:self.assert_failed_preserved()
        finally:self.base.chmod(0o700)

    def test_existing_store_without_image_pointer_is_not_adopted(self):
        (self.root/".git").unlink();self.store.mkdir(parents=True);(self.store/"local").write_text("preserve")
        self.assertNotEqual(self.run_helper().returncode,0);self.assertFalse((self.root/".git").exists());self.assertEqual((self.store/"local").read_text(),"preserve")

    def test_canonical_forge_address_is_used_when_it_resolves_to_loopback(self):
        result=self.run_helper("http://localhost:8317");self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(self.git(self.root,"remote","get-url","forge").stdout.strip(),"http://localhost:8317/fixture/mios.git")

    def test_non_loopback_or_malformed_forge_address_is_refused_before_any_write(self):
        for forge_url in ("http://192.0.2.1:8317","https://127.0.0.1:8317","http://127.0.0.1","http://127.0.0.1:8317/sub","http://u:p@127.0.0.1:8317"):
            with self.subTest(forge_url=forge_url):self.assert_failed_preserved(forge_url)


@unittest.skipUnless(os.geteuid()==0,"protected firstboot fixture requires root ownership")
class TestForgeFirstbootContract(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory(prefix="mios-forge-firstboot-fixture-");self.base=Path(self.temp.name)
        self.bin=self.base/"bin";self.bin.mkdir();self.sentinel=self.base/"state/done";self.runner=self.base/"forge/runner-token";self.calls=self.base/"calls"
        self.token="synthetic-fixture-registration-0123456789"
        values={"services.forge.admin_user":"fixture","ports.forge_http":"8317","network.loopback":"127.0.0.1","services.forge.initial_repo":"mios","units.forge":"mios-forge.service","units.forge_runner":"mios-forgejo-runner.service","services.forge.home":"/data/git","services.forge.app_ini":"/data/forgejo/conf/app.ini","services.forge.runner_instance_url":""}
        cred=self.bin/"credential"
        cred.write_text("#!/usr/bin/python3\nimport json,os,sys\nv="+repr(values)+"\nif sys.argv[1]=='get': print(v[sys.argv[2]])\nelse: sys.exit(int(os.environ.get('FIXTURE_CRED_FAIL','0')))\n");cred.chmod(0o755)
        for name,body in {"logger":"exit 0", "systemctl":'printf "%s\\n" "$*" >> "$FIXTURE_CALLS"',"podman":'printf "%s\\n" "$FIXTURE_TOKEN"'}.items():
            p=self.bin/name;p.write_text("#!/bin/bash\n"+body+"\n");p.chmod(0o755)
        self.script=_read(os.path.join(_HERE,"forge-firstboot.sh")).replace("/usr/libexec/mios/mios-credential",str(cred)).replace("/var/lib/mios/forge/.firstboot-done",str(self.sentinel)).replace("/etc/mios/forge",str(self.base/"forge")).replace("-g mios-forge","-g root")
        self.env=_clean_env(PATH=str(self.bin)+":/usr/bin:/bin",FIXTURE_CALLS=str(self.calls),FIXTURE_TOKEN=self.token)
    def tearDown(self):self.temp.cleanup()
    def run_script(self):return subprocess.run(["bash","-c",self.script],capture_output=True,text=True,timeout=15,env=self.env)
    def test_verified_bootstrap_private_runner_and_nonblocking_activation(self):
        result=self.run_script();self.assertEqual(result.returncode,0,result.stderr)
        self.assertTrue(self.sentinel.exists());self.assertEqual(self.runner.stat().st_mode&0o777,0o600)
        self.assertIn(self.token,self.runner.read_text());self.assertNotIn(self.token,result.stdout+result.stderr)
        self.assertEqual(self.calls.read_text().splitlines(),["start --no-block mios-forgejo-runner.service","start --no-block mios-git-root-init.service"])
        previous=self.runner.read_bytes();self.sentinel.unlink();self.env["FIXTURE_TOKEN"]="invalid"
        self.assertEqual(self.run_script().returncode,0);self.assertEqual(self.runner.read_bytes(),previous)
    def test_failed_credentials_never_register_or_mark_complete(self):
        self.env["FIXTURE_CRED_FAIL"]="1";result=self.run_script()
        self.assertNotEqual(result.returncode,0);self.assertFalse(self.sentinel.exists());self.assertFalse(self.runner.exists());self.assertFalse(self.calls.exists())
    def test_existing_link_conflict_or_duplicate_runner_values_fail_closed(self):
        self.runner.parent.mkdir();outside=self.base/"outside";outside.write_text("preserve")
        self.runner.symlink_to(outside);self.assertNotEqual(self.run_script().returncode,0);self.assertEqual(outside.read_text(),"preserve")
        self.runner.unlink();self.runner.write_text("FORGEJO_RUNNER_REGISTRATION_TOKEN="+self.token+"\nFORGEJO_INSTANCE_URL=http://127.0.0.1:8317/\nFORGEJO_INSTANCE_URL=http://other.invalid/\n");self.runner.chmod(0o600)
        before=self.runner.read_bytes();self.assertNotEqual(self.run_script().returncode,0);self.assertEqual(self.runner.read_bytes(),before);self.assertFalse(self.sentinel.exists())


class TestForgeBuildProvenance(unittest.TestCase):
    def run_recipe(self, version="17.0.2", source="v17.0.2", digest="sha256:"+"a"*64):
        text=_read(os.path.join(_HERE,"57-mios-sys-build.sh"))
        body=text.split("# Resolve latest stable once;",1)[1].split("# Update bound-images SBOM",1)[0]
        # Stop at the end of the scoped build call, before unrelated image inspection.
        body=body.split('SBOM_DIR=',1)[0]
        body=body.split("\n",1)[1]
        body=body.replace("/usr/bin/mios-bake-plan","fixture_latest").replace("sha256sum /usr/share/mios/forge/password-stdin.patch","sha256sum "+os.path.join(_ROOT,"usr/share/mios/forge/password-stdin.patch"))
        pre=r"""set -euo pipefail
log() { printf '%s\n' "$*"; }
fixture_latest() { if [[ "$1" == latest-git ]]; then printf '%s\n' "$TEST_REF"; else printf '%s\n' "$2"; fi; }
skopeo() { if [[ "$*" == *org.opencontainers.image.version* ]]; then printf '%s\n' "$TEST_VERSION"; else printf '%s\n' "$TEST_DIGEST"; fi; }
git() { printf '%s\trefs/tags/%s\n' 1111111111111111111111111111111111111111 "$TEST_REF"; }
build_image_with_retry() { printf 'BUILD'; printf ' <%s>' "$@"; printf '\n'; }
_forge_source=https://example.invalid/forge.git
_forge_base=example.invalid/forge:latest
_forge_builder=example.invalid/go:alpine
_forge_image=localhost/mios-forge:latest
_forge_jobs=1
_forge_memory=2g
_forge_go_memory=1400MiB
"""
        return subprocess.run(["bash","-c",pre+body],capture_output=True,text=True,timeout=10,env=_clean_env(TEST_REF=source,TEST_VERSION=version,TEST_DIGEST=digest))
    def test_matching_release_builds_with_immutable_inputs_and_limits(self):
        result=self.run_recipe();self.assertEqual(result.returncode,0,result.stderr)
        for required in ("BUILD <localhost/mios-forge:latest>","@sha256:"+"a"*64,"SOURCE_REF=v17.0.2","SOURCE_COMMIT="+"1"*40,"--cpu-quota=100000","--memory=2g","GO_MEMORY_LIMIT=1400MiB"):
            self.assertIn(required,result.stdout)
    def test_mismatched_or_nonstable_release_and_invalid_digest_never_build(self):
        for kwargs in ({"version":"17.0.1"},{"source":"v18.0.0-rc1"},{"digest":"latest"}):
            with self.subTest(kwargs=kwargs):
                result=self.run_recipe(**kwargs);self.assertNotEqual(result.returncode,0);self.assertNotIn("BUILD",result.stdout)


class TestGitRootInitForgeUrlResolution(unittest.TestCase):
    """Two-sided controls for git-root-init.sh PYURL SSOT resolution and mios_toml._tier_dirs."""

    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="mios-git-root-url-fixture-")
        self.base = Path(self.temp.name)
        self.absent = self.base / "absent"
        self.absent.mkdir()

    def tearDown(self) -> None:
        self.temp.cleanup()

    def _pyurl_block(self) -> str:
        text = _read(_GIT_ROOT_INIT)
        return text[text.index("_mios_lib="):text.index('\npython3 - "$root"')]

    def _hermetic_env(
        self,
        root: str | Path,
        *,
        home: str | None = None,
        xdg_config_home: str | None = "",
        host_toml: str | Path | None = None,
        resolver_native: str | None = "0",
        **extra: str,
    ) -> dict[str, str]:
        env = _clean_env(
            MIOS_TOML_ROOT=str(root),
            MIOS_DB_AUTHORITATIVE="0",
            MIOS_HOST_TOML=str(host_toml if host_toml is not None else self.absent / "host.toml"),
            MIOS_HOST_TOML_D=str(self.absent / "host.d"),
            MIOS_USER_TOML=str(self.absent / "user.toml"),
            MIOS_USER_TOML_D=str(self.absent / "user.d"),
            **extra,
        )
        if home is None:
            env.pop("HOME", None)
        else:
            env["HOME"] = home
        if xdg_config_home is None:
            env.pop("XDG_CONFIG_HOME", None)
        else:
            env["XDG_CONFIG_HOME"] = xdg_config_home
        if resolver_native is not None:
            env["MIOS_RESOLVER_NATIVE"] = resolver_native
        return env

    def _run_pyurl(
        self,
        env: dict[str, str],
        *,
        block: str | None = None,
        arg0: str = _GIT_ROOT_INIT,
    ) -> subprocess.CompletedProcess:
        snippet = "set -euo pipefail\n" + (block if block is not None else self._pyurl_block()) + '\nprintf "%s\\n" "$forge_url"\n'
        return subprocess.run(
            ["/bin/bash", "-c", snippet, arg0],
            capture_output=True,
            text=True,
            timeout=20,
            env=env,
        )

    def _make_scratch_root(self, name: str, vendor_toml: str) -> Path:
        root = self.base / name
        vendor = root / "usr" / "share" / "mios" / "mios.toml"
        vendor.parent.mkdir(parents=True, exist_ok=True)
        vendor.write_text(vendor_toml, encoding="utf-8")
        return root

    def test_pyurl_resolves_forge_url_under_minimal_systemd_env(self) -> None:
        scratch_root = self._make_scratch_root(
            "vendor-valid",
            '[ports.categories.forge]\nbase = 8400\nstride = 10\nmembers = ["forge_http"]\n'
            '[urls]\nforge = "http://localhost:${MIOS_PORTS_FORGE_HTTP}"\n',
        )
        for label, root in (("repo", _ROOT), ("scratch", scratch_root)):
            for native in ("0", None):
                with self.subTest(root=label, resolver_native=native):
                    res = self._run_pyurl(self._hermetic_env(root, home=None, xdg_config_home="", resolver_native=native))
                    self.assertEqual(res.returncode, 0, res.stderr)
                    self.assertEqual(res.stdout, "http://localhost:8400\n")

    def test_host_tier_override_propagates_through_pyurl(self) -> None:
        host_port = self.base / "host-port.toml"
        host_port.write_text('[ports.categories.forge]\nbase = 8500\nstride = 10\nmembers = ["forge_http"]\n', encoding="utf-8")
        host_url = self.base / "host-url.toml"
        host_url.write_text('[urls]\nforge = "http://127.0.0.1:8600"\n', encoding="utf-8")
        for host_toml, expected in ((host_port, "http://localhost:8500\n"), (host_url, "http://127.0.0.1:8600\n")):
            for native in ("0", None):
                with self.subTest(host_toml=host_toml.name, resolver_native=native):
                    res = self._run_pyurl(self._hermetic_env(_ROOT, host_toml=host_toml, resolver_native=native))
                    self.assertEqual(res.returncode, 0, res.stderr)
                    self.assertEqual(res.stdout, expected)

    def test_tier_dirs_respects_environ_home_empty_xdg_and_toml_root(self) -> None:
        env = _clean_env()
        env.pop("HOME", None)
        env["XDG_CONFIG_HOME"] = ""
        probe = (
            "import json, sys\n"
            f"sys.path.insert(0, {_LIB!r})\n"
            "import mios_toml\n"
            "cases = {\n"
            "  'custom_home': mios_toml._tier_dirs(environ={'HOME': '/tmp/custom-home', 'XDG_CONFIG_HOME': ''}),\n"
            "  'empty_home': mios_toml._tier_dirs(environ={'HOME': '', 'XDG_CONFIG_HOME': ''}),\n"
            "  'toml_root': mios_toml._tier_dirs(environ={'MIOS_TOML_ROOT': '/scratch/root'}),\n"
            "  'explicit_host': mios_toml._tier_dirs(environ={'MIOS_TOML_ROOT': '/scratch/root', 'MIOS_HOST_TOML': '/explicit/host.toml'}),\n"
            "}\n"
            "print(json.dumps(cases))\n"
        )
        res = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True, timeout=15, env=env)
        self.assertEqual(res.returncode, 0, res.stderr)
        cases = json.loads(res.stdout)
        self.assertEqual(cases["custom_home"][4], "/tmp/custom-home/.config/mios/mios.toml")
        self.assertEqual(cases["empty_home"][4], "/.config/mios/mios.toml")
        self.assertNotEqual(cases["empty_home"][4], "mios/mios.toml")
        self.assertEqual(cases["toml_root"][0], "/scratch/root/usr/share/mios/mios.toml")
        self.assertEqual(cases["toml_root"][2], "/scratch/root/etc/mios/mios.toml")
        self.assertEqual(cases["explicit_host"][2], "/explicit/host.toml")

    def test_pyurl_fails_closed_on_missing_empty_or_unresolved_forge_url(self) -> None:
        bad_roots = {
            "missing": "[ports]\nforge_http = 8400\n[urls]\n",
            "empty": '[urls]\nforge = ""\n',
            "unresolved": '[urls]\nforge = "http://localhost:${MIOS_PORTS_UNSET}"\n',
        }
        for label, content in bad_roots.items():
            root = self._make_scratch_root(f"bad-{label}", content)
            for native in ("0", None):
                with self.subTest(case=label, resolver_native=native):
                    res = self._run_pyurl(self._hermetic_env(root, resolver_native=native))
                    self.assertNotEqual(res.returncode, 0)
                    self.assertIn("[git-root-init] FAILED:", res.stderr)
                    self.assertIn("MIOS_URLS_FORGE does not resolve from the layered mios.toml SSOT", res.stderr)
                    self.assertNotIn("Traceback", res.stdout + res.stderr)

    def test_pyurl_fails_closed_on_value_error_and_import_error_without_traceback(self) -> None:
        for native in ("0", None):
            with self.subTest(case="conflicting_aliases", resolver_native=native):
                env = self._hermetic_env(
                    _ROOT,
                    resolver_native=native,
                    MIOS_PORT_FORGE_HTTP="8401",
                    MIOS_FORGE_HTTP_PORT="8402",
                )
                res = self._run_pyurl(env)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn("[git-root-init] FAILED:", res.stderr)
                self.assertNotIn("Traceback", res.stdout + res.stderr)

        bad_env_host = self.base / "host-bad-env.toml"
        bad_env_host.write_text('env = "bad"\n', encoding="utf-8")
        for native in ("0", None):
            with self.subTest(case="non_table_env", resolver_native=native):
                env = self._hermetic_env(
                    _ROOT,
                    host_toml=bad_env_host,
                    resolver_native=native,
                    MIOS_PORT_FORGE_HTTP="8401",
                )
                res = self._run_pyurl(env)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn("[git-root-init] FAILED: SSOT env must be a table", res.stderr)
                self.assertNotIn("Traceback", res.stdout + res.stderr)

        isolated_block = self._pyurl_block().replace("/usr/lib/mios", str(self.absent / "no-lib"))
        isolated_script = self.base / "isolated" / "libexec" / "mios" / "git-root-init.sh"
        isolated_script.parent.mkdir(parents=True, exist_ok=True)
        isolated_script.write_text("#!/usr/bin/env bash\n", encoding="utf-8")
        res = self._run_pyurl(self._hermetic_env(_ROOT), block=isolated_block, arg0=str(isolated_script))
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("[git-root-init] FAILED:", res.stderr)
        self.assertNotIn("Traceback", res.stdout + res.stderr)

        shadow_lib = self.base / "shadow-lib"
        shadow_lib.mkdir()
        (shadow_lib / "mios_toml.py").write_text('raise ImportError("shadowed mios_toml")\n', encoding="utf-8")
        res = self._run_pyurl(self._hermetic_env(_ROOT, MIOS_LIB=str(shadow_lib), PYTHONPATH=str(shadow_lib)))
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("[git-root-init] FAILED: shadowed mios_toml", res.stderr)
        self.assertNotIn("Traceback", res.stdout + res.stderr)


if __name__ == "__main__":
    unittest.main()
