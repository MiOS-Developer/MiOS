# AI-hint: Windows programs on MiOS Linux ([wincompat] in mios.toml): pinned Proton runtimes (umu-proton, GE-Proton) and Steam Linux Runtimes, each checked against its publisher's sha256; Fedora's Wine; the toolkit of [field.toolkit] (MediCat's tools and PortableApps.com, platform = "windows") in a per-person prefix with launcher entries; the updater that moves a pin only after its check passed. Used by /usr/libexec/mios/mios-wincompat and the MiOS-Xbox payload (stage_toolkit).
# AI-related: usr/libexec/mios/mios-wincompat, usr/share/mios/mios.toml [wincompat] [field.toolkit], usr/libexec/mios/win/xbox/answer.py, tests/test-wincompat.py, installation/field-image.sh
# AI-functions: settings, runtimes, toolkit_tools, fetch, install_proton, install_runtimes, ensure_umu_runtime, stage_tool, stage_toolkit, install_toolkit, launch, desktop_entry, write_entries, candidate, update, write_pins
"""Windows programs on MiOS Linux, from the [wincompat] tree of the SSOT.

Every download names a pinned version, URL and sha256 in mios.toml; nothing is fetched
unpinned. The updater reads upstream's newest release, installs it beside the pinned one,
runs a check and only then writes the new pin (host tier, [wincompat].pins_file)."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import urllib.request
import zipfile
from pathlib import Path
from typing import Any, Callable, Dict, Iterable, List, Optional, Tuple

MARK = ".mios-runtime.json"          # what a runtime folder holds: name, version, sha256
KIT_MARK = ".mios-toolkit.json"      # what a toolkit drive holds: {tool: version}
UMU_MARK = ".mios-version"           # the Steam Linux Runtime version in a person's umu folder


class WincompatError(Exception):
    pass


# ---- the SSOT --------------------------------------------------------------------------

def get(d: Any, dotted: str, default: Any = None) -> Any:
    for part in dotted.split("."):
        if not isinstance(d, dict) or part not in d:
            return default
        d = d[part]
    return d


def req(d: Any, dotted: str) -> Any:
    v = get(d, dotted)
    if v is None or v == "":
        raise WincompatError(f"mios.toml has no [{dotted.rsplit('.', 1)[0]}].{dotted.rsplit('.', 1)[-1]}")
    return v


def settings(merged: Dict[str, Any]) -> Dict[str, Any]:
    cfg = get(merged, "wincompat")
    if not isinstance(cfg, dict):
        raise WincompatError("mios.toml has no [wincompat]")
    for k in ("runtimes_dir", "image_runtimes_dir", "cache_dir", "pins_file", "home_dir", "umu_dir", "umu_run",
              "default_runtime"):
        req(merged, f"wincompat.{k}")
    return cfg


def runtimes(merged: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    rts = get(merged, "wincompat.runtimes") or {}
    for name, spec in rts.items():
        for k in ("kind", "version", "url", "sha256"):
            req(merged, f"wincompat.runtimes.{name}.{k}")
        if spec["kind"] not in ("proton", "steamrt"):
            raise WincompatError(f"[wincompat.runtimes.{name}].kind = {spec['kind']}: not proton or steamrt")
        if spec["kind"] == "steamrt":
            for k in ("appid", "variant"):
                req(merged, f"wincompat.runtimes.{name}.{k}")
    return rts


def toolkit_tools(merged: Dict[str, Any]) -> List[Tuple[str, Dict[str, Any]]]:
    """The [field.toolkit.tools.*] of the platform [wincompat.toolkit] takes, in SSOT order."""
    src = req(merged, "wincompat.toolkit.source")
    plat = req(merged, "wincompat.toolkit.platform")
    tools = get(merged, f"{src}.tools") or {}
    return [(n, t) for n, t in tools.items() if isinstance(t, dict) and t.get("platform") == plat]


def runtime_of(merged: Dict[str, Any], spec: Dict[str, Any]) -> str:
    return str(spec.get("linux_runtime") or req(merged, "wincompat.default_runtime"))


# ---- downloads -------------------------------------------------------------------------

def sha_file(path: os.PathLike, algo: str = "sha256") -> str:
    h = hashlib.new(algo)
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def _open(url: str, merged: Optional[Dict[str, Any]] = None, opener: Optional[Callable] = None):
    if opener is not None:
        return opener(url)
    agent = str(get(merged or {}, "wincompat.user_agent") or "MiOS-wincompat")
    timeout = int(get(merged or {}, "wincompat.download_timeout_s") or 600)
    return urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": agent}), timeout=timeout)


def fetch(url: str, sha256: str, dest: os.PathLike, merged: Optional[Dict[str, Any]] = None,
          opener: Optional[Callable] = None) -> Path:
    """dest, downloaded once; a file with another sha256 is never kept."""
    dest = Path(dest)
    want = str(sha256).lower()
    if not re.fullmatch(r"[0-9a-f]{64}", want):
        raise WincompatError(f"{url}: no sha256 pinned")
    if dest.is_file() and sha_file(dest) == want:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_name(dest.name + ".part")
    h = hashlib.sha256()
    with _open(url, merged, opener) as r, open(part, "wb") as out:
        for block in iter(lambda: r.read(1 << 20), b""):
            h.update(block)
            out.write(block)
    if h.hexdigest() != want:
        part.unlink(missing_ok=True)
        raise WincompatError(f"wrong checksum: {url} is {h.hexdigest()}, the pin says {want}")
    os.replace(part, dest)
    return dest


def check_sums(archive: os.PathLike, sums_text: str) -> None:
    """The publisher's own sum file ('<digest>  <name>'): sha512 or sha256 by the digest's length."""
    name = Path(archive).name
    for line in sums_text.splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].lstrip("*").split("/")[-1] == name:
            algo = {128: "sha512", 64: "sha256"}.get(len(parts[0]))
            if algo and sha_file(archive, algo) == parts[0].lower():
                return
            raise WincompatError(f"{name}: does not match the publisher's sum file")
    raise WincompatError(f"{name}: not in the publisher's sum file")


def read_url(url: str, merged: Optional[Dict[str, Any]] = None, opener: Optional[Callable] = None) -> str:
    with _open(url, merged, opener) as r:
        return r.read().decode("utf-8", "replace")


def cache_file(cache: os.PathLike, group: str, url: str) -> Path:
    name = url.rstrip("/")
    if name.endswith("/download"):        # SourceForge: .../<file>/download
        name = name[: -len("/download")]
    return Path(cache) / group / name.rsplit("/", 1)[-1]


# ---- runtimes ---------------------------------------------------------------------------

def runtime_path(merged: Dict[str, Any], name: str, version: Optional[str] = None) -> Optional[Path]:
    """The installed folder of runtime NAME at its pinned VERSION: the machine's first, then the image's."""
    spec = runtimes(merged)[name]
    version = version or spec["version"]
    for root in (req(merged, "wincompat.runtimes_dir"), req(merged, "wincompat.image_runtimes_dir")):
        p = Path(root) / name / version
        if (p / MARK).is_file():
            return p
    return None


def _extract(archive: Path, into: Path, strip: int = 0) -> None:
    into.mkdir(parents=True, exist_ok=True)
    cmd = ["tar", "-xf", str(archive), "-C", str(into), "--no-same-owner", "--no-same-permissions"]
    if strip:
        cmd.append(f"--strip-components={strip}")
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        raise WincompatError(f"cannot unpack {archive}: {r.stderr.strip()[-400:]}")


def install_proton(merged: Dict[str, Any], name: str, spec: Dict[str, Any], dest_root: os.PathLike,
                   cache: os.PathLike, opener: Optional[Callable] = None) -> Path:
    """dest_root/NAME/VERSION from the pinned archive (its one top folder dropped), read-only for everybody."""
    dest = Path(dest_root) / name / spec["version"]
    if (dest / MARK).is_file() and json.loads((dest / MARK).read_text()).get("sha256") == spec["sha256"]:
        return dest
    archive = fetch(spec["url"], spec["sha256"], cache_file(cache, "runtimes", spec["url"]), merged, opener)
    if spec.get("sums_url"):
        check_sums(archive, read_url(spec["sums_url"], merged, opener))
    tmp = Path(tempfile.mkdtemp(prefix=f".{name}-", dir=dest.parent if dest.parent.exists() else _mk(dest.parent)))
    try:
        _extract(archive, tmp, strip=1)
        for f in ("proton", "toolmanifest.vdf"):
            if not (tmp / f).is_file():
                raise WincompatError(f"{spec['url']}: no {f} at the top of the Proton folder")
        (tmp / MARK).write_text(json.dumps({"name": name, "version": spec["version"], "sha256": spec["sha256"]}) + "\n")
        for d, _, files in os.walk(tmp):
            os.chmod(d, 0o755)
        if dest.exists():
            shutil.rmtree(dest)
        os.rename(tmp, dest)
    except BaseException:
        shutil.rmtree(tmp, ignore_errors=True)
        raise
    return dest


def _mk(p: Path) -> Path:
    p.mkdir(parents=True, exist_ok=True)
    return p


def required_appids(proton_dir: os.PathLike) -> List[str]:
    """The Steam Linux Runtime a Proton asks for (toolmanifest.vdf require_tool_appid)."""
    text = (Path(proton_dir) / "toolmanifest.vdf").read_text(errors="replace")
    return re.findall(r'"require_tool_appid"\s+"(\d+)"', text)


def steamrt_for(merged: Dict[str, Any], appid: str) -> str:
    for name, spec in runtimes(merged).items():
        if spec["kind"] == "steamrt" and str(spec["appid"]) == str(appid):
            return name
    raise WincompatError(f"no [wincompat.runtimes.*] with appid = {appid} (a pinned Proton needs it)")


def install_runtimes(merged: Dict[str, Any], dest_root: os.PathLike, cache: os.PathLike,
                     names: Optional[Iterable[str]] = None, bake_only: bool = False,
                     opener: Optional[Callable] = None) -> List[Dict[str, str]]:
    """Every pinned Proton (or NAMES) into dest_root, and the Steam Linux Runtimes they need into the cache."""
    rows, need = [], set()
    rts = runtimes(merged)
    for name, spec in rts.items():
        if spec["kind"] != "proton" or (names and name not in names) or (bake_only and not spec.get("bake")):
            continue
        p = install_proton(merged, name, spec, dest_root, cache, opener)
        need.update(steamrt_for(merged, a) for a in required_appids(p))
        rows.append({"name": name, "version": spec["version"], "path": str(p)})
    for name in sorted(need | {n for n in (names or []) if rts.get(n, {}).get("kind") == "steamrt"}):
        spec = rts[name]
        f = fetch(spec["url"], spec["sha256"], cache_file(cache, "runtimes", spec["url"]), merged, opener)
        rows.append({"name": name, "version": spec["version"], "path": str(f)})
    return rows


def ensure_umu_runtime(merged: Dict[str, Any], name: str, home: os.PathLike, caches: List[os.PathLike],
                       opener: Optional[Callable] = None) -> Path:
    """The person's own copy of Steam Linux Runtime NAME where umu looks for it (umu_dir/<variant>), from the
    checked archive. umu itself never downloads it: the launch sets UMU_RUNTIME_UPDATE=0."""
    spec = runtimes(merged)[name]
    umu = Path(home) / req(merged, "wincompat.umu_dir")
    local = umu / spec["variant"]
    if (local / UMU_MARK).is_file() and (local / UMU_MARK).read_text().strip() == spec["version"]:
        return local
    archive = _cached(merged, spec, "runtimes", caches, opener)
    umu.mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(prefix=f".{name}-", dir=umu))
    try:
        _extract(archive, tmp)
        tops = [p for p in tmp.iterdir() if p.is_dir()]
        if len(tops) != 1 or not (tops[0] / "_v2-entry-point").exists():
            raise WincompatError(f"{spec['url']}: not a Steam Linux Runtime (no _v2-entry-point)")
        top = tops[0]
        (top / UMU_MARK).write_text(spec["version"] + "\n")
        if not (top / "umu").exists():
            (top / "umu").symlink_to("_v2-entry-point")
        old = None
        if local.exists() or local.is_symlink():
            old = umu / f".{spec['variant']}-old"
            shutil.rmtree(old, ignore_errors=True)
            os.rename(local, old)
        os.rename(top, local)
        if old:
            shutil.rmtree(old, ignore_errors=True)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return local


def _cached(merged: Dict[str, Any], spec: Dict[str, Any], group: str, caches: List[os.PathLike],
            opener: Optional[Callable] = None) -> Path:
    """The checked archive from the first cache that has it; else downloaded into the last (the person's own)."""
    for c in caches:
        p = cache_file(c, group, spec["url"])
        if p.is_file() and sha_file(p) == str(spec["sha256"]).lower():
            return p
    return fetch(spec["url"], spec["sha256"], cache_file(caches[-1], group, spec["url"]), merged, opener)


# ---- the toolkit ------------------------------------------------------------------------

def _version_of_appinfo(path: Path) -> str:
    for line in path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
        if line.strip().startswith("DisplayVersion="):
            return line.split("=", 1)[1].strip()
    return ""


def _safe_member(name: str) -> bool:
    parts = name.replace("\\", "/").split("/")
    return not (name.startswith(("/", "\\")) or ":" in name or ".." in parts)


def stage_tool(name: str, spec: Dict[str, Any], archive: os.PathLike, stage: os.PathLike,
               seven_zip: str = "7z") -> Path:
    """One tool unpacked as on the field drive (installation/field-image.sh stage_tool, same keys):
    stage/<path>. A PortableApps.com package is unpacked, never run."""
    stage = Path(stage)
    kind = spec.get("unpack")
    dest = stage / spec["path"] if spec["path"] != "." else stage
    with tempfile.TemporaryDirectory(prefix=f".{name}-", dir=_mk(stage)) as raw:
        raw = Path(raw)
        if kind == "nsis":
            r = subprocess.run([seven_zip, "x", "-tNsis", "-y", "-bso0", "-bsp0", f"-o{raw}", str(archive)],
                               capture_output=True, text=True)
            if r.returncode != 0:
                raise WincompatError(f"{name}: cannot unpack {archive}: {r.stderr.strip()[-300:]}")
            for p in raw.glob("$*"):
                shutil.rmtree(p, ignore_errors=True) if p.is_dir() else p.unlink()
            (raw / "[NSIS].nsi").unlink(missing_ok=True)
            info = raw / spec.get("appinfo", "App/AppInfo/appinfo.ini")
            if not info.is_file():
                raise WincompatError(f"{name}: {archive} is not a PortableApps.com package (no {info.relative_to(raw)})")
            got = _version_of_appinfo(info)
            if got != spec["version"]:
                raise WincompatError(f"{name}: {archive} holds version {got}, [field.toolkit.tools.{name}].version is {spec['version']}")
            src = raw
        elif kind == "zip":
            with zipfile.ZipFile(archive) as z:
                for m in z.infolist():
                    if not _safe_member(m.filename):
                        raise WincompatError(f"{name}: unsafe member {m.filename!r} in {archive}")
                z.extractall(raw)
            src = raw / spec.get("zip_root", "")
            if not src.is_dir():
                raise WincompatError(f"{name}: {archive} has no folder {spec.get('zip_root')}")
            for pat in str(spec.get("exclude", "")).split():
                for p in list(src.glob(pat)):
                    shutil.rmtree(p, ignore_errors=True) if p.is_dir() else p.unlink(missing_ok=True)
            if not (src / spec["check"]).is_file():
                raise WincompatError(f"{name}: {spec['check']} is not in {archive}")
        else:
            raise WincompatError(f"[field.toolkit.tools.{name}].unpack = {kind}: not nsis or zip")
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copytree(src, dest, dirs_exist_ok=True)
    return dest


def stage_toolkit(merged: Dict[str, Any], stage: os.PathLike, caches: List[os.PathLike],
                  opener: Optional[Callable] = None, seven_zip: str = "7z",
                  only: Optional[Iterable[str]] = None) -> Dict[str, str]:
    """Every tool of the platform (or ONLY these) into stage, as on the drive; {tool: version}."""
    done = {}
    for name, spec in toolkit_tools(merged):
        if only is not None and name not in only:
            continue
        archive = _cached(merged, spec, "toolkit", caches, opener)
        stage_tool(name, spec, archive, stage, seven_zip)
        done[name] = spec["version"]
    return done


def kit_paths(merged: Dict[str, Any], home: os.PathLike) -> Dict[str, Path]:
    base = Path(home) / req(merged, "wincompat.home_dir") / req(merged, "wincompat.toolkit.dir")
    return {"base": base, "drive": base / "drive"}


def install_toolkit(merged: Dict[str, Any], home: os.PathLike, caches: List[os.PathLike],
                    opener: Optional[Callable] = None, seven_zip: str = "7z") -> Dict[str, Any]:
    """The person's toolkit drive: each tool whose pinned version it does not hold yet is unpacked over it,
    so the settings PortableApps.com programs keep in their Data folders stay."""
    drive = kit_paths(merged, home)["drive"]
    drive.mkdir(parents=True, exist_ok=True)
    mark = drive / KIT_MARK
    have = json.loads(mark.read_text()) if mark.is_file() else {}
    want = {n: s["version"] for n, s in toolkit_tools(merged)}
    todo = [n for n, v in want.items() if have.get(n) != v]
    if todo:
        with tempfile.TemporaryDirectory(prefix=".stage-", dir=drive.parent) as st:
            done = stage_toolkit(merged, st, caches, opener, seven_zip, only=todo)
            shutil.copytree(st, drive, dirs_exist_ok=True)
        have.update(done)
    for gone in set(have) - set(want):
        have.pop(gone)                # a tool the SSOT dropped: its entry goes; its files stay with the person's data
    mark.write_text(json.dumps(have, indent=1, sort_keys=True) + "\n")
    return {"drive": str(drive), "updated": todo, "tools": have}


# ---- prefixes and starting a program --------------------------------------------------

def prefix_dir(merged: Dict[str, Any], home: os.PathLike, runtime: str) -> Path:
    return kit_paths(merged, home)["base"] / runtime


def win_path(path: os.PathLike, drive_letter: str, drive_dir: os.PathLike) -> str:
    """A Linux path as the Windows program sees it: on the toolkit's own drive, else on Z: (Wine's /)."""
    p = os.path.abspath(path)
    d = os.path.abspath(drive_dir)
    if p == d or p.startswith(d + os.sep):
        return f"{drive_letter.upper()}:\\" + os.path.relpath(p, d).replace("/", "\\").lstrip(".")
    return "Z:" + p.replace("/", "\\")


def _dosdevices(prefix: Path) -> Optional[Path]:
    for p in (prefix / "dosdevices", prefix / "pfx" / "dosdevices"):
        if p.is_dir():
            return p
    return None


def map_drive(merged: Dict[str, Any], home: os.PathLike, prefix: Path) -> bool:
    """drive_letter: -> the toolkit drive, in a prefix that exists. False while the prefix is not made yet."""
    dd = _dosdevices(prefix)
    if dd is None:
        return False
    link = dd / f"{req(merged, 'wincompat.toolkit.drive_letter').lower()}:"
    target = kit_paths(merged, home)["drive"]
    if link.is_symlink() and os.readlink(link) == str(target):
        return True
    if link.is_symlink() or link.exists():
        link.unlink()
    link.symlink_to(target)
    return True


def launch(merged: Dict[str, Any], home: os.PathLike, runtime: str, program: List[str],
           environ: Optional[Dict[str, str]] = None) -> Tuple[List[str], Dict[str, str]]:
    """argv and environment that run PROGRAM (a Windows program and its arguments) in RUNTIME's prefix."""
    env = dict(environ if environ is not None else os.environ)
    prefix = prefix_dir(merged, home, runtime)
    env["WINEPREFIX"] = str(prefix)
    env["WINEDEBUG"] = str(get(merged, "wincompat.wine.debug") or "-all")
    env["WINEDLLOVERRIDES"] = str(get(merged, "wincompat.wine.dll_overrides") or "")
    if runtime == "wine":
        return [req(merged, "wincompat.wine.binary"), *program], env
    rts = runtimes(merged)
    if runtime not in rts or rts[runtime]["kind"] != "proton":
        raise WincompatError(f"runtime {runtime}: neither wine nor a [wincompat.runtimes.*] Proton")
    path = runtime_path(merged, runtime)
    if path is None:
        raise WincompatError(f"{runtime} {rts[runtime]['version']} is not installed (mios-wincompat runtimes install, as root)")
    env.update({"PROTONPATH": str(path), "GAMEID": str(req(merged, "wincompat.umu_game_id")), "STORE": "none", "UMU_RUNTIME_UPDATE": "0"})
    return [req(merged, "wincompat.umu_run"), *program], env


# ---- launcher entries -------------------------------------------------------------------

def _desk(v: Any) -> str:
    return str(v).replace("\\", "\\\\").replace("\n", " ").strip()


def icon_for(merged: Dict[str, Any], name: str, spec: Dict[str, Any], drive: os.PathLike) -> Optional[Path]:
    """The PortableApps.com icon of a tool (App/AppInfo/appicon_<size>.png), largest of icon_sizes first."""
    base = Path(drive) / (spec["path"] if spec["path"] != "." else "")
    info_dir = (base / spec.get("appinfo", "App/AppInfo/appinfo.ini")).parent
    for size in get(merged, "wincompat.toolkit.icon_sizes") or []:
        p = info_dir / f"appicon_{size}.png"
        if p.is_file():
            return p
    return None


def desktop_entry(merged: Dict[str, Any], name: str, spec: Dict[str, Any], icon: str, command: str) -> str:
    cats = get(merged, "wincompat.toolkit.categories") or {}
    kit = req(merged, "wincompat.toolkit.source")
    group = get(merged, f"{kit}.categories.{spec.get('category')}") or ""
    status = spec.get("linux", "")
    comment = spec.get("menu", spec["name"])
    if status in ("limited", "no") and spec.get("linux_instead"):
        comment += f" (on MiOS Linux: {spec['linux_note']}; instead: {spec['linux_instead']})"
    lines = [
        "[Desktop Entry]",
        "Type=Application",
        f"Name={_desk(spec['name'])}",
        f"GenericName={_desk(group)}" if group else None,
        f"Comment={_desk(comment)}",
        f"Exec={command} {name} %F",
        f"Icon={icon}",
        f"Categories={cats.get(spec.get('category'), 'Utility;')}",
        f"Keywords={_desk(spec['name'])};windows;toolkit;medicat;portableapps;",
        "Terminal=true" if spec.get("terminal") else "Terminal=false",
        f"MimeType={spec['mime_types']}" if spec.get("mime_types") else None,
        f"StartupWMClass={spec['window_class']}" if spec.get("window_class") else None,
        f"X-MiOS-Toolkit={name}",
        f"X-MiOS-Linux={status}",
        f"X-MiOS-Runtime={runtime_of(merged, spec)}",
    ]
    return "\n".join(x for x in lines if x is not None) + "\n"


def write_entries(merged: Dict[str, Any], home: os.PathLike,
                  command: str = "/usr/libexec/mios/mios-wincompat run") -> List[Path]:
    """One launcher entry per toolkit program, with its own icon; entries of tools the SSOT dropped go."""
    home = Path(home)
    apps = home / req(merged, "wincompat.toolkit.entries_dir")
    icons = home / req(merged, "wincompat.toolkit.icons_dir")
    prefix = req(merged, "wincompat.toolkit.entry_prefix")
    drive = kit_paths(merged, home)["drive"]
    apps.mkdir(parents=True, exist_ok=True)
    written = []
    for name, spec in toolkit_tools(merged):
        icon = str(get(merged, "wincompat.toolkit.fallback_icon") or "wine")
        src = icon_for(merged, name, spec, drive)
        if src is not None:
            icons.mkdir(parents=True, exist_ok=True)
            dst = icons / f"{prefix}{name}.png"
            shutil.copyfile(src, dst)
            icon = str(dst)
        path = apps / f"{prefix}{name}.desktop"
        text = desktop_entry(merged, name, spec, icon, command)
        if not path.is_file() or path.read_text() != text:
            tmp = path.with_suffix(".tmp")
            tmp.write_text(text)
            os.replace(tmp, path)
        written.append(path)
    keep = {p.name for p in written}
    for old in apps.glob(f"{prefix}*.desktop"):
        if old.name not in keep:
            old.unlink()
            (icons / (old.name[: -len(".desktop")] + ".png")).unlink(missing_ok=True)
    return written


# ---- the updater ------------------------------------------------------------------------

def _json(url: str, merged: Dict[str, Any], opener: Optional[Callable]) -> Any:
    return json.loads(read_url(url, merged, opener))


def latest_github(merged: Dict[str, Any], repo: str, asset: str, sums: str = "",
                  opener: Optional[Callable] = None) -> Optional[Dict[str, str]]:
    """Upstream's newest release (no drafts, no pre-releases) and the asset the pattern names, with the sha256
    GitHub records for it."""
    api = str(get(merged, "wincompat.updater.github_api") or "https://api.github.com").rstrip("/")
    for rel in _json(f"{api}/repos/{repo}/releases?per_page=10", merged, opener):
        if rel.get("draft") or rel.get("prerelease"):
            continue
        found = {"version": rel["tag_name"]}
        for a in rel.get("assets") or []:
            if re.search(asset, a["name"]):
                digest = str(a.get("digest") or "")
                if not digest.startswith("sha256:"):
                    raise WincompatError(f"{repo} {rel['tag_name']}: GitHub records no sha256 for {a['name']}")
                found.update(url=a["browser_download_url"], sha256=digest.split(":", 1)[1])
            elif sums and re.search(sums, a["name"]):
                found["sums_url"] = a["browser_download_url"]
        if "url" not in found:
            raise WincompatError(f"{repo} {rel['tag_name']}: no asset matches {asset}")
        return found
    return None


def latest_steamrt(merged: Dict[str, Any], base: str, track: str, file: str,
                   opener: Optional[Callable] = None) -> Dict[str, str]:
    base = base.rstrip("/")
    version = read_url(f"{base}/{track}.txt", merged, opener).strip()
    if not re.fullmatch(r"[0-9][0-9.]*", version):
        raise WincompatError(f"{base}/{track}.txt: {version!r} is not a version")
    for line in read_url(f"{base}/{version}/SHA256SUMS", merged, opener).splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].lstrip("*") == file:
            return {"version": version, "url": f"{base}/{version}/{file}", "sha256": parts[0].lower()}
    raise WincompatError(f"{base}/{version}/SHA256SUMS names no {file}")


