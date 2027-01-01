#!/usr/bin/env python3
# AI-hint: Strict OpenAI tool schemas and caller-owned function/custom namespace projection.
# AI-related: mios_mcp, mios_mcp_transport
"""Pure schema translation, split out of mios_mcp.py.

Schema conversion and request-local projection are pure over their input dicts.
A bounded diagnostic cache records only validated tool identities, never request
arguments, prompts, headers, credentials or tool results.
"""
from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Dict, Optional, Tuple

from collections import deque
import copy
import hashlib
import json
import logging
import threading

_CLIENT_TOOL_LOG = logging.getLogger("mios-agent-pipe.client-tools")
_CLIENT_TOOL_INVENTORIES = deque(maxlen=16)
_CLIENT_TOOL_INVENTORY_LOCK = threading.Lock()


def _log_client_tool_inventory(names, tools, choice):
    """Log bounded protocol identities once per catalog, without request data."""
    if not _CLIENT_TOOL_LOG.isEnabledFor(logging.INFO):
        return
    active = {tool["function"]["name"] for tool in tools}
    rows = [{"namespace": namespace[:128] if namespace is not None else None,
             "namespace_truncated": namespace is not None and len(namespace) > 128,
             "name": name, "engine_alias": alias, "engine_offered": alias in active}
            for alias, (namespace, name) in list(names.items())[:256]]
    # The fingerprint covers complete validated identities; only bounded names
    # enter the logger, and only bounded fingerprints remain in the cache.
    signature = hashlib.sha256(json.dumps(
        [list(names), sorted(active), choice], ensure_ascii=True).encode()).hexdigest()
    with _CLIENT_TOOL_INVENTORY_LOCK:
        if signature in _CLIENT_TOOL_INVENTORIES:
            return
        _CLIENT_TOOL_INVENTORIES.append(signature)
    _CLIENT_TOOL_LOG.info("Client tool projection inventory: %s", json.dumps({
        "fingerprint": signature, "declared_count": len(names),
        "engine_offered_count": len(active), "tool_choice": choice,
        "identity_map": rows, "truncated": len(names) > len(rows)},
        ensure_ascii=True, separators=(",", ":")))


# ---------------------------------------------------------------------------
# Strict OpenAI Function Schema Conversion
# ---------------------------------------------------------------------------

_VALID_JSON_TYPES = frozenset({"object", "array", "string", "number", "integer", "boolean", "null"})
_UNSUPPORTED_STRICT_KEYWORDS = frozenset({
    "not", "if", "then", "else", "patternProperties", "dependentSchemas",
    "dependentRequired", "dependencies", "prefixItems", "contains",
    "unevaluatedProperties", "unevaluatedItems", "propertyNames", "additionalItems",
})



def _json_pointer(segments: Tuple[str, ...]) -> str:
    if not segments:
        return ""
    return "/" + "/".join(seg.replace("~", "~0").replace("/", "~1") for seg in segments)


def _append_null_type(prop_val: dict) -> None:
    """Widen a strict property schema to accept null (type, enum, const, or anyOf)."""
    if "anyOf" in prop_val and isinstance(prop_val["anyOf"], list):
        if not any(isinstance(b, dict) and b.get("type") == "null" for b in prop_val["anyOf"]):
            prop_val["anyOf"] = list(prop_val["anyOf"]) + [{"type": "null"}]
        return
    if "oneOf" in prop_val and isinstance(prop_val["oneOf"], list):
        if not any(isinstance(b, dict) and b.get("type") == "null" for b in prop_val["oneOf"]):
            prop_val["oneOf"] = list(prop_val["oneOf"]) + [{"type": "null"}]
        return

    if "const" in prop_val and "enum" not in prop_val:
        const_val = prop_val.pop("const")
        prop_val["enum"] = [const_val] if const_val is None else [const_val, None]
    elif "enum" in prop_val and isinstance(prop_val["enum"], list):
        enum_vals = list(prop_val["enum"])
        if not any(v is None for v in enum_vals):
            enum_vals.append(None)
        prop_val["enum"] = enum_vals

    t = prop_val.get("type")
    if isinstance(t, str):
        if t != "null":
            prop_val["type"] = [t, "null"]
    elif isinstance(t, list):
        if "null" not in t:
            prop_val["type"] = list(t) + ["null"]
    elif "enum" not in prop_val:
        prop_val["type"] = ["object", "null"]




def make_schema_strict(schema: Optional[dict]) -> dict:
    """Convert an arbitrary JSON Schema (such as an MCP tool inputSchema) into
    a strict OpenAI function parameter definition.
    - Ensures root type is 'object'
    - Ensures all properties are listed in 'required'
    - Widens optional properties with 'null' type
    - Sets 'additionalProperties: False'
    - Recursively processes nested objects and arrays."""
    if not isinstance(schema, dict) or not schema:
        return {"type": "object", "properties": {}, "required": [], "additionalProperties": False}

    s = dict(schema)
    stype = s.get("type")

    types = stype if isinstance(stype, list) else [stype]
    if "object" in types or ("properties" in s) or stype is None:
        if "object" not in types:
            s["type"] = "object"
        properties = s.get("properties") or {}
        if not isinstance(properties, dict):
            properties = {}
        s["properties"] = dict(properties)

        required = s.get("required") or []
        if not isinstance(required, list):
            required = []
        new_required = list(required)

        for prop_name, prop_val in s["properties"].items():
            if isinstance(prop_val, dict):
                prop_val = make_schema_strict(prop_val)
                s["properties"][prop_name] = prop_val
                if prop_name not in required:
                    new_required.append(prop_name)
                    t = prop_val.get("type")
                    if isinstance(t, str):
                        if t != "null":
                            prop_val["type"] = [t, "null"]
                    elif isinstance(t, list):
                        if "null" not in t:
                            prop_val["type"] = list(t) + ["null"]
                    else:
                        prop_val["type"] = ["object", "null"]
                    enum = prop_val.get("enum")
                    if isinstance(enum, list) and None not in enum:
                        # A null type alone cannot admit null when enum is present.
                        prop_val["enum"] = [*enum, None]
            else:
                prop_val = {"type": ["string", "null"]}
                s["properties"][prop_name] = prop_val
                if prop_name not in required:
                    new_required.append(prop_name)

        s["required"] = new_required
        s["additionalProperties"] = False

    if "array" in types:
        items = s.get("items")
        if isinstance(items, dict):
            s["items"] = make_schema_strict(items)

    return s

class McpWireContractError(ValueError):
    """The admitted MCP input schema or arguments cannot be validated."""


def canonical_mcp_arguments(schema, arguments, *, from_model=False):
    """Validate the original MCP contract; no remote schema resolution.

    The strict model projection requires optional keys. Only a model-origin
    call may turn top-level null in a plainly non-null optional field back
    into absence. Explicit nulls that might be meaningful stay untouched.
    """
    from jsonschema import Draft202012Validator
    from referencing import Registry

    if not isinstance(schema, dict) or not isinstance(arguments, dict):
        raise McpWireContractError("MCP input schema and arguments must be objects")
    if schema.get("$schema", "https://json-schema.org/draft/2020-12/schema") != "https://json-schema.org/draft/2020-12/schema":
        raise McpWireContractError("Unsupported MCP input schema dialect")
    try:
        Draft202012Validator.check_schema(schema)
        validator = Draft202012Validator(schema, registry=Registry())
        wire = dict(arguments)
        properties = schema.get("properties", {})
        required = set(schema.get("required", ()))
        simple_types = {"array", "boolean", "integer", "number", "object", "string"}
        if from_model:
            for key, value in arguments.items():
                child = properties.get(key)
                if value is not None or key in required or not isinstance(child, dict):
                    continue
                declared = child.get("type")
                types = declared if isinstance(declared, list) else [declared]
                if types and all(isinstance(t, str) and t in simple_types for t in types):
                    del wire[key]
        # Validate the original (not OpenAI-projected) schema before transport.
        # Do not include object contents, remote identifiers or schema text in errors.
        if json.loads(json.dumps(wire, allow_nan=False)) != wire:
            raise McpWireContractError("MCP arguments must be JSON values")
        if not validator.is_valid(wire):
            raise McpWireContractError("MCP arguments violate the admitted input schema")
        return wire
    except McpWireContractError:
        raise
    except Exception:
        raise McpWireContractError("MCP input contract could not be validated") from None


