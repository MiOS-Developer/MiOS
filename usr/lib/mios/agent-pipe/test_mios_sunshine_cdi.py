# AI-hint: Isolated controls for user Sunshine CDI projection across GPU vendors.
# AI-related: usr/libexec/mios/mios-gpu-passthrough, usr/share/mios/mios.toml
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[4]
HELPER = ROOT / "usr/libexec/mios/mios-gpu-passthrough"

class TestSunshineCdi(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.cdi = self.root / "cdi"
        self.cdi.mkdir()
        self.units = self.root / "users"
        self.output = self.units / "mios-sunshine.container.d/20-mios-cdi.conf"
        self.log = self.root / "commands"
        self.config = {
            "services.sunshine": {"cdi_vendors": ["nvidia"]},
            "gpu.cdi": {
                "nvidia": {"device": "nvidia.com/gpu=all", "specs": ["nvidia.yaml"]},
                "amd": {"device": "amd.com/gpu=all", "specs": ["amd.json"]},
            },
            "gpu.vendors": {},
        }
        self.config_file = self.root / "config.json"
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.tool("toml", '#!/usr/bin/env python3\nimport json, os, sys\nprint(json.load(open(os.environ["CONFIG"]))[sys.argv[2]])\n'.replace(
            'print(json.load(open(os.environ["CONFIG"]))[sys.argv[2]])',
            'print(json.dumps(json.load(open(os.environ["CONFIG"]))[sys.argv[2]]))'))
        self.tool("systemctl", '#!/bin/sh\nprintf "systemctl %s\\n" "$*" >> "$COMMANDS"\nif [ "$1" = list-units ]; then echo "user@1000.service loaded active running User Manager"; exit 0; fi\nif [ "$1" = --user ]; then exit "${RELOAD_RC:-0}"; fi\n')
        self.tool("getent", '#!/bin/sh\necho "operator:x:1000:1000::/home/operator:/bin/bash"\n')
        self.tool("runuser", '#!/bin/sh\nprintf "%s\\n" "$*" >> "$COMMANDS"\nexit "$' + '{RELOAD_RC:-0}"\n')
        self.tool("setpriv", '#!/bin/sh\nwhile [ "$#" -gt 0 ]; do case "$1" in --) shift; break ;; *) shift ;; esac; done\nexec "$@"\n')
        self.env = dict(os.environ, PATH=str(self.bin)+":"+os.environ["PATH"],
                        _MIOS_TOML_GET=str(self.bin/"toml"), CONFIG=str(self.config_file),
                        COMMANDS=str(self.log), MIOS_CDI_DIR=str(self.cdi),
                        MIOS_USER_QUADLET_DIR=str(self.units),
                        MIOS_GPU_PASSTHROUGH_CONF=str(self.root/"absent.conf"))

    def tool(self, name, text):
        path=self.bin/name
        path.write_text(text)
        path.chmod(0o755)

    def spec(self, nodes=None):
        content={"cdiVersion":"0.6.0","kind":"nvidia.com/gpu",
                 "devices":[{"name":"all","containerEdits":{"deviceNodes":nodes if nodes is not None else [{"path":"/dev/null"}]}}]}
        (self.cdi/"nvidia.yaml").write_text(json.dumps(content))
        return content

    def run_helper(self, code=0):
        self.config_file.write_text(json.dumps(self.config))
        result=subprocess.run(["bash",str(HELPER),"--sunshine-only"],env=self.env,text=True,capture_output=True)
        self.assertEqual(result.returncode,code,result.stderr)
        return result

    def test_absent_nvidia_preserves_base_devices_and_never_restarts(self):
        self.run_helper()
        self.assertNotIn("AddDevice=",self.output.read_text())
        commands=self.log.read_text()
        self.assertIn("systemctl --user daemon-reload",commands)
        self.assertNotIn("restart",commands)

    def test_amd_only_never_requests_nvidia(self):
        (self.cdi/"amd.json").write_text('{"kind":"amd.com/gpu","devices":[{"name":"all"}]}')
        self.run_helper()
        self.assertNotIn("AddDevice=",self.output.read_text())

    def test_nvidia_appends_and_second_run_is_idempotent(self):
        self.spec()
        self.run_helper()
        self.assertIn("AddDevice=nvidia.com/gpu=all\n",self.output.read_text())
        self.assertNotIn("AddDevice=\n",self.output.read_text())
        stamp=self.output.stat().st_mtime_ns
        self.run_helper()
        self.assertEqual(self.output.stat().st_mtime_ns,stamp)
        self.assertNotIn('restart',self.log.read_text())

    def test_removal_clears_only_managed_cdi(self):
        self.spec()
        self.run_helper()
        operator=self.output.with_name("90-operator.conf")
        operator.write_text("[Container]\nAddDevice=/dev/video0\n")
        (self.cdi/"nvidia.yaml").unlink()
        self.run_helper()
        self.assertNotIn("AddDevice=",self.output.read_text())
        self.assertIn("/dev/video0",operator.read_text())

    def test_empty_spec_and_regular_file_node_are_rejected(self):
        for nodes in ([], [{"path":str(self.config_file)}], [{"path":"/absent/mios-device"}]):
            with self.subTest(nodes=nodes):
                self.spec(nodes)
                self.run_helper()
                self.assertNotIn("AddDevice=",self.output.read_text())

    def test_missing_driver_mount_and_hook_are_rejected(self):
        for key,item in (("mounts",{"hostPath":"/missing-driver"}),("hooks",{"path":"/missing-hook"})):
            with self.subTest(key=key):
                spec=self.spec()
                spec["containerEdits"]={key:[item]}
                (self.cdi/"nvidia.yaml").write_text(json.dumps(spec))
                self.run_helper()
                self.assertNotIn("AddDevice=",self.output.read_text())

    def test_disabled_vendor(self):
        self.spec()
        self.config["gpu.vendors"]["nvidia"]=False
        self.run_helper()
        self.assertNotIn("AddDevice=",self.output.read_text())

    def test_unowned_dropin_is_preserved(self):
        self.output.parent.mkdir(parents=True)
        self.output.write_text("[Container]\nAddDevice=operator.example/gpu=all\n")
        before=self.output.read_bytes()
        self.run_helper(2)
        self.assertEqual(self.output.read_bytes(),before)

    def test_symlink_spec_is_rejected(self):
        target=self.root/"spec"
        target.write_text(json.dumps(self.spec()))
        (self.cdi/"nvidia.yaml").unlink()
        (self.cdi/"nvidia.yaml").symlink_to(target)
        self.run_helper()
        self.assertNotIn("AddDevice=",self.output.read_text())

    def test_unprotected_spec_is_rejected(self):
        self.spec()
        (self.cdi/"nvidia.yaml").chmod(0o666)
        self.run_helper()
        self.assertNotIn("AddDevice=",self.output.read_text())

    def test_invalid_ssot_preserves_existing_projection(self):
        self.spec()
        self.run_helper()
        before=self.output.read_bytes()
        self.config["services.sunshine"]["cdi_vendors"]="nvidia"
        self.run_helper(2)
        self.assertEqual(self.output.read_bytes(),before)

    def test_reload_failure_is_reported(self):
        self.env["RELOAD_RC"]="1"
        self.run_helper(2)
        self.env["RELOAD_RC"]="0"
        self.run_helper()
        self.assertEqual(self.log.read_text().count("systemctl --user daemon-reload"),2)

    def test_canonical_unit_retains_generic_devices_and_refresh_hook(self):
        ssot=tomllib.loads((ROOT/"usr/share/mios/mios.toml").read_text())
        self.assertEqual(ssot["services"]["sunshine"]["cdi_vendors"],["nvidia"])
        self.assertEqual(ssot["containers"]["mios-sunshine"]["Container"]["AddDevice"],["/dev/dri","/dev/uinput"])
        hook=ssot["units"]["nvidia-cdi-refresh.service.d/50-mios-sunshine.conf"]["Service"]
        self.assertEqual(hook["ExecStartPost"],"/usr/libexec/mios/mios-gpu-passthrough --sunshine-only")

if __name__ == "__main__":
    unittest.main()
