#!/usr/bin/env python3
"""Validate >4 effective alpha levels over both known controlled backdrops."""
import argparse
from pathlib import Path
from statistics import median

def stripes(image):
    if image.size != (32,16):
        raise ValueError("expected exact controlled rectangle 32x16")
    # Inset from stripe boundaries to avoid scale/filter edge contamination.
    pix=image.convert("RGB")
    return [
        [median(sum(pix.getpixel((4*i+x,y)))/3 for x in (1,2) for y in ys) for i in range(8)]
        for ys in ((3,4,5),(11,12,13))
    ]

def verified(upper, lower):
    if len(upper)!=8 or len(lower)!=8: return False
    if lower[0]-upper[0] < 32 or abs(lower[-1]-upper[-1]) > 5: return False
    if upper[-1]-upper[0] < 8 or lower[0]-lower[-1] < 8: return False
    # Eight intended levels; allow at most two quantized ties. HDR10 2-bit
    # alpha cannot pass this >4 step condition on both constant backgrounds.
    if len({round(v) for v in upper}) < 6 or len({round(v) for v in lower}) < 6: return False
    return all(b>=a-2 for a,b in zip(upper,upper[1:])) and all(b<=a+2 for a,b in zip(lower,lower[1:]))

if __name__ == "__main__":
    from PIL import Image
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("capture",type=Path)
    args=p.parse_args()
    upper,lower=stripes(Image.open(args.capture))
    print("dark backdrop:",*[round(v,2) for v in upper])
    print("light backdrop:",*[round(v,2) for v in lower])
    result=verified(upper,lower)
    print("fine effective compositor alpha passed" if result else "fine alpha not established")
    raise SystemExit(0 if result else 1)
