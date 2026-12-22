#!/usr/bin/env python3
# AI-hint: Private hardware and official-toolkit boundary controls for hardware-backed CDI generation.
# AI-doc: usr/share/doc/mios/manual/ch20-container-device-interface-plumbing.md
# AI-related: usr/libexec/mios/mios-cdi-gen, tests/test-cdi-device-isolate.sh
from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import tomllib
import unittest

_ROOT = Path(__file__).resolve().parent.parent
_MIOSD = str(_ROOT / "tools/lib/miosd.sh")


class Hardware:
    """Drive mios-cdi-gen against private /dev, /sys and /proc trees and a stub toolkit; no host device mutation."""

    def __init__(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-cdi-hardware-")
        self.root = Path(self.temp.name)
        self.characters = set()
        self.output = self.root / "output"
        self.scope = self.root / "scope.toml"
        self.toolkit = True
        self.tool_status = 0
        self.tool_error = ""
        self.tool_output = None
        self.after_generate = ""
        self.calls = self.root / "toolkit-calls"
        self.hook = self.root / "driver/nvidia-cdi-hook"
        self.hook.parent.mkdir()
        self.hook.write_text("#!/bin/sh\nexit 0\n")
        self.hook.chmod(0o755)
        self.library = self.root / "driver/libcuda.so"
        self.library.write_bytes(b"private driver library")
        # A closed PATH, so a real toolkit on this machine is never found.
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name in ("bash", "sh", "cat", "ln", "grep", "dirname"):
            (self.bin / name).symlink_to(shutil.which(name))

    def path(self, path):
        return str(self.root / path.lstrip("/"))

    def write(self, path, text=""):
        target = Path(self.path(path))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        return target

    def character(self, path):
        """/dev/null is the one character device every machine has, so links to it stand for GPU nodes."""
        self.remove(path)
        target = Path(self.path(path))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.symlink_to("/dev/null")
        self.characters.add(path)

    def remove(self, path):
        Path(self.path(path)).unlink(missing_ok=True)
        self.characters.discard(path)

    def regular(self, path):
        self.remove(path)
        self.write(path)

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

    def write_toolkit(self):
        tool = self.bin / "nvidia-ctk"
        tool.unlink(missing_ok=True)
        self.calls.unlink(missing_ok=True)
        if not self.toolkit:
            return
        answer = self.root / "toolkit-output"
        answer.write_text(json.dumps(self.official_spec()) if self.tool_output is None else self.tool_output)
        tool.write_text(f"""#!/bin/sh
printf '%s\\n' "$@" >>'{self.calls}'
{self.after_generate}
cat '{answer}'
echo '{self.tool_error}' >&2
exit {self.tool_status}
""")
        tool.chmod(0o755)

    def toolkit_args(self):
        """Arguments the last run gave the toolkit; empty when it was not started."""
        return self.calls.read_text().splitlines() if self.calls.exists() else []

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.temp.cleanup()

    def mark_managed(self, name):
        state_path = self.output / ".mios-cdi-state"
        state = json.loads(state_path.read_text()) if state_path.exists() else {
            "owner": "mios-cdi-gen", "version": 1, "files": {}}
        state["files"][name] = hashlib.sha256((self.output / name).read_bytes()).hexdigest()
        state_path.write_text(json.dumps(state))

    def cli(self, *args):
        self.write_toolkit()
        env = dict(os.environ, PATH=str(self.bin), MIOS_CDI_GEN_ROOT=str(self.root), MIOS_CDI_GEN_TOML=str(self.scope))
        result = subprocess.run([_MIOSD, "mios-cdi-gen", "--output-dir", str(self.output), "--json", *args],
                                env=env, text=True, capture_output=True, timeout=30)
        if result.returncode == 127:
            raise unittest.SkipTest(result.stderr.strip())
        return result.returncode, json.loads(result.stdout)

    def preview(self, vendor):
        """The spec a dry run would publish, or None."""
        _, result = self.cli("--vendor", vendor, "--dry-run")
        assert not result["errors"], result
        return result["specs"].get(vendor, {}).get("spec")

    def renders(self, vendor):
        devices = (self.preview(vendor) or {"devices": []})["devices"]
        return [device["containerEdits"]["deviceNodes"][0]["path"] for device in devices if device["name"] != "all"]


class TestCdiGen(unittest.TestCase):
    def refused(self, fixture, reason, vendor="nvidia"):
        """Generation fails for `reason` and nothing is offered in its place."""
        status, result = fixture.cli("--vendor", vendor, "--dry-run")
        self.assertEqual((status, result["status"], result["specs"]), (1, "error", {}), result)
        self.assertRegex(result["errors"][vendor], reason)

    def unprobed(self, fixture):
        """No NVIDIA GPU is found, so the toolkit is not even asked."""
        status, result = fixture.cli("--vendor", "nvidia", "--dry-run")
        self.assertEqual((status, result["status"], result["errors"]), (1, "unavailable", {}), result)
        self.assertEqual(fixture.toolkit_args(), [])

    def test_no_hardware_means_no_specs_even_when_all_forced(self):
        with Hardware() as f:
            status, result = f.cli("--vendor", "all", "--dry-run")
            self.assertEqual(status, 0)
            self.assertEqual(result["generated"], [])
            self.assertEqual(result["specs"], {})
            self.assertEqual(sorted(result["unavailable"]), ["amd", "intel", "nvidia"])
            self.assertEqual(result["errors"], {})
            self.assertFalse(f.output.exists())
            self.assertEqual(f.toolkit_args(), [])

    def test_forced_vendor_without_hardware_is_unavailable(self):
        for vendor in ("nvidia", "amd", "intel"):
            with self.subTest(vendor=vendor), Hardware() as f:
                status, result = f.cli("--vendor", vendor, "--dry-run")
                self.assertEqual(status, 1)
                self.assertEqual(result["status"], "unavailable")
                self.assertEqual(result["generated"], [])

    def test_nvidia_requires_current_driver_binding(self):
        with Hardware() as f:
            f.nvidia(driver="vfio-pci")
            self.unprobed(f)

    def test_nvidia_rejects_regular_file_instead_of_device(self):
        with Hardware() as f:
            f.nvidia()
            f.regular("/dev/nvidia0")
            self.unprobed(f)

    def test_nvidia_requires_driver_minor_evidence(self):
        with Hardware() as f:
            f.nvidia()
            f.write("/proc/driver/nvidia/gpus/0000:01:00.0/information", "unreadable minor")
            self.unprobed(f)

    def test_nvidia_sparse_minors_are_preserved(self):
        with Hardware() as f:
            f.nvidia(minor=3)
            devices = f.preview("nvidia")["devices"]
            self.assertEqual([(d["name"], d["containerEdits"]["deviceNodes"]) for d in devices],
                             [(name, [{"path": "/dev/nvidia3"}]) for name in ("3", "all")])

    def test_nvidia_non_display_pci_function_is_not_a_gpu(self):
        with Hardware() as f:
            f.nvidia()
            f.write("/sys/bus/pci/devices/0000:01:00.0/class", "0x040300")
            self.unprobed(f)

    def test_dri_vendor_and_bound_driver_must_match(self):
        with Hardware() as f:
            f.dri()
            f.dri(index=129, vendor="0x8086", driver="i915")
            self.assertEqual(f.renders("amd"), ["/dev/dri/renderD128"])
            self.assertEqual(f.renders("intel"), ["/dev/dri/renderD129"])
            f.driver("/sys/class/drm/renderD128/device", "vfio-pci")
            self.assertEqual(f.renders("amd"), [])

    def test_unknown_dri_vendor_is_not_any_requested_vendor(self):
        with Hardware() as f:
            f.dri(vendor="")
            self.assertEqual(f.renders("amd"), [])
            self.assertEqual(f.renders("intel"), [])

    def test_regular_dri_file_is_not_a_device(self):
        with Hardware() as f:
            f.dri()
            self.assertEqual(f.renders("amd"), ["/dev/dri/renderD128"])
            f.regular("/dev/dri/renderD128")
            self.assertEqual(f.renders("amd"), [])

    def test_amd_kfd_without_render_gpu_does_not_advertise_a_gpu(self):
        with Hardware() as f:
            f.character("/dev/kfd")
            status, result = f.cli("--vendor", "all", "--dry-run")
            self.assertEqual(status, 0)
            self.assertEqual(result["generated"], [])

    def test_dri_binding_change_after_probe_is_rejected(self):
        with Hardware() as f:
            f.dri()
            device = "/sys/class/drm/renderD128/device"
            first, second = Path(f.path(device + "/vendor")), f.root / "second-read"
            first.unlink()
            os.mkfifo(first)
            os.mkfifo(second)

            def rebind_between_probes():
                # The second pipe is in place before the first read ends, so each probe reads its own.
                with open(first, "w") as pipe:
                    pipe.write("0x1002")
                    pipe.flush()
                    second.rename(first)
                with open(first, "w") as pipe:
                    f.driver(device, "vfio-pci")
                    pipe.write("0x1002")
            threading.Thread(target=rebind_between_probes, daemon=True).start()
            self.refused(f, "ownership changed", vendor="amd")

    def test_official_nvidia_spec_is_preserved_including_mounts_hooks_aliases(self):
        with Hardware() as f:
            f.nvidia()
            expected = f.official_spec()
            self.assertEqual(f.preview("nvidia"), expected)
            command = f.toolkit_args()
            self.assertIn("--output=", command)
            self.assertIn("--format=json", command)
            self.assertIn("--mode=nvml", command)
            self.assertIn("--device-id=all", command)

    def test_nvidia_requires_official_toolkit(self):
        with Hardware() as f:
            f.nvidia()
            f.toolkit = False
            self.refused(f, "unavailable")

    def test_toolkit_failure_has_no_handrolled_fallback(self):
        with Hardware() as f:
            f.nvidia()
            f.tool_status = 42
            f.tool_error = "driver/library mismatch"
            self.refused(f, "driver/library mismatch")

    def test_malformed_empty_or_wrong_kind_toolkit_spec_is_rejected(self):
        for value, reason in (("bad JSON", "invalid CDI JSON"), ("[]", "unexpected CDI kind"),
                              ('{"kind":"nvidia.com/gpu","devices":[]}', "unexpected CDI kind"),
                              ('{"kind":"nvidia.com/gpu","cdiVersion":"0.8.0","devices":[]}', "no NVIDIA CDI devices"),
                              ('{"kind":"intel.com/gpu","cdiVersion":"0.8.0","devices":[]}', "unexpected CDI kind"),
                              ('{"kind":"intel.com/gpu"}', "unexpected CDI kind")):
            with self.subTest(value=value), Hardware() as f:
                f.nvidia()
                f.tool_output = value
                self.refused(f, reason)

    def test_device_nodes_without_driver_edits_are_rejected(self):
        with Hardware() as f:
            f.nvidia()
            spec = f.official_spec()
            del spec["containerEdits"]
            f.tool_output = json.dumps(spec)
            self.refused(f, "mounts or runtime hooks")

    def test_missing_mount_hook_or_node_is_rejected(self):
        for missing, reason in (("library", "missing driver mount"), ("hook", "unavailable runtime hook"),
                                ("node", "unavailable character device")):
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
                self.refused(f, reason)

    def test_nvidia_binding_change_during_generation_is_rejected(self):
        with Hardware() as f:
            f.nvidia()
            driver = f.path("/sys/bus/pci/devices/0000:01:00.0/driver")
            f.after_generate = f"ln -sfn /sys/bus/pci/drivers/vfio-pci '{driver}'"
            self.refused(f, "ownership changed")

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
            self.assertEqual(f.preview("nvidia"), f.official_spec())
            self.assertIn("--mode=wsl", f.toolkit_args())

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
            self.refused(f, "control device")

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
                    for path in list(f.characters):
                        f.remove(path)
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
                self.assertEqual(f.toolkit_args(), [])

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
        for output, code, expected in [("none", 1, "none"), ("", 1, "none"), ("microsoft", 0, "microsoft")]:
            with self.subTest(output=output, code=code):
                probe = f'systemd-detect-virt() {{ printf "%s" "{output}"; return {code}; }}\n'
                result = subprocess.run(["bash", "-c", probe + source],
                                        text=True, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), f"[mios-gpu-detect] Virtualization: {expected}")

    def test_collector_records_real_utc_time_and_observed_hardware_flags(self):
        source = (self.root() / "usr/libexec/mios/gpu-pv-detect").read_text()
        with tempfile.TemporaryDirectory(prefix="mios-gpu-status-") as temp:
            root = Path(temp)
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
                    probes = 'logger() { :; }; nvidia-smi() { return "$FAKE_NVIDIA_STATUS"; };\n'
                    result = subprocess.run(["bash", "-c", probes + source],
                                            env={**os.environ, "FAKE_NVIDIA_STATUS": "0" if present else "1"},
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
                # Functions keep fake commands inside the trusted shell; a
                # native enforcing host must not need temporary executables
                # registered in its real fapolicyd trust database for tests.
                'cat() { if [[ "$1" == /tmp/mios-kver ]]; then printf "mios-fixture-kernel\\n"; else /bin/cat "$@"; fi; }\n'
                'modinfo() { return 0; }\n'
                'rpm() { printf "%s" "$FAKE_UNIT_OWNER"; }\n'
                'nvidia-ctk() { echo "ctk:$*" >> "$FAKE_CALLS"; return 7; }\n'
            )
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
            env.update(FAKE_CALLS=str(calls),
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
