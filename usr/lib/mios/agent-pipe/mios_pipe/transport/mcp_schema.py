#!/usr/bin/env python3
# AI-hint: Strict OpenAI tool schemas and caller-owned function/custom namespace projection.
# AI-related: mios_mcp, mios_mcp_transport
"""Pure schema translation, split out of mios_mcp.py.

Schema conversion and request-local projection are pure over their input dicts.
A bounded diagnostic cache records only validated tool identities, never request
arguments, prompts, headers, credentials or tool results.
"""
from __future__ import annotations

from typing import Any, Dict, Optional

from collections import deque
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
