#!/usr/bin/env python3
# AI-hint: Suite for the unified log pipeline that streams journald events to pgvector. Runs mios-log-streamer (compiled into miosd) through tools/lib/miosd.sh with a stub psql that keeps the SQL, a stub journalctl that keeps its arguments, and a loopback embeddings endpoint.
# AI-related: tools/lib/miosd.sh, usr/libexec/mios/log/mios-log-streamer, usr/lib/systemd/system/mios-log-streamer.service
"""Automated tests for WS-DURA unified journald log streaming to pgvector (task_355 / task_2588)."""

from __future__ import annotations

import http.server
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_STREAMER = [os.path.join(_ROOT, "tools", "lib", "miosd.sh"), "mios-log-streamer"]
_COLUMNS = ("unit", "priority", "message", "metadata", "emb", "ts", "origin_node", "emb_version")
_TEXT = r"'((?:[^']|'')*)'"
_ROW = re.compile(rf"\({_TEXT}, (\d+), {_TEXT}, {_TEXT}::jsonb, {_TEXT}::vector, {_TEXT}, {_TEXT}, (NULL|{_TEXT})\)")


def setUpModule():
    probe = subprocess.run([*_STREAMER, "--help"], capture_output=True, text=True, timeout=60)
    if probe.returncode == 127:
        raise unittest.SkipTest(probe.stderr.strip())


