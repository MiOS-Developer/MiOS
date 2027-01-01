#!/usr/bin/env python3
# AI-hint: Lists the compute devices (CPU, GPU, NPU) this machine really has, and refuses saved entries that are false or old. Opt-in: nothing starts it and no lane reads it yet.
# AI-related: usr/share/mios/mios.toml [llamacpp.tier_policy], usr/share/mios/llamacpp/native/README.md, src/mios-rs/mios-tests/src/ai_models/ai_models_unused.rs
"""The compute devices this machine really has.

Every fact comes from the kernel or the GPU's driver, never from an inference engine: OpenVINO and
Hexagon call an NPU a GPU, and the free memory they report is not the device's free memory.
WSL has no PCI entry for the Windows machine's GPU. An NVIDIA GPU is listed there too, because
MiOS AI uses it; another GPU is not, because llama.cpp cannot use it from WSL.
"""
import argparse
import json
import subprocess
import sys
from dataclasses import asdict, dataclass
from pathlib import Path

# What llama.cpp can use through each kernel driver. An NPU, or a GPU with another driver, offers nothing yet.
WSL = "dxgkrnl"
APIS = {"nvidia": ["cuda", "vulkan"], "amdgpu": ["vulkan"], WSL: ["cuda"]}
GPU_VENDORS = ("0x10de", "0x1002", "0x8086")  # NVIDIA, AMD, Intel: the others are virtual or only show a picture


@dataclass
class Device:
    boot: str  # changes at every start, and differs between machines
    id: str  # "cpu", or where the device is connected
    kind: str  # cpu, gpu or npu
    driver: str
    apis: list[str]
    memory_mib: int | None  # in total, not free; None when unknown
    separate: bool  # has its own memory, and does not use the machine's RAM


def devices(root, apu_max_vram_mib, nvidia_mib):
    """One entry per physical device, however many APIs it has. The CPU always comes first."""
    def read(path):
        return path.read_text().strip() if path.exists() else ""

    def driver(device):
        return (device / "driver").resolve().name if (device / "driver").exists() else ""

    boot = read(root / "proc/sys/kernel/random/boot_id")
    ram = next(line for line in read(root / "proc/meminfo").splitlines() if line.startswith("MemTotal:"))
    found = [Device(boot, "cpu", "cpu", "", ["cpu"], int(ram.split()[1]) // 1024, True)]
    for device in sorted((root / "sys/bus/pci/devices").glob("*")):
        # A virtual function (physfn) is a part of another GPU.
        if (not read(device / "class").startswith("0x03") or read(device / "vendor") not in GPU_VENDORS
                or (device / "physfn").exists()):
            continue
        name = driver(device)
        memory = nvidia_mib.get(device.name) if name == "nvidia" else int(read(device / "mem_info_vram_total") or 0) >> 20
        apis = APIS.get(name, []) if memory else []
        if not any(device.glob("drm/renderD*")):
            apis = [api for api in apis if api != "vulkan"]
        separate = bool(memory) and (name == "nvidia" or memory > apu_max_vram_mib)
        found.append(Device(boot, device.name, "gpu", name, apis, memory or None, separate))
    if (root / "sys/bus/pci/drivers" / WSL).exists():
        listed = {device.id for device in found}
        found += [Device(boot, address, "gpu", WSL, APIS[WSL], memory, True)
                  for address, memory in sorted(nvidia_mib.items()) if address not in listed]
    for link in sorted((root / "sys/class/accel").glob("accel*/device")):
        found.append(Device(boot, link.resolve().name, "npu", driver(link), [], None, False))
    return [asdict(device) for device in found]


def refused(entries, real):
    """The entries that are not exactly what this machine has now, or that are there twice."""
    if not isinstance(entries, list):
        return [entries]
    left = [json.dumps(device, sort_keys=True) for device in real]
    wrong = []
    for entry in entries:
        text = json.dumps(entry, sort_keys=True)
        if text in left:
            left.remove(text)
        else:
            wrong.append(entry)
    return wrong


def nvidia_memory(programs):
    """The memory of each NVIDIA GPU, as its driver reports it."""
    for program in programs:
        try:
            out = subprocess.run([program, "--query-gpu=pci.bus_id,memory.total", "--format=csv,noheader,nounits"],
                                 capture_output=True, text=True, timeout=10, check=True).stdout
        except (OSError, subprocess.SubprocessError):
            continue
        rows = [line.partition(", ")[::2] for line in out.splitlines()]
        return {bus[-12:].lower(): int(mib) for bus, mib in rows if mib.isdigit()}
    return {}


def main():
    ap = argparse.ArgumentParser(description="List the compute devices this machine really has (JSON).")
    ap.add_argument("--check", type=Path, metavar="FILE", help="refuse the saved entries that are false or old")
    args = ap.parse_args()
    sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "lib/mios"))
    import mios_toml
    policy = mios_toml.section(mios_toml.load_merged(), "llamacpp.tier_policy")
    real = devices(Path("/"), policy["apu_max_vram_mib"], nvidia_memory(policy["nvidia_smi"]))
    wrong = refused(json.loads(args.check.read_text()), real) if args.check else []
    print(json.dumps(wrong if args.check else real, indent=2))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
