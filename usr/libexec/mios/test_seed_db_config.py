#!/usr/bin/env python3
# AI-hint: Runs seed-db-config.py (compiled into miosd) against a loopback server that speaks the PostgreSQL protocol, and checks the rows it commits; also that no credential leaks from the seeder, mios-credential or the installer.
# AI-functions: FakePostgres, seed, seeded, TestSeedDbConfig, TestWrittenProjection, TestLogicalPhaseCatalog, TestSentinelCredentialNoLeak

import json
import os
import re
import shutil
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MANIFEST = ROOT / "usr/share/mios/mios.toml"
# A loopback address that is none of the names by which a MiOS machine reaches its own database.
HOST = "127.0.0.2"


class FakePostgres(socketserver.ThreadingTCPServer):
    """Takes every statement of the seeder and keeps the parameters of the committed ones."""

    allow_reuse_address = daemon_threads = True
    TYPES = {**dict.fromkeys(("value", "params", "examples", "aliases", "pkgs", "deps", "rules", "features"), 3802),
             **dict.fromkeys(("ordinal", "layer", "parallel_limit", "max_result_chars"), 23),
             **dict.fromkeys(("hidden", "enable"), 16)}

    def __init__(self):
        super().__init__((HOST, 0), self.Client)
        self.login, self.connections, self.pending, self.committed = {}, 0, [], []

    def __enter__(self):
        threading.Thread(target=self.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_):
        self.shutdown()
        self.server_close()

    def rows(self, table):
        """The committed rows of `table`, each {column: value}."""
        return [row for name, row in self.committed if name == table]

    def config_kv(self):
        """{(scope, key): value} of the committed config_kv rows."""
        return {(row["scope"], row["key"]): row["value"] for row in self.rows("config_kv")
                if "scope" in row}      # the row of [verbs._defaults] too

    class Client(socketserver.StreamRequestHandler):
        disable_nagle_algorithm, wbufsize = True, -1

        def send(self, kind, body=b""):
            self.wfile.write(kind + struct.pack("!i", len(body) + 4) + body)
            if kind == b"Z":        # ready for the next query: the answer is complete
                self.wfile.flush()

        def handle(self):
            server, statements, bound = self.server, {}, None
            server.connections += 1
            head = self.rfile.read(4)
            if len(head) < 4:
                return
            words = self.rfile.read(struct.unpack("!i", head)[0] - 4)[4:].split(b"\0")
            server.login = {k.decode(): v.decode() for k, v in zip(words[::2], words[1::2]) if k}
            self.send(b"R", struct.pack("!i", 0))
            self.send(b"Z", b"I")
            while kind := self.rfile.read(1):
                body = self.rfile.read(struct.unpack("!i", self.rfile.read(4))[0] - 4)
                if kind == b"Q":
                    word = body.split(b"\0")[0].decode().strip().upper()
                    if word == "COMMIT":
                        server.committed += server.pending
                        server.pending = []
                    self.send(b"C", word.split()[0].encode() + b"\0")
                    self.send(b"Z", b"I" if word == "COMMIT" else b"T")
                elif kind == b"P":
                    name, sql = body.split(b"\0")[:2]
                    statements[name] = self.columns(sql.decode())
                    self.send(b"1")
                elif kind == b"D":
                    columns = statements[body[1:-1]][1]
                    self.send(b"t", struct.pack(f"!h{len(columns)}i", len(columns),
                                                *(server.TYPES.get(c, 25) for c in columns)))
                    self.send(b"n")
                elif kind == b"B":
                    portal, name, rest = body.split(b"\0", 2)
                    table, columns = statements[name]
                    bound = (table, dict(zip(columns, self.values(rest, columns))))
                    self.send(b"2")
                elif kind == b"E":
                    server.pending.append(bound)
                    self.send(b"C", b"INSERT 0 1\0")
                elif kind == b"C":
                    self.send(b"3")
                elif kind == b"S":
                    self.send(b"Z", b"T")
                elif kind == b"X":
                    return

        @staticmethod
        def columns(sql):
            """The table a statement changes, and the column of each of its parameters in their order."""
            insert = re.match(r"INSERT INTO (\w+) \(([^)]*)\) (?:VALUES \(([^)]*)\)|SELECT (.*?) FROM verb WHERE name = \$2)", sql)
            if not insert:
                return sql.split()[0], []
            names = [name.strip() for name in insert[2].split(",")]
            values = [value.strip() for value in (insert[3] or insert[4].replace("name", "$2")).split(",")]
            found = {int(value[1:]): name for name, value in zip(names, values) if value.startswith("$")}
            return insert[1], [found[number] for number in sorted(found)]

        def values(self, rest, columns):
            formats = struct.unpack_from("!h", rest)[0]
            at = 2 + 2 * formats + 2
            for column in columns:
                size = struct.unpack_from("!i", rest, at)[0]
                raw, at = rest[at + 4:at + 4 + max(size, 0)], at + 4 + max(size, 0)
                kind = self.server.TYPES.get(column, 25)
                yield (None if size < 0 else json.loads(raw[1:]) if kind == 3802 else raw.decode() if kind == 25
                       else int.from_bytes(raw, "big", signed=True) if kind == 23 else raw == b"\1")


