#!/usr/bin/env python3
# AI-hint: Offline admission and runtime guard tests using the installed native resolver; all probes, sleeps and service actions are mocked.
# AI-related: usr/libexec/mios/ai/heavy-resource-guard, usr/libexec/mios/mios-gpu-passthrough, usr/share/mios/mios.toml
# AI-functions: HeavyResourceGuardTests, HeavyGuardEntryPointTests

import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from settings_page import fields  # noqa: E402


ROOT = Path(__file__).resolve().parents[1]
GUARD = Path(os.environ.get("MIOS_TEST_HEAVY_GUARD", ROOT / "usr/libexec/mios/ai/heavy-resource-guard"))
GPU_PASSTHROUGH = ROOT / "usr/libexec/mios/mios-gpu-passthrough"
SECTION = "wsl2.dev_vm.heavy_resource_guard"
DEFAULTS = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["wsl2"]["dev_vm"]["heavy_resource_guard"]
NUMERIC = tuple(key for key, value in DEFAULTS.items() if type(value) is int)
HARNESS = r'''
source "$1"
log() { printf '%s\n' "$*"; }
sleep() { printf '%s\n' "$1" >> "$TEST_ROOT/sleeps"; }
next_sample() {
    local key=$1 count=0 value
    [[ -f "$TEST_ROOT/$key.count" ]] && read -r count < "$TEST_ROOT/$key.count"
    count=$((count + 1)); printf '%s\n' "$count" > "$TEST_ROOT/$key.count"
    value=$(sed -n "${count}p" "$TEST_ROOT/$key.samples")
    [[ "$value" == FAIL ]] && return 1
    printf '%s\n' "$value"
}
if [[ "$TEST_REAL_WINDOWS_PROBE" != 1 ]]; then win_avail() { next_sample win; }; fi
wsl_avail() { next_sample wsl; }
vram_free() { next_sample vram; }
systemctl() {
    printf '%s\n' "$*" >> "$TEST_ROOT/service-calls"
    case "$1" in
        is-active)
            local count=0
            [[ -f "$TEST_ROOT/active.count" ]] && read -r count < "$TEST_ROOT/active.count"
            count=$((count + 1)); printf '%s\n' "$count" > "$TEST_ROOT/active.count"
            (( count <= TEST_LOOPS ));;
        stop) return 0;;
        *) return 99;;
    esac
}
main "$2"
'''


def toml_table(values):
    return f"[{SECTION}]\n" + "".join(f"{key} = {json.dumps(value)}\n" for key, value in values.items())


