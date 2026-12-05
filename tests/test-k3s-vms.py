#!/usr/bin/env python3
# AI-hint: Virtual machines in K3s ([k3s.vms], ADR-0032 D3) without a cluster: each kind renders the right objects or none, nothing renders while switched off, VMs and KubeVirt stay on KVM machines, the rescue timer acts only on lost machines and only with quorum (recorded kubectl JSON and a fake kubectl), the operator file is checked, and no image tag is written outside mios.toml.
# AI-related: usr/libexec/mios/mios-vm-rescue, usr/share/mios/k3s/kubevirt/20-kubevirt.yaml, usr/share/mios/mios.toml, tests/fixtures/k3s-vms
import datetime
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
PROGRAM = ROOT / "usr/libexec/mios/mios-vm-rescue"
FIX = ROOT / "tests/fixtures/k3s-vms"
SSOT_TEXT = (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
SSOT = tomllib.loads(SSOT_TEXT)
NOW = datetime.datetime(2026, 12, 4, 23, 0, tzinfo=datetime.timezone.utc)
CR = ROOT / "usr/share/mios/k3s/kubevirt/20-kubevirt.yaml"


def load_program():
    loader = importlib.machinery.SourceFileLoader("mios_vm_rescue", str(PROGRAM))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


VM = load_program()
VMS = {**SSOT["k3s"]["vms"], **VM.cluster_keys(SSOT["k3s"])}


def cfg(vms=None, k3s=None):
    """The program's settings: the vendor [k3s.vms] with changes, as mios.toml would merge them."""
    merged = json.loads(json.dumps(VMS))
    merged.update(vms or {})
    return {"k3s": dict(k3s or {}), "vms": merged, "sidecars": SSOT["image"]["sidecars"]}


def docs(text):
    return [d for d in yaml.safe_load_all(text) if d]


class Rendering(unittest.TestCase):
    def render(self, entries, **vms):
        files, problems = VM.render(cfg({"enabled": True, **entries, **vms}))
        return files, problems

    def test_image_kind_is_a_container_disk_that_runs_anywhere_with_kvm(self):
        files, problems = self.render({"web": {"kind": "image", "image": "registry.invalid/web:1",
                                               "cpu": 2, "memory": "2Gi", "run": "always"}})
        self.assertEqual(problems, [])
        self.assertEqual(list(files), ["30-vm-web.yaml"])
        (vm,) = docs(files["30-vm-web.yaml"])
        self.assertEqual((vm["kind"], vm["metadata"]["namespace"]), ("VirtualMachine", VMS["namespace"]))
        self.assertEqual(vm["spec"]["runStrategy"], "Always")
        self.assertEqual(vm["metadata"]["labels"], {VMS["kind_label"]: "image"})
        tpl = vm["spec"]["template"]
        # The label reaches the virt-launcher pod, which is what mios-vm-rescue selects.
        self.assertEqual(tpl["metadata"]["labels"], {VMS["kind_label"]: "image"})
        self.assertEqual(tpl["spec"]["nodeSelector"], {VMS["kvm_label"]: "true"})
        self.assertEqual(tpl["spec"]["volumes"],
                         [{"name": "root", "containerDisk": {"image": "registry.invalid/web:1",
                                                             "imagePullPolicy": "IfNotPresent"}}])
        self.assertEqual(tpl["spec"]["domain"]["cpu"], {"cores": 2})
        self.assertEqual(tpl["spec"]["domain"]["memory"], {"guest": "2Gi"})

    def test_disk_kind_keeps_its_disk_on_local_path_and_never_loses_it(self):
        files, problems = self.render({"files": {"kind": "disk", "size": "40Gi", "cpu": 1,
                                                 "memory": "4Gi", "run": "manual", "node": "mios-x570-wsl"}})
        self.assertEqual(problems, [])
        pvc, vm = docs(files["30-vm-files.yaml"])
        self.assertEqual(pvc["kind"], "PersistentVolumeClaim")
        self.assertEqual(pvc["spec"]["storageClassName"], VMS["storage_class"])
        self.assertEqual(VMS["storage_class"], "local-path")
        self.assertEqual(pvc["spec"]["resources"]["requests"]["storage"], "40Gi")
        self.assertEqual(pvc["metadata"]["labels"][VMS["keep_label"]], "true")
        self.assertEqual(vm["spec"]["runStrategy"], "Manual")
        spec = vm["spec"]["template"]["spec"]
        self.assertEqual(spec["volumes"], [{"name": "root", "persistentVolumeClaim": {"claimName": "files-disk"}}])
        self.assertEqual(spec["nodeSelector"], {VMS["kvm_label"]: "true", "kubernetes.io/hostname": "mios-x570-wsl"})
        self.assertEqual(vm["metadata"]["labels"], {VMS["kind_label"]: "disk"})

    def test_disk_kind_may_start_from_an_installer_while_its_disk_is_empty(self):
        files, _ = self.render({"files": {"kind": "disk", "size": "40Gi", "cpu": 1, "memory": "4Gi",
                                          "image": "registry.invalid/installer:1"}})
        spec = docs(files["30-vm-files.yaml"])[1]["spec"]["template"]["spec"]
        self.assertEqual([(d["name"], d["bootOrder"]) for d in spec["domain"]["devices"]["disks"]],
                         [("root", 1), ("install", 2)])

    def test_device_kind_renders_nothing_in_k3s(self):
        files, problems = self.render({"gpu": {"kind": "device"}})
        self.assertEqual((files, problems), ({}, []))

    def test_nothing_while_switched_off(self):
        entries = {"web": {"kind": "image", "image": "registry.invalid/web:1", "cpu": 1, "memory": "1Gi"}}
        self.assertEqual(VM.render(cfg({"enabled": False, **entries})), ({}, []))
        self.assertEqual(VM.image_refs(cfg({"enabled": False, **entries})), [])
        files, _ = self.render({"web": {**entries["web"], "enabled": False}})
        self.assertEqual(files, {})

    def test_the_shipped_settings_render_nothing(self):
        self.assertIs(VMS["enabled"], False)
        example = [v for v in VMS.values() if isinstance(v, dict)]
        self.assertTrue(example, "an example entry documents the schema")
        self.assertTrue(all(e.get("enabled") is False for e in example))
        self.assertEqual(VM.render(cfg()), ({}, []))
        # Even switched on, the example stays off.
        self.assertEqual(VM.render(cfg({"enabled": True})), ({}, []))

    def test_a_wrong_entry_is_named_and_the_others_still_render(self):
        files, problems = self.render({
            "ok": {"kind": "image", "image": "registry.invalid/ok:1", "cpu": 1, "memory": "1Gi"},
            "nocpu": {"kind": "image", "image": "registry.invalid/x:1", "memory": "1Gi"},
            "nosize": {"kind": "disk", "cpu": 1, "memory": "1Gi"},
            "Bad_Name": {"kind": "image", "image": "registry.invalid/x:1", "cpu": 1, "memory": "1Gi"},
            "what": {"kind": "floppy"},
        })
        self.assertEqual(list(files), ["30-vm-ok.yaml"])
        self.assertEqual(len(problems), 4, problems)

    def test_render_writes_files_and_removes_vms_that_are_gone(self):
        with tempfile.TemporaryDirectory() as d:
            (pathlib.Path(d) / "30-vm-old.yaml").write_text("old")
            (pathlib.Path(d) / "20-kubevirt.yaml").write_text("not mine")
            files, _ = self.render({"web": {"kind": "image", "image": "registry.invalid/web:1",
                                            "cpu": 1, "memory": "1Gi"}})
            VM.write_dir(d, files)
            self.assertEqual(sorted(p.name for p in pathlib.Path(d).iterdir()),
                             ["20-kubevirt.yaml", "30-vm-web.yaml"])

    def test_the_command_line_reads_the_host_file(self):
        with tempfile.TemporaryDirectory() as d:
            host = pathlib.Path(d) / "host.toml"
            host.write_text('[k3s.vms]\nenabled = true\n[k3s.vms.web]\nkind = "image"\n'
                            'image = "registry.invalid/web:1"\ncpu = 1\nmemory = "1Gi"\n')
            env = {**os.environ, "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"),
                   "MIOS_HOST_TOML": str(host), "MIOS_VENDOR_TOML_D": d + "/none",
                   "MIOS_HOST_TOML_D": d + "/none", "MIOS_USER_TOML": d + "/none.toml"}
            out = subprocess.run([sys.executable, str(PROGRAM), "render", "--out", d + "/m"], env=env,
                                 capture_output=True, text=True)
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertEqual(os.listdir(d + "/m"), ["30-vm-web.yaml"])
            imgs = subprocess.run([sys.executable, str(PROGRAM), "images"], env=env,
                                  capture_output=True, text=True).stdout.split()
            sidecars = SSOT["image"]["sidecars"]
            self.assertEqual(imgs, [sidecars[k] for k in VMS["images"]] + ["registry.invalid/web:1"])
            on = subprocess.run([sys.executable, str(PROGRAM), "enabled"], env=env)
            self.assertEqual(on.returncode, 0)
            host.write_text("")
            off = subprocess.run([sys.executable, str(PROGRAM), "enabled"], env=env)
            self.assertEqual(off.returncode, 1)


