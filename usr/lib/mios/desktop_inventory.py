# AI-hint: Generative desktop inventory from XDG entries and source/RPM/Flatpak provenance. User-installed apps stay loose; system folders are categories, never a hardcoded app list.
# AI-related: usr/share/mios/mios.toml [desktop.dock.app_inventory]
# AI-functions: load_groups, classify, inventory
"""Classify installed desktop entries from provenance, not from a hand-kept app list."""

from __future__ import annotations

import configparser
from pathlib import Path

VENDOR = Path("/usr/share/mios/mios.toml")


def load_groups(merged):
    table = ((merged.get("desktop") or {}).get("dock") or {}).get("app_inventory") or {}
    groups = table.get("groups")
    if not isinstance(groups, list) or not groups:
        raise ValueError("desktop.dock.app_inventory.groups missing")
    out = []
    for group in groups:
        if not isinstance(group, dict) or not isinstance(group.get("id"), str):
            raise ValueError("invalid inventory group")
        if "ids" in group:
            raise ValueError("inventory groups must not hardcode individual app lists")
        cats = group.get("categories") or []
        roles = group.get("package_roles") or []
        if not isinstance(cats, list) or not isinstance(roles, list):
            raise ValueError("inventory group categories and package_roles must be lists")
        out.append({"id": group["id"], "name": str(group.get("name") or group["id"]),
                    "categories": [str(c) for c in cats], "package_roles": [str(r) for r in roles],
                    "fallback": group.get("fallback") is True})
    return out


def _desktop(path: Path):
    parser = configparser.ConfigParser(interpolation=None, strict=False, delimiters=("=",))
    parser.optionxform = str
    parser.read_string(path.read_text(encoding="utf-8"))
    return parser["Desktop Entry"]


def provenance(desktop_id, path: Path, declared_pkgs, flatpaks, source_ids):
    text = str(path)
    if desktop_id in source_ids or text.startswith("/usr/share/applications/mios-"):
        return "source"
    if "/flatpak/" in text or desktop_id.removesuffix(".desktop") in flatpaks:
        return "flatpak"
    if text.startswith("/usr/share/applications/") or text.startswith("/usr/local/share/applications/"):
        return "rpm"
    return "user"


def classify(entry, origin, groups):
    """System apps join a generative folder. User-installed apps stay loose."""
    if origin == "user":
        return None
    categories = {c for c in str(entry.get("Categories") or "").split(";") if c}
    roles = {r for r in str(entry.get("X-MiOS-Package-Role") or "").split(";") if r}
    fallback = None
    for group in groups:
        if group["fallback"]:
            fallback = group["id"]
            continue
        if categories & set(group["categories"]) or roles & set(group["package_roles"]):
            return group["id"]
    return fallback


def inventory(desktops, merged, *, declared_pkgs=None, flatpaks=None, source_ids=None, origins=None):
    """desktops: iterable of (desktop_id, Path). Returns loose user apps and generative system folders."""
    groups = load_groups(merged)
    declared_pkgs = declared_pkgs or set()
    flatpaks = set(flatpaks or [])
    source_ids = set(source_ids or [])
    origins = origins or {}
    folders = {g["id"]: [] for g in groups}
    loose = []
    for desktop_id, path in desktops:
        try:
            entry = _desktop(path)
        except (OSError, UnicodeError, configparser.Error, KeyError):
            continue
        if entry.get("Type", "Application") != "Application":
            continue
        if entry.get("Hidden", "false").lower() == "true" or entry.get("NoDisplay", "false").lower() == "true":
            continue
        origin = origins.get(desktop_id) or provenance(desktop_id, path, declared_pkgs, flatpaks, source_ids)
        folder = classify(entry, origin, groups)
        row = {"id": desktop_id, "name": entry.get("Name") or desktop_id, "origin": origin, "folder": folder}
        if folder is None:
            loose.append(row)
        else:
            folders[folder].append(row)
    return {"groups": groups, "folders": folders, "loose": loose}