@unittest.skipUnless(Path("/usr/bin/mios-toml-get").exists() and Path("/usr/bin/jq").exists(), "requires installed native MiOS resolver and jq")
class HeavyResourceGuardTests(unittest.TestCase):
    def run_guard(self, mode="check", *, changes=None, missing=(), win=None, wsl=None,
                  vram=None, host=None, invalid_toml=False, real_win_probe=False):
        config = dict(DEFAULTS, windows_probe_python="/unused/python.exe",
                      windows_probe_script=r"C:\unused\memory probe.py")
        config.update(changes or {})
        for key in missing:
            config.pop(key)
        with tempfile.TemporaryDirectory(prefix="mios-heavy-guard-") as temporary:
            root = Path(temporary)
            env = dict(os.environ, TEST_ROOT=temporary, TEST_LOOPS=str(len(win or [4096] * 3)),
                       TEST_REAL_WINDOWS_PROBE="1" if real_win_probe else "0")
            for tier in ("VENDOR", "HOST", "USER"):
                path = root / f"{tier.lower()}.toml"
                path.write_text(toml_table(config) if tier == "VENDOR" else toml_table(host or {}) if tier == "HOST" else "")
                directory = root / f"{tier.lower()}.d"
                directory.mkdir()
                env[f"MIOS_{tier}_TOML"] = str(path)
                env[f"MIOS_{tier}_TOML_D"] = str(directory)
            if invalid_toml:
                (root / "vendor.toml").write_text("[broken")
            count = int(env["TEST_LOOPS"])
            for key, values in (("win", win or [4096] * count), ("wsl", wsl or [4608] * count), ("vram", vram or [6144] * count)):
                (root / f"{key}.samples").write_text("\n".join(map(str, values)) + "\n")
            result = subprocess.run(["bash", "-c", HARNESS, "bash", str(GUARD), mode], env=env,
                                    text=True, capture_output=True, timeout=5)
            artifacts = {path.name: path.read_text() for path in root.iterdir() if path.is_file()}
            return result, artifacts

    def assert_held(self, **kwargs):
        result, artifacts = self.run_guard(**kwargs)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("HELD:", result.stdout)
        self.assertNotIn("service-calls", artifacts)
        return artifacts

    def test_three_healthy_start_samples_have_two_short_intervals(self):
        result, artifacts = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(artifacts["win.count"], "3\n")
        self.assertEqual(artifacts["sleeps"], "2\n2\n")
        self.assertNotIn("service-calls", artifacts)

    def test_start_requires_four_gib_not_running_floor(self):
        for value in (2048, 3072, 4095):
            with self.subTest(value=value):
                artifacts = self.assert_held(win=[value])
                self.assertEqual(artifacts["win.count"], "1\n")

    def test_late_headroom_drop_rejects_start_without_retry(self):
        artifacts = self.assert_held(win=[4096, 4096, 4095])
        self.assertEqual(artifacts["win.count"], "3\n")
        self.assertEqual(artifacts["sleeps"], "2\n2\n")

    def test_start_margin_covers_observed_model_load(self):
        self.assertGreater(DEFAULTS["windows_start_min_mib"] - 1229, DEFAULTS["windows_run_min_mib"])

    def test_other_start_floors_remain_enforced(self):
        self.assert_held(wsl=[4607])
        self.assert_held(vram=[6143])

    def test_running_floor_and_interval_are_unchanged(self):
        result, artifacts = self.run_guard("watch", win=[3072, 2048, 2300], wsl=[1536] * 3)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("stop", artifacts["service-calls"])
        self.assertEqual(artifacts["sleeps"], "10\n10\n10\n")

    def test_three_low_samples_stop_once(self):
        for samples in ({"win": [2047] * 3}, {"win": [4096] * 3, "wsl": [1535] * 3}):
            with self.subTest(samples=samples):
                result, artifacts = self.run_guard("watch", **samples)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(artifacts["service-calls"].count("stop --no-block mios-llm-heavy.service"), 1)
                self.assertEqual(artifacts["sleeps"], "10\n10\n")

    def test_healthy_sample_resets_low_strikes(self):
        result, artifacts = self.run_guard("watch", win=[2047, 2047, 2048, 2047, 2047])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("stop", artifacts["service-calls"])

    def test_missing_or_invalid_probe_data_fails_closed(self):
        for value in ("", "FAIL", "error 4096", "-1", "1.0", "0004096", "2147483648"):
            with self.subTest(value=value):
                self.assert_held(win=[value])

    def test_missing_host_probe_counts_runtime_strikes(self):
        result, artifacts = self.run_guard("watch", win=["FAIL"] * 3)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("stop --no-block", artifacts["service-calls"])

    def test_actual_missing_host_probe_executable_fails_closed(self):
        self.assert_held(real_win_probe=True)

    def test_actual_host_probe_output_is_not_digit_scraped(self):
        self.assert_held(real_win_probe=True, changes={"windows_probe_python": "/bin/printf",
                                                    "windows_probe_script": "error 4096"})
        self.assert_held(real_win_probe=True, changes={"windows_probe_python": "/bin/printf",
                                                    "windows_probe_script": "4096\\n4096"})

    def test_actual_host_probe_path_and_argument_are_used(self):
        result, artifacts = self.run_guard(real_win_probe=True,
                                          changes={"windows_probe_python": "/bin/printf",
                                                   "windows_probe_script": "4096"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(artifacts["sleeps"], "2\n2\n")

    def test_unresponsive_host_probe_times_out_closed(self):
        self.assert_held(real_win_probe=True, changes={"windows_probe_python": "/bin/sleep",
                                                    "windows_probe_script": "30",
                                                    "probe_timeout_seconds": 1})

    def test_all_numeric_settings_reject_missing_or_invalid_values(self):
        for key in NUMERIC:
            with self.subTest(key=key, value="missing"):
                self.assertNotIn("win.count", self.assert_held(missing=[key]))
            for value in (0, -1, True, "3", 1.5, 1.0, 2147483648):
                with self.subTest(key=key, value=value):
                    self.assertNotIn("win.count", self.assert_held(changes={key: value}))

    def test_missing_disabled_or_invalid_probe_config_fails_closed(self):
        for key in ("enabled", "windows_probe_python", "windows_probe_script"):
            with self.subTest(key=key, value="missing"):
                self.assertNotIn("win.count", self.assert_held(missing=[key]))
        for changes in ({"enabled": False}, {"enabled": "true"}, {"windows_probe_python": ""},
                        {"windows_probe_script": ""}, {"windows_probe_script": "bad\npath"},
                        {"windows_start_min_mib": 2047}, {"wsl_start_min_mib": 1535}):
            with self.subTest(changes=changes):
                self.assertNotIn("win.count", self.assert_held(changes=changes))

    def test_malformed_native_config_fails_closed(self):
        self.assertNotIn("win.count", self.assert_held(invalid_toml=True))

    def test_native_host_override_is_used(self):
        self.assert_held(host={"windows_start_min_mib": 5000}, win=[4999])
        result, artifacts = self.run_guard(host={"windows_start_min_mib": 5000}, win=[5000] * 3)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(artifacts["win.count"], "3\n")

    def test_configurator_has_every_guard_setting(self):
        keys = {f"{SECTION}.{key}" for key in DEFAULTS}
        self.assertEqual(set(fields(*keys)), keys)


class HeavyGuardEntryPointTests(unittest.TestCase):
    """`mios-gpu-passthrough --heavy-guard` is the guard's only entry point."""

    def run_entry(self, *args):
        env = {"PATH": "/usr/bin:/bin", "MIOS_GPU_PASSTHROUGH_CONF": "/nonexistent", "MIOS_HEAVY_GUARD_LIB": str(GUARD)}
        return subprocess.run(["bash", str(GPU_PASSTHROUGH), *args], env=env, capture_output=True, text=True, timeout=30)

    def test_the_mode_reaches_the_guard_and_refuses_an_unknown_action(self):
        result = self.run_entry("--heavy-guard", "start")
        self.assertEqual(result.returncode, 2, result)
        self.assertIn("usage: mios-gpu-passthrough --heavy-guard check|watch", result.stderr)

    def test_the_library_is_sourced_not_run(self):
        self.assertFalse(os.access(GUARD, os.X_OK), "the guard is a sourced library of mios-gpu-passthrough")
        self.assertNotIn('BASH_SOURCE[0]', GUARD.read_text(encoding="utf-8"))
        self.assertTrue(os.access(GPU_PASSTHROUGH, os.X_OK))

    def test_an_unknown_option_is_still_refused(self):
        result = self.run_entry("--bogus")
        self.assertEqual(result.returncode, 2, result)


if __name__ == "__main__":
    unittest.main()
