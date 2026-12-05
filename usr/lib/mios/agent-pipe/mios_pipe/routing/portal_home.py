# AI-hint: The MiOS Portal home's server side (the page itself is Bun/TS: usr/lib/mios/ts/portal -> usr/share/mios/portal/home.js). Serves the Cockpit-style shell at / when [portal.home].enabled, GET /portal/home.json (a whitelisted projection of the layered SSOT plus live probes: tailnet, [units], AI lanes, web apps, this machine's system information, file systems, interfaces, containers and login accounts, whether the other machines' Portals answer, the operator's published `miosd sessions --list` inventory), GET /portal/home/desktops (one host's [remote.sessions] targets via `miosd remote-session`, its IDE (code-server) row included, and `mios-rdp windows-sessions` for Windows hosts), the bundle, and a plain list of the services for a browser without JavaScript. Never sends a credential, identity file or probe list to the browser.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, /usr/lib/mios/ts/portal/facts.ts, /usr/share/mios/portal/home.js, src/mios-rs/miosd/src/sessions.rs (miosd sessions --publish), /usr/lib/mios/agent-pipe/test_mios_portal_home.py, /usr/share/mios/mios.toml, mios.toml [portal.home] [tailscale.serve] [units] [remote.sessions]
# AI-functions: home_config, ide_workspace_path, ide_open, ide_targets, ssot_facts, glass_tokens, boot_payload, shell_html, parse_tailnet, parse_units, parse_sessions, app_probe_targets, system_facts, parse_volumes, volumes, parse_interfaces, containers, accounts, portal_probe_targets, read_sessions, collect_probes, collect_facts, host_index, catalogue_roles, blade_markers, desktop_facts, home_enabled, plain_list, shell_response, home_page

from __future__ import annotations

import asyncio
import grp
import hashlib
import html
import json
import logging
import os
import pwd
import re
import time
from typing import Any, Awaitable, Callable, Optional

import httpx
from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse, Response

log = logging.getLogger("mios-agent-pipe")

FACTS_OBJECT = "mios.portal.home.facts"
DESKTOPS_OBJECT = "mios.portal.home.desktops"
_LIB = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
_TREE = os.path.normpath(os.path.join(_LIB, "..", "..", ".."))
BUNDLE = os.path.join(_TREE, "usr", "share", "mios", "portal", "home.js")
# Fixed safety bounds on what the server reads back, not display choices.
_MAX_SNAPSHOT, _MAX_OUT, _MAX_LIST, _MAX_TEXT = 1 << 20, 1 << 20, 64, 200
_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:@%-]{0,252}")
_ID = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")
_WINDOWS_BACKENDS = ("windows-interop", "native-windows")

Json = dict[str, Any]


def _text(value: Any, limit: int = _MAX_TEXT) -> str:
    return value[:limit] if isinstance(value, str) else ""


def _name(value: Any) -> str:
    s = _text(value, 253).rstrip(".")
    return s if _NAME.fullmatch(s) else ""


def _strs(value: Any, limit: int = _MAX_LIST) -> list[str]:
    return [v[:_MAX_TEXT] for v in value[:limit] if isinstance(v, str)] if isinstance(value, list) else []


def _table(data: Any, *path: str) -> Json:
    for part in path:
        data = data.get(part) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _str_map(value: Any) -> dict[str, str]:
    return {str(k): v[:_MAX_TEXT] for k, v in value.items() if isinstance(v, str)} if isinstance(value, dict) else {}


def home_config(merged: Json) -> Optional[Json]:
    """[portal.home] validated, or None (/ is then a plain list of the services) when a required key is missing or mistyped."""
    h = _table(merged, "portal", "home")
    ints = ("refresh_s", "cache_s", "phone_max_px", "desktops_cache_s")
    if h.get("enabled") is not True or not isinstance(h.get("title"), str) or type(h.get("hosts_show_offline")) is not bool:
        return None
    if any(type(h.get(k)) is not int or h[k] < 0 for k in ints) or h["refresh_s"] < 1:
        return None
    timeout = h.get("probe_timeout_s")
    if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not 0 < timeout <= 30:
        return None
    nav = [{"id": n["id"], "label": n["label"][:_MAX_TEXT], "group": _text(n.get("group")), "services": _strs(n.get("services")),
            "cockpit": _text(n.get("cockpit")) if re.fullmatch(r"(/[a-z][a-z-]*)+", _text(n.get("cockpit"))) else ""}
           for n in h.get("nav") or []
           if isinstance(n, dict) and isinstance(n.get("id"), str) and _ID.fullmatch(n["id"]) and isinstance(n.get("label"), str)]
    if not nav or not isinstance(h.get("lanes"), list) or not isinstance(h.get("hide_apps"), list):
        return None
    return {"title": h["title"][:_MAX_TEXT], "refresh_s": h["refresh_s"], "cache_s": h["cache_s"],
            "desktops_cache_s": h["desktops_cache_s"], "probe_timeout_s": float(timeout),
            "phone_max_px": h["phone_max_px"], "nav": nav, "lanes": _strs(h["lanes"]), "hide_apps": _strs(h["hide_apps"]),
            "labels": _str_map(h.get("labels")), "category_labels": _str_map(h.get("category_labels")),
            "app_paths": {k: v for k, v in _str_map(h.get("app_paths")).items() if v.startswith("/")},
            "hosts_show_offline": h["hosts_show_offline"], "pins": _strs(h.get("pins")),
            "served": [{"label": _text(x.get("label")), "service": x["service"]} for x in (h.get("served") or [])[:_MAX_LIST]
                       if isinstance(x, dict) and _text(x.get("label")) and isinstance(x.get("service"), str) and _ID.fullmatch(x["service"])]}


_LINK_SCHEME = re.compile(r"[a-z][a-z0-9+.-]{0,31}://[^\s<>\"'`]+")
_UNSAFE_SCHEMES = ("javascript", "data", "file", "vbscript", "blob", "http", "https")
_PLATFORMS = ("windows", "macos", "linux", "ios", "android", "other")
# The only values a native link is filled with; none is a password, key or token.
_PLACEHOLDERS = frozenset(("authority", "path", "command"))