def seed(case, server, toml, *command, **env):
    """Run the seeder on the file `toml` against `server` and return its completed process."""
    clean = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    if named := os.environ.get("MIOS_MIOSD_BIN"):      # the build to test, which `env` may not lose
        clean["MIOS_NATIVE_BIN_DIR"] = os.path.dirname(named)
    clean.update(MIOS_TOML=str(toml), MIOS_PGVECTOR_HOST=HOST, MIOS_PORTS_PGVECTOR=str(server.server_address[1]), **env)
    command = command or ("bash", str(ROOT / "tools/lib/miosd.sh"), "seed-db-config.py")
    done = subprocess.run(command, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=100, env=clean)
    if done.returncode == 127:
        case.skipTest(done.stderr.strip())
    return done


def catalog_stub(directory):
    """A miosd that knows one build phase, for a file that has none."""
    path = Path(directory) / "catalog"
    path.write_text('#!/bin/sh\necho \'[{"ordinal": 1, "script": "01-a.sh", "deps": []}]\'\n')
    path.chmod(0o755)
    return str(path)


def seeded(case, text):
    """(server, process) of a successful run on a file with this text."""
    with tempfile.TemporaryDirectory(prefix="mios-seed-") as directory, FakePostgres() as server:
        toml = Path(directory) / "mios.toml"
        toml.write_text(text)
        done = seed(case, server, toml, MIOS_MIOSD_BIN=catalog_stub(directory))
        case.assertEqual(done.returncode, 0, done.stderr)
        return server, done


class TestSeedDbConfig(unittest.TestCase):
    def test_get_pg_config_defaults(self):
        server, _ = seeded(self, "")
        self.assertEqual((server.login["user"], server.login["database"]), ("mios", "mios"))
        self.assertEqual(server.connections, 1, "the port of the environment is used")


class TestWrittenProjection(unittest.TestCase):
    """task_3236: config_kv carries every table as written, so the database alone can
    reproduce mios.toml (the verb, domain_verb and package_set tables hold only columns)."""

    DATA = """
        [security.secret_keys]
        keys = ["MIOS_VERBS_LOGIN_TOKEN", "MIOS_PORTAL_PASSWORD"]
        [portal]
        password = "hunter2"
        title = "Portal"
        [routing]
        mode = "auto"
        domains.files = { desc = "Files", verbs = ["b", "a"] }
        [packages]
        sections = ["base"]
        base = { enable = true, pkgs = ["audit"], requires_sections = ["x"] }
        [verbs]
        _defaults = { tier = "common" }
        login = { sig = "login", desc = "Log in", token = "abc", sandbox_profile = "ro" }
        not_a_table = 3
        """

    def test_packages_and_routing_domains_reach_config_kv_as_written(self):
        rows = seeded(self, self.DATA)[0].config_kv()
        self.assertEqual(rows[("packages", "base")], tomllib.loads(self.DATA)["packages"]["base"])
        self.assertEqual(rows[("packages", "sections")], ["base"])
        self.assertEqual(rows[("routing", "domains")]["files"]["verbs"], ["b", "a"])
        self.assertNotIn(("portal", "password"), rows)
        self.assertEqual(rows[("portal", "title")], "Portal")

    def test_each_verb_reaches_config_kv_as_written_without_credentials(self):
        def verbs(text):
            return {key: value for (scope, key), value in seeded(self, text)[0].config_kv().items()
                    if scope == "verbs" and key != "_defaults"}
        self.assertEqual(verbs(self.DATA), {"login": {"sig": "login", "desc": "Log in", "sandbox_profile": "ro"}})
        self.assertEqual(verbs("verbs = []"), {})
        self.assertEqual(verbs(""), {})