class KubeVirtPlacement(unittest.TestCase):
    def cr(self):
        text = CR.read_text(encoding="utf-8")
        names = set(re.findall(r"\$\{(MIOS_[A-Z0-9_]+)\}", text))
        self.assertEqual(names, {"MIOS_K3S_LABELS_KVM"})
        # The placeholder exists in install.env, as mios-k3s fills it in from there.
        sys.path.insert(0, str(ROOT / "usr/lib/mios"))
        import mios_toml
        exports = mios_toml.emit_exports(json.loads(json.dumps(SSOT)))
        self.assertEqual(exports["MIOS_K3S_LABELS_KVM"], VMS["kvm_label"])
        return yaml.safe_load(text.replace("${MIOS_K3S_LABELS_KVM}", exports["MIOS_K3S_LABELS_KVM"]))

    def test_kubevirt_runs_once_only_on_kvm_machines_and_never_emulates(self):
        cr = self.cr()
        spec = cr["spec"]
        sel = {VMS["kvm_label"]: "true"}
        self.assertEqual(VMS["kvm_label"], "mios.dev/kvm")
        self.assertEqual(spec["infra"]["replicas"], 1)
        self.assertEqual(spec["infra"]["nodePlacement"]["nodeSelector"], sel)
        self.assertEqual(spec["workloads"]["nodePlacement"]["nodeSelector"], sel)
        self.assertIs(spec["configuration"]["developerConfiguration"]["useEmulation"], False)
        self.assertEqual(spec["imagePullPolicy"], "Never")
        self.assertIn("migrations", spec["configuration"])

    def test_only_yaml_files_k3s_should_apply_lie_in_the_folder(self):
        # 10-operator.yaml is added by the image build; a VM is written by `render`, never kept here.
        here = sorted(p.name for p in CR.parent.iterdir() if p.suffix in (".yaml", ".yml", ".json"))
        self.assertEqual([p for p in here if p != "10-operator.yaml"], ["20-kubevirt.yaml"])


