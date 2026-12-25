#!/usr/bin/env python3
# AI-hint: A loopback server that speaks the PostgreSQL protocol and keeps the rows that seed-db-config.py commits, for test_mios_firstboot_seeders.py. The seeder itself is tested in mios-tests.
# AI-functions: FakePostgres, seed, seeded

import json
import os
import re
import socketserver
import struct
import subprocess
import tempfile
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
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