class TestLogicalPhaseCatalog(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-seed-phases-")
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name)

    def program(self):
        """The miosd that tools/lib/miosd.sh starts: the seeder starts this one, which names its parent."""
        stub, found = self.directory / "parent", self.directory / "program"
        stub.write_text(f'#!/bin/sh\nreadlink "/proc/$PPID/exe" > "{found}"\n')
        stub.chmod(0o755)
        with FakePostgres() as server:
            seed(self, server, MANIFEST, MIOS_MIOSD_BIN=str(stub))
        return found.read_text().strip()

    def catalog(self):
        done = subprocess.run([self.program(), "build-phase-catalog", "--toml", str(MANIFEST)],
                              capture_output=True, text=True, check=True, timeout=30)
        return json.loads(done.stdout)

    def installed(self):
        """A system tree with the program where the image has it, and the tree itself."""
        tree = self.directory / "tree"
        program = tree / "usr/libexec/mios/miosd"
        program.parent.mkdir(parents=True)
        built = self.program()
        try:
            os.link(built, program)
        except OSError:
            shutil.copy2(built, program)
        shutil.copytree(ROOT / "automation/firstboot", tree / "automation/firstboot")
        return str(program), tree

    def test_real_native_catalog_preserves_native_members_and_dependency_order(self):
        original = tomllib.loads(MANIFEST.read_text())["build"]["phases"]["list"]
        rows = self.catalog()
        self.assertEqual([row["script"] for row in rows], [phase["script"] for phase in original])
        self.assertEqual(sum(row.get("native") is not None for row in rows), 2)
        for index, row in enumerate(rows):
            self.assertEqual(row["deps"], [rows[index-1]["script"]] if index else [])
            self.assertEqual(row["stage"], "container")

    def test_a_build_left_in_the_source_folder_does_not_replace_the_installed_program(self):
        program, tree = self.installed()
        started = self.directory / "started"
        for profile in ("release", "debug"):
            old = tree / "src/mios-rs/target" / profile / "miosd"
            old.parent.mkdir(parents=True)
            old.write_text(f'#!/bin/sh\ntouch "{started}"\necho \'[{{"ordinal": 1, "script": "old", "deps": []}}]\'\n')
            old.chmod(0o755)
        with FakePostgres() as server:
            done = seed(self, server, MANIFEST, program, "run", "seed-db-config.py")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertFalse(started.exists())
        self.assertNotIn("old", [row["script"] for row in server.rows("build_phase")])

    def test_catalog_error_and_explicit_missing_native_binary_fail_before_connection(self):
        invalid = self.directory / "invalid.toml"
        text = MANIFEST.read_text()
        self.assertIn('native = "chrony"', text)
        invalid.write_text(text.replace('native = "chrony"', 'native = "unknown"'))
        for toml, environment in [
            (invalid, {}),
            (MANIFEST, {"MIOS_MIOSD_BIN": str(self.directory/"missing")}),
            (MANIFEST, {"MIOS_MIOSD_BIN": ""}),
        ]:
            with self.subTest(environment=environment), FakePostgres() as server:
                done = seed(self, server, toml, **environment)
                self.assertEqual(done.returncode, 1)
                self.assertIn("Build phase catalog unavailable", done.stderr)
                self.assertEqual(server.connections, 0)

    def test_seed_records_all_logical_phases_with_real_native_provider_and_firstboot(self):
        program, _ = self.installed()
        with FakePostgres() as server:
            done = seed(self, server, MANIFEST, program, "run", "seed-db-config.py")
        self.assertEqual(done.returncode, 0, done.stderr)
        records = server.rows("build_phase")
        containers = [row for row in records if row["stage"] == "container"]
        expected = self.catalog()
        self.assertEqual([row["script"] for row in containers], [row["script"] for row in expected])
        self.assertIn("42-chrony-render.sh", [row["script"] for row in containers])
        self.assertIn("43-nut-render.sh", [row["script"] for row in containers])
        for actual, row in zip(containers, expected):
            self.assertEqual((actual["ordinal"], actual["deps"]), (row["ordinal"], row["deps"]))
        firstboot = [row["script"] for row in records if row["stage"] == "firstboot"]
        expected_firstboot = {"firstboot/"+path.name for path in (ROOT/"automation/firstboot").glob("*.sh")}
        self.assertEqual(set(firstboot), expected_firstboot)
        self.assertEqual(len(records), len(containers) + len(firstboot))

    def test_unavailable_database_still_fails_honestly(self):
        server = FakePostgres()
        server.server_close()       # nothing listens on its port any more
        done = seed(self, server, MANIFEST)
        self.assertEqual(done.returncode, 1)
        self.assertIn("DEGRADED: database seeding failed", done.stderr)