# Alias for backward compatibility
_make_schema_strict = make_schema_strict

class StrictSchemaProjectionError(ValueError):
    """Raised when a canonical JSON Schema cannot be projected or validated fail-closed."""

    def __init__(self, reason: str, pointer: str = "", *, status: str = "unsupported"):
        self.reason = reason
        self.pointer = pointer
        self.status = status
        super().__init__(f"{reason} (at {pointer or '/'})")


def _value_matches_json_type(value: Any, json_type: str) -> bool:
    if json_type == "null":
        return value is None
    if json_type == "boolean":
        return isinstance(value, bool)
    if json_type == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if json_type == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if json_type == "string":
        return isinstance(value, str)
    if json_type == "array":
        return isinstance(value, list)
    if json_type == "object":
        return isinstance(value, dict)
    return False


def _json_equal(left: Any, right: Any) -> bool:
    """JSON Schema equality where True != 1 and False != 0."""
    if isinstance(left, bool) != isinstance(right, bool):
        return False
    if type(left) is not type(right) and not (
        isinstance(left, (int, float)) and isinstance(right, (int, float))
        and not isinstance(left, bool) and not isinstance(right, bool)
    ):
        return False
    if isinstance(left, dict):
        return (
            set(left.keys()) == set(right.keys())
            and all(_json_equal(left[k], right[k]) for k in left)
        )
    if isinstance(left, list):
        return len(left) == len(right) and all(_json_equal(a, b) for a, b in zip(left, right))
    return left == right


def _is_canonically_nullable(schema: dict) -> bool:
    """Return True iff JSON `null` is already accepted by this resolved canonical schema."""
    if "anyOf" in schema and isinstance(schema["anyOf"], list):
        return any(isinstance(b, dict) and _is_canonically_nullable(b) for b in schema["anyOf"])
    if "oneOf" in schema and isinstance(schema["oneOf"], list):
        return sum(1 for b in schema["oneOf"] if isinstance(b, dict) and _is_canonically_nullable(b)) == 1
    if "const" in schema:
        if schema["const"] is not None:
            return False
    if "enum" in schema and isinstance(schema["enum"], list):
        if not any(v is None for v in schema["enum"]):
            return False
    stype = schema.get("type")
    if stype is None:
        return "enum" in schema or ("const" in schema and schema["const"] is None)
    if isinstance(stype, str):
        return stype == "null"
    if isinstance(stype, list):
        return "null" in stype
    return False


def _decode_local_ref(ref: str, root: dict, pointer: str) -> dict:
    if not isinstance(ref, str) or not ref:
        raise StrictSchemaProjectionError("malformed $ref: must be a non-empty string", pointer)
    if ref == "#":
        raise StrictSchemaProjectionError("cyclic $ref '#' references root", pointer)
    if not ref.startswith("#/"):
        raise StrictSchemaProjectionError(
            "external or non-local $ref is not permitted (no network/file access)", pointer
        )
    raw_segments = ref[2:].split("/")
    target: Any = root
    for raw in raw_segments:
        i = 0
        decoded_chars = []
        while i < len(raw):
            ch = raw[i]
            if ch == "~":
                if i + 1 >= len(raw) or raw[i + 1] not in ("0", "1"):
                    raise StrictSchemaProjectionError(f"malformed JSON Pointer escape in $ref '{ref}'", pointer)
                decoded_chars.append("~" if raw[i + 1] == "0" else "/")
                i += 2
            else:
                decoded_chars.append(ch)
                i += 1
        key = "".join(decoded_chars)
        if isinstance(target, dict) and key in target:
            target = target[key]
        else:
            raise StrictSchemaProjectionError(f"unresolved local $ref '{ref}'", pointer)
    if not isinstance(target, dict):
        raise StrictSchemaProjectionError(f"local $ref '{ref}' does not target a schema object", pointer)
    return target


def _normalize_by_adapter(value: Any, adapter: Any) -> Any:
    if adapter is None:
        return value
    kind = adapter.get("kind")
    if kind == "object" and isinstance(value, dict):
        omitted = adapter["omitted_null_keys"]
        children = adapter["children"]
        out = {}
        for k, v in value.items():
            if v is None and k in omitted:
                continue
            out[k] = _normalize_by_adapter(v, children.get(k))
        return out
    if kind == "array" and isinstance(value, list):
        item_adapter = adapter.get("items")
        return [_normalize_by_adapter(el, item_adapter) for el in value]
    if kind == "union":
        for branch_schema, branch_adapter in adapter["branches"]:
            if _matches_projected_branch(value, branch_schema):
                return _normalize_by_adapter(value, branch_adapter)
        return value
    return value


def _matches_projected_branch(value: Any, schema: dict) -> bool:
    if not isinstance(schema, dict):
        return False
    stype = schema.get("type")
    if isinstance(stype, str):
        if not _value_matches_json_type(value, stype):
            return False
    elif isinstance(stype, list):
        if not any(_value_matches_json_type(value, t) for t in stype):
            return False
    if "enum" in schema and not any(_json_equal(value, cand) for cand in schema["enum"]):
        return False
    if "const" in schema and not _json_equal(value, schema["const"]):
        return False
    if isinstance(value, dict) and schema.get("type") == "object":
        props = schema.get("properties") or {}
        req = schema.get("required") or []
        if any(k not in value for k in req):
            return False
        if schema.get("additionalProperties") is False and any(k not in props for k in value):
            return False
    return True


def _validate_canonical_fallback(value: Any, schema: dict, root: dict, path: Tuple[str, ...] = (),
                                 active_refs: frozenset = frozenset()) -> None:
    if "$ref" in schema:
        ref = schema["$ref"]
        if ref in active_refs:
            raise StrictSchemaProjectionError(f"cyclic $ref '{ref}'", _json_pointer(path))
        target = _decode_local_ref(ref, root, _json_pointer(path))
        _validate_canonical_fallback(value, target, root, path, active_refs | {ref})
        return
    if "allOf" in schema:
        for branch in schema["allOf"]:
            _validate_canonical_fallback(value, branch, root, path, active_refs)
    if "anyOf" in schema:
        errors = []
        for branch in schema["anyOf"]:
            try:
                _validate_canonical_fallback(value, branch, root, path, active_refs)
                break
            except StrictSchemaProjectionError as exc:
                errors.append(exc)
        else:
            raise StrictSchemaProjectionError("value did not match any anyOf branch", _json_pointer(path))
    if "oneOf" in schema:
        matched = 0
        for branch in schema["oneOf"]:
            try:
                _validate_canonical_fallback(value, branch, root, path, active_refs)
                matched += 1
            except StrictSchemaProjectionError:
                pass
        if matched != 1:
            raise StrictSchemaProjectionError(
                f"value matched {matched} oneOf branches (expected 1)", _json_pointer(path)
            )
    stype = schema.get("type")
    if isinstance(stype, str):
        if not _value_matches_json_type(value, stype):
            raise StrictSchemaProjectionError(f"expected type '{stype}'", _json_pointer(path))
    elif isinstance(stype, list):
        if not any(_value_matches_json_type(value, t) for t in stype):
            raise StrictSchemaProjectionError(f"expected type in {stype}", _json_pointer(path))
    if "enum" in schema:
        if not any(_json_equal(value, cand) for cand in schema["enum"]):
            raise StrictSchemaProjectionError("value is not in canonical enum", _json_pointer(path))
    if "const" in schema:
        if not _json_equal(value, schema["const"]):
            raise StrictSchemaProjectionError("value does not match canonical const", _json_pointer(path))
    if isinstance(value, dict):
        props = schema.get("properties") or {}
        for req_key in schema.get("required") or []:
            if req_key not in value:
                raise StrictSchemaProjectionError(f"missing required property '{req_key}'", _json_pointer(path + (req_key,)))
        addl = schema.get("additionalProperties", True)
        for k, v in value.items():
            if k in props:
                _validate_canonical_fallback(v, props[k], root, path + (k,), active_refs)
            elif addl is False:
                raise StrictSchemaProjectionError(f"additional property '{k}' is not allowed", _json_pointer(path + (k,)))
    elif isinstance(value, list) and isinstance(schema.get("items"), dict):
        for idx, el in enumerate(value):
            _validate_canonical_fallback(el, schema["items"], root, path + (str(idx),), active_refs)


