#!/usr/bin/env python3
# AI-hint: Native provider-mock unit controls for the actual Windows installer login resolver and stdin hash handoff; never run the installer or a Windows provisioning command.
# AI-related: build-mios.ps1, tests/test-credential-ssot.py
"""Extract two actual functions with the PowerShell AST and test their boundaries.

These are Linux MiOS-DEV unit fixtures, not Windows installation acceptance.
The only executables named wsl.exe and podman resolve to private fixture files.
No real account, distro, machine, OpenSSL process or credential is accessed.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest


ROOT = Path(os.environ.get("MIOS_CRED_TEST_ROOT") or Path(__file__).resolve().parents[1])
PWSH = shutil.which("pwsh")
FIXTURE_HASH = "$6$fixturesalt$" + "A" * 86  # Format fixture, never a real password hash.
FIXTURE_PASSWORD = "fixture-stdin-\u0394\u03a9-'-$-`-password"

PS_FIXTURE = r"""
$ErrorActionPreference = 'Stop'
$tokens = $null; $errors = $null
$tree = [System.Management.Automation.Language.Parser]::ParseFile($env:MIOS_LOGIN_UNIT_SOURCE, [ref]$tokens, [ref]$errors)
if ($errors.Count -ne 0) { throw 'installer-source-parse-error' }
foreach ($name in @('Resolve-MiosLoginCredential', 'Get-PasswordHash')) {
    $found = @($tree.FindAll({ param($n)
        $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name
    }, $true))
    if ($found.Count -ne 1) { throw 'installer-function-not-unique' }
    . ([ScriptBlock]::Create($found[0].Extent.Text))
}
$script:Fixture = ConvertFrom-Json ([IO.File]::ReadAllText($env:MIOS_LOGIN_UNIT_INPUT))
function Resolve-MiosTomlLayers {
    foreach ($layer in $script:Fixture.layers) { [pscustomobject]@{ Path = $layer.path } }
}
function Get-MiosTomlValue {
    param($Section, $Key, $Default, $SourcePath)
    foreach ($layer in $script:Fixture.layers) {
        if ($layer.path -eq $SourcePath) {
            $property = $layer.values.PSObject.Properties[($Section + '.' + $Key)]
            if ($null -ne $property -and $property.Value) { return [string]$property.Value }
            return $Default
        }
    }
    return $Default
}
$script:BuilderDistro = 'MiOS-fixture-primary'
$script:LegacyDistro = 'MiOS-fixture-legacy'
$OutputEncoding = [Text.Encoding]::ASCII
try {
    if ($script:Fixture.action -eq 'resolve') {
        $value = Resolve-MiosLoginCredential
    } else {
        $value = Get-PasswordHash -Plain $script:Fixture.plain
    }
    @{ ok = $true; value = $value; encoding_after = $OutputEncoding.CodePage } | ConvertTo-Json -Depth 8 -Compress
} catch {
    @{ ok = $false; error = $_.Exception.Message; encoding_after = $OutputEncoding.CodePage } | ConvertTo-Json -Depth 8 -Compress
}
"""

PROVIDER_FIXTURE = r"""
import json
import os
from pathlib import Path
import sys

provider = Path(sys.argv[0]).name
incoming = sys.stdin.buffer.read()
row = {"provider": provider, "argv": sys.argv[1:], "stdin": incoming.decode("utf-8")}
with open(os.environ["MIOS_LOGIN_UNIT_LOG"], "a", encoding="utf-8") as output:
    output.write(json.dumps(row, ensure_ascii=False) + "\n")
mode = os.environ["MIOS_LOGIN_UNIT_MODE"]
if mode == "fail" or (mode == "wsl-fail" and provider == "wsl.exe"):
    raise SystemExit(17)