class TestSentinelCredentialNoLeak(unittest.TestCase):
    """task_2493: a deterministic sentinel credential must never reach stdout, stderr,
    error messages, or generated artifacts across seed-db-config, mios-credential, and
    installation/mios-install.sh on both success and failure paths."""

    SENTINEL = "MIOS-SENTINEL-CRED-9f3c7a1e"

    def setUp(self):
        from pathlib import Path
        import tempfile
        self.root = Path(__file__).resolve().parents[3]
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-sentinel-audit-")
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)

    def _assert_no_sentinel(self, *blobs: str) -> None:
        for idx, blob in enumerate(blobs):
            self.assertNotIn(self.SENTINEL, blob, f"sentinel leaked in output #{idx}")

    def test_negative_control_detector_catches_planted_leak(self):
        with self.assertRaises(AssertionError):
            self._assert_no_sentinel(f"debug: password={self.SENTINEL}")

    def test_seed_db_config_withholds_sentinel_from_all_rows(self):
        server, done = seeded(self, f"""
            [security.secret_keys]
            keys = ["MIOS_PORTAL_PASSWORD", "MIOS_IDENTITY_DEFAULT_PASSWORD", "MIOS_FORGE_ADMIN_PASSWORD",
                    "MIOS_VERBS_LOGIN_TOKEN"]
            [identity]
            username = "operator"
            default_password = "{self.SENTINEL}"
            [portal]
            password = "{self.SENTINEL}"
            title = "MiOS"
            [forge]
            admin_password = "{self.SENTINEL}"
            [verbs]
            _defaults = {{ tier = "common" }}
            login = {{ sig = "login", desc = "Sign in", token = "{self.SENTINEL}" }}
            """)
        rows = json.dumps(server.committed)
        self._assert_no_sentinel(rows, done.stdout, done.stderr)
        self.assertIn("operator", rows)
        self.assertIn("Sign in", rows)

    def test_mios_credential_cli_never_leaks_sentinel_on_success_or_failure(self):
        import subprocess
        cred = ["bash", str(ROOT / "tools/lib/miosd.sh"), "mios-credential"]
        vendor = self.dir / "vendor.toml"
        user = self.dir / "user.toml"
        vendor.write_text(
            '[identity]\nusername = "operator"\ndefault_password = "vendor-default-pw"\n'
            '[autounattend.service]\nenable = false\n'
            '[security.secret_keys]\npaths = ["identity.default_password", "portal.password"]\n'
            '[security.operator_tier]\nvalues = ["identity.default_password"]\n'
            '[portal]\npassword = "' + self.SENTINEL + '"\n',
            encoding="utf-8",
        )
        user.write_text(f'[identity]\ndefault_password = "{self.SENTINEL}"\n', encoding="utf-8")
        os.chmod(user, 0o600)
        base_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "MIOS_VENDOR_TOML": str(vendor),
            "MIOS_HOST_TOML": str(self.dir / "missing-host.toml"),
            "MIOS_USER_TOML": str(user),
            "MIOS_TOML": str(vendor),
            **{name: os.environ[name] for name in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if name in os.environ},
        }
        # Success paths: check, username, hash (outputs sha512-crypt, never plaintext).
        for args in (["check"], ["username"], ["hash"]):
            proc = subprocess.run([*cred, *args],
                                  capture_output=True, text=True, env=base_env, timeout=15)
            if proc.returncode == 127:
                self.skipTest(proc.stderr.strip())
            self.assertEqual(proc.returncode, 0, (args, proc.stderr))
            self._assert_no_sentinel(proc.stdout, proc.stderr)
            if args == ["hash"]:
                self.assertTrue(proc.stdout.strip().startswith("$6$"))

        # Failure paths: secret-path get refusal, bad env hash carrying sentinel, control-char password.
        for args, extra_env in (
            (["get", "identity.default_password"], {}),
            (["get", "portal.password"], {}),
            (["hash"], {"MIOS_USER_PASSWORD_HASH": self.SENTINEL}),
            (["bake-hash"], {"MIOS_USER_PASSWORD_HASH": self.SENTINEL}),
        ):
            env = {**base_env, **extra_env}
            proc = subprocess.run([*cred, *args],
                                  capture_output=True, text=True, env=env, timeout=15)
            self.assertNotEqual(proc.returncode, 0, (args, proc.stdout))
            self._assert_no_sentinel(proc.stdout, proc.stderr)

    def test_install_script_credential_writer_and_install_env_never_leak_sentinel(self):
        import re
        import subprocess
        install_sh = (self.root / "installation/mios-install.sh").read_text(encoding="utf-8")
        # 1) Verify install.env heredoc carries no secret variables and .git-credentials uses umask 077.
        m_env = re.search(r'cat > "\$\{PROFILE_FILE\}" <<EOF(.*?)^EOF$', install_sh, re.S | re.M)
        self.assertIsNotNone(m_env, "install.env heredoc missing in installation/mios-install.sh")
        env_block = m_env.group(1)
        for forbidden in ("USER_PASSWORD", "DEFAULT_PASSWORD", "TAILSCALE_KEY", "GH_TOKEN", "MIOS_PASSWORD", "MIOS_GITHUB_TOKEN"):
            self.assertNotIn(forbidden, env_block, f"{forbidden} must never be written into install.env")
        self.assertIn('(umask 077; printf \'https://%s:%s@github.com\\n\' "${LINUX_USER}" "${GH_TOKEN}" > "${home}/.git-credentials")', install_sh)

        # 2) Execute the real write_operator_credential Python writer on success + 3 failure paths.
        m_py = re.search(r"<<'OPERATOR_CREDENTIAL_PY'\n(.*?)\nOPERATOR_CREDENTIAL_PY", install_sh, re.S)
        self.assertIsNotNone(m_py, "OPERATOR_CREDENTIAL_PY writer missing")
        writer_code = m_py.group(1)

        home = self.dir / "home"
        home.mkdir()
        # Success path: creates 0600 ~/.config/mios/mios.toml, zero sentinel in stdout/stderr.
        ok = subprocess.run(
            [sys.executable, "-I", "-c", writer_code, str(home)],
            input=self.SENTINEL, capture_output=True, text=True, timeout=15,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self._assert_no_sentinel(ok.stdout, ok.stderr)
        out_toml = home / ".config/mios/mios.toml"
        self.assertEqual(os.stat(out_toml).st_mode & 0o777, 0o600)

        # Failure path 1: control character in sentinel password.
        ctrl = subprocess.run(
            [sys.executable, "-I", "-c", writer_code, str(home)],
            input=self.SENTINEL + "\n", capture_output=True, text=True, timeout=15,
        )
        self.assertNotEqual(ctrl.returncode, 0)
        self._assert_no_sentinel(ctrl.stdout, ctrl.stderr)

        # Failure path 2: shadowing fragment refuses without echoing sentinel.
        drop_d = home / ".config/mios/mios.d"
        drop_d.mkdir(parents=True)
        (drop_d / "99-shadow.toml").write_text('[identity]\ndefault_password = "shadowed"\n', encoding="utf-8")
        shad = subprocess.run(
            [sys.executable, "-I", "-c", writer_code, str(home)],
            input=self.SENTINEL + "-v2", capture_output=True, text=True, timeout=15,
        )
        self.assertNotEqual(shad.returncode, 0)
        self._assert_no_sentinel(shad.stdout, shad.stderr)

        # Failure path 3: unparseable existing mios.toml refuses without echoing sentinel.
        (drop_d / "99-shadow.toml").unlink()
        out_toml.write_text("[identity\nbroken = true\n", encoding="utf-8")
        bad = subprocess.run(
            [sys.executable, "-I", "-c", writer_code, str(home)],
            input=self.SENTINEL, capture_output=True, text=True, timeout=15,
        )
        self.assertNotEqual(bad.returncode, 0)
        self._assert_no_sentinel(bad.stdout, bad.stderr)


if __name__ == "__main__":
    unittest.main()