@dataclass(frozen=True)
class StrictSchemaProjection:
    """Result of compiling a canonical JSON Schema 2020-12 contract to the OpenAI strict subset."""

    status: str  # "exact" | "adapted" | "unsupported"
    canonical_schema: Optional[dict]
    projected_schema: Optional[dict]
    omission_pointers: Tuple[str, ...] = ()
    reason: Optional[str] = None
    pointer: Optional[str] = None
    _adapter_tree: Any = None

    @property
    def ok(self) -> bool:
        return self.status in ("exact", "adapted") and self.projected_schema is not None

    def normalize_arguments(self, provider_args: dict) -> dict:
        """Reverse adapter-only null omissions without stripping canonically nullable values."""
        if not self.ok:
            raise StrictSchemaProjectionError(
                self.reason or "cannot normalize arguments for unsupported schema",
                self.pointer or "",
            )
        if not isinstance(provider_args, dict):
            raise StrictSchemaProjectionError("provider arguments must be a JSON object", "")
        return _normalize_by_adapter(copy.deepcopy(provider_args), self._adapter_tree)

    def validate_canonical(self, arguments: dict) -> None:
        """Validate normalized arguments against the untouched canonical JSON Schema."""
        if not self.ok or self.canonical_schema is None:
            raise StrictSchemaProjectionError(
                self.reason or "cannot validate arguments for unsupported schema",
                self.pointer or "",
            )
        if not isinstance(arguments, dict):
            raise StrictSchemaProjectionError("arguments must be a JSON object", "")
        try:
            import jsonschema
            from referencing import Registry

            def _deny_remote(uri: str):
                raise StrictSchemaProjectionError(f"remote schema retrieval denied: {uri}", "")

            validator = jsonschema.Draft202012Validator(
                self.canonical_schema,
                registry=Registry(retrieve=_deny_remote),
            )
            err = next(iter(validator.iter_errors(arguments)), None)
            if err is not None:
                ptr = _json_pointer(tuple(str(p) for p in err.absolute_path))
                raise StrictSchemaProjectionError(err.message, ptr, status="invalid_arguments")
        except ImportError:
            _validate_canonical_fallback(arguments, self.canonical_schema, self.canonical_schema)

    def normalize_and_validate(self, provider_args: dict) -> dict:
        """Normalize provider output using reversible adapter metadata and validate canonically."""
        normalized = self.normalize_arguments(provider_args)
        self.validate_canonical(normalized)
        return normalized


def _merge_allof_objects(branches: list, path: Tuple[str, ...]) -> dict:
    """Merge compatible object branches of an allOf into a single canonical object schema."""
    allowed_keys = frozenset({"type", "properties", "required", "additionalProperties", "description", "title", "$defs", "definitions"})
    merged_props: Dict[str, Any] = {}
    merged_req: list = []
    merged_desc: Optional[str] = None
    addl_false = False
    for idx, b in enumerate(branches):
        bpath = path + ("allOf", str(idx))
        if not isinstance(b, dict):
            raise StrictSchemaProjectionError("allOf branch must be a schema object", _json_pointer(bpath))
        for kw in sorted(_UNSUPPORTED_STRICT_KEYWORDS):
            if kw in b:
                raise StrictSchemaProjectionError(f"unsupported keyword '{kw}'", _json_pointer(bpath + (kw,)))
        btype = b.get("type")
        if btype is not None and btype != "object":
            raise StrictSchemaProjectionError("unsupported non-object allOf composition", _json_pointer(bpath))
        if any(k in b for k in ("anyOf", "oneOf", "allOf", "enum", "const")):
            raise StrictSchemaProjectionError("unsupported nested composition inside allOf", _json_pointer(bpath))
        extra_keys = sorted(k for k in b if k not in allowed_keys)
        if extra_keys:
            raise StrictSchemaProjectionError(
                f"unsupported keyword '{extra_keys[0]}' inside allOf branch",
                _json_pointer(bpath + (extra_keys[0],)),
            )
        if "additionalProperties" in b:
            if b["additionalProperties"] is False:
                addl_false = True
            else:
                raise StrictSchemaProjectionError(
                    "unsupported additionalProperties inside allOf",
                    _json_pointer(bpath + ("additionalProperties",)),
                )
        props = b.get("properties", {})
        if not isinstance(props, dict):
            raise StrictSchemaProjectionError("properties must be an object", _json_pointer(bpath + ("properties",)))
        for k, v in props.items():
            if k in merged_props and merged_props[k] != v:
                raise StrictSchemaProjectionError(
                    f"conflicting property '{k}' across allOf branches",
                    _json_pointer(bpath + ("properties", k)),
                )
            merged_props[k] = v
        req = b.get("required", [])
        if not isinstance(req, list) or any(not isinstance(r, str) for r in req):
            raise StrictSchemaProjectionError("required must be a list of strings", _json_pointer(bpath + ("required",)))
        for r in req:
            if r not in merged_req:
                merged_req.append(r)
        if merged_desc is None and isinstance(b.get("description"), str):
            merged_desc = b["description"]
    merged: Dict[str, Any] = {"type": "object", "properties": merged_props, "required": merged_req}
    for idx, b in enumerate(branches):
        if b.get("additionalProperties") is False:
            branch_props = b.get("properties", {})
            foreign = [k for k in merged_props if k not in branch_props]
            if foreign:
                raise StrictSchemaProjectionError(
                    f"allOf branch additionalProperties: false conflicts with sibling property '{foreign[0]}'",
                    _json_pointer(path + ("allOf", str(idx), "additionalProperties")),
                )
    if addl_false:
        merged["additionalProperties"] = False
    if merged_desc is not None:
        merged["description"] = merged_desc
    return merged