class TestLogStreamer(unittest.TestCase):
    """Validates journal record parsing, priority filtering, 768-dim embeddings, SQL batch formatting, and cursor persistence."""

    def setUp(self):
        self.test_dir = tempfile.mkdtemp(prefix="mios_test_log_streamer_")
        self.addCleanup(shutil.rmtree, self.test_dir, ignore_errors=True)
        self.cursor_file = os.path.join(self.test_dir, "state", "cursor.state")
        for name, body in (("psql", 'cat >>"$0.sql"'), ("journalctl", 'printf "%s\\n" "$@" >"$0.args"')):
            stub = os.path.join(self.test_dir, name)
            with open(stub, "w", encoding="utf-8") as f:
                f.write(f"#!/bin/sh\n{body}\n")
            os.chmod(stub, 0o755)

    def written(self, name):
        """What a stub recorded, or None when it was not started."""
        path = os.path.join(self.test_dir, name)
        if not os.path.exists(path):
            return None
        with open(path, encoding="utf-8") as f:
            return f.read()

    def stream(self, records=None, *args):
        """Stream the records (None: from journalctl) and return the program's JSON summary."""
        if records is not None:
            log_file = os.path.join(self.test_dir, "journal.jsonl")
            with open(log_file, "w", encoding="utf-8") as f:
                f.writelines(json.dumps(record) + "\n" for record in records)
            args += ("--input-file", log_file)
        # The checkout's vendor settings only: no host or user layer.
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
        env.update(MIOS_TOML_ROOT=_ROOT, XDG_CONFIG_HOME=self.test_dir,
                   PATH=self.test_dir + os.pathsep + env["PATH"])
        run = subprocess.run([*_STREAMER, "--once", "--json", "--cursor-file", self.cursor_file, *args],
                             capture_output=True, text=True, timeout=60, env=env)
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        return json.loads(run.stdout)

    def rows(self, records, *args):
        """The rows the program inserts for these records, read back from its SQL."""
        summary = self.stream(records, *(args or ("--mock-embeddings",)))
        rows = []
        for m in _ROW.finditer(self.written("psql.sql") or ""):
            row = dict(zip(_COLUMNS, (g and g.replace("''", "'") for g in m.groups())))
            row.update(priority=int(row["priority"]), metadata=json.loads(row["metadata"]), emb=json.loads(row["emb"]),
                       emb_version=None if row["emb_version"] == "NULL" else row["emb_version"].strip("'"))
            rows.append(row)
        self.assertEqual(len(rows), summary["records_processed"])
        return rows

    def test_journal_record_priority_filtering(self):
        """
        Verify that priority <= 3 (emerg, alert, crit, err) are accepted,
        while priority > 3 (warning, notice, info, debug) are discarded to avoid embedding saturation.
        """
        crit = {
            "PRIORITY": "2",
            "_SYSTEMD_UNIT": "mios-llm-light.service",
            "MESSAGE": "CUDA out of memory error during KV slot allocation",
            "__REALTIME_TIMESTAMP": "1724698800000000",
            "_PID": "10442",
            "_HOSTNAME": "mios-node-01",
        }
        info = {
            "PRIORITY": "6",
            "_SYSTEMD_UNIT": "systemd.service",
            "MESSAGE": "Periodic timer tick heartbeat OK",
        }
        warn = {
            "PRIORITY": "4",
            "_SYSTEMD_UNIT": "sshd.service",
            "MESSAGE": "Connection closed by authenticating user",
        }
        rows = self.rows([info, crit, warn], "--mock-embeddings", "--priority", "3")
        self.assertEqual(len(rows), 1, "only the critical line may be stored")
        self.assertEqual(rows[0]["unit"], "mios-llm-light.service")
        self.assertEqual(rows[0]["priority"], 2)
        self.assertEqual(rows[0]["message"], "CUDA out of memory error during KV slot allocation")
        self.assertEqual(rows[0]["metadata"]["pid"], "10442")

    def test_deterministic_768_dim_embeddings(self):
        messages = [
            "Fatal: CephFS OSD daemon failed to acquire lock on /dev/nvme0n1",
            "Error: PostgreSQL connection pool exhausted",
            "Critical: Thermal throttling active on GPU 0",
        ]
        rows = self.rows([{"PRIORITY": "3", "MESSAGE": m} for m in messages])
        self.assertEqual(len(rows), 3)
        for row in rows:
            self.assertEqual(len(row["emb"]), 768)
            # Verify L2 normalization: sqrt(sum(x^2)) ~= 1.0
            self.assertAlmostEqual(math.sqrt(sum(x * x for x in row["emb"])), 1.0, places=3)

    def test_sql_insert_formatting(self):
        self.stream([{
            "PRIORITY": "3",
            "_SYSTEMD_UNIT": "mios-agent-pipe.service",
            "MESSAGE": "Failed to connect to Hermes gateway at 127.0.0.1:8642: Connection refused",
            "_PID": "8821",
            "_HOSTNAME": "mios-dev",
        }], "--mock-embeddings")
        sql = self.written("psql.sql")
        self.assertIn("INSERT INTO system_logs", sql)
        self.assertIn("mios-agent-pipe.service", sql)
        self.assertIn("Connection refused", sql)
        self.assertIn("::jsonb", sql)
        self.assertIn("::vector", sql)

    def test_cursor_load_and_save(self):
        test_cursor = "s=548a349b81f34f719001;i=1a4b;b=9d832"

        self.stream()
        self.assertNotIn("--after-cursor", self.written("journalctl.args"))

        self.stream([{"PRIORITY": "3", "MESSAGE": "disk full", "__CURSOR": test_cursor}], "--mock-embeddings")
        self.stream()
        self.assertIn(f"--after-cursor\n{test_cursor}\n", self.written("journalctl.args"))

    def test_stream_from_input_file(self):
        rows = self.rows([
            {"PRIORITY": "3", "_SYSTEMD_UNIT": "systemd-networkd", "MESSAGE": "Failed to configure interface eth0"},
            {"PRIORITY": "6", "_SYSTEMD_UNIT": "cron", "MESSAGE": "Job completed successfully"},
            {"PRIORITY": "1", "_SYSTEMD_UNIT": "kernel", "MESSAGE": "Kernel panic: unable to handle kernel paging request"},
        ])
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["unit"], "systemd-networkd")
        self.assertEqual(rows[1]["unit"], "kernel")
        self.assertEqual(rows[1]["priority"], 1)

    def test_end_to_end_batch_processing(self):
        batch = [{
            "PRIORITY": "3",
            "_SYSTEMD_UNIT": "mios-backup-remote.service",
            "MESSAGE": "Remote endpoint s3://backup-bucket unreachable after 3 retries",
            "__CURSOR": "cursor_marker_999",
            "_PID": "5512",
        }]
        summary = self.stream(batch, "--mock-embeddings", "--mock-db")
        self.assertEqual((summary["status"], summary["batches_flushed"]), ("success", 1))
        self.assertIsNone(self.written("psql.sql"), "a mock run must not reach the database")
        self.assertEqual(self.written("state/cursor.state"), "cursor_marker_999")
        self.assertEqual(len(self.rows(batch)[0]["emb"]), 768)

    def test_repeated_lines_are_embedded_once(self):
        sent = []

        class Endpoint(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                texts = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["input"]
                sent.append(texts)
                body = json.dumps({"data": [{"index": i, "embedding": [float(i + 1)] * 768} for i in range(len(texts))]}).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args):
                pass

        with http.server.HTTPServer(("127.0.0.1", 0), Endpoint) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                rows = self.rows([{"PRIORITY": "3", "_SYSTEMD_UNIT": "a.service", "MESSAGE": m}
                                  for m in ("db down", "db down", "disk full", "db down")],
                                 "--endpoint", f"http://127.0.0.1:{server.server_port}/v1")
            finally:
                server.shutdown()
        self.assertEqual(sent, [["[a.service] db down", "[a.service] disk full"]])
        self.assertEqual(len(rows), 4)
        self.assertEqual(rows[0]["emb"], rows[1]["emb"])
        self.assertEqual(rows[0]["emb"], rows[3]["emb"])
        self.assertNotEqual(rows[0]["emb"], rows[2]["emb"])
        self.assertTrue(all(r["emb_version"] for r in rows))

    def test_own_unit_lines_are_skipped(self):
        units = ("mios-log-streamer.service", "mios-backup-remote.service")
        rows = self.rows([{"PRIORITY": "3", "MESSAGE": "embed failed", "_SYSTEMD_UNIT": unit} for unit in units])
        self.assertEqual([r["unit"] for r in rows], ["mios-backup-remote.service"])

    def test_stderr_non_errors_are_skipped(self):
        skip = [
            '2026-12-12 22:06:01.123 UTC [812] LOG:  connection authenticated: identity="mios-ai" method=peer',
            'time=2026-12-12T22:06:01Z level=debug msg="span finished"',
            '127.0.0.1 - - [12/Dec/2026 22:06:01] "GET /info HTTP/1.1" 200 -',
        ]
        keep = [
            '2026-12-12 22:06:01.123 UTC [812] FATAL:  password authentication failed for user "x"',
            'time=2026-12-12T22:06:01Z level=error msg="push failed"',
            '127.0.0.1 - - [12/Dec/2026 22:06:01] "GET /info HTTP/1.1" 500 -',
        ]
        rows = self.rows([{"PRIORITY": "3", "MESSAGE": m, "_SYSTEMD_UNIT": "mios-pgvector.service"} for m in skip + keep])
        self.assertEqual([r["message"] for r in rows], keep)

def main() -> int:
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1

if __name__ == "__main__":
    sys.exit(main())
