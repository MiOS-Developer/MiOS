#!/usr/bin/env python3
# AI-hint: Fixtures only, no tests: the stale dotfiles tree and the mios-gen lookup that tests/test-sync-dotfiles-native.py loads.
# AI-related: tools/native/mios-gen/src/dotfiles_sync.rs, tests/test-sync-dotfiles-native.py, src/mios-rs/mios-tests/src/ssot_and_config/sync.rs
# AI-functions: native_gen
"""Fixtures of tests/test-sync-dotfiles-native.py: a stale tree and the mios-gen to run on it.
The cases themselves are in src/mios-rs/mios-tests/src/ssot_and_config/sync.rs."""
from __future__ import annotations

import json
import os
import shutil

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
MUSL = "x86_64-unknown-linux-musl"


def native_gen():
    """The mios-gen under test: MIOS_GEN_BIN, else this tree's tools/native build (under CARGO_TARGET_DIR
    or tools/native/target), else mios-gen on PATH, else the installed one; None when there is none."""
    override = os.environ.get("MIOS_GEN_BIN")
    if override:
        return override if os.access(override, os.X_OK) else None
    target = os.environ.get("CARGO_TARGET_DIR") or os.path.join(ROOT, "tools", "native", "target")
    cands = [os.path.join(target, *parts, "mios-gen")
             for parts in ((MUSL, "release"), (MUSL, "debug"), ("release",), ("debug",))]
    cands += [shutil.which("mios-gen") or "", "/usr/libexec/mios/mios-gen", "/usr/bin/mios-gen"]
    return next((c for c in cands if c and os.access(c, os.X_OK)), None)


DESKTOP_ONLY = ["window.customTitleBarVisibility", "window.titleBarStyle"]
UNREGISTERED = ["vscode_custom_css.policy"]
SSOT = {
    "workbench.colorTheme": "MiOS-Dev",
    "window.titleBarStyle": "custom",
    "window.customTitleBarVisibility": "never",
    "editor.fontSize": 15,
    "window.density.layout": "compact",
    "workbench.experimental.modernUI": True,
}
EDGE = '[theme.edge]\ncode_server_density = "compact"\ncode_server_modern_ui = true\n'
FWD_KEYS = '["web", "api"]'
PORTS = "[ports]\nstack_id = 0\nweb = 9100\napi = 9200\n[ai]\nendpoint = \"http://localhost:${MIOS_PORTS_API}/v1\"\n"
ENV_KEYS = '["MIOS_AI_ENDPOINT"]'
WORKSPACE = (
    "[workspace]\n"
    'root = "/workspaces"\n'
    'primary = "MiOS"\n'
    'devcontainer = ".devcontainer/devcontainer.json"\n'
    'repos = [{ name = "MiOS", url = "https://github.com/mios-dev/MiOS.git" }]\n'
)
HOST = '{ cpus = 8, memory = "32gb", storage = "64gb" }'
IDENTITY = '[identity]\nusername = "fx-user"\n'


def _toml(desktop_only, fwd_keys=FWD_KEYS, ports=PORTS, env_keys=ENV_KEYS, edge=EDGE, workspace=WORKSPACE,
          host=HOST, identity=IDENTITY):
    keys = "".join(f'    "{k}",\n' for k in desktop_only)
    unreg = "".join(f'    "{k}",\n' for k in UNREGISTERED)
    return ("[dotfiles.vscode]\n"
            f"desktop_only_keys = [\n{keys}]\n"
            "user_only_keys = []\n"
            f"unregistered_keys = [\n{unreg}]\n"
            'client_portable_surfaces = [".devcontainer/devcontainer.json", "x.code-workspace"]\n'
            'bootstrap_client_portable_surfaces = [".devcontainer/devcontainer.json"]\n'
            + "[dotfiles.devcontainer]\n"
            + (f"forward_port_keys = {fwd_keys}\n" if fwd_keys is not None else "")
            + (f"container_env_keys = {env_keys}\n" if env_keys is not None else "")
            + (f"host_requirements = {host}\n" if host is not None else "")
            + ports + edge + workspace + (identity or ""))


def _write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="") as fh:
        fh.write(text)


def _fixture(root, desktop_only=DESKTOP_ONLY):
    """A minimal MiOS root + a bootstrap sibling, each surface still carrying
    the whole profile plus a surface-only key that must survive."""
    _write(os.path.join(root, "usr/share/mios/mios.toml"), _toml(desktop_only))
    _write(os.path.join(root, ".dotfiles/vscode/settings.json"), json.dumps(SSOT, indent=2) + "\n")
    _write(os.path.join(root, ".dotfiles/code-server/settings.json"), json.dumps(SSOT, indent=2) + "\n")
    _write(os.path.join(root, "usr/share/mios/keybindings/vscode-settings.json"), "{}\n")
    stale = dict(SSOT, **{"vscode_custom_css.policy": True, "zenMode.showTabs": "none"})
    dev = {"name": "fx", "build": {"dockerfile": "Containerfile", "args": {"KEEP_ME": "preserved"}}, "containerEnv": {"MIOS_AI_ENDPOINT": "http://127.0.0.1:8080/v1", "MIOS_AI_ROLE": "builder"},
           "customizations": {"vscode": {"settings": stale}}, "forwardPorts": [8080, 11450]}
    _write(os.path.join(root, ".devcontainer/devcontainer.json"), json.dumps(dev, indent=2) + "\n")
    _write(os.path.join(root, "x.code-workspace"), json.dumps({"folders": [], "settings": stale}, indent=2) + "\n")
    boot = os.path.join(root, "..", "mios-bootstrap")
    _write(os.path.join(boot, ".devcontainer/devcontainer.json"), json.dumps(dev, indent=2) + "\n")
    return boot