def ide_workspace_path(merged: Json) -> str:
    """[ide].open as a path on the host: the IDE's Quadlet mounts the host's / at a directory, and the workspace lies
    under it. "" when no such mount holds it."""
    opened = _text(_table(merged, "ide").get("open"), 1024)
    volumes = _table(merged, "containers", "mios-ide", "Container").get("Volume")
    for v in volumes if isinstance(volumes, list) else []:
        parts = v.split(":") if isinstance(v, str) else []
        if len(parts) >= 2 and parts[0] == "/" and parts[1]:
            inside = parts[1].rstrip("/")
            if opened.startswith(inside + "/") and ".." not in opened.split("/"):
                return opened[len(inside):]
    return ""


def ide_open(merged: Json) -> Json:
    """[portal.home.ide_open] for the browser: the native "Open in IDE" links per platform (app link schemes only,
    never a web or script scheme, no placeholder but {authority}, {path} and {command}, so no link carries a secret) and
    the workspace path on the host."""
    t = _table(merged, "portal", "home", "ide_open")
    links = []
    for link in (t.get("links") or [])[:_MAX_LIST] if isinstance(t.get("links"), list) else []:
        if not isinstance(link, dict) or not isinstance(link.get("id"), str) or not _ID.fullmatch(link["id"]):
            continue
        template, label = _text(link.get("template"), 400), _text(link.get("label"))
        if not label or not _LINK_SCHEME.fullmatch(template) or template.split(":", 1)[0] in _UNSAFE_SCHEMES:
            continue
        if not set(re.findall(r"\{([^{}]*)\}", template)) <= _PLACEHOLDERS:
            continue
        links.append({"id": link["id"], "label": label, "template": template, "copy": link.get("copy") is True})
    known = {link["id"] for link in links}
    platforms = _table(t, "platforms")
    return {"links": links, "path": ide_workspace_path(merged),
            "platforms": {p: [i for i in _strs(platforms.get(p)) if i in known] for p in _PLATFORMS},
            "targets": ide_targets(merged, t)}


def _expanded(merged: Json, value: str) -> str:
    """value with its ${MIOS_*} references filled from the same settings; "" when one stays unresolved."""
    import mios_toml
    try:
        return mios_toml.expand_refs(merged, value)
    except mios_toml.LayerError:
        return ""


def ide_targets(merged: Json, table: Json) -> list:
    """[portal.home.ide_open].targets: where an editor's ssh-remote link opens, in order. port 0 = the ssh port of the IDE
    target's tunnel (the machine's sshd), else the [ports] value of ssh_port; path = the workspace there: [ide].open as a
    path on the host ("host") or as it is in the IDE container ("container", only while [ide.ssh].enabled)."""
    ports, opened, out = _table(merged, "ports"), _text(_table(merged, "ide").get("open"), 1024), []
    ssh_on = _table(merged, "ide", "ssh").get("enabled") is True
    for t in (table.get("targets") or [])[:_MAX_LIST] if isinstance(table.get("targets"), list) else []:
        if not isinstance(t, dict) or not isinstance(t.get("id"), str) or not _ID.fullmatch(t["id"]) or not _text(t.get("label")):
            continue
        key, where = _text(t.get("ssh_port"), 64), t.get("workspace")
        port = ports.get(key) if key else 0
        if type(port) is not int or not 0 <= port < 65536:
            continue
        if where == "host":
            path = ide_workspace_path(merged)
        elif where == "container" and ssh_on and port:
            path = _expanded(merged, opened)
            path = path if path.startswith("/") and ".." not in path.split("/") else ""
        else:
            continue
        out.append({"id": t["id"], "label": _text(t.get("label")), "port": port, "path": path})
    return out


def ssot_facts(merged: Json, home: Json) -> Json:
    """The browser's view of the SSOT: ports, categories, serve routes (no credential names, no probe
    lists), named services, [urls], [units], configured peers (no identity files) and [portal.home]."""
    ports_raw = _table(merged, "ports")
    ports = {k: v for k, v in ports_raw.items() if type(v) is int}
    cats = {name: {"members": _strs(c.get("members")), "doc": _text(c.get("doc"), 600)}
            for name, c in _table(ports_raw, "categories").items() if isinstance(c, dict)}
    serve = _table(merged, "tailscale", "serve")
    routes = {rid: {"enabled": r.get("enabled") is True, "proto": _text(r.get("proto"), 16), "path": _text(r.get("path"), 200),
                    "front_door": r.get("front_door") is True, "upstream": _text(r.get("upstream"), 64),
                    "require_auth": r.get("require_auth") is True}
              for rid, r in _table(serve, "routes").items() if isinstance(r, dict)}
    svc = _table(merged, "tailscale", "services")
    items = {label: {"enabled": s.get("enabled") is True, "routes": _strs(s.get("routes"))}
             for label, s in svc.items() if isinstance(s, dict) and _ID.fullmatch(label)}
    sessions = _table(merged, "terminal", "sessions")
    peers = [{"node": _name(p.get("node")), "label": _text(p.get("label")), "backend": _text(p.get("backend"), 32),
              "address": _name(p.get("address"))}
             for p in (sessions.get("peers") or [])[:_MAX_LIST] if isinstance(p, dict) and _name(p.get("node"))]
    remote = _table(merged, "remote", "sessions")
    public = _text(_table(merged, "portal").get("public_host"), 253)
    return {"home": {k: home[k] for k in ("title", "refresh_s", "phone_max_px", "nav", "lanes", "hide_apps", "labels",
                                          "category_labels", "app_paths", "hosts_show_offline", "pins", "served")},
            "public_host": os.environ.get("MIOS_PUBLIC_HOST", "").strip() or public,
            "ports": ports, "port_categories": cats,
            "serve": {"enabled": serve.get("enabled") is True, "routes": routes},
            "services": {"enabled": svc.get("enabled") is True, "items": items},
            "urls": _str_map(_table(merged, "urls")), "units": _str_map(_table(merged, "units")),
            "peers": peers, "host_tags": _strs(svc.get("host_tags")), "node_os": _strs(sessions.get("node_os")),
            "remote_sessions": remote.get("enabled") is True, "ide_open": ide_open(merged)}


