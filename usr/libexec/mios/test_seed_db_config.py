#!/usr/bin/env python3
# AI-hint: Unit and regression test suite for seed_db_config functionality.
# AI-functions: test_get_pg_config_defaults, TestSeedDbConfig, TestWrittenProjection

import os
import sys
import json
import unittest

sys.path.insert(0, os.path.dirname(__file__))

# Import seed-db-config module dynamically or directly
import importlib.util
spec = importlib.util.spec_from_file_location("seed_db_config", os.path.join(os.path.dirname(__file__), "seed-db-config.py"))
seed_db_config = importlib.util.module_from_spec(spec)
spec.loader.exec_module(seed_db_config)

class TestSeedDbConfig(unittest.TestCase):
    def test_get_pg_config_defaults(self):
        cfg = seed_db_config.get_pg_config()
        self.assertEqual(cfg["user"], os.environ.get("MIOS_PGVECTOR_USER", "mios"))
        self.assertIn("port", cfg)


class TestWrittenProjection(unittest.TestCase):
    """task_3236: config_kv carries every table as written, so the database alone can
    reproduce mios.toml (the verb, domain_verb and package_set tables hold only columns)."""

    DATA = {
        "security": {"secret_keys": {"keys": ["MIOS_VERBS_LOGIN_TOKEN", "MIOS_PORTAL_PASSWORD"]}},
        "portal": {"password": "hunter2", "title": "Portal"},
        "routing": {"mode": "auto", "domains": {"files": {"desc": "Files", "verbs": ["b", "a"]}}},
        "packages": {"sections": ["base"], "base": {"enable": True, "pkgs": ["audit"], "requires_sections": ["x"]}},
        "verbs": {
            "_defaults": {"tier": "common"},
            "login": {"sig": "login", "desc": "Log in", "token": "abc", "sandbox_profile": "ro"},
            "not_a_table": 3,
        },
    }

    def test_packages_and_routing_domains_reach_config_kv_as_written(self):
        rows = {(scope, key): json.loads(value) for scope, key, value in seed_db_config.config_kv_rows(self.DATA)}
        self.assertEqual(rows[("packages", "base")], self.DATA["packages"]["base"])
        self.assertEqual(rows[("packages", "sections")], ["base"])
        self.assertEqual(rows[("routing", "domains")]["files"]["verbs"], ["b", "a"])
        self.assertNotIn(("portal", "password"), rows)
        self.assertEqual(rows[("portal", "title")], "Portal")

    def test_each_verb_reaches_config_kv_as_written_without_credentials(self):
        rows = {key: json.loads(value) for scope, key, value in seed_db_config.verb_kv_rows(self.DATA)
                if scope == "verbs"}
        self.assertEqual(rows, {"login": {"sig": "login", "desc": "Log in", "sandbox_profile": "ro"}})
        self.assertEqual(seed_db_config.verb_kv_rows({"verbs": []}), [])
        self.assertEqual(seed_db_config.verb_kv_rows({}), [])


