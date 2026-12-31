#!/usr/bin/env python3
"""Admission verifier for the isolated WAYLAND_DEBUG=client probe, not app logs."""
import argparse
import re
from pathlib import Path

ALPHA_FP16 = {int.from_bytes(b"AB4H", "little"), int.from_bytes(b"AR4H", "little")}

def verified(trace: str) -> bool:
    """Require actual RHI + same surface committed alpha-FP16 and presentation."""
    if "MIOS_FP16_RHI actual=1 supported=1 premul=1" not in trace:
        return False
    params, descriptions, color_surfaces, active, pending_desc = {}, {}, {}, {}, {}
    buffers, pending_buffers, current_buffers = {}, {}, {}
    feedback_pending, feedback_committed = {}, {}
    for line in trace.splitlines():
        m = re.search(r"(\w+#[0-9]+)\.(\w+)\((.*?)\)", line)
        if not m:
            continue
        obj, event, args = m.groups()
        outgoing = "-> " in line[:m.start()]
        ids = re.findall(r"\w+#[0-9]+", args)
        if outgoing and obj.startswith("wp_color_manager_v1#"):
            if event == "create_parametric_creator" and ids:
                params[ids[0]] = {}
            elif event == "create_windows_scrgb" and ids:
                descriptions[ids[0]] = ("scrgb", False)
            elif event == "get_surface" and len(ids) == 2:
                color_surfaces[ids[0]] = ids[1]
        elif outgoing and obj.startswith("wp_image_description_creator_params_v1#"):
            if obj not in params:
                continue
            if event in ("set_primaries_named", "set_tf_named"):
                params[obj][event] = args
            elif event == "create" and ids:
                p = params.pop(obj)
                if p.get("set_primaries_named") == "1" and p.get("set_tf_named") == "5":
                    descriptions[ids[0]] = ("parametric-linear-srgb", False)
                else:
                    descriptions.pop(ids[0], None)
        elif not outgoing and obj.startswith("wp_image_description_v1#"):
            if event == "ready" and obj in descriptions:
                descriptions[obj] = (descriptions[obj][0], True)
            elif event == "failed":
                descriptions.pop(obj, None)
        elif outgoing and obj.startswith("wp_color_management_surface_v1#"):
            surface = color_surfaces.get(obj)
            if surface is None:
                continue
            if event == "set_image_description" and ids:
                pending_desc[surface] = bool(descriptions.get(ids[0], ("", False))[1])
            elif event == "unset_image_description":
                pending_desc[surface] = False
            elif event == "destroy":
                # Destroying the color-management surface restores the default.
                pending_desc[surface] = False
                color_surfaces.pop(obj, None)
        elif outgoing and obj.startswith("zwp_linux_buffer_params_v1#"):
            if event == "create_immed" and ids:
                # new buffer, width, height, DRM format, flags
                parts = args.split(",")
                if len(parts) == 5:
                    try:
                        buffers[ids[0]] = int(parts[3]) in ALPHA_FP16
                    except ValueError:
                        buffers[ids[0]] = False
        elif outgoing and obj.startswith("wl_buffer#") and event == "destroy":
            buffers.pop(obj, None)
        elif outgoing and obj.startswith("wp_presentation#") and event == "feedback" and len(ids) == 2:
            feedback_pending[ids[1]] = ids[0]
            feedback_committed.pop(ids[1], None)
        elif outgoing and obj.startswith("wl_surface#"):
            if event == "attach":
                pending_buffers[obj] = bool(ids and buffers.get(ids[0], False))
            elif event == "commit":
                if obj in pending_desc:
                    active[obj] = pending_desc.pop(obj)
                if obj in pending_buffers:
                    current_buffers[obj] = pending_buffers.pop(obj)
                for token, surface in list(feedback_pending.items()):
                    if surface == obj:
                        feedback_committed[token] = active.get(obj, False) and current_buffers.get(obj, False)
                        del feedback_pending[token]
            elif event == "destroy":
                active.pop(obj, None)
                pending_desc.pop(obj, None)
                current_buffers.pop(obj, None)
                pending_buffers.pop(obj, None)
        elif not outgoing and obj.startswith("wp_presentation_feedback#"):
            if event == "presented" and feedback_committed.pop(obj, False):
                return True
            if event == "discarded":
                feedback_committed.pop(obj, None)
                feedback_pending.pop(obj, None)
    return False

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    args = parser.parse_args()
    accepted = verified(args.trace.read_text())
    print("FP16 alpha-bearing linear surface presented" if accepted else "FP16 evidence not established; retain SDR")
    raise SystemExit(0 if accepted else 1)