def project_strict_schema(
    schema: Optional[dict],
    *,
    max_depth: int = 32,
    max_nodes: int = 512,
    fail_closed: bool = False,
) -> StrictSchemaProjection:
    """Compile a canonical JSON Schema 2020-12 object into the OpenAI strict subset.

    - Absent schema (`None` or `{}`) compiles cleanly to an empty strict object (`exact`).
    - Malformed schemas, external/cyclic `$ref`s, depth/size overflows, and unrepresentable
      keywords fail closed with `status='unsupported'`, reason, and RFC 6901 JSON Pointer
      (or raise `StrictSchemaProjectionError` when `fail_closed=True`).
    - Reversible adapter metadata records only adapter-synthesized null omissions, keeping
      canonically nullable properties distinct from omitted optional properties.
    """
    if schema is None or (isinstance(schema, dict) and len(schema) == 0):
        empty = {"type": "object", "properties": {}, "required": [], "additionalProperties": False}
        return StrictSchemaProjection(
            status="exact",
            canonical_schema=copy.deepcopy(empty),
            projected_schema=copy.deepcopy(empty),
            omission_pointers=(),
            _adapter_tree={"kind": "object", "omitted_null_keys": frozenset(), "children": {}},
        )

    if not isinstance(schema, dict):
        err = StrictSchemaProjectionError("schema must be a JSON object", "")
        if fail_closed:
            raise err
        return StrictSchemaProjection(
            status="unsupported", canonical_schema=None, projected_schema=None,
            reason=err.reason, pointer=err.pointer,
        )

    canonical_root = copy.deepcopy(schema)
    node_count = 0
    adapted = False
    omission_pointers: list = []

    def _validate_defs(container: dict, base_path: Tuple[str, ...]) -> None:
        for kw in ("$defs", "definitions"):
            if kw in container:
                defs_obj = container[kw]
                if not isinstance(defs_obj, dict):
                    raise StrictSchemaProjectionError(f"{kw} must be an object", _json_pointer(base_path + (kw,)))
                for dk, dv in defs_obj.items():
                    if not isinstance(dv, dict):
                        raise StrictSchemaProjectionError(
                            f"{kw} entry '{dk}' must be a schema object",
                            _json_pointer(base_path + (kw, dk)),
                        )

    def _compile(node: Any, path: Tuple[str, ...], depth: int, active_refs: frozenset,
                 *, root: bool = False) -> Tuple[dict, Any, dict]:
        nonlocal node_count, adapted
        if depth > max_depth:
            raise StrictSchemaProjectionError(f"schema depth exceeds limit ({max_depth})", _json_pointer(path))
        node_count += 1
        if node_count > max_nodes:
            raise StrictSchemaProjectionError(f"schema size exceeds node limit ({max_nodes})", _json_pointer(path))
        if not isinstance(node, dict):
            raise StrictSchemaProjectionError("schema node must be a JSON object", _json_pointer(path))

        for kw in sorted(_UNSUPPORTED_STRICT_KEYWORDS):
            if kw in node:
                raise StrictSchemaProjectionError(f"unsupported keyword '{kw}'", _json_pointer(path + (kw,)))

        _validate_defs(node, path)

        if "$ref" in node:
            ref = node["$ref"]
            ref_ptr = _json_pointer(path + ("$ref",))
            if not isinstance(ref, str):
                raise StrictSchemaProjectionError("$ref must be a string", ref_ptr)
            if ref in active_refs:
                raise StrictSchemaProjectionError(f"cyclic $ref '{ref}'", ref_ptr)
            target = _decode_local_ref(ref, canonical_root, ref_ptr)
            disallowed_siblings = [
                k for k in node
                if k not in ("$ref", "description", "title", "default", "$defs", "definitions")
            ]
            if disallowed_siblings:
                raise StrictSchemaProjectionError(
                    f"unsupported sibling keyword '{disallowed_siblings[0]}' alongside $ref",
                    _json_pointer(path + (disallowed_siblings[0],)),
                )
            adapted = True
            proj, adp, resolved = _compile(target, path, depth + 1, active_refs | {ref}, root=root)
            if "description" in node and isinstance(node["description"], str) and "description" not in proj:
                proj["description"] = node["description"]
            return proj, adp, resolved

        if "allOf" in node:
            branches = node["allOf"]
            if not isinstance(branches, list) or not branches:
                raise StrictSchemaProjectionError("allOf must be a non-empty array", _json_pointer(path + ("allOf",)))
            resolved_branches = []
            for idx, b in enumerate(branches):
                bpath = path + ("allOf", str(idx))
                if not isinstance(b, dict):
                    raise StrictSchemaProjectionError("allOf branch must be an object", _json_pointer(bpath))
                seen_branch_refs = set(active_refs)
                while isinstance(b, dict) and "$ref" in b:
                    ref = b["$ref"]
                    if not isinstance(ref, str):
                        raise StrictSchemaProjectionError("$ref must be a string", _json_pointer(bpath + ("$ref",)))
                    if ref in seen_branch_refs:
                        raise StrictSchemaProjectionError(f"cyclic $ref '{ref}'", _json_pointer(bpath + ("$ref",)))
                    seen_branch_refs.add(ref)
                    b = _decode_local_ref(ref, canonical_root, _json_pointer(bpath + ("$ref",)))
                resolved_branches.append(b)
            merged = _merge_allof_objects(resolved_branches, path)
            for k in ("description", "title"):
                if k in node and k not in merged:
                    merged[k] = node[k]
            adapted = True
            return _compile(merged, path, depth + 1, active_refs, root=root)

        if "anyOf" in node or "oneOf" in node:
            kw = "anyOf" if "anyOf" in node else "oneOf"
            if root:
                raise StrictSchemaProjectionError(
                    f"root schema cannot use top-level {kw} in OpenAI strict mode",
                    _json_pointer(path + (kw,)),
                )
            branches = node[kw]
            if not isinstance(branches, list) or not branches:
                raise StrictSchemaProjectionError(f"{kw} must be a non-empty array", _json_pointer(path + (kw,)))
            if kw == "oneOf":
                adapted = True
            proj_branches = []
            adp_branches = []
            for idx, b in enumerate(branches):
                bp, ba, _ = _compile(b, path + (kw, str(idx)), depth + 1, active_refs)
                proj_branches.append(bp)
                adp_branches.append((bp, ba))
            out: Dict[str, Any] = {"anyOf": proj_branches}
            if isinstance(node.get("description"), str):
                out["description"] = node["description"]
            return out, {"kind": "union", "branches": adp_branches}, node

        stype = node.get("type")
        if stype is not None:
            if isinstance(stype, str):
                if stype not in _VALID_JSON_TYPES:
                    raise StrictSchemaProjectionError(f"invalid JSON Schema type '{stype}'", _json_pointer(path + ("type",)))
            elif isinstance(stype, list):
                if not stype or not all(isinstance(t, str) and t in _VALID_JSON_TYPES for t in stype):
                    raise StrictSchemaProjectionError("invalid JSON Schema type union", _json_pointer(path + ("type",)))
            else:
                raise StrictSchemaProjectionError("JSON Schema type must be a string or array", _json_pointer(path + ("type",)))

        if "enum" in node:
            enum_vals = node["enum"]
            if not isinstance(enum_vals, list) or not enum_vals:
                raise StrictSchemaProjectionError("enum must be a non-empty array", _json_pointer(path + ("enum",)))

        if root:
            if stype not in (None, "object"):
                raise StrictSchemaProjectionError("root schema must describe an object", _json_pointer(path + ("type",)))

        is_object = (
            root
            or stype == "object"
            or (isinstance(stype, list) and "object" in stype)
            or "properties" in node
        )
        if is_object:
            if isinstance(stype, list) and len(stype) > 1:
                non_null = [t for t in stype if t != "null"]
                if non_null != ["object"]:
                    raise StrictSchemaProjectionError(
                        "mixed object type union requires explicit anyOf", _json_pointer(path + ("type",))
                    )
            props = node.get("properties", {})
            if not isinstance(props, dict):
                raise StrictSchemaProjectionError("properties must be an object", _json_pointer(path + ("properties",)))
            req = node.get("required", [])
            if (not isinstance(req, list) or any(not isinstance(k, str) for k in req)
                    or len(set(req)) != len(req)):
                raise StrictSchemaProjectionError("required must be a list of unique property names", _json_pointer(path + ("required",)))
            for k in req:
                if k not in props:
                    raise StrictSchemaProjectionError(
                        f"required property '{k}' is not declared in properties",
                        _json_pointer(path + ("required",)),
                    )
            if "additionalProperties" in node:
                if node["additionalProperties"] is not False:
                    raise StrictSchemaProjectionError(
                        "strict mode cannot represent open additionalProperties",
                        _json_pointer(path + ("additionalProperties",)),
                    )
            else:
                adapted = True

            proj_props: Dict[str, Any] = {}
            child_adapters: Dict[str, Any] = {}
            omitted_null_keys = set()
            proj_required = list(req)

            for prop_name, prop_schema in props.items():
                prop_path = path + ("properties", prop_name)
                if not isinstance(prop_schema, dict):
                    raise StrictSchemaProjectionError(
                        f"property '{prop_name}' schema must be an object", _json_pointer(prop_path)
                    )
                p_proj, p_adp, p_resolved = _compile(prop_schema, prop_path, depth + 1, active_refs)
                if prop_name not in req:
                    adapted = True
                    proj_required.append(prop_name)
                    if not _is_canonically_nullable(p_resolved):
                        omitted_null_keys.add(prop_name)
                        omission_pointers.append(_json_pointer(prop_path))
                        _append_null_type(p_proj)
                proj_props[prop_name] = p_proj
                if p_adp is not None:
                    child_adapters[prop_name] = p_adp

            out_obj = {
                k: copy.deepcopy(v)
                for k, v in node.items()
                if k not in ("$defs", "definitions", "properties", "required", "additionalProperties")
            }
            out_obj["type"] = stype if isinstance(stype, list) else "object"
            out_obj["properties"] = proj_props
            out_obj["required"] = proj_required
            out_obj["additionalProperties"] = False
            adapter = {
                "kind": "object",
                "omitted_null_keys": frozenset(omitted_null_keys),
                "children": child_adapters,
            }
            return out_obj, adapter, node

        if stype == "array" or "items" in node:
            if "items" not in node:
                raise StrictSchemaProjectionError("array schema must declare items in strict mode", _json_pointer(path))
            items_schema = node["items"]
            if not isinstance(items_schema, dict):
                raise StrictSchemaProjectionError("array items must be a schema object", _json_pointer(path + ("items",)))
            item_proj, item_adp, _ = _compile(items_schema, path + ("items",), depth + 1, active_refs)
            out_arr = {
                k: copy.deepcopy(v)
                for k, v in node.items()
                if k not in ("$defs", "definitions", "items")
            }
            out_arr["type"] = stype or "array"
            out_arr["items"] = item_proj
            return out_arr, ({"kind": "array", "items": item_adp} if item_adp is not None else None), node

        if stype is None and "enum" not in node and "const" not in node:
            raise StrictSchemaProjectionError("schema node requires an explicit type, enum, or const", _json_pointer(path))

        out_scalar = {
            k: copy.deepcopy(v) for k, v in node.items() if k not in ("$defs", "definitions")
        }
        return out_scalar, None, node

    try:
        projected, adapter_tree, _ = _compile(canonical_root, (), 0, frozenset(), root=True)
    except StrictSchemaProjectionError as err:
        if fail_closed:
            raise
        return StrictSchemaProjection(
            status="unsupported",
            canonical_schema=canonical_root,
            projected_schema=None,
            omission_pointers=(),
            reason=err.reason,
            pointer=err.pointer,
        )

    return StrictSchemaProjection(
        status="adapted" if adapted else "exact",
        canonical_schema=canonical_root,
        projected_schema=projected,
        omission_pointers=tuple(sorted(omission_pointers)),
        _adapter_tree=adapter_tree,
    )