print(os.environ["MIOS_LOGIN_UNIT_HASH"])
"""


@unittest.skipUnless(os.name == "posix", "Linux MiOS-DEV is required for executable provider fixtures")
@unittest.skipUnless(PWSH, "pwsh is required for Native installer-function unit controls")
class TestWindowsLoginCredential(unittest.TestCase):
    def _run(self, action: str, *, layers=(), plain=None, mode="success"):
        with tempfile.TemporaryDirectory(prefix="mios-login-unit-") as directory:
            work = Path(directory)
            commands = work / "bin"
            commands.mkdir(mode=0o700)
            provider = "#!" + sys.executable + "\n" + textwrap.dedent(PROVIDER_FIXTURE)
            for name in ("wsl.exe", "podman"):
                path = commands / name
                path.write_text(provider, encoding="utf-8")
                path.chmod(0o700)
            request = work / "request.json"
            request.write_text(json.dumps({"action": action, "layers": layers, "plain": plain}), encoding="utf-8")
            script = work / "unit.ps1"
            script.write_text(PS_FIXTURE, encoding="utf-8")
            log = work / "provider.jsonl"
            env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
            env.update({
                "PATH": str(commands) + os.pathsep + env.get("PATH", ""),
                "MIOS_LOGIN_UNIT_SOURCE": str(ROOT / "build-mios.ps1"),
                "MIOS_LOGIN_UNIT_INPUT": str(request),
                "MIOS_LOGIN_UNIT_LOG": str(log),
                "MIOS_LOGIN_UNIT_MODE": mode,
                "MIOS_LOGIN_UNIT_HASH": FIXTURE_HASH,
            })
            result = subprocess.run(
                [PWSH, "-NoProfile", "-NonInteractive", "-File", str(script)],
                capture_output=True, text=True, env=env, timeout=60,
            )
            self.assertEqual(result.returncode, 0, result.stderr[-600:])
            reply = json.loads(result.stdout)
            calls = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()] if log.exists() else []
            return reply, calls

    def _assert_private_stdin(self, calls):
        self.assertTrue(calls)
        for call in calls:
            self.assertEqual(call["stdin"].rstrip("\r\n"), FIXTURE_PASSWORD)
            self.assertIn("-stdin", call["argv"])
            self.assertNotIn(FIXTURE_PASSWORD, " ".join(call["argv"]))
            self.assertNotIn("run", call["argv"])
            self.assertNotIn("apk", call["argv"])

    def test_layered_resolution_keeps_operator_priority_and_explicit_hash(self):
        for values, expected in (
            ({"identity.default_password": FIXTURE_PASSWORD}, {"Hash": "", "Plain": FIXTURE_PASSWORD}),
            ({"auth.password_hash": FIXTURE_HASH}, {"Hash": FIXTURE_HASH, "Plain": ""}),
        ):
            with self.subTest(keys=tuple(values)):
                reply, calls = self._run("resolve", layers=[
                    {"path": "operator", "values": values},
                    {"path": "vendor", "values": {"auth.password_hash": FIXTURE_HASH}},
                ])
                self.assertTrue(reply["ok"], reply)
                self.assertEqual(reply["value"], expected)
                self.assertEqual(calls, [])

    def test_missing_invalid_and_control_credentials_never_fall_back(self):
        cases = [
            ([], "no login credential in any mios.toml layer"),
            ([{"path": "operator", "values": {}}], "no login credential in any mios.toml layer"),
            ([{"path": "operator", "values": {"auth.password_hash": "not-a-hash"}}], "auth.password_hash"),
            ([{"path": "operator", "values": {"auth.password_hash": "$6$truncated"}}], "auth.password_hash"),
            ([{"path": "operator", "values": {"identity.default_password": "fixture-refused\ncredential"}}], "control characters"),
        ]
        for layers, error in cases:
            with self.subTest(error=error, layers=len(layers)):
                if layers and layers[0]["values"]:
                    layers = layers + [{"path": "vendor", "values": {"identity.default_password": FIXTURE_PASSWORD}}]
                reply, calls = self._run("resolve", layers=layers)
                self.assertFalse(reply["ok"], reply)
                self.assertIn(error, reply["error"])
                self.assertNotIn(FIXTURE_PASSWORD, reply["error"])
                self.assertNotIn("fixture-refused", reply["error"])
                self.assertEqual(calls, [])

    def test_wsl_hashing_uses_unicode_stdin_and_restores_encoding(self):
        reply, calls = self._run("hash", plain=FIXTURE_PASSWORD)
        self.assertTrue(reply["ok"], reply)
        self.assertEqual(reply["value"], FIXTURE_HASH)
        self.assertEqual(reply["encoding_after"], 20127)
        self.assertEqual([c["provider"] for c in calls], ["wsl.exe"])
        self._assert_private_stdin(calls)

    def test_existing_machine_fallback_uses_the_same_private_stdin(self):
        reply, calls = self._run("hash", plain=FIXTURE_PASSWORD, mode="wsl-fail")
        self.assertTrue(reply["ok"], reply)
        self.assertEqual(reply["value"], FIXTURE_HASH)
        self.assertEqual(reply["encoding_after"], 20127)
        self.assertEqual([c["provider"] for c in calls], ["wsl.exe", "wsl.exe", "podman"])
        self.assertEqual(calls[-1]["argv"][:3], ["machine", "ssh", "MiOS-fixture-primary"])
        self._assert_private_stdin(calls)

    def test_invalid_plaintext_never_invokes_hash_providers(self):
        for plain in (None, "", "fixture-refused\ncredential", "fixture-refused\x00credential"):
            with self.subTest(kind="empty" if not plain else "control"):
                reply, calls = self._run("hash", plain=plain)
                self.assertFalse(reply["ok"], reply)
                self.assertIn("identity.default_password", reply["error"])
                self.assertNotIn("fixture-refused", reply["error"])
                self.assertEqual(calls, [])

    def test_provider_failure_has_no_default_or_unrelated_image_fallback(self):
        reply, calls = self._run("hash", plain=FIXTURE_PASSWORD, mode="fail")
        self.assertFalse(reply["ok"], reply)
        self.assertIn("no credential was substituted", reply["error"])
        self.assertNotIn(FIXTURE_PASSWORD, reply["error"])
        self.assertEqual(reply["encoding_after"], 20127)
        self.assertEqual([c["provider"] for c in calls], ["wsl.exe", "wsl.exe", "podman"])
        self._assert_private_stdin(calls)



@unittest.skipUnless(os.name == "posix" and PWSH, "Linux PowerShell is required")
class TestInstallerSettingsFiles(unittest.TestCase):
    def test_the_checkout_every_account_can_change_is_no_settings_layer(self):
        """C:\\MiOS inherits write access for every signed-in account; a planted file bounded the elevated firewall step."""
        with tempfile.TemporaryDirectory(prefix="mios-installer-layers-") as directory:
            root = Path(directory)
            for tree, value in (("", "admin"), ("MiOS/", "planted")):
                path = root / f"{tree}usr/share/mios/mios.toml"
                path.parent.mkdir(parents=True)
                path.write_text(f'[ports]\n{value} = 1\n')
            script = root / "unit.ps1"
            script.write_text(r"""
