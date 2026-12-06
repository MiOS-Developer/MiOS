# AI-hint: Android on the MiOS desktop ([android.waydroid] in mios.toml): the pinned LineageOS system and vendor images fetched and checked against the sha256 Waydroid's OTA list publishes, validated (zip holds one ext4 image whose build.prop names the pinned build), handed to `waydroid init -i`, the updater that moves a pin to the channel's newest build only after fetch and validate passed, and a person's folders shared into Android's storage.
# AI-related: usr/libexec/mios/mios-waydroid, usr/share/mios/mios.toml [android], usr/lib/mios/mios_wincompat.py (fetch, write_pins), mios-waydroid-init.service, mios-waydroid-update.timer, tests/test-waydroid.py
# AI-functions: images, image_dir, fetch_images, validate, ext4_files, init_argv, latest, update, share_plan
"""Waydroid images from pins, never Waydroid's own unpinned download."""

from __future__ import annotations

import json
import os
import re
import shutil
import struct
import zipfile
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

import mios_wincompat as W

KINDS = ("system", "vendor")
MARK = ".mios-images.json"


class WaydroidError(Exception):
    pass


def images(merged: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    out = {}
    for kind in KINDS:
        for k in ("channel", "romtype", "version", "file", "url", "sha256", "image"):
            W.req(merged, f"android.waydroid.{kind}.{k}")
        out[kind] = W.get(merged, f"android.waydroid.{kind}")
    gapps = bool(W.get(merged, "android.waydroid.gapps"))
    if (out["system"]["romtype"] == "GAPPS") != gapps:
        raise WaydroidError(f"[android.waydroid].gapps = {str(gapps).lower()} but the system pin is {out['system']['romtype']}")
    return out


def image_dir(merged: Dict[str, Any]) -> Path:
    imgs = images(merged)
    return Path(W.req(merged, "android.waydroid.images_dir")) / f"{imgs['system']['version']}_{imgs['vendor']['version']}"


# ---- ext4: enough to read build.prop out of an image without mounting it ---------------

def _ext4(f) -> Dict[str, int]:
    f.seek(1024)
    sb = f.read(1024)
    if struct.unpack_from("<H", sb, 0x38)[0] != 0xEF53:
        raise WaydroidError("not an ext4 image")
    log_bs = struct.unpack_from("<I", sb, 0x18)[0]
    inc = struct.unpack_from("<I", sb, 0x60)[0]
    return {"bs": 1024 << log_bs, "ipg": struct.unpack_from("<I", sb, 0x28)[0],
            "isz": struct.unpack_from("<H", sb, 0x58)[0], "first": struct.unpack_from("<I", sb, 0x14)[0],
            "desc": struct.unpack_from("<H", sb, 0xFE)[0] if inc & 0x80 else 32, "bit64": bool(inc & 0x80)}


def _inode(f, s: Dict[str, int], ino: int) -> bytes:
    grp, idx = divmod(ino - 1, s["ipg"])
    f.seek((s["first"] + 1) * s["bs"] + grp * s["desc"])
    d = f.read(s["desc"])
    table = struct.unpack_from("<I", d, 8)[0] | ((struct.unpack_from("<I", d, 0x28)[0] << 32) if s["bit64"] and s["desc"] >= 64 else 0)
    f.seek(table * s["bs"] + idx * s["isz"])
    return f.read(s["isz"])


def _blocks(f, s: Dict[str, int], node: bytes) -> List[Tuple[int, int, int]]:
    """(logical, physical, length) of an inode's extents (extent tree, any depth)."""
    out = []

    def walk(buf: bytes) -> None:
        magic, entries, _, depth = struct.unpack_from("<HHHH", buf, 0)
        if magic != 0xF30A:
            raise WaydroidError("inode without extents (not supported)")
        for i in range(entries):
            e = buf[12 + 12 * i: 24 + 12 * i]
            if depth == 0:
                lblk, ln, hi, lo = struct.unpack("<IHHI", e)
                out.append((lblk, (hi << 32) | lo, ln & 0x7FFF))
            else:
                _, lo, hi, _ = struct.unpack("<IIHH", e)
                f.seek(((hi << 32) | lo) * s["bs"])
                walk(f.read(s["bs"]))
    walk(node[0x28:0x28 + 60])
    return out


def _read(f, s: Dict[str, int], ino: int) -> bytes:
    node = _inode(f, s, ino)
    size = struct.unpack_from("<I", node, 4)[0] | (struct.unpack_from("<I", node, 0x6C)[0] << 32)
    if struct.unpack_from("<I", node, 0x20)[0] & 0x10000000:      # inline data
        return node[0x28:0x28 + min(size, 60)]
    data = bytearray(size)
    for lblk, pblk, ln in _blocks(f, s, node):
        f.seek(pblk * s["bs"])
        chunk = f.read(ln * s["bs"])
        start = lblk * s["bs"]
        data[start:start + len(chunk)] = chunk[: max(0, size - start)]
    return bytes(data[:size])


def ext4_files(path: os.PathLike, wanted: str) -> bytes:
    """The bytes of the file at WANTED (a path inside the image)."""
    with open(path, "rb") as f:
        s = _ext4(f)
        ino = 2
        for part in [p for p in wanted.split("/") if p]:
            d = _read(f, s, ino)
            pos, found = 0, None
            while pos + 8 <= len(d):
                child, rec, nlen = struct.unpack_from("<IHB", d, pos)
                if rec == 0:
                    break
                if child and d[pos + 8: pos + 8 + nlen].decode(errors="replace") == part:
                    found = child
                    break
                pos += rec
            if not found:
                raise WaydroidError(f"{path}: no {wanted}")
            ino = found
        return _read(f, s, ino)


def build_props(img: os.PathLike, kind: str) -> Dict[str, str]:
    text = ext4_files(img, "system/build.prop" if kind == "system" else "build.prop").decode("utf-8", "replace")
    return dict(line.split("=", 1) for line in text.splitlines() if "=" in line and not line.startswith("#"))


# ---- fetch, validate, init -------------------------------------------------------------

def fetch_images(merged: Dict[str, Any], cache: os.PathLike, opener: Optional[Callable] = None,
                 pins: Optional[Dict[str, Dict[str, Any]]] = None, dest: Optional[Path] = None) -> Path:
    """Both zips (each checked against its pinned sha256) unpacked into images_dir/<system>_<vendor>."""
    pins = pins or images(merged)
    dest = dest or image_dir(merged)
    if (dest / MARK).is_file() and json.loads((dest / MARK).read_text()) == {k: pins[k]["sha256"] for k in KINDS}:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    free_mb = shutil.disk_usage(dest.parent).free // (1 << 20)
    if free_mb < int(W.get(merged, "android.waydroid.min_free_mb") or 0):
        raise WaydroidError(f"{dest.parent}: {free_mb} MB free, [android.waydroid].min_free_mb wants more")
    tmp = dest.with_name(dest.name + ".part")
    shutil.rmtree(tmp, ignore_errors=True)
    tmp.mkdir()
    try:
        for kind in KINDS:
            p = pins[kind]
            z = W.fetch(p["url"], p["sha256"], Path(cache) / "waydroid" / p["file"], merged, opener)
            with zipfile.ZipFile(z) as zf:
                names = [n for n in zf.namelist() if not n.endswith("/")]
                if names != [p["image"]]:
                    raise WaydroidError(f"{p['file']}: holds {names}, not just {p['image']}")
                zf.extract(p["image"], tmp)
        (tmp / MARK).write_text(json.dumps({k: pins[k]["sha256"] for k in KINDS}) + "\n")
        problems = validate(merged, tmp, pins)
        if problems:
            raise WaydroidError("; ".join(problems))
        if dest.exists():
            shutil.rmtree(dest)
        os.rename(tmp, dest)
    except BaseException:
        shutil.rmtree(tmp, ignore_errors=True)
        raise
    return dest


def validate(merged: Dict[str, Any], folder: os.PathLike, pins: Optional[Dict[str, Dict[str, Any]]] = None) -> List[str]:
    """What is wrong with the images in FOLDER, compared with the pins ([] = they are the pinned build)."""
    pins = pins or images(merged)
    problems = []
    for kind in KINDS:
        p = pins[kind]
        img = Path(folder) / p["image"]
        if not img.is_file():
            problems.append(f"{kind}: no {p['image']}")
            continue
        try:
            props = build_props(img, kind)
        except (WaydroidError, OSError, struct.error) as e:
            problems.append(f"{kind}: {e}")
            continue
        date = re.search(r"-(\d{8})$", p["version"])
        fp = props.get("ro.build.fingerprint") or props.get(f"ro.{kind}.build.fingerprint") or ""
        flavour = props.get("ro.build.flavor") or props.get("ro.lineage.version") or ""
        if kind == "system":
            if props.get("ro.build.version.release") != str(p.get("android", props.get("ro.build.version.release"))):
                problems.append(f"system: Android {props.get('ro.build.version.release')}, the pin says {p.get('android')}")
            ver = props.get("ro.lineage.version", "")
            if date and date.group(1) not in ver:
                problems.append(f"system: build {ver}, the pin is {p['version']}")
            gapps = any(k.startswith("ro.opa.") or k == "ro.com.google.gmsversion" for k in props)
            if gapps != (p["romtype"] == "GAPPS"):
                problems.append(f"system: {'has' if gapps else 'has no'} Google apps, the pin is {p['romtype']}")
        elif not (fp or flavour or props.get("ro.vendor.build.fingerprint")):
            problems.append("vendor: build.prop names no build")
    return problems


def init_argv(merged: Dict[str, Any]) -> List[str]:
    return ["waydroid", "init", "-f", "-i", str(image_dir(merged))]


# ---- the updater -----------------------------------------------------------------------

def latest(merged: Dict[str, Any], kind: str, opener: Optional[Callable] = None) -> Dict[str, Any]:
    """The newest build of the pinned channel and romtype, from Waydroid's OTA list (its id is the sha256)."""
    p = images(merged)[kind]
    url = f"{str(W.req(merged, 'android.waydroid.ota')).rstrip('/')}/{p['channel']}/{p['romtype']}.json"
    resp = json.loads(W.read_url(url, merged, opener)).get("response") or []
    if not resp:
        raise WaydroidError(f"{url}: no builds")
    new = max(resp, key=lambda r: int(r["datetime"]))
    m = re.match(r"(.+)-[A-Z_0-9]+-waydroid_", new["filename"])
    return {"version": m.group(1) if m else new["filename"], "file": new["filename"], "url": new["url"],
            "sha256": str(new["id"]).lower(), "size": int(new["size"])}


def update(merged: Dict[str, Any], cache: os.PathLike, opener: Optional[Callable] = None,
           dry_run: bool = False) -> List[Dict[str, str]]:
    """Both pins to the channel's newest build when the new pair fetches and validates; else nothing moves."""
    pins = images(merged)
    news = {k: latest(merged, k, opener) for k in KINDS}
    if all(news[k]["version"] == pins[k]["version"] and news[k]["sha256"] == pins[k]["sha256"] for k in KINDS):
        return [{"name": k, "state": "current", "version": pins[k]["version"]} for k in KINDS]
    if dry_run:
        return [{"name": k, "state": "newer", "version": news[k]["version"], "pinned": pins[k]["version"]} for k in KINDS]
    trial = {k: dict(pins[k], **news[k]) for k in KINDS}
    dest = Path(W.req(merged, "android.waydroid.images_dir")) / f"{trial['system']['version']}_{trial['vendor']['version']}"
    try:
        fetch_images(merged, cache, opener, trial, dest)
    except (WaydroidError, W.WincompatError, OSError, zipfile.BadZipFile) as e:
        return [{"name": k, "state": "kept", "version": pins[k]["version"], "tried": news[k]["version"], "detail": str(e)} for k in KINDS]
    W.write_pins(W.req(merged, "android.waydroid.pins_file"), "android.waydroid", news)
    return [{"name": k, "state": "moved", "version": news[k]["version"], "pinned": pins[k]["version"]} for k in KINDS]


# ---- a person's folders in Android's storage -------------------------------------------

def user_dirs(home: os.PathLike) -> Dict[str, Path]:
    """XDG user folders of a home (user-dirs.dirs), NAME -> path."""
    out = {}
    f = Path(home) / ".config" / "user-dirs.dirs"
    if f.is_file():
        for line in f.read_text().splitlines():
            m = re.match(r'XDG_([A-Z]+)_DIR="(.*)"', line.strip())
            if m:
                out[m.group(1)] = Path(m.group(2).replace("$HOME", str(home)))
    return out


def share_plan(merged: Dict[str, Any], home: os.PathLike) -> List[Tuple[Path, Path]]:
    """(the person's folder, its place in Android's storage) for each of share_folders that exists."""
    names = W.get(merged, "android.waydroid.android_folders") or {}
    data = Path(home) / W.req(merged, "android.waydroid.data_dir")
    dirs = user_dirs(home)
    plan = []
    for key in W.get(merged, "android.waydroid.share_folders") or []:
        src = dirs.get(key)
        if src and src.is_dir() and src != Path(home) and key in names:
            plan.append((src, data / names[key]))
    return plan