def convert_mcp_to_openai_schema_strict(
    mcp_tool: dict,
    server_id: str = "",
    *,
    max_depth: int = 32,
    max_nodes: int = 512,
) -> Tuple[dict, StrictSchemaProjection]:
    """Fail-closed MCP-to-OpenAI strict tool projection returning (openai_tool, projection).

    Rejects malformed or unrepresentable inputSchema contracts with
    StrictSchemaProjectionError (including RFC 6901 JSON Pointer) before dispatch.
    """
    if not isinstance(mcp_tool, dict):
        raise StrictSchemaProjectionError("mcp_tool must be an object", "")
    raw_name = str(mcp_tool.get("name") or "").strip()
    if not raw_name:
        raise StrictSchemaProjectionError("mcp_tool requires a non-empty name", "/name")
    if server_id and not raw_name.startswith(f"mcp.{server_id}."):
        tool_name = raw_name if raw_name.startswith("mcp.") else f"mcp.{server_id}.{raw_name}"
    else:
        tool_name = raw_name
    desc = mcp_tool.get("description") or f"MCP tool {tool_name}"
    input_schema = mcp_tool.get("inputSchema") if "inputSchema" in mcp_tool else None
    projection = project_strict_schema(
        input_schema, max_depth=max_depth, max_nodes=max_nodes, fail_closed=True
    )
    tool: Dict[str, Any] = {
        "type": "function",
        "function": {
            "name": tool_name,
            "description": desc,
            "strict": True,
            "parameters": projection.projected_schema,
        },
    }
    sid = server_id or mcp_tool.get("server_id")
    if sid:
        tool["x-mios-mcp-server"] = sid
    return tool, projection


# Alias for backward compatibility with existing agent-pipe modules
_mcp_tool_to_openai_tool = lambda key, info: convert_mcp_to_openai_schema(
    {"name": key, "description": info.get("description"), "inputSchema": info.get("inputSchema")},
    server_id=info.get("server_id", ""),
)




def convert_mcp_to_openai_schema(mcp_tool: dict, server_id: str = "") -> dict:
    """Convert an MCP tool definition (name, description, inputSchema) into a
    strict OpenAI function tool schema:
    {"type": "function", "function": {"name": ..., "description": ..., "parameters": ..., "strict": True}}"""
    raw_name = str(mcp_tool.get("name") or "").strip()
    if server_id and not raw_name.startswith(f"mcp.{server_id}."):
        if raw_name.startswith("mcp."):
            tool_name = raw_name
        else:
            tool_name = f"mcp.{server_id}.{raw_name}"
    else:
        tool_name = raw_name

    desc = mcp_tool.get("description") or f"MCP tool {tool_name}"
    input_schema = mcp_tool.get("inputSchema") or {}
    strict_parameters = make_schema_strict(input_schema)

    schema: Dict[str, Any] = {
        "type": "function",
        "function": {
            "name": tool_name,
            "description": desc,
            "strict": True,
            "parameters": strict_parameters,
        },
    }
    sid = server_id or mcp_tool.get("server_id")
    if sid:
        schema["x-mios-mcp-server"] = sid
    return schema

# Alias for backward compatibility with existing agent-pipe modules
def _mcp_tool_to_openai_tool(key, info):
    cached = info.get("_mios_openai_projection")
    if isinstance(cached, tuple) and cached[0] == key:
        return json.loads(cached[1])
    return convert_mcp_to_openai_schema(
        {"name": key, "description": info.get("description"), "inputSchema": info.get("inputSchema")},
        server_id=info.get("server_id", ""),
    )



class ClientToolSchemaError(ValueError):
    """A caller-owned tool cannot be represented without changing its contract."""

    def __init__(self, message, *, param="tools"):
        super().__init__(message)
        self.param = param


class ClientToolResponseError(ValueError):
    """An engine returned a tool outside the caller's declared tool set."""


_GRAMMAR_LIMITS = {"client_grammar_max_bytes": 16384, "client_grammar_lexer_fuel": 20000,
                   "client_grammar_cpu_seconds": 2, "client_grammar_memory_mb": 1024}