class Rescue(unittest.TestCase):
    nodes = json.loads((FIX / "nodes.json").read_text())
    pods = json.loads((FIX / "pods.json").read_text())

    def test_only_image_vms_of_machines_lost_long_enough_are_deleted(self):
        p = VM.plan(self.nodes, self.pods, NOW, 300, VMS["kind_label"])
        self.assertEqual(sorted(p["lost"]), ["mios-old", "mios-x570-wsl"])  # mios-x870e: 60 s only
        self.assertEqual(p["delete"], [("mios", "virt-launcher-web-x7k2p", "mios-x570-wsl", "web")])
        self.assertEqual(p["confirm"], [("mios", "virt-launcher-files-q9d4m", "mios-x570-wsl", "files")])
        # Someone already confirmed mios-old is off: Kubernetes moves on by itself.
        self.assertEqual(p["confirmed"], [("mios", "virt-launcher-db-r6v1c", "mios-old", "db")])

    def test_a_longer_wait_spares_the_machine(self):
        p = VM.plan(self.nodes, self.pods, NOW, 3600, VMS["kind_label"])
        self.assertEqual((p["lost"], p["delete"], p["confirm"]), ({}, [], []))

    def run_rescue(self, readyz="ok", readyz_rc=0, vms=None, k3s=None):
        with tempfile.TemporaryDirectory() as d:
            calls = pathlib.Path(d) / "calls"
            fake = pathlib.Path(d) / "kubectl"
            fake.write_text(f"""#!/bin/sh
echo "$*" >> {calls}
case "$*" in
  *--raw=/readyz*) printf '%s' '{readyz}'; exit {readyz_rc} ;;
  *"get nodes"*) cat {FIX / 'nodes.json'} ;;
  *"get pods"*) cat {FIX / 'pods.json'} ;;
esac
""")
            fake.chmod(0o755)
            old = os.environ.get("MIOS_KUBECTL")
            os.environ["MIOS_KUBECTL"] = f"sh {fake}"  # through sh: no program runs from a temporary folder
            os.environ["STATE_DIRECTORY"] = d
            logs = []
            try:
                p = VM.rescue(cfg({"enabled": True, **(vms or {})},
                                  {"lost_after_s": 300} if k3s is None else k3s), now=NOW, log=logs.append)
            finally:
                os.environ.pop("STATE_DIRECTORY")
                if old is None:
                    os.environ.pop("MIOS_KUBECTL")
                else:
                    os.environ["MIOS_KUBECTL"] = old
            return p, (calls.read_text().splitlines() if calls.exists() else []), logs

    def test_force_deletes_with_grace_zero_and_prints_the_confirmation_for_disks(self):
        p, calls, logs = self.run_rescue()
        deletes = [c for c in calls if c.split()[1:2] == ["delete"]]
        self.assertEqual(deletes, ["--request-timeout=15s delete pod -n mios virt-launcher-web-x7k2p "
                                   "--grace-period=0 --force --wait=false"])
        self.assertTrue(any("get pods -n mios -l kubevirt.io=virt-launcher" in c for c in calls))
        (disk,) = [m for m in logs if "files" in m]
        self.assertIn("kubectl taint node mios-x570-wsl node.kubernetes.io/out-of-service=nodeshutdown:NoExecute",
                      disk)
        self.assertFalse(any("db" in m.split() for m in logs))

    def test_nothing_without_quorum(self):
        for readyz, rc in (("", 1), ("[-]etcd failed: reason withheld\nreadyz check failed", 1)):
            p, calls, logs = self.run_rescue(readyz=readyz, readyz_rc=rc)
            self.assertIsNone(p)
            self.assertEqual(len(calls), 1, calls)  # only /readyz was asked
            self.assertIn("no quorum", logs[0])

    def test_nothing_while_off_or_without_the_dead_time(self):
        p, calls, _ = self.run_rescue(vms={"enabled": False})
        self.assertEqual((p, calls), (None, []))
        p, calls, logs = self.run_rescue(k3s={})
        self.assertEqual((p, calls), (None, []))
        self.assertIn("lost_after_s", logs[0])

    def test_the_dead_time_is_k3s_lost_after_s_and_not_a_second_key(self):
        self.assertFalse([k for k in VMS if "lost" in k or "dead" in k])
        reads = re.findall(r'cfg\["(\w+)"\]\.get\("(lost_after_s)"\)', PROGRAM.read_text())
        self.assertEqual(reads, [("k3s", "lost_after_s")])