def glass_tokens(merged: Json) -> Json:
    """The [theme.shell] design language for the page: a panel's corner, its padding, the glass fill and outline."""
    shell = _table(merged, "theme", "shell")
    n = {k: v for k, v in {"bar": shell.get("top_height_px"), "inset": shell.get("inset_px"), "fill": shell.get("fill_opacity_pct"),
                           "outline": shell.get("outline_opacity_pct"),
                           "round": _table(merged, "desktop", "hyprland", "config", "decoration").get("rounding")}.items() if type(v) is int}
    out = {k: n[k] for k in ("inset", "fill", "outline") if k in n}
    if {"bar", "inset", "round"} <= set(n):
        out["radius"] = min(n["round"], n["bar"] // 2 + n["inset"])
    return out


def boot_payload(home: Json, user: str, host: str, merged: Optional[Json] = None) -> Json:
    """What the shell renders before the first facts: title, user, host, navigation, pins, breakpoint, cadence, theme."""
    return {"title": home["title"], "user": user, "host": host, "nav": home["nav"], "pins": home["pins"],
            "phone_max_px": home["phone_max_px"], "refresh_s": home["refresh_s"],
            "mode": _text(_table(merged or {}, "theme").get("mode"), 8), "glass": glass_tokens(merged or {})}


def plain_list(services: list[Json]) -> str:
    """The services of this machine as links: all a browser without JavaScript can show."""
    items = "".join(f'<li><a href="{html.escape(s["url"], quote=True)}">{html.escape(s["name"])}</a></li>' for s in services)
    return f"<h1>Services on this machine</h1><ul>{items}</ul>" if items else "<h1>No service runs on this machine</h1>"


def shell_html(theme_css: str, theme_color: str, boot: Json, plain: str = "") -> str:
    """The page: PWA heads, the [colors] projection, #mh-boot (</script>-safe), the deferred bundle, and plain without JavaScript."""
    data = json.dumps(boot, separators=(",", ":")).replace("<", "\\u003c").replace(">", "\\u003e").replace("&", "\\u0026")
    color = f'<meta name="theme-color" content="{theme_color}">' if re.fullmatch(r"#[0-9A-Fa-f]{3,8}", theme_color or "") else ""
    title = re.sub(r"[<>&\"]", "", str(boot.get("title") or ""))
    return ('<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8">'
            '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">'
            f"<title>{title}</title>"
            '<link rel="manifest" href="/portal/manifest.webmanifest">' + color +
            '<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">'
            '<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">'
            f'<meta name="apple-mobile-web-app-title" content="{title}">'
            '<link rel="icon" href="/portal/icon.svg"><link rel="apple-touch-icon" href="/portal/icon-192.png">'
            + theme_css + '</head><body><div id="mh-root"><noscript>' + plain + '</noscript></div>'
            f'<script type="application/json" id="mh-boot">{data}</script>'
            '<script src="/portal/home.js" defer></script></body></html>')


def parse_tailnet(raw: str) -> Optional[Json]:
    """`tailscale status --json` reduced to names, MagicDNS names, OS, tags, online and the first address."""
    try:
        doc = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(doc, dict):
        return None

    def node(p: Any) -> Optional[Json]:
        if not isinstance(p, dict) or not _name(p.get("HostName")):
            return None
        ips = _strs(p.get("TailscaleIPs"), 4)
        return {"name": _name(p.get("HostName")), "dns_name": _name(p.get("DNSName")), "os": _text(p.get("OS"), 32),
                "tags": _strs(p.get("Tags"), 16), "online": p.get("Online") is True,
                "address": next((ip for ip in ips if "." in ip), ips[0] if ips else "")}

    peers = [n for n in (node(p) for p in list((doc.get("Peer") or {}).values())[:_MAX_LIST]) if n]
    suffix = _name(doc.get("MagicDNSSuffix")) or _name(_table(doc, "CurrentTailnet").get("MagicDNSSuffix"))
    return {"suffix": suffix, "self": node(doc.get("Self")), "peers": peers}


def parse_units(raw: str) -> dict[str, Json]:
    """`systemctl show` blocks -> {unit: state}. unmet: the start conditions of a unit that was skipped for them."""
    out: dict[str, Json] = {}
    for block in raw.split("\n\n"):
        kv = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
        unit = kv.get("Id", "")
        if unit:
            out[unit] = {"load": kv.get("LoadState", ""), "active": kv.get("ActiveState", ""),
                         "sub": kv.get("SubState", ""), "file": kv.get("UnitFileState", ""), "desc": _text(kv.get("Description")),
                         "result": _text(kv.get("Result"), 32), "unmet": []}
            # ConditionResult is also "no" before the first start, when ConditionTimestampMonotonic is still 0.
            if kv.get("ConditionResult") == "no" and kv.get("ConditionTimestampMonotonic", "0") != "0":
                out[unit]["unmet"] = re.findall(r"^Condition([A-Za-z]+=\S.*)$", _read(kv.get("FragmentPath", "")), re.M)[:3] or ["a start condition"]
    return out


def _read(path: str, limit: int = 1 << 18) -> str:
    try:
        with open(path, "rb") as fh:
            return fh.read(limit).decode("utf-8", "replace")
    except (OSError, ValueError):
        return ""


def system_facts() -> Json:
    """What this machine is, and its counters since boot (the page turns two readings into a rate)."""
    out: Json = {"kernel": os.uname().release}
    release = re.search(r'^PRETTY_NAME="?([^"\n]+)', _read("/etc/os-release"), re.M)
    cpu = re.search(r"^model name\s*:\s*(.+)$", _read("/proc/cpuinfo", 8192), re.M)
    vendor, product, board = (_read(f"/sys/class/dmi/id/{k}", 200).strip() for k in ("sys_vendor", "product_name", "board_name"))
    if re.match(r"(?i)system product|to be filled|default string|$", product):  # a self-built machine is known by its board
        product = board
    out.update({k: _text(v) for k, v in (("os", release and release.group(1)), ("cpu_model", cpu and cpu.group(1)),
                                        ("model", f"{vendor} {product}".strip())) if v})
    ticks = [int(v) for v in _read("/proc/stat", 4096).split("\n", 1)[0].split()[1:9] if v.isdigit()]
    if len(ticks) >= 5:
        out["cpu_ticks"] = [sum(ticks) - ticks[3] - ticks[4], sum(ticks)]  # busy = not idle and not waiting for a disk
    mem = dict(re.findall(r"^(Swap(?:Total|Free)):\s+(\d+)", _read("/proc/meminfo"), re.M))
    if int(mem.get("SwapTotal", 0)):
        out["swap_used_pct"] = round(100 - 100 * int(mem.get("SwapFree", 0)) / int(mem["SwapTotal"]))
    net = [v.split() for k, v in re.findall(r"^\s*(\S+):(.+)$", _read("/proc/net/dev"), re.M) if os.path.exists(f"/sys/class/net/{k}/device")]
    out["net_bytes"] = [sum(int(v[0]) for v in net), sum(int(v[8]) for v in net)]
    disks = [v for v in (line.split() for line in _read("/proc/diskstats").splitlines())
             if len(v) > 9 and os.path.exists(f"/sys/block/{v[2]}/device")]
    out["disk_bytes"] = [512 * sum(int(v[5]) for v in disks), 512 * sum(int(v[9]) for v in disks)]
    return out


_LOCAL_FS = ("btrfs", "ext4", "f2fs", "vfat", "xfs", "zfs")
_NETWORK_FS = ("9p", "ceph", "cifs", "fuse.ceph", "fuse.sshfs", "glusterfs", "nfs", "nfs4", "smb3", "virtiofs")


def parse_volumes(mountinfo: str) -> list[Json]:
    """/proc/self/mountinfo -> one row per device (its shortest mount point) and per network mount, sizes still unknown."""
    rows: dict[str, Json] = {}
    for line in mountinfo.splitlines():
        left, _, right = line.partition(" - ")
        a, b = left.split(), right.split()
        if len(a) < 5 or len(b) < 2 or b[0] not in _LOCAL_FS + _NETWORK_FS:
            continue
        mount = a[4].replace("\\040", " ")
        if b[1] not in rows or len(mount) < len(rows[b[1]]["mount"]):
            rows[b[1]] = {"mount": mount[:_MAX_TEXT], "source": b[1][:_MAX_TEXT], "type": b[0], "size_gb": None, "used_pct": None,
                          "network": b[0] in _NETWORK_FS}
    return sorted(rows.values(), key=lambda v: v["mount"])[:_MAX_LIST]


def volumes() -> list[Json]:
    """The mounted file systems with their use. A network one is never measured: a dead server would hang the call."""
    rows = parse_volumes(_read("/proc/self/mountinfo"))
    for v in rows:
        if v["network"]:
            continue
        try:
            st = os.statvfs(v["mount"])
        except OSError:
            continue
        if st.f_blocks:
            used = st.f_blocks - st.f_bfree
            v.update(size_gb=round(st.f_blocks * st.f_frsize / 1e9), used_pct=round(100 * used / max(1, used + st.f_bavail)))
    return rows


def parse_interfaces(raw: bytes) -> Optional[list[Json]]:
    """`ip -j -s address` -> the interfaces a person knows: no loopback, no container ends; global addresses only."""
    try:
        doc = json.loads(raw)
    except ValueError:
        return None
    out = []
    for i in doc if isinstance(doc, list) else []:
        name = _text(i.get("ifname"), 32) if isinstance(i, dict) else ""
        if not name or i.get("link_type") == "loopback" or name.startswith("veth"):
            continue
        stats = _table(i, "stats64")
        speed = _read(f"/sys/class/net/{name}/speed", 16).strip() if "/" not in name else ""
        up = i.get("operstate") == "UP" or (i.get("operstate") == "UNKNOWN" and "UP" in (i.get("flags") or []))
        out.append({"name": name, "state": "up" if up else "down", "speed_mbps": int(speed) if speed.isdigit() and int(speed) else None,
                    "addresses": [_text(a.get("local"), 64) for a in i.get("addr_info") or [] if isinstance(a, dict) and a.get("scope") == "global"][:8],
                    "rx": int(_table(stats, "rx").get("bytes") or 0), "tx": int(_table(stats, "tx").get("bytes") or 0)})
    return out[:_MAX_LIST]


def containers(podman: Json) -> list[Json]:
    """The Portal's container snapshot as rows: name, state, image and host ports; never its command or environment."""
    ports: dict[str, list[int]] = {}
    for port, c in podman["port"].items():
        ports.setdefault(c["container"], []).append(int(port))
    return [{"name": _text(n, 96), "state": _text(c.get("state"), 32), "image": _text(c.get("image")), "ports": sorted(ports.get(c["container"], []))[:8]}
            for n, c in sorted(podman["name"].items())][:4 * _MAX_LIST]


def accounts(users: Optional[list[Any]] = None, admins: Optional[list[str]] = None) -> list[Json]:
    """The accounts that can sign in here: names and roles from the user database; no password field is read."""
    if admins is None:
        try:
            admins = grp.getgrnam("wheel").gr_mem
        except KeyError:
            admins = []
    out = []
    for u in pwd.getpwall() if users is None else users:
        if os.path.basename(u.pw_shell) in ("nologin", "false", "sync", "halt", "shutdown", "git-shell", "") or 0 < u.pw_uid < 1000 or u.pw_uid >= 60000:
            continue
        out.append({"name": _text(u.pw_name, 64), "full": _text(u.pw_gecos.split(",")[0]), "uid": u.pw_uid, "admin": u.pw_uid == 0 or u.pw_name in admins,
                    "role": "system administrator" if u.pw_uid == 0 else "MiOS system account" if u.pw_name.split("-")[0] == "mios" else "person"})
    return sorted(out, key=lambda a: (a["uid"] == 0, a["name"]))[:_MAX_LIST]


def portal_probe_targets(ssot: Json, tailnet: Optional[Json]) -> dict[str, str]:
    """{MagicDNS name or address: Portal URL} of the MiOS machines that are on, where links.ts portalRoot sends the browser."""
    route = ssot["serve"]["routes"].get("portal") or {}
    front = ssot["serve"]["enabled"] and route.get("enabled") and route.get("proto") == "https" and route.get("front_door")
    out = {}
    for p in (tailnet or {}).get("peers") or []:
        host = p["dns_name"] or p["address"]
        if p["online"] and host and (p["os"].lower() in [o.lower() for o in ssot["node_os"]] or set(p["tags"]) & set(ssot["host_tags"])):
            out[host] = f"https://{p['dns_name']}/login" if front and p["dns_name"] else f"http://{host}:{ssot['ports'].get('agent_pipe')}/login"
    return out


def _sessions(value: Any) -> list[Json]:
    return [{"name": _text(s.get("name"), 96), "windows": s["windows"] if type(s.get("windows")) is int else 0,
             "attached": s.get("attached") is True, **({"unavailable": _text(s["unavailable"])} if isinstance(s.get("unavailable"), str) else {})}
            for s in (value or [])[:_MAX_LIST] if isinstance(s, dict) and isinstance(s.get("name"), str)] if isinstance(value, list) else []


def parse_sessions(raw: bytes, age_s: Optional[int], stale_after_s: int) -> Json:
    """The operator's `miosd sessions --list` snapshot re-whitelisted field by field."""
    try:
        doc = json.loads(raw)
    except (ValueError, UnicodeDecodeError):
        return _no_sessions("corrupt", "snapshot unreadable")
    if not isinstance(doc, dict) or not isinstance(doc.get("nodes"), list):
        return _no_sessions("corrupt", "snapshot schema mismatch")
    nodes = [{"name": _name(n.get("name")), "address": _name(n.get("address")), "local": n.get("local") is True,
              "online": n.get("online") is True, "error": _text(n.get("error")) or None, "sessions": _sessions(n.get("sessions"))}
             for n in doc["nodes"][:_MAX_LIST] if isinstance(n, dict) and _name(n.get("name"))]
    systems = [{"selector": _text(s.get("selector"), 96), "label": _text(s.get("label")), "ready": s.get("ready") is True,
                "remote": s.get("remote") is True, "operator": s.get("operator") is True, "error": _text(s.get("error"))}
               for s in (_table(doc, "global").get("systems") or [])[:_MAX_LIST] if isinstance(s, dict)]
    nested = [{"seat": _text(n.get("seat"), 96), "user": _text(n.get("user"), 64), "target": _text(n.get("target"), 96),
               "sessions": _sessions(n.get("sessions"))} for n in (doc.get("nested") or [])[:_MAX_LIST] if isinstance(n, dict)]
    stale = age_s is not None and stale_after_s > 0 and age_s > stale_after_s
    return {"state": "stale" if stale else "ok", "detail": "snapshot stale" if stale else "snapshot fresh",
            "age_s": age_s, "nodes": nodes, "systems": systems, "nested": nested}


def _no_sessions(state: str, detail: str) -> Json:
    return {"state": state, "detail": detail, "age_s": None, "nodes": [], "systems": [], "nested": []}


def app_probe_targets(facts_ssot: Json, merged_urls: dict[str, str]) -> dict[str, tuple[str, int, str]]:
    """{ports key: (scheme, port, path)} for every https serve route and port-templated [urls] entry, minus hide_apps."""
    home, ports = facts_ssot["home"], facts_ssot["ports"]
    hide = set(home["hide_apps"])
    out: dict[str, tuple[str, int, str]] = {}
    for rid, r in facts_ssot["serve"]["routes"].items():
        key = r["upstream"]
        if r["proto"] == "https" and rid not in hide and key not in hide and key in ports:
            out[key] = ("http", ports[key], home["app_paths"].get(key, "/"))
    for ukey, value in merged_urls.items():
        m = re.fullmatch(r"(https?)://(?:localhost|127\.0\.0\.1):\$\{MIOS_PORTS_([A-Z0-9_]+)\}(/\S*)?", value)
        if not m or ukey in hide:
            continue
        key = m.group(2).lower()
        if key in ports and key not in hide:
            out[key] = (m.group(1), ports[key], home["app_paths"].get(key, m.group(3) or "/"))
    return out


async def _run(argv: list[str], timeout: float) -> tuple[int, bytes]:
    """(returncode, stdout) of a probe program; (-1, b"") when it is absent, hangs or overflows."""
    try:
        proc = await asyncio.create_subprocess_exec(*argv, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
                                                    stdin=asyncio.subprocess.DEVNULL)
    except OSError:
        return -1, b""
    try:
        out, _ = await asyncio.wait_for(proc.communicate(), timeout=timeout)
    except asyncio.TimeoutError:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        return -1, b""
    return (proc.returncode if proc.returncode is not None else -1), (out if len(out) <= _MAX_OUT else b"")


async def _http_probe(client: httpx.AsyncClient, url: str, models: bool) -> Json:
    t0 = time.monotonic()
    try:
        r = await client.get(url)
        res: Json = {"ok": r.status_code < 500, "ms": int((time.monotonic() - t0) * 1000), "status": r.status_code}
        if models and r.status_code < 400:
            try:
                data = (r.json() or {}).get("data") or []
                res["models"] = [str(m["id"])[:96] for m in data[:8] if isinstance(m, dict) and m.get("id")]
            except (ValueError, AttributeError):
                pass
        return res
    except (httpx.HTTPError, OSError):
        if url.startswith("https://"):  # tailscale serve proxies plain HTTP; a loopback listener may speak only that
            return await _http_probe(client, "http://" + url[len("https://"):], models)
        return {"ok": False, "ms": int((time.monotonic() - t0) * 1000)}


def _snapshot_dir(merged: Json) -> str:
    return _text(_table(merged, "portal", "status").get("snapshot_dir"), 256)


def _operator_uid(merged: Json) -> Optional[int]:
    name = _table(merged, "identity").get("username")
    try:
        return pwd.getpwnam(name).pw_uid if isinstance(name, str) and name else None
    except KeyError:
        return None


def read_sessions(merged: Json, now: float) -> Json:
    """The operator's inventory from <[portal.status].snapshot_dir>/sessions-<uid>.json, bound to that uid."""
    from mios_pipe.portal_status import _read_bounded  # the producer-snapshot reader: owner, mode, size, no symlink
    base, uid = _snapshot_dir(merged), _operator_uid(merged)
    if not base or uid is None:
        return _no_sessions("unavailable", "configuration missing or invalid")
    raw, state, detail, mtime = _read_bounded(os.path.join(base, f"sessions-{uid}.json"), _MAX_SNAPSHOT, uid)
    if raw is None:
        return _no_sessions(state, detail)
    stale = _table(merged, "portal", "status").get("stale_after_s")
    return parse_sessions(raw, None if mtime is None else max(0, int(now - mtime)), stale if type(stale) is int else 0)


def _pinned() -> Json:
    """The SSOT with portal_spec's vendor/host pins: snapshot_dir and the operator are never user-tier values."""
    try:
        from mios_pipe.portal_status import _ssot
        doc = _ssot()
        return doc if isinstance(doc, dict) else {}
    except Exception:  # noqa: BLE001 -- fail closed: the inventory reads "unavailable"
        return {}


async def collect_probes(merged: Json, ssot: Json, timeout: float) -> Json:
    """Every live probe at once, each bounded by [portal.home].probe_timeout_s."""
    from mios_pipe.kernel.config import PROBE_VERIFY_TLS
    from mios_pipe.routing import portal as _portal  # host stats from /proc
    loop = _text(_table(merged, "network").get("loopback"), 64)
    units = sorted({u for u in ssot["units"].values() if "${" not in u})
    apps = app_probe_targets(ssot, _str_map(_table(merged, "urls")))
    lanes = {k: ssot["ports"][k] for k in ssot["home"]["lanes"] if k in ssot["ports"]}
    host = loop if ":" not in loop else f"[{loop}]"
    async with httpx.AsyncClient(verify=PROBE_VERIFY_TLS, timeout=timeout, follow_redirects=False) as client:
        lane_jobs = {k: _http_probe(client, f"http://{host}:{p}/v1/models", True) for k, p in lanes.items()} if loop else {}
        app_jobs = {k: _http_probe(client, f"{s}://{host}:{p}{path}", False) for k, (s, p, path) in apps.items()} if loop else {}
        keys = list(lane_jobs) + list(app_jobs)
        async def mesh() -> tuple[Optional[Json], Json]:
            """The tailnet, then whether each other machine's sign-in page answers; no session goes with the question."""
            rc, out = await _run(["tailscale", "status", "--json"], timeout)
            tailnet = parse_tailnet(out.decode("utf-8", "replace")) if rc == 0 else None
            urls = portal_probe_targets(ssot, tailnet)
            return tailnet, dict(zip(urls, await asyncio.gather(*(_http_probe(client, u, False) for u in urls.values()))))

        results = await asyncio.gather(mesh(),
                                       _run(["systemctl", "show", *(a for p in _UNIT_PROPERTIES for a in ("-p", p)), "--", *units], timeout) if units else _none(),
                                       asyncio.to_thread(lambda: read_sessions(_pinned(), time.time())),
                                       _run(["systemctl", "list-units", "--state=failed", "--plain", "--no-legend", "--full"], timeout),
                                       _run(["ip", "-j", "-s", "address"], timeout),
                                       asyncio.to_thread(lambda: (system_facts(), volumes(), accounts())), _portal._podman_ps(),
                                       *lane_jobs.values(), *app_jobs.values())
    (tailnet, portals), (_rc, u_out), sessions, (failed_rc, failed), (_ip_rc, ip_out), (system, disks, people), podman = results[:7]
    probed = dict(zip(keys, results[7:]))
    return {"host": {**_portal._host_stats(), **system}, "tailnet": tailnet, "portals": portals,
            "units": parse_units(u_out.decode("utf-8", "replace")) if u_out else {},
            "failed_units": [line.split()[0][:_MAX_TEXT] for line in failed.decode("utf-8", "replace").splitlines() if line.strip()][:_MAX_LIST] if failed_rc == 0 else None,
            "volumes": disks, "network": parse_interfaces(ip_out), "containers": containers(podman), "accounts": people,
            "lanes": {k: probed[k] for k in lane_jobs}, "apps": {k: probed[k] for k in app_jobs}, "sessions": sessions}


_UNIT_PROPERTIES = ("Id", "LoadState", "ActiveState", "SubState", "UnitFileState", "Description", "Result", "ConditionResult",
                    "ConditionTimestampMonotonic", "FragmentPath")


async def _none() -> tuple[int, bytes]:
    return -1, b""


_CACHE: dict[str, Any] = {}


def _merged() -> Json:
    import mios_toml
    from mios_settings import overlay_operator_toggles  # what root acts on: mios.html may set the serve toggles
    return overlay_operator_toggles(mios_toml.load_merged())


async def collect_facts(request_host: str, scheme: str, user: str, proxy_ports: list[int],
                        merged: Optional[Json] = None, probes: Optional[Callable[..., Awaitable[Json]]] = None) -> Optional[Json]:
    """The /portal/home.json payload; the SSOT projection and probes are shared for [portal.home].cache_s."""
    merged = _merged() if merged is None else merged
    home = home_config(merged)
    if home is None:
        return None
    now = time.time()
    hit = _CACHE.get("facts")
    if hit and now - hit[0] < home["cache_s"]:
        ssot, probed = hit[1], hit[2]
    else:
        ssot = ssot_facts(merged, home)
        probed = await (probes or collect_probes)(merged, ssot, home["probe_timeout_s"])
        _CACHE["facts"] = (now, ssot, probed)
    return {"object": FACTS_OBJECT, "ts": int(now), "user": user, "request": {"host": request_host, "scheme": scheme},
            "proxy_ports": sorted(proxy_ports), "ssot": ssot, "probes": probed,
            "credentials_pending": credential_status(merged), "app": app_install(merged)}


def host_index(facts: Json) -> list[Json]:
    """This node and the mesh hosts the browser may ask desktops for: tailnet nodes and configured peers."""
    tn, out = facts["probes"].get("tailnet") or {}, []
    me = tn.get("self") or {"name": facts["probes"]["host"].get("host") or "", "dns_name": "", "os": "linux", "tags": [], "address": ""}
    out.append({**me, "self": True, "backend": ""})
    out += [{**p, "self": False, "backend": ""} for p in tn.get("peers") or []]
    for peer in facts["ssot"]["peers"]:
        if not any(h["name"].lower() == peer["node"].lower() for h in out):
            out.append({"name": peer["node"], "dns_name": "", "os": "", "tags": [], "address": peer["address"], "self": False,
                        "backend": peer["backend"]})
        else:
            next(h for h in out if h["name"].lower() == peer["node"].lower())["backend"] = peer["backend"]
    return out


def catalogue_roles(catalogue: Json, host: Json, virt: str, markers: Optional[bool] = None) -> list[str]:
    """[remote.sessions].roles a host holds -- tag, peer backend, tailnet OS, or (this node) virtualization with its
    Blade markers (`markers`: whether etc/mios/blade.d names a capability; a role that asks for them matches only when
    they are known and agree); none = the default role. Mirrors the catalogue's own rule (Catalogue::roles_for) so the
    gateway can be named to the resolver."""
    roles = [r for r in catalogue.get("roles") or [] if isinstance(r, dict) and isinstance(r.get("id"), str)]
    held = [r["id"] for r in roles if (r.get("tailscale_tag") and r["tailscale_tag"] in host.get("tags", []))
            or any(t in host.get("tags", []) for t in (r.get("tailscale_tags") or []))
            or (host.get("backend") and host["backend"] in (r.get("peer_backends") or []))
            or (host.get("os") and host["os"] in (r.get("tailscale_os") or []))
            or (host.get("self") and virt and virt in (r.get("virtualization") or [])
                and (r.get("blade_markers") is None or r.get("blade_markers") == markers))]
    return held or [r["id"] for r in roles if r.get("default") is True]


def blade_markers(root: str = _TREE) -> bool:
    """Whether this node names a Blade capability in etc/mios/blade.d (as `miosd sessions` reads it)."""
    try:
        return any(True for _ in os.scandir(os.path.join(root, "etc", "mios", "blade.d")))
    except OSError:
        return False


def _catalogue_view(catalogue: Json) -> Json:
    entries = [{"id": _text(e.get("id"), 64), "label": _text(e.get("label")), "type": _text(e.get("type"), 16),
                "transports": _strs(e.get("transports"), 16), **({"delivery": _strs(e.get("delivery"), 4)} if e.get("delivery") else {})}
               for e in catalogue.get("entries") or [] if isinstance(e, dict)]
    transports = [{"id": _text(t.get("id"), 32), "label": _text(t.get("label"))} for t in catalogue.get("transports") or []
                  if isinstance(t, dict) and t.get("enabled", True) is not False]
    return {"entries": entries, "transports": transports}


_TARGET_KEYS = ("entry", "label", "transport", "host", "session", "account", "app", "rdp_file", "browser", "service", "note",
                "warning", "tunnel", "local", "client_label", "client")


def for_person(desktops: Json, owner: bool, owner_only: list[str]) -> Json:
    """One host's desktops as one person may use them: the owner all of them; anybody else none of the sessions only the
    owner gets ([portal.app].owner_only_sessions, the screen of the machine) and no browser stream, whose Guacamole
    has the owner's login alone (they keep their RDP and app targets: a desktop of their own)."""
    if owner:
        return desktops
    targets = [t for t in desktops.get("targets") or [] if t.get("entry") not in owner_only and t.get("transport") != "guacamole-browser"]
    return {**desktops, "targets": targets, "state": desktops.get("state") if targets or desktops.get("windows") else "unavailable"}


def credential_status(merged: Json) -> Json:
    """<[paths].run_credential_status>: the surfaces that still wait to take a changed password ({surface: {since, why}}),
    as mios-credential apply last wrote it. Names and times only."""
    path = _text(_table(merged, "paths").get("run_credential_status"), 256)
    try:
        pending = json.loads(_read(path, 1 << 16) or "{}").get("pending") if path.startswith("/") else {}
    except (ValueError, AttributeError):
        return {}
    return {k: {"since": int(v.get("since") or 0), "why": _text(v.get("why"), 16)}
            for k, v in (pending or {}).items() if _ID.fullmatch(str(k)) and isinstance(v, dict)} if isinstance(pending, dict) else {}


def app_install(merged: Json) -> Json:
    """[portal.app].install_steps: per platform, how to install the Portal as an app."""
    steps = _table(merged, "portal", "app").get("install_steps")
    return {"steps": [{"platform": _text(x.get("platform")), "steps": _text(x.get("steps"), 600)}
                      for x in (steps if isinstance(steps, list) else [])[:_MAX_LIST]
                      if isinstance(x, dict) and _text(x.get("platform")) and _text(x.get("steps"), 600)]}


async def desktop_facts(facts: Json, host_name: str, merged: Json, timeout: float,
                        run: Callable[[list[str], float], Awaitable[tuple[int, bytes]]] = _run) -> Optional[Json]:
    """One host's desktop targets: every graphical and ide [remote.sessions] entry x transport `miosd remote-session
    resolve` offers there (the IDE: its tailnet URL, ssh tunnel and phone command), and `mios-rdp windows-sessions`
    (with each RDP option's .rdp) on a Windows host."""
    hosts = host_index(facts)
    want = host_name.lower()
    host = next((h for h in hosts if want in (h["name"].lower(), h["dns_name"].split(".")[0].lower())), None)
    if host is None:
        return None
    miosd = _text(_table(merged, "terminal", "sessions").get("program"), 256)
    out: Json = {"object": DESKTOPS_OBJECT, "host": host["name"], "state": "ok", "detail": "", "catalogue": None,
                 "targets": [], "windows": None}
    rc, raw = await run([miosd, "remote-session", "catalogue", "--root", _TREE], timeout) if miosd else (-1, b"")
    try:
        catalogue = json.loads(raw) if rc == 0 else None
    except ValueError:
        catalogue = None
    if isinstance(catalogue, dict):
        out["catalogue"] = _catalogue_view(catalogue)
        me = hosts[0]
        _rc, virt_raw = await run(["systemd-detect-virt"], timeout)
        virt = virt_raw.decode("utf-8", "replace").strip()
        base = [miosd, "remote-session", "resolve", "--root", _TREE, "--host", host["name"], "--host-name", host["name"],
                "--dns-name", host["dns_name"], "--address", host["address"] or (facts["request"]["host"] if host["self"] else "")]
        markers = blade_markers()
        base += [a for r in catalogue_roles(catalogue, host, virt, markers) for a in ("--role", r)]
        base += ["--gateway-name", me["name"], "--gateway-dns-name", me["dns_name"]]
        base += [a for r in catalogue_roles(catalogue, me, virt, markers) for a in ("--gateway-role", r)]
        jobs = [base + ["--entry", e["id"], "--transport", t] for e in out["catalogue"]["entries"]
                if e["type"] in ("graphical", "ide") for t in e["transports"]]
        sem = asyncio.Semaphore(6)

        async def one(argv: list[str]) -> tuple[int, bytes]:
            async with sem:
                return await run(argv, timeout)

        for code, body in await asyncio.gather(*(one(j) for j in jobs)):
            try:
                t = json.loads(body) if code == 0 else None
            except ValueError:
                t = None
            if isinstance(t, dict):
                row = {k: (_text(t[k], 4000) if isinstance(t.get(k), str) else None) for k in _TARGET_KEYS}
                # A stream's launch_help (how to open a client the page cannot launch) rides in the note.
                help_text = _text(t["help"], 4000) if isinstance(t.get("help"), str) else None
                if help_text:
                    row["note"] = f"{row['note']} {help_text}" if row["note"] else help_text
                out["targets"].append(row)
    else:
        out["detail"] = "the [remote.sessions] catalogue is not available here"
    if host["os"].lower() == "windows" or host["backend"] in _WINDOWS_BACKENDS:
        out["windows"] = await _windows_sessions(host, timeout, run)
    if not out["targets"] and not out["windows"]:
        out["state"] = "unavailable"
    return out


async def _windows_sessions(host: Json, timeout: float, run: Callable[[list[str], float], Awaitable[tuple[int, bytes]]]) -> Optional[Json]:
    """`mios-rdp windows-sessions` for a Windows host, each RDP option with its generated .rdp text."""
    tool = os.path.join(_TREE, "usr", "libexec", "mios", "mios-rdp")
    name = host["dns_name"] or host["name"]
    rc, raw = await run([tool, "windows-sessions", "--host", name], timeout)
    try:
        doc = json.loads(raw) if rc == 0 else None
    except ValueError:
        return None
    if not isinstance(doc, dict) or not isinstance(doc.get("options"), list):
        return None
    keys = ("id", "label", "transport", "address", "uri", "user", "warning")
    options = []
    for o in doc["options"][:_MAX_LIST]:
        if not isinstance(o, dict):
            continue
        row: Json = {k: _text(o.get(k), 2000) for k in keys if isinstance(o.get(k), str)}
        row.update({k: o.get(k) is True for k in ("default", "reconnects", "explicit")})
        row["disconnects"] = _text(o.get("disconnects"), 64) or None
        if row.get("transport") == "rdp" and row.get("id"):
            frc, text = await run([tool, "windows-sessions", "--host", name, "--rdp-file", row["id"]], timeout)
            if frc == 0 and text:
                row["rdp_file"] = text.decode("utf-8", "replace")[:4000]
        options.append(row)
    return {"host": _text(doc.get("host"), 253), "console_user": _text(doc.get("console_user"), 64) or None,
            "probed": doc.get("probed") is True, "options": options}


def home_enabled(merged: Json) -> bool:
    """True when [portal.home] validates and the bundle is on disk: / then serves the Portal."""
    try:
        return home_config(merged) is not None and os.path.isfile(BUNDLE)
    except Exception:  # noqa: BLE001 -- a bad tier never takes / down: the plain list answers
        return False


def _hostname() -> str:
    try:
        with open("/proc/sys/kernel/hostname", encoding="utf-8") as fh:
            return _name(fh.read().strip())
    except OSError:
        return ""


def shell_response(merged: Json, theme_css: str, user: str, plain: str = "") -> HTMLResponse:
    import mios_toml
    home = home_config(merged)
    assert home is not None
    return HTMLResponse(shell_html(theme_css, str(mios_toml.colors().get("bg") or ""), boot_payload(home, user, _hostname(), merged), plain),
                        headers={"Cache-Control": "no-store, must-revalidate"})


async def home_page(request: Request) -> Response:
    """GET / and /configure: the Portal while [portal.home] validates and its bundle exists, else a plain list of the services."""
    from mios_pipe.routing import portal as _portal, portal_proxy
    if not _portal._portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    merged = _merged()
    public = str(_table(merged, "portal").get("public_host") or "")
    plain = plain_list([{"name": s["name"], "url": portal_proxy.resolve_public_url(request, s, _portal.PORTAL_PUBLIC_HOST, public)}
                        for s in _portal._PORTAL_SERVICES])
    if home_enabled(merged):
        return shell_response(merged, _portal._portal_theme_css(), _portal.PORTAL_USER, plain)
    return HTMLResponse('<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">'
                        f"<title>MiOS</title></head><body>{plain}</body></html>", headers={"Cache-Control": "no-store, must-revalidate"})


def _request_origin(request: Request) -> tuple[str, str]:
    from mios_pipe.routing import portal_proxy
    host = portal_proxy._strip_host_port(str(request.headers.get("x-forwarded-host", "")).split(",")[0].strip()
                                         or str(request.headers.get("host", "")))
    return host.strip("[]"), portal_proxy._request_scheme(request)


home_router = APIRouter()


@home_router.get("/portal/home.json")
async def portal_home_facts(request: Request) -> JSONResponse:
    """The Portal home facts: whitelisted SSOT projection + live probes (auth-gated)."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    host, scheme = _request_origin(request)
    facts = await collect_facts(host, scheme, _portal.PORTAL_USER, [int(s["port"]) for s in _portal._PORTAL_SERVICES])
    if facts is None:
        return JSONResponse({"error": "[portal.home] is disabled or invalid"}, status_code=404)
    return JSONResponse(facts, headers={"Cache-Control": "no-store"})


@home_router.get("/portal/home/desktops")
async def portal_home_desktops(request: Request, host: str = "") -> JSONResponse:
    """One host's desktop launch targets, resolved on demand and cached for [portal.home].desktops_cache_s."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    merged = _merged()
    home = home_config(merged)
    if home is None or not _name(host):
        return JSONResponse({"error": "unknown host"}, status_code=404)
    from mios_callers import OWNER_UID
    from mios_pipe.routing import portal_app
    owner = await portal_app._person(request) == OWNER_UID
    owner_only = portal_app.app_config(merged)["owner_only"]
    key, now = "desktops:" + host.lower(), time.time()
    hit = _CACHE.get(key)
    if hit and now - hit[0] < home["desktops_cache_s"]:
        return JSONResponse(for_person(hit[1], owner, owner_only), headers={"Cache-Control": "no-store"})
    origin, scheme = _request_origin(request)
    facts = await collect_facts(origin, scheme, _portal.PORTAL_USER, [], merged=merged)
    out = await desktop_facts(facts, host, merged, home["probe_timeout_s"]) if facts else None
    if out is None:
        return JSONResponse({"error": "unknown host"}, status_code=404)
    _CACHE[key] = (now, out)
    return JSONResponse(for_person(out, owner, owner_only), headers={"Cache-Control": "no-store"})


@home_router.get("/portal/home.js")
async def portal_home_js(request: Request) -> Response:
    """The bundle built from usr/lib/mios/ts/portal (ETag-revalidated)."""
    from mios_pipe.routing import portal as _portal
    if not _portal._portal_authed(request):
        return Response("auth required", status_code=401, media_type="text/plain")
    try:
        with open(BUNDLE, "rb") as fh:
            body = fh.read()
    except OSError:
        return Response("bundle missing", status_code=404, media_type="text/plain")
    tag = '"' + hashlib.sha256(body).hexdigest()[:32] + '"'
    if request.headers.get("if-none-match") == tag:
        return Response(status_code=304, headers={"ETag": tag})
    return Response(body, media_type="application/javascript", headers={"ETag": tag, "Cache-Control": "no-cache"})


@home_router.get("/portal/classic")
async def portal_classic(request: Request) -> Response:
    """The old dashboard's address leads to the Portal."""
    from mios_pipe.routing import portal as _portal
    return RedirectResponse("/" if _portal._portal_authed(request) else "/login", status_code=303)