def _grammar_limits():
    """[agent_pipe] caps: matching cost grows with the square of a grammar's size."""
    try:
        from mios_pipe.kernel.config import _toml_section
        section = _toml_section("agent_pipe") or {}
    except Exception:  # noqa: BLE001 - config is optional; the defaults still cap
        section = {}
    limits = dict(_GRAMMAR_LIMITS)
    for key in limits:
        value = section.get(key)
        if isinstance(value, int) and not isinstance(value, bool) and value > 0:
            limits[key] = value
    return limits


def _engine_check(grammars, fuel):
    """Child side: {"status": "ok"}, or which grammar is invalid, or whose input does not match."""
    try:
        from llguidance import LLMatcher, LLParserLimits, LLTokenizer, TokenizerWrapper
    except ImportError:
        return {"status": "unavailable"}

    class ByteTokenizer:
        # Grammar acceptance uses bytes, independent of the inference vocabulary.
        eos_token_id = 256
        bos_token_id = None
        tokens = [bytes([i]) for i in range(256)] + [b"<eos>"]
        special_token_ids = [256]

        def __call__(self, value):
            return list(value.encode("utf-8") if isinstance(value, str) else value)

    tokenizer = LLTokenizer(TokenizerWrapper(ByteTokenizer()), slices=[])
    limits = LLParserLimits(verbose_errors=False, initial_lexer_fuel=fuel, step_lexer_fuel=fuel)
    for index, item in enumerate(grammars):
        try:
            compiled = getattr(LLMatcher, "grammar_from_" + item["syntax"])(item["definition"])
            matcher = LLMatcher(tokenizer, compiled, log_level=0, limits=limits)
            if matcher.is_error():
                raise ValueError("invalid grammar")
        except Exception:  # noqa: BLE001 -- the engine raises its own types
            return {"status": "grammar", "index": index}
        for value in item["inputs"]:
            run = matcher.deep_copy()
            if not (run.consume_tokens(list(value.encode("utf-8"))) and run.is_accepting()):
                return {"status": "input", "index": index}
    return {"status": "ok"}


def _grammar_child():
    """Entry point of the child: read one request, limit this process, answer on stdout."""
    import ctypes
    import json
    import resource
    import sys
    request = json.load(sys.stdin)
    # PR_SET_DUMPABLE=0: a refused grammar must not leave a core dump behind.
    ctypes.CDLL(None).prctl(4, 0, 0, 0, 0)
    seconds, size = request["seconds"], request["memory_mb"] * 1024 * 1024
    resource.setrlimit(resource.RLIMIT_CPU, (seconds, seconds))
    resource.setrlimit(resource.RLIMIT_AS, (size, size))
    json.dump(_engine_check(request["grammars"], request["fuel"]), sys.stdout)


def _check_grammars(grammars, limits):
    """Compile [{syntax, definition, inputs}] and match the inputs in one bounded child.

    A caller's grammar never runs in this process. The engine's own fuel does not
    bound every grammar: a few hundred bytes of terminals joined with "&" run for
    minutes and take gigabytes, so the kernel bounds the child. Returns the child's reply; a child
    that hit a limit or died counts as an invalid grammar."""
    import json
    import subprocess
    import sys
    if not grammars:
        return {"status": "ok"}
    seconds = limits["client_grammar_cpu_seconds"]
    request = {"grammars": grammars, "fuel": limits["client_grammar_lexer_fuel"],
               "seconds": seconds, "memory_mb": limits["client_grammar_memory_mb"]}
    try:
        # CPU time is the budget; the wall clock only ends a child that is stuck or starved.
        child = subprocess.run([sys.executable, "-I", __file__], input=json.dumps(request).encode(), env={},
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=seconds * 5 + 5)
        reply = json.loads(child.stdout) if child.returncode == 0 else None
    except (OSError, ValueError, subprocess.SubprocessError):
        reply = None
    return reply if isinstance(reply, dict) else {"status": "grammar"}


class _CustomToolFormat:
    """The shape of an official custom format; _check_grammars runs the engine on it."""

    def __init__(self, value, limits=None):
        self.limits = dict(limits or _grammar_limits())
        limits = self.limits
        self.grammar, self.definition_bytes = None, 0
        if value is None:
            return
        if not isinstance(value, dict):
            raise ClientToolSchemaError("custom format must be an object")
        if value.get("type") == "text" and set(value) == {"type"}:
            return
        if value.get("type") != "grammar":
            raise ClientToolSchemaError("unsupported custom input format")
        nested = "grammar" in value
        grammar = value.get("grammar", value)
        expected = {"syntax", "definition"} if nested else {"type", "syntax", "definition"}
        if nested and set(value) != {"type", "grammar"}:
            raise ClientToolSchemaError("invalid custom grammar format fields")
        if (not isinstance(grammar, dict) or set(grammar) != expected
                or grammar.get("syntax") not in ("lark", "regex")
                or not isinstance(grammar.get("definition"), str)
                or not grammar["definition"].strip() or "\x00" in grammar["definition"]):
            raise ClientToolSchemaError("custom grammar requires a supported syntax and nonempty definition")
        self.definition_bytes = len(grammar["definition"].encode("utf-8", "surrogatepass"))
        if self.definition_bytes > limits["client_grammar_max_bytes"]:
            raise ClientToolSchemaError("custom grammars exceed the size limit")
        self.grammar = {"syntax": grammar["syntax"], "definition": grammar["definition"]}

    @staticmethod
    def is_text(value):
        try:
            return isinstance(value, str) and value.encode("utf-8") is not None
        except UnicodeError:
            return False

    def accepts(self, value):
        if not self.is_text(value):
            return False
        return self.grammar is None or _check_grammars(
            [{**self.grammar, "inputs": [value]}], self.limits)["status"] == "ok"