class Operator(unittest.TestCase):
    image = SSOT["image"]["sidecars"]["virt_operator"]

    def upstream(self, image=None):
        text = (FIX / "operator-deployment.yaml").read_text()
        return text.replace("@OPERATOR@", image or self.image).replace("@VERSION@", self.image.rsplit(":", 1)[1])

    def test_one_operator_whose_image_is_never_pulled(self):
        out = VM.operator_manifest(self.upstream(), self.image)
        (dep,) = docs(out)
        self.assertEqual(dep["spec"]["replicas"], 1)
        (c,) = dep["spec"]["template"]["spec"]["containers"]
        self.assertEqual((c["image"], c["imagePullPolicy"]), (self.image, "Never"))

    def test_a_different_image_or_shape_stops_the_build(self):
        with self.assertRaises(VM.Invalid):
            VM.operator_manifest(self.upstream("registry.invalid/other:v0"), self.image)
        with self.assertRaises(VM.Invalid):
            VM.operator_manifest(self.upstream().replace("replicas: 2", "replicas: 3"), self.image)

    def test_the_build_fetches_the_pinned_file_and_never_the_machine(self):
        tools = (ROOT / "automation/59-tools.sh").read_text()
        block = tools[tools.index("# BEGIN MIOS KUBEVIRT"):tools.index("# END MIOS KUBEVIRT")]
        self.assertIn("mios_pinned_asset kubevirt", block)
        self.assertIn("mios-vm-rescue\" operator", block)
        self.assertIn("mios_record_resolved kubevirt", block)
        unit = SSOT["units"]["mios-vm-rescue.service"]
        self.assertNotIn("http", PROGRAM.read_text() + json.dumps(unit))