def candidate(merged: Dict[str, Any], name: str, spec: Dict[str, Any],
              opener: Optional[Callable] = None) -> Optional[Dict[str, str]]:
    """Upstream's newest release of runtime NAME when it is not the pinned one; else None."""
    lt = spec.get("latest") or {}
    if lt.get("github"):
        new = latest_github(merged, lt["github"], lt["asset"], lt.get("sums", ""), opener)
    elif lt.get("steamrt"):
        new = latest_steamrt(merged, lt["steamrt"], lt["track"], lt["file"], opener)
    else:
        return None
    if not new or new["version"] == spec["version"]:
        return None
    return new


def write_pins(pins_file: os.PathLike, section: str, moved: Dict[str, Dict[str, str]]) -> None:
    """The moved pins into the host tier fragment: [<section>.<name>] version, url, sha256 (and sums_url)."""
    pins_file = Path(pins_file)
    data: Dict[str, Any] = {}
    if pins_file.is_file():
        with open(pins_file, "rb") as f:
            data = tomllib.load(f)
    node = data
    for part in section.split("."):
        node = node.setdefault(part, {})
    for name, new in moved.items():
        node.setdefault(name, {}).update({k: v for k, v in new.items() if k in ("version", "url", "sha256", "sums_url", "file", "size")})
    out = ["# Written by MiOS's updaters (mios-wincompat update, mios-waydroid update): pins they moved after",
           "# their checks passed. Remove a table to go back to the image's pin."]

    def emit(prefix: str, node: Dict[str, Any]) -> None:
        scalars = {k: v for k, v in node.items() if not isinstance(v, dict)}
        if scalars:
            out.append(f"\n[{prefix}]")
            for k, v in scalars.items():
                out.append(f"{k} = {json.dumps(v) if not isinstance(v, (int, float)) or isinstance(v, bool) else v}")
        for k, v in node.items():
            if isinstance(v, dict):
                emit(f"{prefix}.{k}" if prefix else k, v)

    for k, v in data.items():
        emit(k, v)
    pins_file.parent.mkdir(parents=True, exist_ok=True)
    tmp = pins_file.with_name(pins_file.name + ".tmp")
    tmp.write_text("\n".join(out) + "\n")
    os.chmod(tmp, 0o644)
    os.replace(tmp, pins_file)


