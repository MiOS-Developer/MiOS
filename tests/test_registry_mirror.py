#!/usr/bin/env python3
# AI-hint: Deterministic isolated test suite for Docker Hub registry mirror/auth configuration and bounded HTTP 429 rate-limit retry/recovery policy (task_3431 / task_01M3QSRT0CK1T1TFNJG8YP7TYP); never touches live /etc or persists credentials.
# AI-related: usr/libexec/mios/mios-registry-config, usr/libexec/mios/mios-bake-group, usr/lib/systemd/system/mios-registry-config.service, tests/test-registry-config.sh
"""Isolated positive and planted-negative tests for MiOS registry mirror and 429 retry policy."""

from __future__ import annotations

import http.server
import stat
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REG_CFG = [str(ROOT / "tools/lib/miosd.sh"), "mios-registry-config"]
BAKE_GROUP_BIN = ROOT / "usr/libexec/mios/mios-bake-group"


def _write_exec(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8", newline="\n")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class _RateLimitFixtureServer:
    """Isolated localhost HTTP server returning scripted status codes per path."""

    def __init__(self, responses: dict[str, list[tuple[int, dict[str, str], str]]]) -> None:
        self.responses = {k: list(v) for k, v in responses.items()}
        self.counts: dict[str, int] = {}
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                parent.counts[self.path] = parent.counts.get(self.path, 0) + 1
                seq = parent.responses.get(self.path) or [(404, {}, "not found")]
                idx = min(parent.counts[self.path] - 1, len(seq) - 1)
                status, headers, body = seq[idx]
                self.send_response(status)
                for hk, hv in headers.items():
                    self.send_header(hk, hv)
                encoded = body.encode("utf-8")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def log_message(self, format: str, *args: object) -> None:
                return

        self.httpd = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.httpd.server_address[1]
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    def url(self, path: str) -> str:
        return f"http://127.0.0.1:{self.port}{path}"

    def __enter__(self) -> "_RateLimitFixtureServer":
        self.thread.start()
        return self

    def __exit__(self, *_exc: object) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=5)


