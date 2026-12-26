#!/usr/bin/env python3
# AI-hint: Projects the MiOS face of a Hermes home from mios.toml: renders skins/mios.yaml (the [branding].logo_ascii art over [branding].tagline as the banner hero, [colors] as the palette, [mios].name with [meta].mios_version as the frame title and the branding, no upstream credit or mark), selects it, and keeps the mios MCP server enabled in config.yaml.
# AI-related: /usr/libexec/mios/mios-hermes-firstboot, /usr/share/mios/mios.toml, /usr/share/mios/branding/mios.txt, /usr/share/mios/hermes/config.yaml, automation/support/hermes-brand-patch.py
# AI-functions: parse_args, load_ssot, render_skin, apply_config, project, main

import argparse
import json
import os
import sys
from pathlib import Path

SKIN = "mios"
# The MCP server MiOS ships in /usr/share/mios/hermes/config.yaml: the global tool surface.
SERVER = "mios"
# Skin role -> [colors] token. The palette values themselves live only in mios.toml.
ROLES = {
    "background": "bg", "banner_border": "primary_surface", "banner_title": "primary_surface",
    "banner_accent": "subtle", "banner_dim": "muted", "banner_text": "fg", "session_border": "muted",
    "ui_accent": "primary_surface", "ui_label": "subtle", "ui_ok": "success", "ui_error": "error",
    "ui_warn": "warning", "ui_tool": "primary_surface", "ui_thinking": "muted", "prompt": "fg",
    "input_rule": "primary_surface", "response_border": "primary_surface", "status_bar_bg": "bg",
    "status_bar_text": "fg", "status_bar_strong": "primary_surface", "status_bar_dim": "muted",
    "status_bar_good": "success", "status_bar_warn": "warning", "status_bar_bad": "error",
    "status_bar_critical": "error", "selection_bg": "canvas", "completion_menu_bg": "bg",
    "completion_menu_current_bg": "canvas", "completion_menu_meta_bg": "bg",
    "completion_menu_meta_current_bg": "canvas",
}


def parse_args():
    ap = argparse.ArgumentParser(description="Project the MiOS skin and MCP server into Hermes homes")
    ap.add_argument("homes", nargs="+", help="Hermes home directories (each holds config.yaml)")
    ap.add_argument("--owner", help="user:group to own what is written")
    ap.add_argument("--share", default=os.environ.get("MIOS_SHARE_DIR", "/usr/share/mios"),
                    help="where [branding] paths resolve")
    return ap.parse_args()


def load_ssot():
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lib" / "mios"))
    import mios_toml
    return mios_toml.load_merged()


def _markup(text):
    # Rich markup: only an opening bracket needs escaping in literal art.
    return text.replace("[", "\\[")


def render_skin(ssot, share):
    colors, identity, branding = ssot["colors"], ssot["mios"], ssot["branding"]
    palette = {role: colors[token] for role, token in ROLES.items()}
    art = [line.rstrip() for line in (Path(share) / branding["logo_ascii"]).read_text(encoding="utf-8").splitlines()
           if not line.startswith("#")]
    while art and not art[0]:
        art.pop(0)
    while art and not art[-1]:
        art.pop()
    if not art:
        raise ValueError(f"[branding].logo_ascii {branding['logo_ascii']} holds no art")
    name, tagline = identity["name"], branding["tagline"]
    title = f"{name} {ssot['meta']['mios_version']}".strip()
    # One caption: the art, then the tagline. The name heads the frame (with the version) and the
    # model line; nothing prints above the panel and nothing follows the model name.
    hero = (f"[bold {palette['banner_title']}]" + _markup("\n".join(art)) + "[/]\n\n"
            + f"[{palette['banner_accent']}]{_markup(tagline)}[/]")
    return {
        "name": SKIN,
        "description": f"{name}: generated from mios.toml by mios-hermes-surface",
        "colors": palette,
        "banner_logo": " ",
        "banner_hero": hero,
        "branding": {
            "agent_name": name, "welcome": name, "goodbye": f"{name} session closed.",
            "response_label": f" {name} ", "prompt_symbol": ">", "help_header": f"{name} commands",
            "title": title, "compact_title": f"{name} - {tagline}", "compact_tiny": name,
            "credit": "", "status_mark": "", "working_mark": "*",
        },
    }


def apply_config(config):
    """Select the skin unless the person chose another, and keep the mios MCP server on."""
    display = config.setdefault("display", {}) if isinstance(config.get("display", {}), dict) else None
    if display is not None and display.get("skin") in (None, "", "default", SKIN):
        display["skin"] = SKIN
    servers = config.get("mcp_servers")
    if isinstance(servers, dict) and isinstance(servers.get(SERVER), dict):
        servers[SERVER].pop("enabled", None)
    return config


def _write(path, text, owner):
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, path)
    if owner:
        import shutil
        user, _, group = owner.partition(":")
        shutil.chown(path, user, group or None)


def project(home, skin, owner=None):
    import yaml
    home = Path(home)
    (home / "skins").mkdir(parents=True, exist_ok=True)
    # JSON is YAML: the skin loader reads it, and no art needs YAML block quoting.
    _write(home / "skins" / f"{SKIN}.yaml", json.dumps(skin, indent=2, ensure_ascii=False) + "\n", owner)
    config_path = home / "config.yaml"
    if config_path.is_file():
        config = yaml.safe_load(config_path.read_text(encoding="utf-8")) or {}
        if isinstance(config, dict):
            _write(config_path, yaml.safe_dump(apply_config(config), sort_keys=False, default_flow_style=False), owner)


def main():
    args = parse_args()
    skin = render_skin(load_ssot(), args.share)
    for home in args.homes:
        project(home, skin, args.owner)
        print(f"mios-hermes-surface: {home}: skin {SKIN}, mcp server {SERVER} enabled")
    return 0


if __name__ == "__main__":
    sys.exit(main())
