#!/usr/bin/env python3
"""Capture only the exact two test-owned layer rectangles, or do not capture."""
import argparse
import json
from pathlib import Path
import subprocess
import time

NAMES = {"mios-fp16-ramp-backdrop": 2, "mios-fp16-ramp-overlay": 3}

def geometry(tree):
    matches = {}
    others = []
    for output, monitor in tree.items():
        for level, surfaces in monitor.get("levels", {}).items():
            for s in surfaces:
                r = tuple(s.get(k) for k in ("x", "y", "w", "h"))
                if not all(isinstance(n, int) for n in r):
                    continue
                name = s.get("namespace")
                if name in NAMES:
                    if name in matches or int(level) != NAMES[name]:
                        return None
                    matches[name] = (output, r)
                elif int(level) >= 2:
                    others.append((output,r))
    if set(matches) != set(NAMES):
        return None
    output, rect = matches["mios-fp16-ramp-backdrop"]
    if matches["mios-fp16-ramp-overlay"] != (output,rect):
        return None
    x,y,w,h=rect
    if (w,h) != (32,16):
        return None
    for other, (ox,oy,ow,oh) in others:
        if other == output and x < ox+ow and ox < x+w and y < oy+oh and oy < y+h:
            return None
    return (output,rect)

def sample():
    return geometry(json.loads(subprocess.check_output(["hyprctl","-j","layers"],text=True,timeout=1)))

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("capture",type=Path)
    args=p.parse_args()
    # Require two stable observations before requesting a capture; do not read
    # full desktop, a foreign toplevel, or a region without both proof surfaces.
    end=time.monotonic()+5
    while time.monotonic()<end:
        try:
            a=sample()
            time.sleep(0.10)
            b=sample()
            if a and a==b:
                output,(x,y,w,h)=a
                data=subprocess.check_output(["grim","-o",output,"-s","1","-t","ppm","-g",f"{x},{y} {w}x{h}","-"],timeout=2)
                # If either layer vanished in the tiny capture window, discard
                # bytes without storing or displaying the image.
                if sample()!=a:
                    break
                with args.capture.open("xb") as f:
                    f.write(data)
                print(f"controlled proof area {output} {x},{y} {w}x{h}")
                return 0
        except (subprocess.SubprocessError,ValueError,OSError):
            pass
        time.sleep(0.10)
    print("No stable exclusively test-owned layer rectangle; not captured")
    return 1

if __name__ == "__main__":
    raise SystemExit(main())
