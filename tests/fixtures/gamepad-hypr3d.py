# AI-hint: Gives made-up pad input to the retired Python room daemon and prints what it did; the cases come as JSON on stdin, the results go to stdout.
# AI-related: usr/libexec/mios/mios-gamepad-hypr3d, src/mios-rs/mios-tests/src/hyprland_and_3d/controller.rs
"""Usage: gamepad-hypr3d.py DAEMON play|fits|translate <CASES.json"""
import json
import sys
import types

pad = sys.modules["pad"] = types.ModuleType("pad")
with open(sys.argv[1], encoding="utf-8") as source:
    exec(compile(source.read(), sys.argv[1], "exec"), vars(pad))

HYPRCTL = ["/usr/bin/hyprctl", "dispatch"]
CALLBACKS = "move camera grab resize view mode jump fly posture fullscreen shaderglass_toggle shaderglass_cycle"
FLAGS = {"room": "hypr3d_active", "grab": "rt_grab_active", "resize": "lt_resize_active",
         "moving": "active_continuous_move", "south-held": "south_btn_down", "west-held": "west_btn_down"}
COUNTS = "select start south fly west north rb lb"


def play(case):
    """For every step: the commands it sent, the callbacks it called, and what the daemon holds after it."""
    told, toggles = [], []
    config = pad.ControllerConfig.from_dict({"controller": case.get("config", {})})
    daemon = pad.GamepadHypr3dDaemon(
        config, dry_run=True, toggle_callback=toggles.append,
        dry_run_success_map=dict.fromkeys(case.get("refuses", []), False),
        **{f"{name}_callback": lambda *_, name=name: told.append(name) for name in CALLBACKS.split()})
    daemon.hypr3d_active = case.get("room", True)
    if "axes" in case:
        ranges = {getattr(pad, "ABS_" + axis): tuple(case["range"]) for axis in case["axes"].split()}
        daemon.stick_processor = pad.StickProcessor(config, set(ranges), ranges)

    def step(words):
        told.clear()
        daemon.dispatched_commands.clear()
        for word in words.split():
            name, _, value = word.partition("=")
            if value and hasattr(pad, "ABS_" + name):
                daemon.process_event(pad.EV_ABS, getattr(pad, "ABS_" + name), int(value), now)
            elif value:
                daemon.process_event(pad.EV_KEY, getattr(pad, "BTN_" + name), int(value), now)
            elif word == "SYN":
                daemon.process_event(pad.EV_SYN, pad.SYN_REPORT, 0, now)
            elif word == "HELD":  # the daemon's tick while a stick is held
                daemon.handle_stick_input(daemon.current_left_vector, daemon.current_right_vector, force=True, now=now)
            elif word == "LOST":  # the pad is unplugged
                daemon.chord_detector.reset()
                daemon._release_wasd_keys()
            else:
                now = float(word)
        holds = [name for name, flag in FLAGS.items() if getattr(daemon, flag)] + sorted(daemon.active_wasd_keys)
        holds += [f"no-{verb}" for verb in ("move", "camera") if not getattr(daemon, "has_hypr3d_" + verb)]
        counts = {name: getattr(daemon, name + "_seq") for name in COUNTS.split()} | {"toggled": len(toggles)}
        holds += [f"{name}={count}" for name, count in counts.items() if count]
        assert all(command[:2] == HYPRCTL for command in daemon.dispatched_commands)
        sent = sorted(" ".join(command[2:]) for command in daemon.dispatched_commands)
        return {"sent": sent, "told": sorted(told), "holds": " ".join(holds)}

    return [step(words) for words in case["steps"]]


def fits(case):
    """Whether a device with these keys and axes is taken for a gamepad."""
    def mask(bits, size):
        return sum(1 << (getattr(pad, bit) if isinstance(bit, str) else bit) for bit in bits).to_bytes(size, "little")
    keys, axes = case
    return pad.GamepadDevice.matches_capabilities(True, bool(axes), mask(keys, 96), mask(axes, 8))


def translate(case):
    return pad.GamepadHypr3dDaemon._translate_live_hyprctl(HYPRCTL + case.split())


print(json.dumps([globals()[sys.argv[2]](case) for case in json.load(sys.stdin)]))