Check = Callable[[str, Dict[str, Any], Path], Tuple[bool, str]]


def update(merged: Dict[str, Any], check: Check, dest_root: os.PathLike, cache: os.PathLike,
           pins_file: os.PathLike, dry_run: bool = False, opener: Optional[Callable] = None,
           names: Optional[Iterable[str]] = None) -> List[Dict[str, str]]:
    """Each runtime: upstream's newest release is downloaded and checked; the pin moves only when CHECK
    passed. A failed one is removed again and the pin stays."""
    report, moved = [], {}
    for name, spec in runtimes(merged).items():
        if names and name not in names:
            continue
        try:
            new = candidate(merged, name, spec, opener)
        except (WincompatError, OSError, ValueError) as e:
            report.append({"name": name, "state": "error", "detail": str(e)})
            continue
        if new is None:
            report.append({"name": name, "state": "current", "version": spec["version"]})
            continue
        if dry_run:
            report.append({"name": name, "state": "newer", "version": new["version"], "pinned": spec["version"]})
            continue
        trial = dict(spec, **new)
        installed: Optional[Path] = None
        try:
            if spec["kind"] == "proton":
                installed = install_proton(merged, name, trial, dest_root, cache, opener)
            else:
                installed = fetch(trial["url"], trial["sha256"], cache_file(cache, "runtimes", trial["url"]), merged, opener)
            ok, detail = check(name, trial, installed)
        except (WincompatError, OSError, ValueError, subprocess.SubprocessError) as e:
            ok, detail = False, str(e)
        if ok:
            moved[name] = new
            report.append({"name": name, "state": "moved", "version": new["version"], "pinned": spec["version"], "detail": detail})
        else:
            if installed is not None and installed.exists():
                shutil.rmtree(installed, ignore_errors=True) if installed.is_dir() else installed.unlink()
            report.append({"name": name, "state": "kept", "version": spec["version"], "tried": new["version"], "detail": detail})
    if moved:
        write_pins(pins_file, "wincompat.runtimes", moved)
    return report


def prune(merged: Dict[str, Any], dest_root: os.PathLike, keep: int) -> List[str]:
    """Older Proton versions beyond the newest KEEP (the pinned one always stays)."""
    gone = []
    for name, spec in runtimes(merged).items():
        d = Path(dest_root) / name
        if spec["kind"] != "proton" or not d.is_dir():
            continue
        vers = sorted((p for p in d.iterdir() if (p / MARK).is_file()), key=lambda p: p.stat().st_mtime, reverse=True)
        for p in vers[keep:]:
            if p.name != spec["version"]:
                shutil.rmtree(p, ignore_errors=True)
                gone.append(str(p))
    return gone
