#!/usr/bin/env python3
# AI-hint: Private hardware and official-toolkit boundary controls for hardware-backed CDI generation.
# AI-doc: usr/share/doc/mios/manual/ch20-container-device-interface-plumbing.md
# AI-related: usr/libexec/mios/mios-cdi-gen, tests/test-cdi-device-isolate.sh
from __future__ import annotations

import builtins
import contextlib
from datetime import datetime, timezone
import glob
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

_ROOT = Path(__file__).resolve().parent.parent
_CDI_GEN = os.environ.get("MIOS_CDI_GEN_UNDER_TEST", str(_ROOT / "usr/libexec/mios/mios-cdi-gen"))


def load_generator():
    loader = importlib.machinery.SourceFileLoader("mios_cdi_private", _CDI_GEN)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class Hardware:
    """Map kernel filesystem reads into private files; no host device mutation."""

    def __init__(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-cdi-hardware-")
        self.root = Path(self.temp.name)
        self.module = load_generator()
        self.characters = set()
        self.output = self.root / "output"
        self.original_open = builtins.open
        self.original_glob = glob.glob
        self.original_exists = os.path.exists
        self.original_isfile = os.path.isfile
        self.original_islink = os.path.islink
        self.original_readlink = os.readlink
        self.stack = contextlib.ExitStack()
        self.toolkit = "/usr/bin/nvidia-ctk"
        self.tool_status = 0
        self.tool_error = ""
        self.tool_output = None
        self.after_generate = None
        self.hook = self.root / "driver/nvidia-cdi-hook"
        self.hook.parent.mkdir()
        self.hook.write_text("#!/bin/sh\nexit 0\n")
        self.hook.chmod(0o755)
        self.library = self.root / "driver/libcuda.so"
        self.library.write_bytes(b"private driver library")

    def path(self, path):
        path = os.fspath(path) if isinstance(path, os.PathLike) else path
        if isinstance(path, str) and path.startswith(("/dev/", "/sys/", "/proc/")):
            return str(self.root / path.lstrip("/"))
        return path

    def write(self, path, text=""):
        target = Path(self.path(path))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        return target

    def character(self, path):
        self.write(path)
        self.characters.add(path)

    def driver(self, device, name):
        target = Path(self.path(device + "/driver"))
        if target.is_symlink():
            target.unlink()
        target.parent.mkdir(parents=True, exist_ok=True)
        target.symlink_to("/sys/bus/pci/drivers/" + name)

    def nvidia(self, address="0000:01:00.0", minor=0, driver="nvidia"):
        pci = "/sys/bus/pci/devices/" + address
        self.write(pci + "/vendor", "0x10de")
        self.write(pci + "/class", "0x030000")
        self.driver(pci, driver)
        self.write("/proc/driver/nvidia/gpus/" + address + "/information", f"Device Minor: {minor}\n")
        for path in (f"/dev/nvidia{minor}", "/dev/nvidiactl", "/dev/nvidia-uvm"):
            self.character(path)

    def dri(self, index=128, vendor="0x1002", driver="amdgpu"):
        render = "/dev/dri/renderD" + str(index)
        card = "/dev/dri/card" + str(index - 128)
        pci = "/sys/class/drm/" + Path(render).name + "/device"
        self.character(render)
        self.character(card)
        self.write(pci + "/vendor", vendor)
        self.write(pci + "/drm/" + Path(card).name)
        self.driver(pci, driver)

    def official_spec(self):
        paths = sorted(path for path in self.characters
                       if path.startswith("/dev/nvidia") and path[11:].isdigit())
        devices = [{"name": Path(path).name[6:], "containerEdits": {"deviceNodes": [{"path": path}]}}
                   for path in paths]
        if "/dev/dxg" in self.characters and not paths:
            devices = [{"name": "0", "containerEdits": {"deviceNodes": [{"path": "/dev/dxg"}]}}]
        if devices:
            devices.append({"name": "all", "containerEdits": {
                "deviceNodes": [node for device in devices for node in device["containerEdits"]["deviceNodes"]]}})
        return {
            "cdiVersion": "0.8.0", "kind": "nvidia.com/gpu",
            "annotations": {"fixture": "official-toolkit-output"},
            "devices": devices,
            "containerEdits": {
                "deviceNodes": [{"path": path} for path in ("/dev/nvidiactl", "/dev/nvidia-uvm")
                                if path in self.characters],
                "env": ["NVIDIA_VISIBLE_DEVICES=void"],
                "mounts": [{"hostPath": str(self.library), "containerPath": "/usr/lib64/libcuda.so",
                            "options": ["ro", "nosuid", "nodev", "bind"]}],
                "hooks": [{"hookName": "createContainer", "path": str(self.hook),
                           "args": ["nvidia-cdi-hook", "update-ldcache"]}],
            },
        }

    def generate(self, args, **kwargs):
        output = self.tool_output if self.tool_output is not None else json.dumps(self.official_spec())
        if self.after_generate:
            self.after_generate()
        return subprocess.CompletedProcess(args, self.tool_status, output, self.tool_error)

    def __enter__(self):
        def mapped_glob(pattern, *args, **kwargs):
            return [value.replace(str(self.root), "", 1) for value in
                    self.original_glob(self.path(pattern), *args, **kwargs)]
        self.stack.enter_context(mock.patch.object(glob, "glob", side_effect=mapped_glob))
        self.stack.enter_context(mock.patch.object(builtins, "open",
            side_effect=lambda path, *args, **kwargs: self.original_open(self.path(path), *args, **kwargs)))
        self.stack.enter_context(mock.patch.object(os.path, "exists",
            side_effect=lambda path: self.original_exists(self.path(path))))
        self.stack.enter_context(mock.patch.object(os.path, "isfile",
            side_effect=lambda path: self.original_isfile(self.path(path))))
        self.stack.enter_context(mock.patch.object(os.path, "islink",
            side_effect=lambda path: self.original_islink(self.path(path))))
        self.stack.enter_context(mock.patch.object(os, "readlink",
            side_effect=lambda path, *args, **kwargs: self.original_readlink(self.path(path), *args, **kwargs)))
        self.stack.enter_context(mock.patch.object(self.module, "_is_character_device",
            side_effect=lambda path: path in self.characters and self.original_exists(self.path(path)), create=True))
        self.stack.enter_context(mock.patch.object(shutil, "which", side_effect=lambda name: self.toolkit))
        self.runner = self.stack.enter_context(mock.patch.object(subprocess, "run", side_effect=self.generate))
        return self

    def __exit__(self, *args):
        self.stack.close()
        self.temp.cleanup()

    def mark_managed(self, name):
        state_path = self.output / ".mios-cdi-state"
        state = json.loads(state_path.read_text()) if state_path.exists() else {
            "owner": "mios-cdi-gen", "version": 1, "files": {}}
        state["files"][name] = hashlib.sha256((self.output / name).read_bytes()).hexdigest()
        state_path.write_text(json.dumps(state))

    def cli(self, *args):
        output = io.StringIO()
        with mock.patch.object(sys, "argv", ["mios-cdi-gen", "--output-dir", str(self.output), "--json", *args]), \
                contextlib.redirect_stdout(output):
            status = self.module.main()
        return status, json.loads(output.getvalue())


class TestCdiGen(unittest.TestCase):
    def test_binary_exists_and_executable(self):
        self.assertTrue(Path(_CDI_GEN).is_file())
        self.assertTrue(os.access(_CDI_GEN, os.X_OK))

    def test_real_character_check_rejects_regular_files(self):
        module = load_generator()
        with tempfile.NamedTemporaryFile(prefix="mios-cdi-regular-") as file:
            self.assertFalse(module._is_character_device(file.name))
        self.assertTrue(module._is_character_device("/dev/null"))

    def test_no_hardware_means_no_specs_even_when_all_forced(self):
        with Hardware() as f:
            status, result = f.cli("--vendor", "all", "--dry-run")
            self.assertEqual(status, 0)
            self.assertEqual(result["generated"], [])
            self.assertEqual(result["specs"], {})
            self.assertFalse(f.output.exists())
            f.runner.assert_not_called()

    def test_forced_vendor_without_hardware_is_unavailable(self):
        for vendor in ("nvidia", "amd", "intel"):
            with self.subTest(vendor=vendor), Hardware() as f:
                status, result = f.cli("--vendor", vendor, "--dry-run")
                self.assertEqual(status, 1)
                self.assertEqual(result["status"], "unavailable")
                self.assertEqual(result["generated"], [])

    def test_empty_builders_do_not_fabricate_devices(self):
        with Hardware() as f:
            self.assertEqual(f.module.build_nvidia_cdi_spec({"instances": {}, "common": []})["devices"], [])
            self.assertEqual(f.module.build_amd_cdi_spec([])["devices"], [])
            self.assertEqual(f.module.build_intel_cdi_spec([])["devices"], [])

    def test_nvidia_requires_current_driver_binding(self):
        with Hardware() as f:
            f.nvidia(driver="vfio-pci")
            self.assertEqual(f.module.find_nvidia_devices()["instances"], {})

    def test_nvidia_rejects_regular_file_instead_of_device(self):
        with Hardware() as f:
            f.nvidia()
            f.characters.remove("/dev/nvidia0")
            self.assertEqual(f.module.find_nvidia_devices()["instances"], {})

    def test_nvidia_requires_driver_minor_evidence(self):
        with Hardware() as f:
            f.nvidia()
            f.write("/proc/driver/nvidia/gpus/0000:01:00.0/information", "unreadable minor")
            self.assertEqual(f.module.find_nvidia_devices()["instances"], {})

    def test_nvidia_sparse_minors_are_preserved(self):
        with Hardware() as f:
            f.nvidia(minor=3)
            devices = f.module.find_nvidia_devices()
            self.assertEqual(devices["instances"]["3"]["index"], 3)

    def test_nvidia_non_display_pci_function_is_not_a_gpu(self):
        with Hardware() as f:
            f.nvidia()
            f.write("/sys/bus/pci/devices/0000:01:00.0/class", "0x040300")
            self.assertEqual(f.module.find_nvidia_devices()["instances"], {})

    def test_dri_vendor_and_bound_driver_must_match(self):
        with Hardware() as f:
            f.dri()
            f.dri(index=129, vendor="0x8086", driver="i915")
            self.assertEqual([n["render"] for n in f.module.find_dri_devices("0x1002")], ["/dev/dri/renderD128"])
            self.assertEqual([n["render"] for n in f.module.find_dri_devices("0x8086")], ["/dev/dri/renderD129"])
            f.driver("/sys/class/drm/renderD128/device", "vfio-pci")
            self.assertEqual(f.module.find_dri_devices("0x1002"), [])

    def test_unknown_dri_vendor_is_not_any_requested_vendor(self):
        with Hardware() as f:
            f.dri(vendor="")
            self.assertEqual(f.module.find_dri_devices("0x1002"), [])
            self.assertEqual(f.module.find_dri_devices("0x8086"), [])

    def test_regular_dri_file_is_not_a_device(self):
        with Hardware() as f:
            f.dri()
            f.characters.remove("/dev/dri/renderD128")
            self.assertEqual(f.module.find_dri_devices("0x1002"), [])

    def test_amd_kfd_without_render_gpu_does_not_advertise_a_gpu(self):
        with Hardware() as f:
            f.character("/dev/kfd")
            status, result = f.cli("--vendor", "all", "--dry-run")
            self.assertEqual(status, 0)
            self.assertEqual(result["generated"], [])

    def test_dri_binding_change_after_probe_is_rejected(self):
        with Hardware() as f:
            f.dri()
            nodes = f.module.find_dri_devices("0x1002")
            f.driver("/sys/class/drm/renderD128/device", "vfio-pci")
            with self.assertRaises(RuntimeError):
                f.module.build_amd_cdi_spec(nodes)

    def test_official_nvidia_spec_is_preserved_including_mounts_hooks_aliases(self):
        with Hardware() as f:
            f.nvidia()
            expected = f.official_spec()
            actual = f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())
            self.assertEqual(actual, expected)
            command = f.runner.call_args.args[0]
            self.assertIn("--output=", command)
            self.assertIn("--format=json", command)
            self.assertIn("--mode=nvml", command)
            self.assertIn("--device-id=all", command)

    def test_nvidia_requires_official_toolkit(self):
        with Hardware() as f:
            f.nvidia()
            f.toolkit = None
            with self.assertRaisesRegex(RuntimeError, "unavailable"):
                f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_toolkit_failure_has_no_handrolled_fallback(self):
        with Hardware() as f:
            f.nvidia()
            f.tool_status = 42
            f.tool_error = "driver/library mismatch"
            with self.assertRaisesRegex(RuntimeError, "driver/library mismatch"):
                f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_malformed_empty_or_wrong_kind_toolkit_spec_is_rejected(self):
        for value in ("bad JSON", "[]", '{"kind":"nvidia.com/gpu","devices":[]}', '{"kind":"intel.com/gpu"}'):
            with self.subTest(value=value), Hardware() as f:
                f.nvidia()
                f.tool_output = value
                with self.assertRaises(RuntimeError):
                    f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_device_nodes_without_driver_edits_are_rejected(self):
        with Hardware() as f:
            f.nvidia()
            spec = f.official_spec()
            del spec["containerEdits"]
            f.tool_output = json.dumps(spec)
            with self.assertRaisesRegex(RuntimeError, "mounts or runtime hooks"):
                f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_missing_mount_hook_or_node_is_rejected(self):
        for missing in ("library", "hook", "node"):
            with self.subTest(missing=missing), Hardware() as f:
                f.nvidia()
                spec = f.official_spec()
                f.tool_output = json.dumps(spec)
                if missing == "library":
                    f.library.unlink()
                elif missing == "hook":
                    f.hook.unlink()
                else:
                    spec["devices"][0]["containerEdits"]["deviceNodes"][0]["path"] = "/dev/nvidia99"
                    f.tool_output = json.dumps(spec)
                with self.assertRaises(RuntimeError):
                    f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_nvidia_binding_change_during_generation_is_rejected(self):
        with Hardware() as f:
            f.nvidia()
            f.after_generate = lambda: f.driver("/sys/bus/pci/devices/0000:01:00.0", "vfio-pci")
            with self.assertRaisesRegex(RuntimeError, "ownership changed"):
                f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_dry_run_does_not_create_directory_or_change_existing_spec(self):
        with Hardware() as f:
            f.nvidia()
            f.output.mkdir()
            existing = f.output / "nvidia.yaml"
            existing.write_text("previous receipt")
            status, result = f.cli("--vendor", "nvidia", "--dry-run")
            self.assertEqual(status, 0)
            self.assertEqual(existing.read_text(), "previous receipt")
            self.assertEqual(result["specs"]["nvidia"]["spec"], f.official_spec())

    def test_apply_writes_only_detected_vendors_with_readable_atomic_files(self):
        with Hardware() as f:
            f.dri()
            status, result = f.cli("--vendor", "all")
            self.assertEqual(status, 0)
            self.assertEqual(result["generated"], ["amd"])
            self.assertEqual(sorted(p.name for p in f.output.iterdir() if not p.name.startswith(".mios-cdi-")), ["amd.json"])
            self.assertEqual((f.output / "amd.json").stat().st_mode & 0o777, 0o644)

    def test_detach_removes_only_recorded_spec_and_dry_run_preserves_it(self):
        with Hardware() as f:
            f.nvidia()
            self.assertEqual(f.cli("--vendor", "nvidia")[0], 0)
            (f.output / "operator.json").write_text("operator")
            f.driver("/sys/bus/pci/devices/0000:01:00.0", "vfio-pci")
            status, _ = f.cli("--vendor", "nvidia", "--dry-run")
            self.assertEqual(status, 1)
            self.assertTrue((f.output / "nvidia.yaml").exists())
            status, _ = f.cli("--vendor", "nvidia")
            self.assertEqual(status, 1)
            self.assertFalse((f.output / "nvidia.yaml").exists())
            self.assertEqual((f.output / "operator.json").read_text(), "operator")

    def test_toolkit_failure_cannot_leave_previous_nvidia_advertisement(self):
        with Hardware() as f:
            f.nvidia()
            self.assertEqual(f.cli("--vendor", "nvidia")[0], 0)
            f.tool_status = 42
            status, result = f.cli("--vendor", "nvidia")
            self.assertEqual(status, 1)
            self.assertEqual(result["status"], "error")
            self.assertFalse((f.output / "nvidia.yaml").exists())

    def test_real_wsl_device_uses_official_wsl_discovery(self):
        with Hardware() as f:
            f.character("/dev/dxg")
            spec = f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())
            self.assertEqual(spec, f.official_spec())
            self.assertIn("--mode=wsl", f.runner.call_args.args[0])

    def test_intel_xe_is_published_without_other_vendors(self):
        with Hardware() as f:
            f.dri(vendor="0x8086", driver="xe")
            status, result = f.cli("--vendor", "all")
            self.assertEqual(status, 0)
            self.assertEqual(result["generated"], ["intel"])
            self.assertEqual(sorted(p.name for p in f.output.iterdir() if not p.name.startswith(".mios-cdi-")), ["intel.json"])

    def test_canonical_nvidia_output_retires_legacy_json(self):
        with Hardware() as f:
            f.nvidia()
            f.output.mkdir()
            (f.output / "nvidia.json").write_text("legacy")
            f.mark_managed("nvidia.json")
            (f.output / "operator.yaml").write_text("keep")
            status, result = f.cli("--vendor", "nvidia")
            self.assertEqual(status, 0)
            self.assertEqual(Path(result["specs"]["nvidia"]["target"]).name, "nvidia.yaml")
            self.assertEqual(json.loads((f.output / "nvidia.yaml").read_text()), f.official_spec())
            self.assertFalse((f.output / "nvidia.json").exists())
            self.assertEqual((f.output / "operator.yaml").read_text(), "keep")

    def test_invalid_nested_edits_and_missing_control_nodes_fail_closed(self):
        for key in ("mounts", "hooks", "deviceNodes"):
            with self.subTest(key=key), Hardware() as f:
                f.nvidia()
                spec = f.official_spec()
                spec["containerEdits"][key] = None
                f.tool_output = json.dumps(spec)
                status, result = f.cli("--vendor", "nvidia", "--dry-run")
                self.assertEqual(status, 1)
                self.assertEqual(result["status"], "error")
        with Hardware() as f:
            f.nvidia()
            spec = f.official_spec()
            spec["containerEdits"]["deviceNodes"] = []
            f.tool_output = json.dumps(spec)
            with self.assertRaisesRegex(RuntimeError, "control device"):
                f.module.build_nvidia_cdi_spec(f.module.find_nvidia_devices())

    def test_unmarked_legacy_spec_requires_review_and_is_preserved(self):
        with Hardware() as f:
            f.nvidia()
            f.output.mkdir()
            legacy = f.output / "nvidia.json"
            legacy.write_text("unproven legacy output")
            status, result = f.cli("--vendor", "nvidia")
            self.assertEqual(status, 1)
            self.assertIn("unmanaged CDI", result["errors"]["output"])
            self.assertEqual(legacy.read_text(), "unproven legacy output")
            self.assertFalse((f.output / "nvidia.yaml").exists())
            self.assertEqual(result["published"], [])

    def test_unmanaged_canonical_spec_survives_absent_hardware(self):
        with Hardware() as f:
            f.output.mkdir()
            target = f.output / "nvidia.yaml"
            target.write_text("administrator spec")
            status, result = f.cli("--vendor", "nvidia")
            self.assertEqual(status, 1)
            self.assertTrue(target.exists(), "unmanaged administrator spec was removed")
            self.assertEqual(target.read_text(), "administrator spec")
            self.assertIn("unmanaged CDI", result["errors"]["output"])

    def test_administrator_changes_to_recorded_output_are_preserved(self):
        with Hardware() as f:
            f.nvidia()
            self.assertEqual(f.cli("--vendor", "nvidia")[0], 0)
            target = f.output / "nvidia.yaml"
            target.write_text("administrator edit")
            f.driver("/sys/bus/pci/devices/0000:01:00.0", "vfio-pci")
            status, result = f.cli("--vendor", "nvidia")
            self.assertEqual(status, 1)
            self.assertTrue(target.exists(), "administrator edit was removed")
            self.assertEqual(target.read_text(), "administrator edit")
            self.assertIn("modified CDI", result["errors"]["output"])

    def test_ownership_ledger_must_be_ours_and_cannot_follow_links(self):
        for mode in ("wrong-owner", "linked"):
            with self.subTest(mode=mode), Hardware() as f:
                f.dri()
                f.output.mkdir()
                state = f.output / ".mios-cdi-state"
                if mode == "linked":
                    referent = f.root / "administrator"
                    referent.write_text("preserve")
                    state.symlink_to(referent)
                else:
                    state.write_text('{"owner":"administrator","version":1,"files":{}}')
                status, result = f.cli("--vendor", "amd")
                self.assertEqual(status, 1)
                self.assertEqual(result["published"], [])
                self.assertFalse((f.output / "amd.json").exists())
                if mode == "linked":
                    self.assertEqual(referent.read_text(), "preserve")

    def test_refresh_owner_probe_is_read_only_and_checks_current_binding(self):
        cases = ("absent", "vfio-stale-nodes", "bound-before-udev", "wsl",
                 "regular-dxg", "audio-function", "wrong-vendor")
        for case in cases:
            with self.subTest(case=case), Hardware() as f:
                if case in ("vfio-stale-nodes", "bound-before-udev", "audio-function", "wrong-vendor"):
                    f.nvidia(driver="vfio-pci" if case == "vfio-stale-nodes" else "nvidia")
                if case == "bound-before-udev":
                    f.characters.clear()
                elif case == "wsl":
                    f.character("/dev/dxg")
                elif case == "regular-dxg":
                    f.write("/dev/dxg")
                elif case == "audio-function":
                    f.write("/sys/bus/pci/devices/0000:01:00.0/class", "0x040300")
                elif case == "wrong-vendor":
                    f.write("/sys/bus/pci/devices/0000:01:00.0/vendor", "0x1002")
                expected = case in ("bound-before-udev", "wsl")
                status, result = f.cli("--check-nvidia-owner")
                self.assertEqual(status, 0 if expected else 1)
                self.assertEqual(result["host_owned"], expected)
                self.assertFalse(f.output.exists())
                f.runner.assert_not_called()

    def test_refresh_guard_generator_matches_projections_and_preserves_other_guards(self):
        with tempfile.TemporaryDirectory(prefix="mios-cdi-guards-") as tmp:
            root = Path(tmp)
            automation = root / "automation"
            (automation / "lib").mkdir(parents=True)
            (automation / "lib/common.sh").write_text("mios_log() { :; }\nmios_ok() { :; }\n")
            logs = root / "usr/lib/mios/log.sh"
            logs.parent.mkdir(parents=True)
            shutil.copy2(_ROOT / "usr/lib/mios/log.sh", logs)
            source_path = os.environ.get("MIOS_CDI_GUARD_UNDER_TEST",
                                         str(_ROOT / "automation/22-akmod-guards.sh"))
            source = Path(source_path).read_text()
            destination = root / "units"
            original = '"/usr/lib/systemd/system/${svc}.service.d"'
            self.assertEqual(source.count(original), 1)
            script = automation / "22-akmod-guards.sh"
            script.write_text(source.replace(original, '"' + str(destination) + '/${svc}.service.d"'))
            result = subprocess.run(["/bin/bash", str(script)], text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            outputs = sorted(destination.rglob("*.conf"))
            self.assertEqual(len(outputs), 7)
            for output in outputs:
                shipped = _ROOT / "usr/lib/systemd/system" / output.relative_to(destination)
                self.assertEqual(output.read_bytes(), shipped.read_bytes(), str(shipped))
            refresh = (destination / "nvidia-cdi-refresh.service.d/10-mios-akmod-guard.conf").read_text()
            self.assertEqual(refresh, "[Service]\nExecCondition=\n"
                             "ExecCondition=/usr/libexec/mios/mios-cdi-gen --check-nvidia-owner\n")
            persistence = (destination / "nvidia-persistenced.service.d/10-mios-akmod-guard.conf").read_text()
            self.assertIn("modules.dep", persistence)
            self.assertIn("/sys/bus/pci/drivers/nvidia/", persistence)

    def test_foreign_owned_lock_is_rejected_before_publishing(self):
        with Hardware() as f:
            f.dri()
            original = os.fstat
            def foreign(descriptor):
                metadata = list(original(descriptor))
                metadata[4] = os.geteuid() + 1
                return os.stat_result(metadata)
            with mock.patch.object(os, "fstat", side_effect=foreign):
                status, result = f.cli("--vendor", "amd")
            self.assertEqual(status, 1)
            self.assertIn("owned by the current user", result["errors"]["output"])
            self.assertFalse((f.output / "amd.json").exists())

    def test_foreign_owned_ledger_is_preserved(self):
        with Hardware() as f:
            f.dri()
            f.output.mkdir()
            state = f.output / ".mios-cdi-state"
            state.write_text('{"owner":"mios-cdi-gen","version":1,"files":{}}')
            original = os.stat
            def foreign(path, *args, **kwargs):
                metadata = original(path, *args, **kwargs)
                if path == str(state) or path == state:
                    values = list(metadata)
                    values[4] = os.geteuid() + 1
                    return os.stat_result(values)
                return metadata
            with mock.patch.object(os, "stat", side_effect=foreign):
                status, result = f.cli("--vendor", "amd")
            self.assertEqual(status, 1)
            self.assertIn("foreign-owned", result["errors"]["output"])
            self.assertFalse((f.output / "amd.json").exists())
            self.assertEqual(json.loads(state.read_text())["files"], {})

    def test_linked_output_is_refused_without_modifying_referent(self):
        with Hardware() as f:
            f.dri()
            f.output.mkdir()
            target = f.root / "operator"
            target.write_text("keep")
            (f.output / "amd.json").symlink_to(target)
            status, result = f.cli("--vendor", "amd")
            self.assertEqual(status, 1)
            self.assertEqual(result["status"], "error")
            self.assertEqual(target.read_text(), "keep")


class TestGpuDetectionOverlay(unittest.TestCase):
    """Run GPU projection and probe boundaries in private filesystem fixtures."""

    def root(self):
        return Path(globals().get("_GPU_DETECTION_ROOT", _ROOT))

    def project(self, *, missing="", executable=True):
        with tempfile.TemporaryDirectory(prefix="mios-gpu-projection-") as temp:
            root = Path(temp)
            automation = root / "automation"
            automation.mkdir()
            collector = root / "usr/libexec/mios/gpu-pv-detect"
            unit = root / "usr/lib/systemd/system/mios-gpu-pv-detect.service"
            originals = {}
            for path in (collector, unit):
                path.parent.mkdir(parents=True, exist_ok=True)
                data = (self.root() / path.relative_to(root)).read_bytes()
                originals[path] = data
                if path.name != missing:
                    path.write_bytes(data)
                    path.chmod(0o755 if path == collector and executable else 0o644)
            source = (self.root() / "automation/20-hardware.sh").read_text()
            boundary = source[source.index('MIOS_LIBEXEC_DIR="${SCRIPT_DIR}/../usr/libexec/mios"'):]
            # Keep the historical producer fault control private too: its unit
            # redirection and wants directory used absolute live-host paths.
            boundary = boundary.replace("cat > /usr/lib/systemd/system/", f"cat > {unit.parent}/")
            boundary = boundary.replace("WANTS=/usr/lib/systemd/system/multi-user.target.wants",
                                        f'WANTS="{unit.parent}/multi-user.target.wants"')
            result = subprocess.run(
                ["bash", "-ceu", 'mios_log() { :; }; mios_ok() { :; }; mios_err() { echo "$*" >&2; };\n' + boundary],
                env={**os.environ, "SCRIPT_DIR": str(automation)}, text=True,
                capture_output=True, timeout=10,
            )
            unchanged = all(not path.exists() if path.name == missing else path.read_bytes() == data
                            for path, data in originals.items())
            link = unit.parent / "multi-user.target.wants" / unit.name
            return result, unchanged, os.readlink(link) if link.is_symlink() else None

    def test_hardware_bake_preserves_canonical_collector_and_ssot_unit(self):
        result, unchanged, link = self.project()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(unchanged, "phase rewrote the shipped GPU-PV collector or unit")
        self.assertEqual(link, "../mios-gpu-pv-detect.service")

    def test_missing_or_unexecutable_gpu_overlay_fails_without_inventing_replacements(self):
        for missing, executable in [("gpu-pv-detect", True), ("mios-gpu-pv-detect.service", True), ("", False)]:
            with self.subTest(missing=missing, executable=executable):
                result, unchanged, link = self.project(missing=missing, executable=executable)
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue(unchanged)
                self.assertIsNone(link)
                self.assertIn("Canonical GPU-PV", result.stderr)

    def test_baremetal_nonzero_probe_does_not_become_a_virtual_machine(self):
        source = (self.root() / "usr/libexec/mios/gpu-detect").read_text().split("\nNVIDIA_CONF=", 1)[0]
        with tempfile.TemporaryDirectory(prefix="mios-gpu-virt-") as temp:
            probe = Path(temp) / "systemd-detect-virt"
            for output, code, expected in [("none", 1, "none"), ("", 1, "none"), ("microsoft", 0, "microsoft")]:
                with self.subTest(output=output, code=code):
                    probe.write_text(f'#!/bin/sh\nprintf "%s" "{output}"\nexit {code}\n')
                    probe.chmod(0o755)
                    result = subprocess.run(["bash", "-c", source],
                                            env={**os.environ, "PATH": temp + ":" + os.defpath},
                                            text=True, capture_output=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), f"[mios-gpu-detect] Virtualization: {expected}")

    def test_collector_records_real_utc_time_and_observed_hardware_flags(self):
        source = (self.root() / "usr/libexec/mios/gpu-pv-detect").read_text()
        with tempfile.TemporaryDirectory(prefix="mios-gpu-status-") as temp:
            root = Path(temp)
            bindir = root / "bin"
            bindir.mkdir()
            for name, body in {"logger": "exit 0", "nvidia-smi": 'exit "$FAKE_NVIDIA_STATUS"'}.items():
                tool = bindir / name
                tool.write_text("#!/bin/sh\n" + body + "\n")
                tool.chmod(0o755)
            paths = root / "paths.sh"
            paths.write_text("")
            source = source.replace("source /usr/lib/mios/paths.sh", "source " + str(paths))
            source = source.replace("/run/mios", str(root / "run"))
            source = source.replace("/dev/dxg", str(root / "dxg"))
            source = source.replace("/mnt/wslg/.X11-unix", str(root / "wslg"))
            for present in (False, True):
                with self.subTest(present=present):
                    if present:
                        (root / "dxg").touch()
                        (root / "wslg").mkdir()
                    before = datetime.now(timezone.utc).replace(microsecond=0)
                    result = subprocess.run(["bash", "-c", source],
                                            env={**os.environ, "PATH": str(bindir) + ":" + os.defpath,
                                                 "FAKE_NVIDIA_STATUS": "0" if present else "1"},
                                            text=True, capture_output=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    status = dict(line.split("=", 1) for line in (root / "run/gpu-pv.status").read_text().splitlines())
                    timestamp = datetime.strptime(status.pop("Timestamp"), "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
                    self.assertGreaterEqual(timestamp, before)
                    self.assertLessEqual(timestamp, datetime.now(timezone.utc))
                    self.assertEqual(status, {key: str(int(present)) for key in ("Gpu_pv_present", "Wslg_active", "Nvidia_in_guest")})


class TestDay0Toolkit(unittest.TestCase):
    """Exercise the real automation boundaries with private package/command fixtures."""

    def phase(self, number, *, missing_tool="", missing_unit="", owner="nvidia-container-toolkit-base",
              install_exit=0, runtime=True, driver=True):
        with tempfile.TemporaryDirectory(prefix="mios-toolkit-") as tmp:
            root = Path(tmp)
            automation = root / "automation"
            (automation / "lib").mkdir(parents=True)
            logdir = root / "usr/lib/mios"
            logdir.mkdir(parents=True)
            (logdir / "log.sh").write_text(
                'mios_log() { echo "$*"; }\n'
                'mios_ok() { echo "$*"; }\n'
                'mios_skip() { echo "$*"; }\n'
                'mios_warn() { echo "$*" >&2; }\n'
                'mios_err() { echo "$*" >&2; }\n'
            )
            (automation / "lib/common.sh").write_text(
                'die() { echo "$*" >&2; exit 1; }\n'
            )
            (automation / "lib/packages.sh").write_text(
                '_in_build_profile() { return 0; }\n'
                '_is_section_enabled() {\n'
                ' case "$1" in\n'
                ' gpu-nvidia-runtime) [[ "$FAKE_RUNTIME" == 1 ]];;\n'
                ' gpu-nvidia) [[ "$FAKE_DRIVER" == 1 ]];;\n'
                ' *) return 0;; esac;\n}\n'
                'install_packages_strict() {\n'
                ' echo "strict:$1" >> "$FAKE_CALLS";\n'
                ' [[ "$1" != gpu-nvidia-runtime ]] || return "$FAKE_INSTALL_EXIT";\n'
                '}\n'
                'install_packages() { echo "optional:$1" >> "$FAKE_CALLS"; }\n'
                'command() {\n'
                ' if [[ "$1" == -v ]]; then\n'
                '  [[ "$2" != "$FAKE_MISSING_TOOL" ]] || return 1;\n'
                '  case "$2" in nvidia-ctk|nvidia-container-cli|nvidia-cdi-hook) return 0;; akmods) return 1;; esac;\n'
                ' fi; builtin command "$@";\n}\n'
            )
            bindir = root / "bin"
            bindir.mkdir()
            for name, body in {
                "cat": 'if [[ "$1" == /tmp/mios-kver ]]; then printf "mios-fixture-kernel\\n"; else /bin/cat "$@"; fi',
                "modinfo": "exit 0",
                "rpm": 'printf "%s" "$FAKE_UNIT_OWNER"',
                "nvidia-ctk": 'echo "ctk:$*" >> "$FAKE_CALLS"; exit 7',
            }.items():
                p = bindir / name
                p.write_text("#!/bin/bash\n" + body + "\n")
                p.chmod(0o755)
            units = root / "usr/lib/systemd/system"
            units.mkdir(parents=True)
            for name in ("nvidia-cdi-refresh.service", "nvidia-cdi-refresh.path"):
                if name != missing_unit:
                    (units / name).write_text("[Unit]\n")
            source_root = Path(globals().get("_DAY0_AUTOMATION_ROOT", _ROOT))
            filename = "20-hardware.sh" if number == 20 else "26-nvidia-cdi-refresh.sh"
            source = (source_root / "automation" / filename).read_text()
            if number == 20:
                source = source.split("\nHW_PROFILE=", 1)[0]
            source = source.replace("/usr/lib/systemd/system", str(units))
            source = source.replace("/usr/share/containers/oci/hooks.d", str(root / "hooks"))
            target = automation / filename
            target.write_text(source)
            calls = root / "calls"
            env = os.environ.copy()
            env.update(PATH=str(bindir) + ":" + env["PATH"], FAKE_CALLS=str(calls),
                       FAKE_MISSING_TOOL=missing_tool, FAKE_UNIT_OWNER=owner,
                       FAKE_INSTALL_EXIT=str(install_exit), FAKE_RUNTIME=str(int(runtime)),
                       FAKE_DRIVER=str(int(driver)))
            result = subprocess.run(["bash", str(target)], env=env, text=True,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            return result, calls.read_text() if calls.exists() else ""

    def test_existing_kernel_module_does_not_skip_required_runtime_install(self):
        result, calls = self.phase(20)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("strict:gpu-nvidia-runtime", calls)
        self.assertNotIn("optional:gpu-nvidia\n", calls)
        self.assertNotIn("ctk:", calls)
        self.assertNotIn("NVIDIA CDI spec generated", result.stdout)

    def test_missing_runtime_command_fails_closed(self):
        for name in ("nvidia-ctk", "nvidia-container-cli", "nvidia-cdi-hook"):
            with self.subTest(command=name):
                result, _ = self.phase(20, missing_tool=name)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(name, result.stderr)

    def test_failed_runtime_package_install_is_not_success(self):
        result, _ = self.phase(20, install_exit=7)
        self.assertEqual(result.returncode, 7)

    def test_required_units_must_exist_and_have_official_owner(self):
        for unit in ("nvidia-cdi-refresh.service", "nvidia-cdi-refresh.path"):
            with self.subTest(unit=unit):
                result, _ = self.phase(20, missing_unit=unit)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(unit, result.stderr)
        result, _ = self.phase(20, owner="unrelated-package")
        self.assertNotEqual(result.returncode, 0)

    def test_disabled_required_runtime_is_not_silently_skipped(self):
        result, _ = self.phase(20, runtime=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("requires selected", result.stderr)

    def test_explicit_non_nvidia_profile_does_not_require_runtime(self):
        result, calls = self.phase(20, runtime=False, driver=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("strict:gpu-nvidia-runtime", calls)

    def test_refresh_phase_requires_both_units(self):
        for unit in ("nvidia-cdi-refresh.service", "nvidia-cdi-refresh.path"):
            with self.subTest(unit=unit):
                result, _ = self.phase(26, missing_unit=unit)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(unit, result.stderr)

    def test_refresh_enablement_does_not_generate_or_apply_hardware(self):
        result, calls = self.phase(26)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("ctk:", calls)
        result, _ = self.phase(26, runtime=False, driver=False)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_vendor_runtime_dependency_and_stable_repo_are_declared(self):
        with (_ROOT / "usr/share/mios/mios.toml").open("rb") as stream:
            doc = tomllib.load(stream)
        packages = doc["packages"]
        self.assertEqual(set(packages["gpu-nvidia-runtime"]["pkgs"]),
                         {"libnvidia-container1", "libnvidia-container-tools",
                          "nvidia-container-toolkit-base", "nvidia-container-toolkit"})
        self.assertIn("gpu-nvidia-runtime", packages["gpu-nvidia"]["requires_sections"])
        self.assertIn("gpu-nvidia-runtime", doc["bootstrap"]["linux"]["categories"])
        repo = doc["repos"]["external"]["nvidia-container-toolkit"]
        self.assertTrue(repo["enabled"])
        self.assertTrue(repo["repo_gpgcheck"])
        self.assertIn("/stable/rpm/", repo["baseurl"])
        self.assertNotIn("/experimental/", repo["baseurl"])
        self.assertEqual(repo["gpgkey"], "https://nvidia.github.io/libnvidia-container/gpgkey")


if __name__ == "__main__":
    unittest.main(verbosity=2)