class Versions(unittest.TestCase):
    def test_one_kubevirt_release_inside_the_v1_9_line(self):
        line = SSOT["versions"]["kubevirt"]
        self.assertEqual(line, "v1.9")
        sidecars = SSOT["image"]["sidecars"]
        keys = VMS["images"]
        self.assertEqual(keys, ["virt_operator", "virt_api", "virt_controller", "virt_handler", "virt_launcher"])
        tags = {sidecars[k].rsplit(":", 1)[1] for k in keys}
        self.assertEqual(len(tags), 1, tags)
        (tag,) = tags
        self.assertRegex(tag, r"^" + re.escape(line) + r"\.\d+$")
        pin = SSOT["build"]["pins"]["kubevirt"]
        self.assertEqual((pin["version"], pin["version_from"]), (tag, "image.sidecars.virt_operator"))
        self.assertRegex(pin["assets"]["noarch"]["sha256"], r"^[0-9a-f]{64}$")
        for k in keys:
            self.assertEqual(sidecars[k], f"quay.io/kubevirt/{k.replace('_', '-')}:{tag}")

    def test_no_image_tag_or_kubevirt_version_outside_mios_toml(self):
        files = [PROGRAM, CR, ROOT / "usr/share/mios/k3s/kubevirt/README.md",
                 ROOT / "usr/lib/systemd/system/mios-vm-rescue.service",
                 ROOT / "usr/lib/systemd/system/mios-vm-rescue.timer", pathlib.Path(__file__)]
        tools = (ROOT / "automation/59-tools.sh").read_text()
        texts = {str(f): f.read_text() for f in files}
        texts["59-tools.sh"] = tools[tools.index("# BEGIN MIOS KUBEVIRT"):tools.index("# END MIOS KUBEVIRT")]
        ref = re.compile(r"\b[a-z0-9-]+(\.[a-z0-9-]+)+/[a-z0-9._/-]+:[A-Za-z0-9._-]*\d")
        version = re.compile(r"\bv1\.\d+\.\d+\b")
        for name, text in texts.items():
            bad = [m.group(0) for m in ref.finditer(text) if not m.group(0).startswith("registry.invalid/")]
            self.assertEqual(bad, [], name)
            self.assertEqual(version.findall(text), [], name)


class Units(unittest.TestCase):
    def test_every_minute_on_servers_only(self):
        svc = SSOT["units"]["mios-vm-rescue.service"]
        self.assertEqual(svc["Unit"]["ConditionPathExists"], "/etc/rancher/k3s/k3s.yaml")
        self.assertEqual(svc["Service"]["ExecCondition"], "/usr/libexec/mios/mios-vm-rescue enabled")
        self.assertEqual(svc["Service"]["ExecStart"], "/usr/libexec/mios/mios-vm-rescue rescue")
        self.assertEqual(SSOT["units"]["mios-vm-rescue.timer"]["Timer"]["OnCalendar"], "minutely")
        preset = (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines()
        self.assertIn("enable mios-vm-rescue.timer", preset)
        self.assertIn("disable mios-vm-rescue.service", preset)


if __name__ == "__main__":
    unittest.main()