class TestRegistryMirrorAndRateLimit(unittest.TestCase):
    def _make_stub_env(
        self,
        td: Path,
        cfg_lines: str,
        *,
        local_image: bool = False,
        podman_rate_limit: bool = True,
        extra_env: dict[str, str] | None = None,
    ) -> tuple[dict[str, str], Path, Path]:
        cfg_file = td / "cfg"
        cfg_file.write_text(cfg_lines, encoding="utf-8", newline="\n")
        log_file = td / "podman.log"
        log_file.write_text("", encoding="utf-8", newline="\n")
        etc_dir = td / "etc-containers"

        toml_get = _write_exec(
            td / "toml-get",
            "#!/usr/bin/env bash\n"
            'v="$(grep -m1 "^$2=" "$MIOS_TEST_CFG" | cut -d= -f2-)"\n'
            'printf "%s\\n" "${v:-${3:-}}"\n',
        )
        pull_body = (
            'echo "toomanyrequests: You have reached your pull rate limit (HTTP 429)" >&2; exit 125;;\n'
            if podman_rate_limit
            else "exit 0;;\n"
        )
        podman = _write_exec(
            td / "podman",
            "#!/usr/bin/env bash\n"
            'echo "$@" >> "$MIOS_TEST_LOG"\n'
            'case "$1" in\n'
            f"  image) [ {'1' if local_image else '0'} = 1 ];;\n"
            f"  pull) {pull_body}"
            "esac\n",
        )
        env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(td),
            "MIOS_TOML_GET": f"bash {toml_get}",
            "MIOS_PODMAN": f"bash {podman}",
            "MIOS_CONTAINERS_ETC": str(etc_dir),
            "MIOS_TEST_CFG": str(cfg_file),
            "MIOS_TEST_LOG": str(log_file),
        }
        if extra_env:
            env.update(extra_env)
        return env, etc_dir, log_file

    def _run_cfg(self, args: list[str], env: dict[str, str]) -> subprocess.CompletedProcess[str]:
        proc = subprocess.run([*REG_CFG, *args], env=env, capture_output=True, text=True)
        if proc.returncode == 127:
            self.skipTest(proc.stderr.strip())
        return proc

    def test_positive_install_time_mirror_and_auth_file_rendering(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-reg-pos-") as td:
            td_path = Path(td)
            env, etc_dir, log_file = self._make_stub_env(
                td_path,
                "retries=3\nretry_delay=2s\non_rate_limit=use-local\n",
                podman_rate_limit=False,
                extra_env={
                    "MIOS_REGISTRY_MIRROR": "mirror-a.example.net/hub, mirror-b.example.net/hub",
                    "MIOS_REGISTRY_AUTH_FILE": "/run/mios-test/auth.json",
                },
            )
            res = self._run_cfg(["render"], env)
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)

            mirror_conf = (etc_dir / "registries.conf.d/50-mios-mirror.conf").read_text(encoding="utf-8")
            self.assertIn('location = "docker.io"', mirror_conf)
            self.assertIn('location = "mirror-a.example.net/hub"', mirror_conf)
            self.assertIn('location = "mirror-b.example.net/hub"', mirror_conf)
            self.assertNotIn("auth.json", mirror_conf)
            self.assertEqual(stat.S_IMODE((etc_dir / "registries.conf.d/50-mios-mirror.conf").stat().st_mode), 0o644)

            retry_conf = (etc_dir / "containers.conf.d/50-mios-pull-retry.conf").read_text(encoding="utf-8")
            self.assertIn("retry = 3\n", retry_conf)
            self.assertIn('retry_delay = "2s"\n', retry_conf)

            pull = self._run_cfg(["pull", "docker.io/library/alpine:latest"], env)
            self.assertEqual(pull.returncode, 0, pull.stdout + pull.stderr)
            logged = log_file.read_text(encoding="utf-8")
            self.assertIn("--retry 3 --retry-delay 2s --authfile /run/mios-test/auth.json", logged)

    def test_positive_isolated_http_429_transient_recovery_and_mirror_failover(self) -> None:
        with _RateLimitFixtureServer(
            {
                "/v2/transient/manifests/latest": [
                    (429, {"Retry-After": "1"}, '{"errors":[{"code":"TOOMANYREQUESTS"}]}'),
                    (429, {"Retry-After": "2"}, '{"errors":[{"code":"TOOMANYREQUESTS"}]}'),
                    (200, {}, '{"schemaVersion":2}'),
                ],
                "/v2/primary-limited/manifests/latest": [
                    (429, {"Retry-After": "1"}, '{"errors":[{"code":"TOOMANYREQUESTS"}]}'),
                ],
                "/v2/mirror-ok/manifests/latest": [
                    (200, {}, '{"schemaVersion":2}'),
                ],
            }
        ) as srv:
            with tempfile.TemporaryDirectory(prefix="mios-reg-429-ok-") as td:
                # The 60s base delay would show up in the run time if Retry-After were ignored.
                env, _, _ = self._make_stub_env(Path(td), "retries=2\nretry_delay=60s\n")

                # Subcase A: transient 429 recovers within bounded retries honoring Retry-After.
                url = srv.url("/v2/transient/manifests/latest")
                start = time.monotonic()
                res_a = self._run_cfg(["probe", url], env)
                elapsed = time.monotonic() - start
                self.assertEqual(res_a.returncode, 0, res_a.stdout + res_a.stderr)
                self.assertIn(f"probe OK {url} (attempts=3)", res_a.stdout)
                self.assertGreaterEqual(elapsed, 3.0)
                self.assertLess(elapsed, 30.0)

                # Subcase B: primary persistently rate-limited -> fails over to mirror within bounded retries.
                mirror = srv.url("/v2/mirror-ok/manifests/latest")
                start = time.monotonic()
                res_b = self._run_cfg(["probe", srv.url("/v2/primary-limited/manifests/latest"), mirror], env)
                elapsed = time.monotonic() - start
                self.assertEqual(res_b.returncode, 0, res_b.stdout + res_b.stderr)
                self.assertIn(f"probe OK {mirror} (attempts=4)", res_b.stdout)
                self.assertEqual(srv.counts["/v2/primary-limited/manifests/latest"], 3)
                self.assertEqual(srv.counts["/v2/mirror-ok/manifests/latest"], 1)
                self.assertGreaterEqual(elapsed, 2.0)
                self.assertLess(elapsed, 30.0)

    def test_negative_persistent_http_429_stops_bounded_and_reports_rate_limited(self) -> None:
        # The capped wait for a huge Retry-After is in the tool's own tests: here it would take a minute.
        path = "/v2/fast-429/manifests/latest"
        limited = (429, {"Retry-After": "0"}, '{"errors":[{"code":"TOOMANYREQUESTS"}]}')
        for retries in (1, 2):
            with (
                self.subTest(retries=retries),
                _RateLimitFixtureServer({path: [limited]}) as srv,
                tempfile.TemporaryDirectory(prefix="mios-reg-429-cli-") as td,
            ):
                env, _, _ = self._make_stub_env(
                    Path(td),
                    f"retries={retries}\nretry_delay=60s\non_rate_limit=fail\n",
                )
                proc = self._run_cfg(["probe", srv.url(path)], env)
                self.assertEqual(proc.returncode, 75, proc.stdout + proc.stderr)
                self.assertIn("RATE-LIMITED", proc.stderr)
                self.assertEqual(srv.counts[path], retries + 1)

    def test_positive_and_negative_pull_recovery_policies(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-reg-pol-") as td:
            td_path = Path(td)
            # Positive: use-local with existing local image recovers from 429.
            env_rec, _, _ = self._make_stub_env(
                td_path,
                "retries=2\nretry_delay=1s\non_rate_limit=use-local\n",
                local_image=True,
                podman_rate_limit=True,
            )
            rec = self._run_cfg(["pull", "docker.io/library/alpine:latest"], env_rec)
            self.assertEqual(rec.returncode, 0, rec.stdout + rec.stderr)
            self.assertIn("using local copy", rec.stderr)

            # Negative: on_rate_limit=fail refuses even when local copy exists.
            env_fail, _, _ = self._make_stub_env(
                td_path,
                "retries=2\nretry_delay=1s\non_rate_limit=fail\n",
                local_image=True,
                podman_rate_limit=True,
            )
            fail = self._run_cfg(["pull", "docker.io/library/alpine:latest"], env_fail)
            self.assertEqual(fail.returncode, 75, fail.stdout + fail.stderr)
            self.assertIn("RATE-LIMITED", fail.stderr)
            self.assertIn("policy=fail", fail.stderr)

    def test_negative_planted_config_and_credential_defects_fail_closed(self) -> None:
        cases = [
            (
                "unbounded_retries_render",
                ["render"],
                "retries=99\n",
                None,
                "bounded",
            ),
            (
                "unbounded_retries_pull",
                ["pull", "docker.io/library/alpine:latest"],
                "retries=99\n",
                None,
                "bounded",
            ),
            (
                "negative_retries_pull",
                ["pull", "docker.io/library/alpine:latest"],
                "retries=-1\n",
                None,
                "bounded",
            ),
            (
                "credentials_in_mirror_env",
                ["render"],
                "retries=2\n",
                {"MIOS_REGISTRY_MIRROR": "user:secret@mirror.example.net/hub"},
                "credentials",
            ),
            (
                "relative_auth_file",
                ["render"],
                "auth_file=relative/auth.json\n",
                None,
                "auth_file",
            ),
            (
                "traversal_auth_file",
                ["render"],
                "retries=2\n",
                {"MIOS_REGISTRY_AUTH_FILE": "/etc/../root/auth.json"},
                "auth_file",
            ),
            (
                "invalid_rate_limit_policy",
                ["pull", "docker.io/library/alpine:latest"],
                "on_rate_limit=ignore-forever\n",
                None,
                "on_rate_limit",
            ),
            (
                "invalid_retry_delay",
                ["pull", "docker.io/library/alpine:latest"],
                "retry_delay=forever\n",
                None,
                "retry_delay",
            ),
        ]
        for name, args, cfg_lines, extra_env, needle in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(prefix="mios-reg-neg-") as td:
                env, _, _ = self._make_stub_env(Path(td), cfg_lines, extra_env=extra_env)
                proc = self._run_cfg(args, env)
                self.assertNotEqual(proc.returncode, 0, f"{name} unexpectedly succeeded")
                self.assertIn(needle, proc.stderr, f"{name}: diagnostic missing {needle!r}: {proc.stderr}")

    def test_bake_group_mirror_env_and_credential_rejection(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-bg-mirror-") as td:
            td_path = Path(td)
            plan_dir = td_path / "plan.d"
            plan_dir.mkdir()
            (plan_dir / "01-test.list").write_text("", encoding="utf-8", newline="\n")
            store = td_path / "store"
            scratch = td_path / "scratch"
            base_env = {
                "PATH": "/usr/bin:/bin",
                "HOME": str(td_path),
                "STORE": str(store),
                "SCRATCH": str(scratch),
                "MIOS_PLAN_DIR": str(plan_dir),
                "MIOS_BAKE_BOUND_IMAGES": "1",
            }
            # Positive: clean install-time mirror lands ahead of mirror.gcr.io.
            pos = subprocess.run(
                ["bash", str(BAKE_GROUP_BIN), "test"],
                env={**base_env, "MIOS_REGISTRY_MIRROR": "mirror.example.net/hub"},
                capture_output=True,
                text=True,
            )
            self.assertEqual(pos.returncode, 0, pos.stdout + pos.stderr)
            reg_conf = (scratch / "registries.conf").read_text(encoding="utf-8")
            self.assertIn('location = "mirror.example.net/hub"', reg_conf)
            self.assertLess(
                reg_conf.index("mirror.example.net/hub"),
                reg_conf.index("mirror.gcr.io"),
            )

            # Negative: credential-bearing mirror URL is rejected fail-closed.
            neg = subprocess.run(
                ["bash", str(BAKE_GROUP_BIN), "test"],
                env={**base_env, "MIOS_REGISTRY_MIRROR": "user:secret@mirror.example.net/hub"},
                capture_output=True,
                text=True,
            )
            self.assertEqual(neg.returncode, 2, neg.stdout + neg.stderr)
            self.assertIn("credentials", neg.stderr)


if __name__ == "__main__":
    unittest.main()