class TestLogicalPhaseCatalog(unittest.TestCase):
    def setUp(self):
        from pathlib import Path
        import tempfile
        self.root = Path(__file__).resolve().parents[3]
        self.manifest = self.root / "usr/share/mios/mios.toml"
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-seed-phases-")
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name)

    def test_real_native_catalog_preserves_native_members_and_dependency_order(self):
        import tomllib
        original = tomllib.loads(self.manifest.read_text())["build"]["phases"]["list"]
        rows = seed_db_config.get_build_phases(str(self.manifest))
        self.assertEqual([row["script"] for row in rows], [phase["script"] for phase in original])
        self.assertEqual(sum(row.get("native") is not None for row in rows), 2)
        for index, row in enumerate(rows):
            self.assertEqual(row["deps"], [rows[index-1]["script"]] if index else [])
            self.assertEqual(row["stage"], "container")

    def test_a_build_left_in_the_source_folder_does_not_replace_the_installed_program(self):
        from unittest.mock import patch
        started = []
        def run(argv, **_):
            started.append(argv[0])
            return type("Result", (), {"stdout": '[{"name": "phase"}]'})
        with patch("os.path.isfile", return_value=True), patch("os.access", return_value=True), \
                patch.object(seed_db_config.subprocess, "run", run), patch.dict(os.environ):
            os.environ.pop("MIOS_MIOSD_BIN", None)
            seed_db_config.get_build_phases(str(self.manifest))
        self.assertEqual(started, ["/usr/libexec/mios/miosd"])

    def test_catalog_error_and_explicit_missing_native_binary_fail_before_connection(self):
        from unittest.mock import MagicMock, patch
        import types
        invalid = self.directory / "invalid.toml"
        invalid.write_text(self.manifest.read_text().replace('native = "chrony"', 'native = "unknown"'))
        psycopg = types.SimpleNamespace(connect=MagicMock())
        for environment in [
            {"MIOS_TOML": str(invalid)},
            {"MIOS_TOML": str(self.manifest), "MIOS_MIOSD_BIN": str(self.directory/"missing")},
            {"MIOS_TOML": str(self.manifest), "MIOS_MIOSD_BIN": ""},
        ]:
            with self.subTest(environment=environment), patch.dict(sys.modules, {"psycopg": psycopg}), patch.dict(os.environ, environment):
                self.assertEqual(seed_db_config.main(), 1)
                psycopg.connect.assert_not_called()

    def test_seed_records_all_logical_phases_with_real_native_provider_and_firstboot(self):
        from unittest.mock import MagicMock, patch
        import types
        connection = MagicMock()
        cursor = connection.cursor.return_value.__enter__.return_value
        psycopg = types.SimpleNamespace(connect=MagicMock())
        psycopg.connect.return_value.__enter__.return_value = connection
        with patch.dict(sys.modules, {"psycopg": psycopg}), patch.dict(os.environ, {"MIOS_TOML": str(self.manifest)}):
            self.assertEqual(seed_db_config.main(), 0)
        records = [call.args[1] for call in cursor.execute.call_args_list
                   if "INSERT INTO build_phase" in call.args[0]]
        containers = [row for row in records if len(row) == 3]
        expected = seed_db_config.get_build_phases(str(self.manifest))
        self.assertEqual([row[1] for row in containers], [row["script"] for row in expected])
        self.assertIn("42-chrony-render.sh", [row[1] for row in containers])
        self.assertIn("43-nut-render.sh", [row[1] for row in containers])
        for actual, row in zip(containers, expected):
            self.assertEqual(json.loads(actual[2]), row["deps"])
        firstboot = [row[0] for row in records if len(row) == 1]
        expected_firstboot = {"firstboot/"+path.name for path in (self.root/"automation/firstboot").glob("*.sh")}
        self.assertEqual(set(firstboot), expected_firstboot)

    def test_unavailable_database_dependency_still_fails_honestly(self):
        from unittest.mock import patch
        with patch.dict(sys.modules, {"psycopg": None}):
            self.assertEqual(seed_db_config.main(), 2)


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
        data = {
            "security": {
                "secret_keys": {
                    "keys": [
                        "MIOS_PORTAL_PASSWORD",
                        "MIOS_IDENTITY_DEFAULT_PASSWORD",
                        "MIOS_FORGE_ADMIN_PASSWORD",
                        "MIOS_VERBS_LOGIN_TOKEN",
                    ]
                }
            },
            "identity": {"username": "operator", "default_password": self.SENTINEL},
            "portal": {"password": self.SENTINEL, "title": "MiOS"},
            "forge": {"admin_password": self.SENTINEL},
            "verbs": {
                "_defaults": {"tier": "common"},
                "login": {"sig": "login", "desc": "Sign in", "token": self.SENTINEL},
            },
        }
        kv_blob = json.dumps(seed_db_config.config_kv_rows(data))
        verb_blob = json.dumps(seed_db_config.verb_kv_rows(data))
        self._assert_no_sentinel(kv_blob, verb_blob)
        self.assertIn("operator", kv_blob)
        self.assertIn("Sign in", verb_blob)

    def test_mios_credential_cli_never_leaks_sentinel_on_success_or_failure(self):
        import subprocess
        cred_bin = self.root / "usr/libexec/mios/mios-credential"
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
        }
        # Success paths: check, username, hash (outputs sha512-crypt, never plaintext).
        for args in (["check"], ["username"], ["hash"]):
            proc = subprocess.run([sys.executable, str(cred_bin), *args],
                                  capture_output=True, text=True, env=base_env, timeout=15)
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
            proc = subprocess.run([sys.executable, str(cred_bin), *args],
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
