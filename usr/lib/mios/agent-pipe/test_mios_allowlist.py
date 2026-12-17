# AI-hint: Offline regression test for the Agent Pipe security host allowlist parser and SSOT wiring.
"""Run with ``python3 test_mios_allowlist.py``; no server or live service is imported."""

import ast
import tomllib
from pathlib import Path


_SERVER = Path(__file__).with_name("server.py")
_TREE = ast.parse(_SERVER.read_text(encoding="utf-8"))
_PARSER_NODE = next(
    node for node in _TREE.body
    if isinstance(node, ast.FunctionDef) and node.name == "_parse_allowlist_hosts"
)
_NAMESPACE = {}
exec(compile(ast.Module(body=[_PARSER_NODE], type_ignores=[]), str(_SERVER), "exec"), _NAMESPACE)
parse = _NAMESPACE["_parse_allowlist_hosts"]

assert parse(["localhost", "127.0.0.1", "::1", "MiOS-Hermes"]) == {
    "localhost", "127.0.0.1", "::1", "mios-hermes"
}, "valid TOML hosts and IP addresses normalize"
assert parse("localhost, mios-hermes") == {"localhost", "mios-hermes"}, \
    "valid environment CSV parses"
for malformed in (
    None, {}, [], ["localhost", 7], ["localhost", ""],
    ["localhost", "https://outside.example"], ["bad host"], ["-invalid"],
):
    assert parse(malformed) == set(), f"malformed allowlist fails closed: {malformed!r}"

_SOURCE = _SERVER.read_text(encoding="utf-8")
assert '(_toml_section("security") or {}).get("allowlist_hosts")' in _SOURCE, \
    "default allowlist reads the shared layered security TOML section"
assert 'os.environ.get("MIOS_SECURITY_ALLOWLIST_HOSTS", "").strip()' in _SOURCE, \
    "nonempty environment override remains supported"
assert "_ALLOWLIST_HOSTS = set(_DEFAULT_ALLOWLIST_HOSTS)" in _SOURCE, \
    "firewall receives only the validated allowlist"

_LEGACY = {
    "localhost", "127.0.0.1", "::1", "host.containers.internal",
    "mios-llm-light", "mios-open-webui", "mios-hermes", "mios-pgvector",
    "mios-forge", "mios-searxng", "mios-agents",
}
_REPO = _SERVER.parents[4]
_STOCK = set(tomllib.loads(
    (_REPO / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
)["security"]["allowlist_hosts"])
_PROJECTED = parse(list(_STOCK)) & _LEGACY
assert _PROJECTED == _STOCK & _LEGACY, "stock SSOT is projected under the legacy ceiling"
assert {"mios-crawl4ai", "mios-code-server"}.isdisjoint(_PROJECTED), \
    "stock SSOT additions cannot widen the previous server allowlist"
assert "mios-agents" not in _PROJECTED, "stock SSOT removal remains effective"
_EXPLICIT_OVERRIDE = parse("mios-hermes, , explicit-override.example,")
assert _EXPLICIT_OVERRIDE == {"mios-hermes", "explicit-override.example"}, \
    "valid nonempty environment override retains explicit host behavior"
assert '_DEFAULT_ALLOWLIST_HOSTS = _parse_allowlist_hosts(_env_allowlist)' in _SOURCE, \
    "environment override bypasses only the TOML fallback ceiling"
print("agent-pipe allowlist checks passed")
