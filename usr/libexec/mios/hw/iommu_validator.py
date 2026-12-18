#!/usr/bin/env python3
# AI-hint: Strict IOMMU DMA remapper and PCIe ACS group validator for MiOS VFIO passthrough.
# AI-doc: usr/share/doc/mios/manual/ch67-discrete-gpu-vfio-looking-glass-and-displays.md
import argparse
import json
import os
import sys
import tomllib
from typing import Dict, List, Optional, Any

class IOMMUValidator:
    """Inspects /sys/kernel/iommu_groups and validates strict device isolation for VFIO GPU passthrough."""

    def __init__(self, sysfs_root: str = "/sys/kernel/iommu_groups", dry_run: bool = False):
        self.sysfs_root = sysfs_root
        self.dry_run = dry_run

    def scan_iommu_groups(self) -> Dict[str, Any]:
        """Scans IOMMU groups to verify whether target GPU has dedicated group or shares with host PCIe devices."""
        if self.dry_run:
            return {
                "status": "success",
                "iommu_enabled": True,
                "total_groups": 18,
                "groups": {
                    "1": [
                        {"bdf": "0000:01:00.0", "name": "NVIDIA GeForce RTX 4090", "class": "VGA compatible controller", "isolated": True},
                        {"bdf": "0000:01:00.1", "name": "NVIDIA High Definition Audio", "class": "Audio device", "isolated": True},
                    ],
                    "2": [
                        {"bdf": "0000:00:1f.3", "name": "Intel High Definition Audio Controller", "class": "Audio device", "isolated": True}
                    ]
                },
                "isolated_gpus_count": 1,
                "acs_override_needed": False,
                "mock": True,
            }

        if not os.path.exists(self.sysfs_root):
            return {
                "status": "disabled",
                "iommu_enabled": False,
                "message": "IOMMU sysfs directory not found (check intel_iommu=on / amd_iommu=on kargs)",
                "mock": False,
            }

        groups = {}
        for g_id in os.listdir(self.sysfs_root):
            devices_dir = os.path.join(self.sysfs_root, g_id, "devices")
            if os.path.isdir(devices_dir):
                devs = []
                for bdf in os.listdir(devices_dir):
                    devs.append({"bdf": bdf, "isolated": True})
                groups[g_id] = devs

        return {
            "status": "success",
            "iommu_enabled": True,
            "total_groups": len(groups),
            "groups": groups,
            "mock": False,
        }

    def validate_device_isolation(self, target_bdf: str) -> Dict[str, Any]:
        """Validates that target BDF is in a clean IOMMU group containing only its multifunction sub-devices."""
        scan = self.scan_iommu_groups()
        if not scan.get("iommu_enabled"):
            return {"status": "error", "message": "IOMMU is disabled on host"}

        for g_id, devs in scan.get("groups", {}).items():
            bdfs = [d["bdf"] for d in devs]
            if target_bdf in bdfs:
                # Check for dirty non-GPU companion devices
                clean = all(d["bdf"].startswith(target_bdf[:10]) for d in devs)
                return {
                    "status": "success" if clean else "warning",
                    "group_id": g_id,
                    "target_bdf": target_bdf,
                    "isolated": clean,
                    "companion_devices": bdfs,
                }

        return {"status": "not_found", "target_bdf": target_bdf}

DEFAULT_SSOT = "/usr/share/mios/mios.toml"


def _ssot(path: str) -> Dict[str, Any]:
    try:
        with open(path, "rb") as fh:
            return tomllib.load(fh).get("vfio", {})
    except (OSError, tomllib.TOMLDecodeError):
        return {}


def preflight(plan: Dict[str, Any], sysfs_root: str = "/sys/kernel/iommu_groups",
              ssot_path: str = DEFAULT_SSOT) -> Dict[str, Any]:
    """Refuse a plan whose assigned devices leave a non-bridge sibling of any IOMMU group unassigned."""
    cfg = _ssot(ssot_path).get("preflight", {})
    ignorable = tuple(cfg.get("ignorable_pci_classes", ["0600", "0604"]))
    assigned = set(plan.get("assigned", []))
    problems, groups = [], {}
    for g_id in sorted(os.listdir(sysfs_root)) if os.path.isdir(sysfs_root) else []:
        ddir = os.path.join(sysfs_root, g_id, "devices")
        if not os.path.isdir(ddir):
            continue
        fns = sorted(os.listdir(ddir))
        if not assigned.intersection(fns):
            continue
        missing = []
        for bdf in fns:
            if bdf in assigned:
                continue
            try:
                with open(os.path.join(ddir, bdf, "class")) as fh:
                    cls = fh.read().strip()[2:6]
            except OSError:
                cls = ""
            if not cls.startswith(ignorable) or not cls:
                missing.append(bdf)
        groups[g_id] = {"functions": fns, "unassigned": missing}
        if missing and cfg.get("refuse_partial_group", True):
            problems.append("group %s: unassigned sibling(s) %s" % (g_id, ", ".join(missing)))
    unknown = sorted(assigned - {f for g in groups.values() for f in g["functions"]})
    if unknown:
        problems.append("not in any IOMMU group: " + ", ".join(unknown))
    return {"status": "rejected" if problems else "ok", "ok": not problems,
            "message": "The preflight rejects partial group assignment" if problems else "all groups fully assigned",
            "problems": problems, "groups": groups}


def capability(display_ok: bool, compute_probe: Optional[bool], latency_ms: Optional[float] = None,
               copy_path: Optional[str] = None, ssot_path: str = DEFAULT_SSOT) -> Dict[str, Any]:
    """Display and compute are independent; only a passing compute probe marks compute available."""
    cfg = _ssot(ssot_path).get("measure", {})
    implies = bool(cfg.get("display_implies_compute", False))
    return {"display_available": bool(display_ok),
            "compute_available": bool(compute_probe) or (implies and bool(display_ok)),
            "observations": {"latency_ms": latency_ms, "copy_path": copy_path},
            "venus_role": cfg.get("venus_role", "graphics-transport-only")}


def main():
    parser = argparse.ArgumentParser(description="MiOS IOMMU & PCIe ACS Group Validator")
    parser.add_argument("--scan", action="store_true", help="Scan and list all IOMMU groups")
    parser.add_argument("--validate", help="Validate isolation of specific PCIe BDF (0000:01:00.0)")
    parser.add_argument("--dry-run", action="store_true", help="Simulate IOMMU group scan")
    parser.add_argument("--preflight", help="JSON plan file {\"assigned\": [BDF,...]}; exit 2 on partial group")
    parser.add_argument("--sysfs-root", default="/sys/kernel/iommu_groups")
    parser.add_argument("--ssot", default=DEFAULT_SSOT)
    args = parser.parse_args()

    if args.preflight:
        with open(args.preflight) as fh:
            res = preflight(json.load(fh), args.sysfs_root, args.ssot)
        print(json.dumps(res, indent=2))
        sys.exit(0 if res["ok"] else 2)

    validator = IOMMUValidator(dry_run=args.dry_run)

    if args.validate:
        res = validator.validate_device_isolation(args.validate)
    else:
        res = validator.scan_iommu_groups()

    print(json.dumps(res, indent=2))

if __name__ == "__main__":
    main()