$tree = [Management.Automation.Language.Parser]::ParseFile($env:SOURCE, [ref]$null, [ref]$null)
$layers = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Resolve-MiosTomlLayers' }, $true)
. ([ScriptBlock]::Create($layers.Extent.Text))
$script:_MiosTomlCache = @{}
Resolve-MiosTomlLayers | ForEach-Object { $_.Text }
""")
            result = subprocess.run(
                [PWSH, "-NoProfile", "-NonInteractive", "-File", str(script)], capture_output=True, text=True, timeout=60,
                env={"PATH": os.environ["PATH"], "HOME": directory, "USERPROFILE": f"{directory}/home",
                     "APPDATA": f"{directory}/appdata", "SystemDrive": directory, "SOURCE": str(ROOT / "build-mios.ps1")})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("admin", result.stdout)
            self.assertNotIn("planted", result.stdout)


class TestWindowsAskProjection(unittest.TestCase):
    """Run the staged ask script against synthetic native/HTTP providers."""
    def setUp(self):
        if not PWSH or os.name != "posix":
            self.skipTest("MiOS-DEV PowerShell required")
        self.temp = tempfile.TemporaryDirectory(prefix="mios-ask-route-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        source = (ROOT / "build-mios.ps1").read_text()
        body = source.split("    $askScript = @'\n", 1)[1].split("\n'@", 1)[0]
        self.script = self.root / "mios-ask.ps1"
        self.script.write_text(body)
        self.provider = self.root / "mios-resolver.exe"
        self.provider.write_text(
            "#!/usr/bin/python3\nimport os,sys\nfrom pathlib import Path\n"
            "assert sys.argv[1:] == ['--emit=json']\n"
            "mode=os.environ.get('MIOS_ASK_TEST_MODE','')\n"
            "if mode=='fail':\n print('fixture-private-key',file=sys.stderr)\n sys.exit(17)\n"
            "print('invalid-json' if mode=='json' else Path(os.environ['MIOS_ASK_TEST_INPUT']).read_text())\n")
        self.provider.chmod(0o700)
        self.exports = {"MIOS_AI_ENDPOINT": "http://127.0.0.1:18700/v1",
                        "MIOS_AI_AGENT_MODEL": "fixture-agent",
                        "MIOS_AI_MODEL": "fixture-backend",
                        "MIOS_AI_KEY": "fixture-private-key"}
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        self.env.update({"MIOS_ASK_TEST_SCRIPT": str(self.script),
                         "MIOS_ASK_TEST_INPUT": str(self.root / "resolved.json"),
                         "MIOS_ASK_TEST_REQUEST": str(self.root / "request.json"),
                         "MIOS_AI_MODEL": "inherited-backend-must-not-route"})

    def run_ask(self):
        (self.root / "resolved.json").write_text(json.dumps({"exports": self.exports}))
        harness = r"""
