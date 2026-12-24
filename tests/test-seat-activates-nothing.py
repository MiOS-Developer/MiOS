#!/usr/bin/env python3
# AI-hint: The executable definition of MiOS-Metal. A seat is [blade].type = "endpoint", an archetype granting NO capabilities, so it must activ...
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Proof: an endpoint blade -- a MiOS-Metal -- activates no service."""

import os
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.dirname(_HERE)

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

SEAT = "endpoint"

def _load():
    with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)

def _caps(v):
    return [v] if isinstance(v, str) else list(v or [])

def _long_running():
    """Shipped .service units that stay up (a oneshot needs no blade gate)."""
    out = set()
    d = os.path.join(_ROOT, "usr/lib/systemd/system")
    for name in sorted(os.listdir(d)):
        if not name.endswith(".service") or "@" in name:
            continue
        with open(os.path.join(d, name), encoding="utf-8", errors="replace") as fh:
            body = fh.read()
        stype = next((l.split("=", 1)[1].strip() for l in body.splitlines()
                      if l.startswith("Type=")), "")
        if stype != "oneshot":
            out.add(name[:-len(".service")])
    return out

def starts(data, archetype) -> set:
    """Containers a blade of this archetype activates.

    The fanout writes one ConditionPathExists per required capability, and
    systemd ANDs them, so a unit runs only when the archetype grants ALL of them.
    """
    blade = data["blade"]
    have = set(_caps(blade["archetypes"][archetype]))
    req = {k: set(_caps(v)) for k, v in blade["requires"].items()}
    return {c for c in data["containers"] if req.get(c, set()) <= have}

class TestSeatActivatesNothing(unittest.TestCase):
    def setUp(self):
        self.d = _load()
        self.conts = set(self.d["containers"])

    def test_the_seat_grants_no_capability(self):
        self.assertEqual(_caps(self.d["blade"]["archetypes"][SEAT]), [])

    def test_the_seat_starts_no_container(self):
        self.assertEqual(starts(self.d, SEAT), set())

    def test_every_container_is_gated(self):
        # If any container required nothing it would start on a seat too, which
        # is the exact state this replaced.
        req = self.d["blade"]["requires"]
        ungated = sorted(c for c in self.conts if not _caps(req.get(c)))
        self.assertEqual(ungated, [])

    def test_native_long_running_units_are_gated_or_declared_seat_side(self):
        # The containers were only half the plane: 18 long-running .service
        # units shipped ungated, so a seat started every one of them.
        req = set(self.d["blade"]["requires"])
        seat = set(self.d["blade"].get("seat_side") or [])
        for u in sorted(_long_running()):
            self.assertTrue(u in req or u in seat, "%s is classified nowhere" % u)

    def test_the_blade_owns_the_hardware_daemons(self):
        # Operator ruling: the host hardware / topology daemons run on Blades
        # only. Each is gated on service-plane exactly like mios-thermald and
        # mios-powerd, so a seat runs none of them -- not as seat-side, and not
        # as ungated debt either.
        req = self.d["blade"]["requires"]
        seat = set(self.d["blade"].get("seat_side") or [])
        ungated = set(self.d["blade"].get("ungated") or [])
        have = set(_caps(self.d["blade"]["archetypes"][SEAT]))
        shipped = _long_running()
        for u in ("mios-thermald", "mios-powerd", "mios-power-sampler",
                  "ventulusd", "mios-fhs-sync"):
            self.assertIn(u, shipped, u)                 # a real long-running unit
            self.assertEqual(_caps(req.get(u)), ["service-plane"], u)
            self.assertNotIn(u, seat, u)
            self.assertNotIn(u, ungated, u)
            self.assertFalse(set(_caps(req[u])) <= have, u)   # the seat cannot start it

    def test_the_seat_runs_its_front_door_and_nothing_that_serves(self):
        seat = set(self.d["blade"].get("seat_side") or [])
        self.assertIn("mios-agent-pipe", seat)      # reaches the blade
        for serving in ("hermes-worker", "k3s", "mios-finetune-serve",
                        "mios-opencode-gateway", "mios-policy-arbiter",
                        # The WORKER's browser, not the person's: its only
                        # client is hermes-worker, which a seat does not run.
                        "mios-hermes-browser-worker"):
            self.assertNotIn(serving, seat, serving)

    def test_the_seat_line_is_io_versus_compute(self):
        """Everything a seat runs is something the PERSON touches."""
        seat = set(self.d["blade"].get("seat_side") or [])
        self.assertEqual(seat, {
            "mios-agent-pipe",        # the front door every client dials
            "hermes-dashboard",       # the UI
            "mios-hermes-browser",    # the browser the person watches
            "mios-hermes-tail",       # the journal view
            "mios-ttyd-bash",         # a pty
            "mios-ttyd-powershell",   # a pty
            "mios-gdm-remote",        # the remote login, on demand
        })

    def test_the_ungated_register_is_drained(self):
        self.assertEqual(list(self.d["blade"].get("ungated") or []), [])

    def test_non_seat_archetypes_still_start_the_service_plane(self):
        for a in ("hybrid", "compute", "controller", "headless", "desktop"):
            self.assertGreater(len(starts(self.d, a)), 0, a)

    def test_only_gpu_archetypes_start_the_gpu_lanes(self):
        # ONE heavy lane: its engine (vLLM or SGLang) is [ai].heavy_engine, not a unit.
        gpu = {"mios-llm-heavy", "mios-llm-worker@"}
        for a in ("hybrid", "compute"):
            self.assertTrue(gpu <= starts(self.d, a), a)
        for a in ("controller", "headless", "desktop", SEAT):
            self.assertFalse(gpu & starts(self.d, a), a)

    def test_the_heavy_engine_is_a_choice_inside_one_lane(self):
        # The second heavy lane was folded in: an engine is an overlay of the one
        # spec, selected by [ai].heavy_engine, so no archetype starts two.
        lanes = {c for c, spec in self.d["containers"].items()
                 if spec.get("engine", {}).get("select") == "ai.heavy_engine"}
        self.assertEqual(lanes, {"mios-llm-heavy"})
        engine = self.d["containers"]["mios-llm-heavy"]["engine"]
        self.assertEqual(engine["select"], "ai.heavy_engine")
        self.assertIn(self.d["ai"]["heavy_engine"], engine)

    def test_canonical_heavy_cuda_is_an_engine_of_the_existing_unit(self):
        heavy = self.d["containers"]["mios-llm-heavy"]
        engine = heavy["engine"]["llamacpp"]
        self.assertEqual(engine["Container"]["Entrypoint"], "/app/llama-server")
        self.assertIn("--device CUDA0 --n-gpu-layers ${MIOS_LLAMACPP_HEAVY_GPU_LAYERS} --fit-target ${MIOS_LLAMACPP_HEAVY_FIT_TARGET_MIB}", engine["Container"]["Exec"])
        self.assertIn("${MIOS_NODES_LOCAL_HEAVY_MODEL}", engine["Container"]["Exec"])
        # Re-run the CDI producer if no listed spec is present, then pick this host's heavy
        # row and run the heavy admission on it.
        self.assertEqual(engine["Service"]["ExecStartPre"], ["-/usr/bin/mios-gen model-tier --root / --lane heavy --ensure-cdi", "/usr/bin/mios-gen model-tier --root / --lane heavy --apply"])
        self.assertEqual(heavy["Container"]["ContainerName"], "mios-llm-heavy")
        self.assertIn("gpu-serving", _caps(self.d["blade"]["requires"]["mios-llm-heavy"]))
        self.assertEqual(set(heavy["engine"]), set(self.d["images"]["mios-llm-heavy"]["engine"]))

    def test_the_vulkan_heavy_engine_serves_an_apu_on_its_render_node(self):
        heavy = self.d["containers"]["mios-llm-heavy"]
        engine = heavy["engine"]["llamacpp-vulkan"]
        self.assertIn("--device Vulkan0 --n-gpu-layers ${MIOS_LLAMACPP_HEAVY_GPU_LAYERS} --fit-target ${MIOS_LLAMACPP_HEAVY_FIT_TARGET_MIB}", engine["Container"]["Exec"])
        self.assertIn("--flash-attn on", engine["Container"]["Exec"])
        self.assertEqual(engine["Container"]["AddDevice"], "${MIOS_LLAMACPP_HEAVY_DEVICE}")
        self.assertEqual(engine["Container"]["GroupAdd"], "${MIOS_LLAMACPP_HEAVY_DEVICE_GID}")
        self.assertEqual(engine["Service"]["ExecStartPre"],
                         "/usr/bin/mios-gen model-tier --root / --lane heavy --apply")
        self.assertEqual(self.d["llamacpp"]["tier_lanes"]["heavy"]["engines"]["llamacpp-vulkan"], "vulkan")
        for name in ("MIOS_LLAMACPP_HEAVY_DEVICE", "MIOS_LLAMACPP_HEAVY_DEVICE_GID"):
            self.assertIn(name, self.d["generator"]["placeholders"])

    def test_the_vendor_heavy_engine_detects_the_gpu_at_start(self):
        # "auto" is one llama.cpp unit for every GPU kind: the model tier detects the GPU,
        # admits it and writes every hardware-specific value; no GPU skips the unit.
        self.assertEqual(self.d["ai"]["heavy_engine"], "auto")
        self.assertEqual(self.d["llamacpp"]["tier_lanes"]["heavy"]["engines"]["auto"], "detect")
        heavy = self.d["containers"]["mios-llm-heavy"]
        engine = heavy["engine"]["auto"]
        c = engine["Container"]
        self.assertEqual(c["AddDevice"], "${MIOS_LLAMACPP_HEAVY_DEVICE}")
        self.assertEqual(c["GroupAdd"], "${MIOS_LLAMACPP_HEAVY_DEVICE_GID}")
        # A bootc-bound Quadlet: Image= is concrete; a Vulkan host's image comes as a drop-in.
        self.assertEqual(c["Image"], "${MIOS_LLM_HEAVY_LLAMACPP_IMAGE}")
        self.assertIn("--device ${MIOS_LLAMACPP_HEAVY_LLAMA_DEVICE} --n-gpu-layers ${MIOS_LLAMACPP_HEAVY_GPU_LAYERS} --fit-target ${MIOS_LLAMACPP_HEAVY_FIT_TARGET_MIB}", c["Exec"])
        self.assertIn("--flash-attn on", c["Exec"])
        self.assertIn("--cache-type-k ${MIOS_LLAMACPP_HEAVY_CACHE_TYPE} --cache-type-v ${MIOS_LLAMACPP_HEAVY_CACHE_TYPE}", c["Exec"])
        self.assertEqual(engine["Service"]["ExecCondition"],
                         "/usr/bin/mios-gen model-tier --root / --lane heavy --probe")
        self.assertEqual(engine["Service"]["ExecStartPre"], ["-/usr/bin/mios-gen model-tier --root / --lane heavy --ensure-cdi", "/usr/bin/mios-gen model-tier --root / --lane heavy --apply"])
        self.assertNotEqual(c["User"], "0")
        placeholders = self.d["generator"]["placeholders"]
        lane_keys = self.d["llamacpp"]["tier_lanes"]["heavy"]["keys"]
        for field in ("device", "device_gid", "llama_device", "gpu_layers", "fit_target_mib"):
            dotted = lane_keys[field]
            section, key = dotted.split(".", 1)
            self.assertIn(key, self.d[section], dotted)
            self.assertIn("MIOS_" + dotted.replace(".", "_").upper(), placeholders, dotted)
        auto = self.d["llamacpp"]["heavy_auto"]
        self.assertEqual(auto["prefer"][0], "cuda")
        self.assertTrue(set(auto["prefer"]) <= set(self.d["llamacpp"]["tier_lanes"]["heavy"]["engines"].values()))
        self.assertIn("auto", self.d["images"]["mios-llm-heavy"]["engine"])

    def test_the_auto_heavy_image_is_projected_before_each_start_never_a_placeholder(self):
        # bootc pulls every bound Quadlet's Image= at upgrade, so it can never be a runtime
        # placeholder; mios-heavy-engine.service writes the Vulkan image as a drop-in instead.
        heavy = self.d["containers"]["mios-llm-heavy"]
        auto = heavy["engine"]["auto"]
        self.assertNotIn("${MIOS_LLAMACPP_HEAVY_IMAGE}", str(heavy))
        self.assertNotIn("MIOS_LLAMACPP_HEAVY_IMAGE", self.d["generator"]["placeholders"])
        self.assertNotIn("heavy_image", self.d["llamacpp"])
        self.assertEqual(auto["Unit"]["Requires"], "mios-heavy-engine.service")
        self.assertIn("mios-heavy-engine.service", auto["Unit"]["After"].split())
        for kept in heavy["Unit"]["After"].split():
            self.assertIn(kept, auto["Unit"]["After"].split(), kept)
        unit = self.d["units"]["mios-heavy-engine.service"]
        self.assertEqual(unit["Unit"]["Before"], "mios-llm-heavy.service")
        self.assertEqual(unit["Service"]["Type"], "oneshot")
        self.assertEqual(unit["Service"]["RemainAfterExit"], "no")
        self.assertEqual(unit["Service"]["ExecStart"],
                         "/usr/bin/mios-gen model-tier --root / --lane heavy --image-dropin --apply --reload")
        self.assertNotIn("Install", unit)
        dropin = self.d["llamacpp"]["tier_policy"]["heavy_dropin"]
        self.assertTrue(dropin.startswith("/etc/containers/systemd/mios-llm-heavy.container.d/30-"), dropin)
        # Both images it can pick are baked into bootc's read-only store.
        core = self.d["build"]["bake"]["core"]
        for key in ("llm_heavy_llamacpp", self.d["llamacpp"]["heavy_vulkan"]["image_key"]):
            self.assertIn(self.d["image"]["sidecars"][key], core, key)

    def test_heavy_gpu_layers_and_fit_margin_come_from_the_ssot(self):
        # A dedicated dGPU or APU keeps every layer on the device; the WSL transport, whose
        # GPU also drives the Windows desktop, lets llama.cpp --fit size them with a margin.
        llama = self.d["llamacpp"]
        self.assertEqual(llama["heavy_gpu_layers"], "all")
        self.assertEqual(llama["heavy_wsl"]["gpu_layers"], "auto")
        self.assertIsInstance(llama["heavy_fit_target_mib"], int)
        self.assertGreater(llama["heavy_fit_target_mib"], 0)
        engines = self.d["containers"]["mios-llm-heavy"]["engine"]
        for name in ("auto", "llamacpp", "llamacpp-vulkan"):
            argv = engines[name]["Container"]["Exec"].split()
            self.assertNotIn("all", argv, name)
            self.assertEqual(argv[argv.index("--n-gpu-layers") + 1], "${MIOS_LLAMACPP_HEAVY_GPU_LAYERS}", name)
            self.assertEqual(argv[argv.index("--fit-target") + 1], "${MIOS_LLAMACPP_HEAVY_FIT_TARGET_MIB}", name)
        for name in ("MIOS_LLAMACPP_HEAVY_GPU_LAYERS", "MIOS_LLAMACPP_HEAVY_FIT_TARGET_MIB"):
            self.assertIn(name, self.d["generator"]["placeholders"])

    def test_wsl_heavy_cuda_reads_the_spec_mios_cdi_detect_writes(self):
        # WSL has no PCI GPU: the admission proves dxg, the driver store and a WSL CDI spec,
        # which mios-cdi-detect writes to /run/cdi, so the heavy unit pulls it in.
        wsl = self.d["llamacpp"]["heavy_wsl"]
        self.assertEqual(wsl["device_node"], "/dev/dxg")
        self.assertEqual(wsl["selector"], self.d["gpu"]["cdi"]["nvidia"]["device"].split("=", 1)[1])
        unit = self.d["containers"]["mios-llm-heavy"]["Unit"]
        self.assertIn("mios-cdi-detect.service", unit["Wants"].split())
        self.assertIn("mios-cdi-detect.service", unit["After"].split())
        with open(os.path.join(_ROOT, "usr/libexec/mios/mios-cdi-detect"), encoding="utf-8") as fh:
            detect = fh.read()
        specs = self.d["gpu"]["cdi"]["nvidia"]["specs"]
        for written in ("nvidia-wsl.yaml", "wsl2-nvidia.yaml"):
            self.assertIn(f"{wsl['cdi_dir']}/{written}", detect)
            self.assertIn(written, specs)

    def test_a_wsl_guest_has_one_nvidia_cdi_producer(self):
        # nvidia-cdi-refresh writes nvidia.yaml beside the WSL spec mios-cdi-detect wrote, both
        # declaring nvidia.com/gpu=all, and podman refuses conflicting definitions.
        path = os.path.join(_ROOT, "usr/lib/systemd/system/nvidia-cdi-refresh.service.d/10-mios-ordering.conf")
        with open(path, encoding="utf-8") as fh:
            self.assertIn("\nConditionVirtualization=!wsl\n", fh.read())

    def test_the_cuda_heavy_lane_reruns_the_cdi_producer_before_each_start(self):
        # A spec lost after boot comes back unattended: before the admission, the CUDA
        # engines re-run mios-cdi-detect when no listed spec is in /run/cdi. The step is
        # "-": a failed re-run leaves the admission to fail closed. The Vulkan engine uses
        # no CDI spec, so it has no such step.
        producer = self.d["gpu"]["cdi"]["nvidia"]["producer"]
        with open(os.path.join(_ROOT, "usr/lib/systemd/system/mios-cdi-detect.service"), encoding="utf-8") as fh:
            unit = fh.read()
        self.assertIn(f"\nExecStart={producer}\n", unit)
        self.assertTrue(os.path.isfile(os.path.join(_ROOT, producer.lstrip("/"))), producer)
        heavy = self.d["containers"]["mios-llm-heavy"]
        for name in ("auto", "llamacpp"):
            steps = heavy["engine"][name]["Service"]["ExecStartPre"]
            self.assertEqual(steps[0], "-/usr/bin/mios-gen model-tier --root / --lane heavy --ensure-cdi", name)
            self.assertTrue(steps[1].endswith("--lane heavy --apply"), name)
        vulkan = heavy["engine"]["llamacpp-vulkan"]["Service"]["ExecStartPre"]
        self.assertNotIn("--ensure-cdi", str(vulkan))
        # Every step runs as root, which writing /run/cdi needs: the system unit sets no
        # [Service] User=; the Container User= is the container's, handed to podman.
        self.assertNotIn("User", heavy.get("Service", {}))
        for name in ("auto", "llamacpp"):
            self.assertNotIn("User", heavy["engine"][name].get("Service", {}), name)
            self.assertIn("User", heavy["engine"][name]["Container"], name)
        # A system Quadlet, not a rootless per-user one ([quadlets.scope].user).
        self.assertNotIn("mios-llm-heavy", self.d["quadlets"]["scope"]["user"])

    def _presets(self):
        out = {}
        with open(os.path.join(_ROOT, "usr/lib/systemd/system-preset/90-mios.preset"), encoding="utf-8") as fh:
            for line in fh:
                words = line.split()
                if len(words) >= 2 and words[0] in ("enable", "disable"):
                    out.setdefault(words[1], words[0])
        return out

    # Containers that are off on a new machine, each with the reason.
    OFF = {
        "mios-radosgw": "no Ceph cluster: it needs disks of its own",
        "mios-code-server": "replaced by mios-ide",
        "mios-headscale": "the owner uses Tailscale's own control server",
        "mios-llm-worker@": "a template that mios-llm starts per worker",
    }

    def test_every_container_is_on_unless_there_is_a_reason(self):
        presets, users = self._presets(), set(self.d["quadlets"]["scope"]["user"])
        off = {name for name, spec in self.d["containers"].items()
               if name not in users and spec.get("Install", {}).get("WantedBy")
               and presets.get(name + ".service") != "enable"}
        self.assertEqual(off, set(self.OFF))

    def test_no_container_stays_off_because_another_one_started_late(self):
        # A container that fails once is retried; systemd does not start what Requires= it again.
        for name, spec in self.d["containers"].items():
            requires = spec.get("Unit", {}).get("Requires", "").split()
            self.assertEqual([r for r in requires if r[:-len(".service")] in self.d["containers"]], [], name)

    # Seat-side units that ship off on a new machine, each with the reason.
    SEAT_OFF = {
        "mios-keys": "the trusted-key watch can power a machine off: the owner enrols a key and enables it per machine",
    }

    def test_what_the_person_touches_is_on(self):
        presets = self._presets()
        for name in self.d["blade"]["seat_side"]:
            install = self.d["units"].get(name + ".service", {}).get("Install", {})
            if install.get("WantedBy"):
                want = "disable" if name in self.SEAT_OFF else "enable"
                self.assertEqual(presets.get(name + ".service"), want, name)

    def test_every_required_capability_is_grantable(self):
        granted = set()
        for caps in self.d["blade"]["archetypes"].values():
            granted |= set(_caps(caps))
        for svc, caps in self.d["blade"]["requires"].items():
            for cap in _caps(caps):
                self.assertIn(cap, granted, "%s requires ungrantable %s" % (svc, cap))

    def test_a_dropin_exists_for_every_required_capability(self):
        need = set()
        for caps in self.d["blade"]["requires"].values():
            need |= set(_caps(caps))
        for cap in sorted(need):
            path = os.path.join(_ROOT, "usr/share/mios/dropins", "blade-%s.conf" % cap)
            self.assertTrue(os.path.isfile(path), path)
            with open(path, encoding="utf-8") as fh:
                self.assertIn("ConditionPathExists=/etc/mios/blade.d/%s" % cap, fh.read())

if __name__ == "__main__":
    unittest.main()
