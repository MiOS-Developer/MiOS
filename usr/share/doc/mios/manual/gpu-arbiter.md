<!-- AI-hint: Dynamic GPU Arbiter manual: state machine, vLLM sleep mode coordination, sysfs driver binding, and QMP device hotplug between AI workloads and gaming guest. -->
<!-- AI-related: src/mios-rs/mios-runtime/src/port/mios_policy_arbiter.rs, usr/lib/systemd/system/mios-policy-arbiter.service, /run/mios/gpu-state -->

# Dynamic GPU Arbiter (`mios-policy-arbiter`)

## 1. Overview & Architectural Problem

On bare-metal MiOS workstations and blades equipped with a single discrete high-performance GPU (e.g. NVIDIA RTX), the operator requires two mutually exclusive workloads:
1. **Heavy Local AI Inference**: `mios-llm-heavy` on port `8520` (`llm_heavy`), running the engine selected by `[ai].heavy_engine` (`"auto"` default using `llama.cpp`, or `"llamacpp"`, `"llamacpp-vulkan"`, `"vllm"`, `"sglang"`).
2. **High-Performance Windows Gaming**: A dedicated virtual machine (`mios-xbox`) requiring direct, bare-metal GPU performance with Looking Glass frame capture.

Per Invariant 4, GPU fractioning (`mdevctl`/vGPU) cannot run on a driver-free host without proprietary out-of-tree host drivers. The Dynamic GPU Arbiter solves this by arbitrating the physical GPU functions via runtime driver rebinding and QEMU QMP hotplug, eliminating host reboots.

## 2. State Machine Transitions

The arbiter is part of `mios-policy-arbiter.service` (`src/mios-rs/mios-runtime/src/port/mios_policy_arbiter.rs`). It implements a strict 4-state finite state machine:

```
      ┌─────────────────────────────────────────────────────────┐
      │                                                         ▼
┌──────────────┐   request_gaming   ┌────────────────┐   qmp device_add   ┌───────────────┐
│ AI_EXCLUSIVE │ ─────────────────> │ DRAINING_SLEEP │ ─────────────────> │  VM_ATTACHED  │
└──────────────┘                    └────────────────┘                    └───────────────┘
      ▲                                                                           │
      │                                                                           │ release_gpu
      │                        ┌──────────────┐      qmp device_del               │
      └─────────────────────── │ RESTORING_AI │ <─────────────────────────────────┘
         wake_up / unpause     └──────────────┘
```

### State 1: `AI_EXCLUSIVE`
- Discrete GPU functions (`0000:01:00.0` VGA, `0000:01:00.1` Audio) are bound to the host `nvidia` kernel driver.
- The `mios-llm-heavy` container is running and active on `http://127.0.0.1:8520`.
- State file `/run/mios/gpu-state` holds `AI_EXCLUSIVE`.

### State 2: `DRAINING_SLEEP`
- Triggered by gaming guest activation or operator request (`POST /gpu/claim`).
- When `heavy_engine = "vllm"`, the arbiter sends `POST /sleep` to port `8520` to flush and release GPU VRAM allocations.
- Fallback (and for `llama.cpp` engines without `/sleep`): executes `podman pause mios-llm-heavy`.
- Unbinds device addresses from `/sys/bus/pci/drivers/nvidia/unbind`.
- Binds device addresses to `/sys/bus/pci/drivers/vfio-pci/bind`.

### State 3: `VM_ATTACHED`
- Connects to the QMP socket (`/var/run/libvirt/qemu/mios-xbox.qmp`).
- Negotiates `qmp_capabilities`.
- Executes `device_add` for `gpu_vga` (`driver=vfio-pci, host=01:00.0, bus=pcie.1`).
- Executes `device_add` for `gpu_audio` (`driver=vfio-pci, host=01:00.1, bus=pcie.1`).
- Gaming guest acquires hardware acceleration; Looking Glass stream begins.

### State 4: `RESTORING_AI`
- Triggered on gaming guest shutdown or release request (`POST /gpu/release`).
- Executes QMP `device_del` for `gpu_audio` and `gpu_vga`.
- Unbinds from `vfio-pci` and rebinds the VGA function to `nvidia` and the audio function to `snd_hda_intel`.
- Sends `POST /wake_up` (when `heavy_engine = "vllm"`) to reload model weights, or executes `podman unpause mios-llm-heavy`.
- Returns to `AI_EXCLUSIVE`.

## 3. Configuration & State Publishing

The devices, the guest (`mios-xbox`) and the inference container (`mios-llm-heavy`) are fixed in the program. These environment variables of the service change the rest:
- `ARBITER_QMP_SOCKET`: The guest's QMP control socket (default `/var/run/libvirt/qemu/mios-xbox.qmp`).
- `MIOS_PORTS_VLLM`: The vLLM port (default 8520).
- `MIOS_GPU_STATE_FILE`: The primary state file (default `/run/mios/gpu-state`).

The arbiter writes the state name to that file and to `/run/mios-gpu-state` with an atomic replace. `GET /gpu/state` on the service returns the state with its holder.