$ErrorActionPreference = 'Stop'
function Invoke-RestMethod {
    param($Method, $Uri, $Headers, $Body, $TimeoutSec, $ErrorAction)
    @{ method=$Method; uri=$Uri; headers=$Headers; body=($Body | ConvertFrom-Json) } |
        ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $env:MIOS_ASK_TEST_REQUEST
    return @{choices=@(@{message=@{content='fixture-ok'}})}
}
try { & $env:MIOS_ASK_TEST_SCRIPT 'fixture question' }
catch { Write-Output $_.Exception.Message; exit 3 }
"""
        result = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", harness],
                                env=self.env, capture_output=True, text=True, timeout=20)
        request = self.root / "request.json"
        return result, json.loads(request.read_text()) if request.exists() else None

    def test_native_resolved_front_door_and_agent_model(self):
        result, request = self.run_ask()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(request["uri"], "http://127.0.0.1:18700/v1/chat/completions")
        self.assertEqual(request["body"]["model"], "fixture-agent")
        self.assertEqual(request["headers"]["Authorization"], "Bearer fixture-private-key")
        self.assertNotIn("fixture-private-key", result.stdout + result.stderr)

    def test_explicit_gateway_settings_win_without_backend_model_fallback(self):
        self.env.update(MIOS_AI_ENDPOINT="https://fixture.invalid:19700/v1/",
                        MIOS_AI_GATEWAY_MODEL="fixture-chosen", MIOS_AI_KEY="fixture-explicit-key")
        result, request = self.run_ask()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(request["uri"], "https://fixture.invalid:19700/v1/chat/completions")
        self.assertEqual(request["body"]["model"], "fixture-chosen")
        self.assertEqual(request["headers"]["Authorization"], "Bearer fixture-explicit-key")
        self.assertNotIn("fixture-explicit-key", result.stdout + result.stderr)

    def test_absent_gateway_model_fails_without_backend_substitution(self):
        self.exports.pop("MIOS_AI_AGENT_MODEL")
        result, request = self.run_ask()
        self.assertNotEqual(result.returncode, 0)
        self.assertIsNone(request)

    def test_invalid_or_credential_bearing_endpoint_never_sends(self):
        for endpoint in ("http://127.0.0.1:PLACEHOLDER/v1",
                         "https://name:fixture-private-key@example.invalid/v1",
                         "http://127.0.0.1/v1?key=fixture-private-key", "file:///v1"):
            with self.subTest(endpoint_kind=endpoint.split(":", 1)[0]):
                self.exports["MIOS_AI_ENDPOINT"] = endpoint
                result, request = self.run_ask()
                self.assertNotEqual(result.returncode, 0)
                self.assertIsNone(request)
                self.assertNotIn("fixture-private-key", result.stdout + result.stderr)

    def test_bad_resolver_output_and_exit_are_private_failures(self):
        for mode in ("fail", "json"):
            with self.subTest(mode=mode):
                self.env["MIOS_ASK_TEST_MODE"] = mode
                result, request = self.run_ask()
                self.assertNotEqual(result.returncode, 0)
                self.assertIsNone(request)
                self.assertNotIn("fixture-private-key", result.stdout + result.stderr)

    def test_missing_resolver_refuses_even_when_raw_env_is_present(self):
        self.provider.unlink()
        result, request = self.run_ask()
        self.assertNotEqual(result.returncode, 0)
        self.assertIsNone(request)

    def test_actual_native_layered_resolver_expands_front_door(self):
        native = os.environ.get("MIOS_ASK_TEST_RESOLVER")
        if not native:
            self.skipTest("Set MIOS_ASK_TEST_RESOLVER for the built native resolver proof")
        self.provider.unlink()
        self.provider.symlink_to(Path(native).resolve(strict=True))
        vendor = self.root / "vendor.toml"
        vendor.write_text(
            '[ai]\nendpoint="http://127.0.0.1:' + chr(36) + '{MIOS_PORTS_AGENT_PIPE}/v1"\n'
            'agent_model="fixture-vendor"\nmodel="fixture-backend"\nkey="fixture-private-key"\n'
            '[ports]\nstack_id=1\nagent_pipe=8700\n')
        host = self.root / "host.toml"
        host.write_text('[ai]\nagent_model="fixture-host"\n')
        user = self.root / "user.toml"
        user.write_text('[ai]\nagent_model="fixture-user"\n')
        self.env["MIOS_TOML_ROOT"] = str(self.root)
        for tier, path in (("VENDOR", vendor), ("HOST", host), ("USER", user)):
            self.env["MIOS_" + tier + "_TOML"] = str(path)
            self.env["MIOS_" + tier + "_TOML_D"] = str(self.root / (tier + ".absent"))
        result, request = self.run_ask()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(request["uri"], "http://127.0.0.1:18700/v1/chat/completions")
        self.assertEqual(request["body"]["model"], "fixture-user")
        self.assertNotIn("fixture-private-key", result.stdout + result.stderr)

    def test_unresolved_credential_never_sends(self):
        self.exports["MIOS_AI_KEY"] = chr(36) + "{MIOS_PRIVATE_KEY}"
        result, request = self.run_ask()
        self.assertNotEqual(result.returncode, 0)
        self.assertIsNone(request)

if __name__ == "__main__":
    unittest.main()