class ClientToolProjection:
    """Request-local namespace projection for engines accepting flat functions.

    No tools are executed here. Caller schemas remain untouched; engine names are
    stable over the namespace/name pair and cannot collide with host-side verbs.
    Tool type, namespace and raw custom input survive both API surfaces.
    Custom grammars use the upstream Rust CFG engine; tools are never executed.
    """

    def __init__(self, body: dict):
        import copy
        import hashlib
        import json
        import re
        self.body = copy.deepcopy(body)
        self.names, self.reverse, self.kinds, self.formats = {}, {}, {}, {}
        self.stream_calls = {}
        self.stream_choices, self.stream_finished = set(), set()
        groups, flat = set(), []
        limits = _grammar_limits()
        tools = body.get("tools")
        if not isinstance(tools, list) or not tools:
            raise ClientToolSchemaError("tools must be a non-empty array")
        for tool_index, tool in enumerate(tools):
            if not isinstance(tool, dict):
                raise ClientToolSchemaError("each tool must be an object")
            namespace, children = None, [tool]
            if tool.get("type") == "namespace":
                namespace = tool.get("name")
                if (not isinstance(namespace, str) or not namespace.strip()
                        or any(ord(c) < 32 for c in namespace) or namespace in groups):
                    raise ClientToolSchemaError("namespace names must be unique non-empty strings")
                groups.add(namespace)
                children = tool.get("tools")
                if not isinstance(children, list) or not children:
                    raise ClientToolSchemaError("a namespace must contain function or custom tools")
            for child_index, child in enumerate(children):
                kind = child.get("type") if isinstance(child, dict) else None
                if kind not in ("function", "custom"):
                    # Report only a bounded protocol tag and numeric location:
                    # never serialize the definition, prompt, name or headers.
                    label = kind if isinstance(kind, str) and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", kind) else "<invalid>"
                    param = f"tools[{tool_index}]"
                    if namespace is not None:
                        param += f".tools[{child_index}]"
                    raise ClientToolSchemaError(
                        f"unsupported caller tool type '{label}'; this engine accepts function/custom tools",
                        param=param + ".type")
                definition = child.get(kind, child)
                if not isinstance(definition, dict):
                    raise ClientToolSchemaError("tool definition must be an object")
                if definition.get("description") is not None and not isinstance(definition["description"], str):
                    raise ClientToolSchemaError("tool description must be a string")
                name = definition.get("name")
                if not isinstance(name, str) or not re.fullmatch(r"[a-zA-Z0-9_.-]{1,128}", name):
                    raise ClientToolSchemaError("tool names must be valid OpenAI identifiers")
                key = (namespace, name)
                if key in self.reverse:
                    raise ClientToolSchemaError("duplicate tool in the same namespace")
                if (definition.get("defer_loading") or definition.get("async")
                        or definition.get("allowed_callers") not in (None, ["direct"])):
                    raise ClientToolSchemaError("this engine cannot preserve deferred, asynchronous or programmatic tools")
                # Keep the caller verb recognizable to the engine while a
                # 128-bit identity suffix separates namespaces and truncated names.
                leaf = name.rsplit("__", 1)[-1] or name
                stem = re.sub(r"[^a-zA-Z0-9_-]", "_", leaf)[:21]
                alias = "mios_tool_" + stem + "_" + hashlib.sha256(json.dumps(key).encode()).hexdigest()[:32]
                if alias in self.names:
                    raise ClientToolSchemaError("tool projection identity collision")
                self.names[alias], self.reverse[key], self.kinds[alias] = key, alias, kind
                if kind == "custom":
                    self.formats[alias] = _CustomToolFormat(definition.get("format"), limits)
                    # One allowance for the whole request, so many tools cannot multiply it.
                    limits["client_grammar_max_bytes"] -= self.formats[alias].definition_bytes
                    projected = {
                        "name": alias, "description": definition.get("description") or name,
                        "strict": True, "parameters": {"type": "object",
                            "properties": {"input": {"type": "string"}},
                            "required": ["input"], "additionalProperties": False}}
                    if definition.get("format"):
                        projected["description"] += "\nThe input must satisfy this custom format: " + json.dumps(
                            definition["format"], ensure_ascii=False)
                else:
                    parameters = definition.get("parameters", {"type": "object", "properties": {}})
                    self._validate_schema(parameters, root=True)
                    projected = {k: copy.deepcopy(v) for k, v in definition.items()
                                 if k in ("description", "parameters", "strict")}
                    projected["name"] = alias
                    projected.setdefault("parameters", copy.deepcopy(parameters))
                if namespace:
                    context = tool.get("description") or namespace
                    projected["description"] = f"{namespace}: {context}\n{projected.get('description') or name}"
                identity = json.dumps({"namespace": namespace, "name": name}, ensure_ascii=False)
                projected["description"] = f"Caller tool {identity}\n{projected.get('description') or name}"
                flat.append({"type": "function", "function": projected})
        self.body["tools"] = flat
        if "tool_choice" in self.body:
            self.body["tool_choice"] = self._choice(self.body["tool_choice"])
        history = {}
        for msg in self.body.get("messages") or []:
            if not isinstance(msg, dict):
                raise ClientToolSchemaError("messages must contain objects")
            for call in msg.get("tool_calls") or []:
                if not isinstance(call, dict) or call.get("type", "function") not in ("function", "custom"):
                    raise ClientToolSchemaError("history contains an invalid tool call")
                kind = call.get("type", "function")
                payload = call.get(kind)
                if not isinstance(payload, dict):
                    raise ClientToolSchemaError("history contains an invalid tool call")
                if ("namespace" in call and "namespace" in payload
                        and call["namespace"] != payload["namespace"]):
                    raise ClientToolSchemaError("history contains conflicting namespaces")
                ns = call.pop("namespace", payload.get("namespace"))
                payload.pop("namespace", None)
                alias = self._alias(payload.get("name"), ns)
                if self.kinds[alias] != kind:
                    raise ClientToolSchemaError("history tool type does not match its declaration")
                if kind == "custom":
                    value = payload.get("input")
                    if not _CustomToolFormat.is_text(value):
                        raise ClientToolSchemaError("history custom input does not satisfy its declared format")
                    history.setdefault(alias, []).append(value)
                    call.pop("custom")
                    call.update(type="function", function={"name": alias,
                        "arguments": json.dumps({"input": value}, ensure_ascii=False)})
                else:
                    payload["name"] = alias
        # One child, so one CPU and memory budget, for the whole request.
        reply = _check_grammars([{**fmt.grammar, "inputs": history.get(alias, [])}
                                 for alias, fmt in self.formats.items() if fmt.grammar], limits)
        if reply["status"] == "input":
            raise ClientToolSchemaError("history custom input does not satisfy its declared format")
        if reply["status"] == "unavailable":
            raise ClientToolSchemaError("the declared grammar validator dependency is unavailable")
        if reply["status"] != "ok":
            raise ClientToolSchemaError("custom grammar is invalid, unsupported or exceeds parser limits")
        _log_client_tool_inventory(self.names, self.body["tools"], self.body.get("tool_choice", "auto"))

    @staticmethod
    def _validate_schema(schema, *, root=False):
        if not isinstance(schema, dict):
            raise ClientToolSchemaError("function parameters must be a JSON Schema object")
        valid_types = {"object", "array", "string", "number", "integer", "boolean", "null"}
        kind = schema.get("type")
        if (kind is not None and not (
                isinstance(kind, str) and kind in valid_types
                or isinstance(kind, list) and kind and all(isinstance(k, str) and k in valid_types for k in kind))):
            raise ClientToolSchemaError("invalid JSON Schema type")
        if root and kind not in (None, "object"):
            raise ClientToolSchemaError("function parameters must describe an object")
        props = schema.get("properties", {})
        if not isinstance(props, dict):
            raise ClientToolSchemaError("JSON Schema properties must be an object")
        for value in props.values():
            ClientToolProjection._validate_schema(value)
        required = schema.get("required", [])
        if (not isinstance(required, list) or any(not isinstance(k, str) for k in required)
                or len(set(required)) != len(required) or any(k not in props for k in required)):
            raise ClientToolSchemaError("JSON Schema required must name declared properties")
        for keyword in ("allOf", "anyOf", "oneOf"):
            if keyword in schema:
                value = schema[keyword]
                if not isinstance(value, list) or not value:
                    raise ClientToolSchemaError(f"JSON Schema {keyword} must be a non-empty array")
                for item in value:
                    ClientToolProjection._validate_schema(item)
        for keyword in ("items", "not"):
            if keyword in schema:
                ClientToolProjection._validate_schema(schema[keyword])
        for keyword in ("$defs", "definitions"):
            if keyword in schema:
                if not isinstance(schema[keyword], dict):
                    raise ClientToolSchemaError(f"JSON Schema {keyword} must be an object")
                for value in schema[keyword].values():
                    ClientToolProjection._validate_schema(value)
        if "additionalProperties" in schema and not isinstance(schema["additionalProperties"], (bool, dict)):
            raise ClientToolSchemaError("invalid JSON Schema additionalProperties")
        if isinstance(schema.get("additionalProperties"), dict):
            ClientToolProjection._validate_schema(schema["additionalProperties"])
        if "$ref" in schema and not isinstance(schema["$ref"], str):
            raise ClientToolSchemaError("JSON Schema reference must be a string")

    def _alias(self, name, namespace=None):
        if not isinstance(name, str) or not name:
            raise ClientToolSchemaError("tool name is required")
        if namespace is not None:
            if not isinstance(namespace, str) or (namespace, name) not in self.reverse:
                raise ClientToolSchemaError("unknown namespace or tool")
            return self.reverse[(namespace, name)]
        if (None, name) in self.reverse:
            return self.reverse[(None, name)]
        qualified = [alias for (ns, leaf), alias in self.reverse.items()
                     if ns and f"{ns}.{leaf}" == name]
        if len(qualified) == 1:
            return qualified[0]
        raise ClientToolSchemaError("tool must identify its declared namespace")

    def _choice(self, choice):
        if isinstance(choice, str) and choice in ("none", "auto", "required"):
            return choice
        if not isinstance(choice, dict):
            raise ClientToolSchemaError("unsupported tool_choice")
        if choice.get("type") == "allowed_tools":
            allowed = choice.get("allowed_tools", choice)
            if not isinstance(allowed, dict) or allowed.get("mode") not in ("auto", "required"):
                raise ClientToolSchemaError("invalid allowed_tools choice")
            tools = allowed.get("tools")
            if not isinstance(tools, list) or not tools:
                raise ClientToolSchemaError("allowed_tools must contain declared tools")
            return {"type": "allowed_tools", "allowed_tools": {
                "mode": allowed["mode"], "tools": [self._choice(t) for t in tools]}}
        kind = choice.get("type")
        if kind not in ("function", "custom"):
            raise ClientToolSchemaError("tool_choice must target a function or custom tool")
        payload = choice.get(kind, choice)
        if not isinstance(payload, dict):
            raise ClientToolSchemaError("invalid tool choice")
        if ("namespace" in payload and "namespace" in choice
                and payload["namespace"] != choice["namespace"]):
            raise ClientToolSchemaError("tool_choice contains conflicting namespaces")
        namespace = payload.get("namespace", choice.get("namespace"))
        alias = self._alias(payload.get("name"), namespace)
        if self.kinds[alias] != kind:
            raise ClientToolSchemaError("tool_choice type does not match its declaration")
        return {"type": "function", "function": {"name": alias}}

    def _custom_input(self, alias, arguments):
        import json
        def pairs(items):
            result = {}
            for name, value in items:
                if name in result:
                    raise ValueError("duplicate custom input field")
                result[name] = value
            return result
        try:
            value = json.loads(arguments, object_pairs_hook=pairs)
            if not isinstance(value, dict) or set(value) != {"input"}:
                raise ValueError("invalid custom input wrapper")
            value = value["input"]
            if not self.formats[alias].accepts(value):
                raise ValueError("custom input violates its declared format")
            return value
        except Exception:
            raise ClientToolResponseError("engine custom input does not satisfy its declared format") from None

    def restore_call(self, call):
        import copy
        result = copy.deepcopy(call)
        fn = result.get("function")
        if (result.get("type", "function") != "function" or not isinstance(fn, dict)
                or fn.get("name") not in self.names):
            raise ClientToolResponseError("engine returned an undeclared function")
        alias = fn["name"]
        namespace, name = self.names[alias]
        if self.kinds[alias] == "custom":
            value = self._custom_input(alias, fn.get("arguments"))
            result.pop("function")
            result.update(type="custom", custom={"name": name, "input": value})
        else:
            fn["name"] = name
            fn.pop("namespace", None)
        result.pop("namespace", None)
        if namespace is not None:
            result["namespace"] = namespace
        return result

    def restore_completion(self, response):
        import copy
        result = copy.deepcopy(response)
        if not isinstance(result, dict) or not isinstance(result.get("choices"), list) or not result["choices"]:
            raise ClientToolResponseError("engine returned no completion")
        for choice in result["choices"]:
            message = choice.get("message")
            if not isinstance(message, dict) or not (message.get("tool_calls")
                    or isinstance(message.get("content"), str) and message["content"].strip()):
                raise ClientToolResponseError("engine returned no assistant output")
            if "tool_calls" in message:
                calls = [self.restore_call(c) for c in message["tool_calls"]]
                if any(c.get("type") == "custom" for c in calls) and choice.get("finish_reason") != "tool_calls":
                    raise ClientToolResponseError("engine did not acknowledge completion of its custom tool call")
                message["tool_calls"] = calls
        return result

    def restore_chunk(self, chunk):
        """Function deltas pass through; custom inputs wait for complete validated JSON."""
        import copy
        result = copy.deepcopy(chunk)
        for choice in result.get("choices") or []:
            choice_index = choice.get("index", 0)
            if choice_index in self.stream_finished:
                raise ClientToolResponseError("engine emitted tool data after completion")
            self.stream_choices.add(choice_index)
            finished = choice.get("finish_reason") is not None
            if finished:
                self.stream_finished.add(choice_index)
            delta = choice.get("delta") or {}
            calls = []
            for call in delta.get("tool_calls") or []:
                key = (choice_index, call.get("index", 0))
                state = self.stream_calls.setdefault(key, {"name": "", "sent": False, "call": {}})
                fn = call.get("function") or {}
                if state["sent"]:
                    if fn.get("name"):
                        raise ClientToolResponseError("engine changed an emitted function name")
                    calls.append(call)
                    continue
                pending = state["call"]
                pending.update({k: v for k, v in call.items() if k != "function"})
                pending_fn = pending.setdefault("function", {})
                state["name"] += fn.get("name") or ""
                if "arguments" in fn:
                    if not isinstance(fn["arguments"], str):
                        raise ClientToolResponseError("engine streamed malformed tool arguments")
                    pending_fn["arguments"] = pending_fn.get("arguments", "") + fn["arguments"]
                if state["name"] in self.names:
                    pending_fn["name"] = state["name"]
                    if self.kinds[state["name"]] == "function":
                        calls.append(self.restore_call(pending))
                        state["sent"] = True
                elif not any(name.startswith(state["name"]) for name in self.names):
                    raise ClientToolResponseError("engine streamed an undeclared function")
            if finished:
                for key, state in self.stream_calls.items():
                    if key[0] != choice_index or state["sent"]:
                        continue
                    alias = state["name"]
                    if alias not in self.names:
                        raise ClientToolResponseError("engine ended before identifying a declared tool")
                    if self.kinds[alias] != "custom" or choice["finish_reason"] != "tool_calls":
                        raise ClientToolResponseError("engine did not complete its custom tool call")
                    calls.append(self.restore_call(state["call"]))
                    state["sent"] = True
            if "tool_calls" in delta or calls:
                if calls:
                    delta["tool_calls"] = calls
                    choice["delta"] = delta
                else:
                    delta.pop("tool_calls", None)
        return result

    def validate_stream_end(self):
        if (not self.stream_choices or self.stream_choices != self.stream_finished
                or any(not state["sent"] for state in self.stream_calls.values())):
            raise ClientToolResponseError("tool stream ended without a completion acknowledgment")

    async def restore_sse(self, lines, model):
        """Translate SSE while validating custom formats off the event loop."""
        import asyncio
        import json
        data, done = [], False
        async def frame():
            nonlocal done
            value = "\n".join(data)
            data.clear()
            if not value:
                return None
            if value.strip() == "[DONE]":
                self.validate_stream_end()
                done = True
                return b"data: [DONE]\n\n"
            chunk = json.loads(value)
            if "error" in chunk:
                raise ClientToolResponseError("engine returned a stream error")
            mapped = await asyncio.to_thread(self.restore_chunk, chunk)
            mapped["model"] = model
            return ("data: " + json.dumps(mapped) + "\n\n").encode()
        async for line in lines:
            if line.startswith("data:"):
                data.append(line[5:].lstrip(" "))
            elif line == "":
                value = await frame()
                if value:
                    yield value
                if done:
                    return
        if data:
            value = await frame()
            if value:
                yield value
        self.validate_stream_end()


if __name__ == "__main__":
    _grammar_child()
