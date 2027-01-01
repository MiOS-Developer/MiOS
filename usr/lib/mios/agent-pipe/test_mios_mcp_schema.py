#!/usr/bin/env python3
# AI-hint: Stdlib unit test for the strict OpenAI function-schema conversion of MCP tools (mios_mcp_schema).
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for mios_mcp_schema: the strict OpenAI function-schema contract."""
import json
import os
import resource
import subprocess
import sys
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import mios_mcp_schema as S


class StrictSchemaTests(unittest.TestCase):
    def test_empty_or_non_dict_yields_a_valid_empty_object(self):
        # A tool with no inputSchema still has to produce a schema the API accepts.
        for bad in ({}, None, [], "nope", 7):
            out = S.make_schema_strict(bad)
            self.assertEqual(out["type"], "object")
            self.assertEqual(out["properties"], {})
            self.assertEqual(out["required"], [])
            self.assertIs(out["additionalProperties"], False)

    def test_every_property_becomes_required(self):
        out = S.make_schema_strict({"type": "object", "properties": {"a": {"type": "string"},
                                                                    "b": {"type": "integer"}}})
        self.assertEqual(sorted(out["required"]), ["a", "b"])
        self.assertIs(out["additionalProperties"], False)

    def test_an_optional_property_is_widened_with_null(self):
        # Strict mode requires every key; optionality is expressed as a null union.
        out = S.make_schema_strict({"type": "object",
                                    "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
                                    "required": ["a"]})
        self.assertEqual(out["properties"]["a"]["type"], "string", "already-required stays narrow")
        self.assertEqual(out["properties"]["b"]["type"], ["string", "null"])

    def test_a_union_typed_optional_gains_null_once(self):
        out = S.make_schema_strict({"properties": {"b": {"type": ["string", "integer"]}}})
        self.assertEqual(out["properties"]["b"]["type"], ["string", "integer", "null"])
        out2 = S.make_schema_strict({"properties": {"b": {"type": ["string", "null"]}}})
        self.assertEqual(out2["properties"]["b"]["type"], ["string", "null"],
                         "null must not be appended twice")

    def test_a_typeless_optional_becomes_object_null(self):
        out = S.make_schema_strict({"properties": {"b": {"description": "no type"}}})
        self.assertEqual(out["properties"]["b"]["type"], ["object", "null"])

    def test_a_non_dict_property_value_is_replaced_not_crashed(self):
        out = S.make_schema_strict({"properties": {"b": "garbage"}})
        self.assertEqual(out["properties"]["b"], {"type": ["string", "null"]})
        self.assertIn("b", out["required"])

    def test_malformed_properties_and_required_do_not_propagate(self):
        out = S.make_schema_strict({"type": "object", "properties": "nope", "required": "nope"})
        self.assertEqual(out["properties"], {})
        self.assertEqual(out["required"], [])

    def test_recursion_reaches_nested_objects(self):
        out = S.make_schema_strict({"properties": {"outer": {"type": "object",
                                                             "properties": {"inner": {"type": "string"}}}}})
        inner = out["properties"]["outer"]
        self.assertIs(inner["additionalProperties"], False, "nested object must be strict too")
        self.assertIn("inner", inner["required"])

    def test_recursion_reaches_array_items(self):
        out = S.make_schema_strict({"type": "array",
                                    "items": {"type": "object", "properties": {"x": {"type": "string"}}}})
        self.assertEqual(out["type"], "array")
        self.assertIs(out["items"]["additionalProperties"], False)
        self.assertIn("x", out["items"]["required"])

    def test_optional_enum_admits_null_without_mutating_canonical_enum(self):
        src = {"properties": {
            "optional": {"type": "string", "enum": ["x"]},
            "required": {"type": "string", "enum": ["x"]},
        }, "required": ["required"]}
        props = S.make_schema_strict(src)["properties"]
        self.assertEqual(props["optional"]["enum"], ["x", None])
        self.assertEqual(props["required"]["enum"], ["x"])
        self.assertEqual(src["properties"]["optional"]["enum"], ["x"])
        self.assertEqual(S.make_schema_strict({
            "properties": {"mode": {"type": ["string", "null"], "enum": ["x", None]}}
        })["properties"]["mode"]["enum"], ["x", None])

    def test_required_nullable_object_and_array_keep_null_and_recurse(self):
        src = {"properties": {
            "obj": {"type": ["object", "null"], "properties": {"name": {"type": "string"}}},
            "arr": {"type": ["array", "null"], "items": {"type": "object",
                    "properties": {"name": {"type": "string"}}}},
        }, "required": ["obj", "arr"]}
        props = S.make_schema_strict(src)["properties"]
        self.assertEqual(props["obj"]["type"], ["object", "null"])
        self.assertEqual(props["arr"]["type"], ["array", "null"])
        for obj in (props["obj"], props["arr"]["items"]):
            self.assertIs(obj["additionalProperties"], False)
            self.assertEqual(obj["required"], ["name"])
            self.assertEqual(obj["properties"]["name"]["type"], ["string", "null"])

    def test_an_array_with_non_dict_items_is_left_alone(self):
        out = S.make_schema_strict({"type": "array", "items": "nope"})
        self.assertEqual(out["items"], "nope")

    def test_the_input_is_not_mutated(self):
        # These are called on tool definitions held in a registry; mutating the
        # caller's dict would corrupt the next conversion.
        src = {"type": "object", "properties": {"a": {"type": "string"}}}
        S.make_schema_strict(src)
        self.assertEqual(src, {"type": "object", "properties": {"a": {"type": "string"}}})


class StrictSchemaProjectionTests(unittest.TestCase):
    def test_optional_enum_projection_and_reversible_round_trip(self):
        canonical = {
            "type": "object",
            "properties": {
                "mode": {"type": "string", "enum": ["fast", "safe"]},
            },
            "required": [],
            "additionalProperties": False,
        }
        proj = S.project_strict_schema(canonical)
        self.assertEqual(proj.status, "adapted")
        self.assertEqual(proj.omission_pointers, ("/properties/mode",))
        self.assertEqual(proj.projected_schema, {
            "type": "object",
            "properties": {
                "mode": {"type": ["string", "null"], "enum": ["fast", "safe", None]},
            },
            "required": ["mode"],
            "additionalProperties": False,
        })
        # Omission via provider null strips back to absent key and passes canonical validation
        self.assertEqual(proj.normalize_and_validate({"mode": None}), {})
        # Valid enum choice passes unchanged
        self.assertEqual(proj.normalize_and_validate({"mode": "fast"}), {"mode": "fast"})
        self.assertEqual(proj.normalize_and_validate({"mode": "safe"}), {"mode": "safe"})
        # Invalid enum choice fails canonical validation with JSON Pointer
        with self.assertRaises(S.StrictSchemaProjectionError) as raised:
            proj.normalize_and_validate({"mode": "turbo"})
        self.assertEqual(raised.exception.pointer, "/mode")
        # Canonical schema remained untouched
        self.assertEqual(canonical["required"], [])
        self.assertEqual(canonical["properties"]["mode"]["enum"], ["fast", "safe"])

    def test_canonically_nullable_enum_preserves_explicit_null_and_rejects_invalid(self):
        canonical = {
            "type": "object",
            "properties": {
                "mode": {"type": ["string", "null"], "enum": ["fast", "safe", None]},
                "required_mode": {"type": "string", "enum": ["fast", "safe"]},
            },
            "required": ["required_mode"],
            "additionalProperties": False,
        }
        proj = S.project_strict_schema(canonical)
        self.assertEqual(proj.status, "adapted")
        # Canonically nullable optional property MUST NOT be stripped when provider sends null
        self.assertEqual(proj.omission_pointers, ())
        self.assertEqual(
            proj.normalize_and_validate({"mode": None, "required_mode": "safe"}),
            {"mode": None, "required_mode": "safe"},
        )
        self.assertEqual(
            proj.normalize_and_validate({"mode": "fast", "required_mode": "safe"}),
            {"mode": "fast", "required_mode": "safe"},
        )
        # Required non-nullable enum rejects null
        with self.assertRaises(S.StrictSchemaProjectionError) as raised:
            proj.normalize_and_validate({"mode": None, "required_mode": None})
        self.assertEqual(raised.exception.pointer, "/required_mode")
        # Invalid enum value on nullable enum still fails
        with self.assertRaises(S.StrictSchemaProjectionError) as raised_bad:
            proj.normalize_and_validate({"mode": "invalid", "required_mode": "fast"})
        self.assertEqual(raised_bad.exception.pointer, "/mode")

    def test_nullable_type_without_null_in_enum_still_treats_null_as_omission(self):
        # In JSON Schema 2020-12, {"type": ["string", "null"], "enum": ["fast", "safe"]}
        # rejects null because null is not in enum.
        canonical = {
            "type": "object",
            "properties": {
                "mode": {"type": ["string", "null"], "enum": ["fast", "safe"]},
            },
            "required": [],
            "additionalProperties": False,
        }
        proj = S.project_strict_schema(canonical)
        self.assertEqual(proj.status, "adapted")
        self.assertEqual(proj.omission_pointers, ("/properties/mode",))
        self.assertIn(None, proj.projected_schema["properties"]["mode"]["enum"])
        self.assertEqual(proj.normalize_and_validate({"mode": None}), {})

    def test_exact_projection_optional_const_nested_objects_arrays_and_local_refs(self):
        exact = {
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
            "additionalProperties": False,
        }
        p_exact = S.project_strict_schema(exact)
        self.assertEqual(p_exact.status, "exact")
        self.assertEqual(p_exact.omission_pointers, ())
        self.assertEqual(p_exact.normalize_and_validate({"id": "abc"}), {"id": "abc"})

        complex_schema = {
            "type": "object",
            "$defs": {
                "tier~0/name": {"type": "string", "enum": ["gold", "silver"]},
                "tag": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "tier": {"$ref": "#/$defs/tier~00~1name"},
                    },
                    "required": ["name"],
                    "additionalProperties": False,
                },
            },
            "properties": {
                "version": {"type": "string", "const": "v1"},
                "nested": {
                    "type": "object",
                    "properties": {
                        "opt": {"type": "string"},
                        "nullable": {"type": ["string", "null"]},
                    },
                    "required": [],
                    "additionalProperties": False,
                },
                "tags": {"type": "array", "items": {"$ref": "#/$defs/tag"}},
            },
            "required": [],
            "additionalProperties": False,
        }
        proj = S.project_strict_schema(complex_schema)
        self.assertEqual(proj.status, "adapted")
        self.assertIn("/properties/version", proj.omission_pointers)
        self.assertIn("/properties/nested/properties/opt", proj.omission_pointers)
        self.assertNotIn("/properties/nested/properties/nullable", proj.omission_pointers)
        self.assertIn("/properties/tags/items/properties/tier", proj.omission_pointers)
        self.assertEqual(
            proj.normalize_and_validate({
                "version": None,
                "nested": {"opt": None, "nullable": None},
                "tags": [{"name": "core", "tier": None}, {"name": "vip", "tier": "gold"}],
            }),
            {
                "nested": {"nullable": None},
                "tags": [{"name": "core"}, {"name": "vip", "tier": "gold"}],
            },
        )
        self.assertEqual(
            proj.normalize_and_validate({"version": "v1", "nested": None, "tags": None}),
            {"version": "v1"},
        )
        with self.assertRaises(S.StrictSchemaProjectionError):
            proj.normalize_and_validate({"version": "v2", "nested": None, "tags": None})

    def test_supported_composition_anyof_oneof_and_compatible_allof(self):
        schema = {
            "type": "object",
            "$defs": {
                "part_a": {
                    "type": "object",
                    "properties": {"a": {"type": "string"}},
                    "required": ["a"],
                },
                "part_b": {
                    "type": "object",
                    "properties": {"b": {"type": "integer"}},
                    "required": [],
                },
            },
            "properties": {
                "merged": {"allOf": [{"$ref": "#/$defs/part_a"}, {"$ref": "#/$defs/part_b"}]},
                "choice": {
                    "oneOf": [
                        {"type": "string", "enum": ["auto"]},
                        {"type": "integer"},
                    ]
                },
            },
            "required": ["merged"],
            "additionalProperties": False,
        }
        proj = S.project_strict_schema(schema)
        self.assertEqual(proj.status, "adapted")
        self.assertEqual(
            proj.normalize_and_validate({"merged": {"a": "ok", "b": None}, "choice": None}),
            {"merged": {"a": "ok"}},
        )
        self.assertEqual(
            proj.normalize_and_validate({"merged": {"a": "ok", "b": 3}, "choice": "auto"}),
            {"merged": {"a": "ok", "b": 3}, "choice": "auto"},
        )
        with self.assertRaises(S.StrictSchemaProjectionError):
            proj.normalize_and_validate({"merged": {"a": "ok", "b": None}, "choice": "nope"})

    def test_absent_schema_is_exact_while_malformed_schemas_fail_closed_with_pointer(self):
        for absent in (None, {}):
            proj = S.project_strict_schema(absent)
            self.assertEqual(proj.status, "exact")
            self.assertEqual(proj.projected_schema, {
                "type": "object", "properties": {}, "required": [], "additionalProperties": False
            })

        malformed_cases = [
            ("bad", ""),
            (123, ""),
            ([], ""),
            ({"type": "string"}, "/type"),
            ({"type": "object", "properties": []}, "/properties"),
            ({"type": "object", "properties": {"a": "garbage"}}, "/properties/a"),
            ({"type": "object", "properties": {}, "required": ["missing"]}, "/required"),
            ({"type": "object", "properties": {"a": {"type": "wat"}}}, "/properties/a/type"),
            ({"type": "object", "properties": {"a": {"type": "string", "enum": []}}}, "/properties/a/enum"),
            ({"type": "object", "properties": {"a": {"type": "array", "items": "nope"}}}, "/properties/a/items"),
            ({"type": "object", "properties": {"a": {"description": "no type"}}}, "/properties/a"),
        ]
        for bad_schema, expected_ptr in malformed_cases:
            with self.subTest(bad_schema=bad_schema):
                proj = S.project_strict_schema(bad_schema)
                self.assertEqual(proj.status, "unsupported")
                self.assertIsNone(proj.projected_schema)
                self.assertEqual(proj.pointer, expected_ptr)
                with self.assertRaises(S.StrictSchemaProjectionError) as raised:
                    S.project_strict_schema(bad_schema, fail_closed=True)
                self.assertEqual(raised.exception.pointer, expected_ptr)

    def test_cycles_external_refs_unsupported_keywords_and_limits_reject_with_pointers(self):
        rejected_cases = [
            # Self cycle
            ({
                "type": "object",
                "$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}, "additionalProperties": False}},
                "properties": {"root": {"$ref": "#/$defs/Node"}},
                "additionalProperties": False,
            }, "/properties/root/properties/next/$ref"),
            # Mutual cycle A -> B -> A
            ({
                "type": "object",
                "$defs": {
                    "A": {"type": "object", "properties": {"b": {"$ref": "#/$defs/B"}}, "additionalProperties": False},
                    "B": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}, "additionalProperties": False},
                },
                "properties": {"start": {"$ref": "#/$defs/A"}},
                "additionalProperties": False,
            }, "/properties/start/properties/b/properties/a/$ref"),
            # External network ref
            ({
                "type": "object",
                "properties": {"ext": {"$ref": "https://example.com/schema.json"}},
                "additionalProperties": False,
            }, "/properties/ext/$ref"),
            # Local file ref
            ({
                "type": "object",
                "properties": {"ext": {"$ref": "file:///etc/passwd"}},
                "additionalProperties": False,
            }, "/properties/ext/$ref"),
            # Unresolved local ref & malformed escape
            ({
                "type": "object",
                "properties": {"missing": {"$ref": "#/$defs/DoesNotExist"}},
                "additionalProperties": False,
            }, "/properties/missing/$ref"),
            ({
                "type": "object",
                "properties": {"bad": {"$ref": "#/$defs/bad~2escape"}},
                "additionalProperties": False,
            }, "/properties/bad/$ref"),
            # Unsupported keywords
            ({
                "type": "object",
                "properties": {"x": {"type": "string", "not": {"const": "bad"}}},
                "additionalProperties": False,
            }, "/properties/x/not"),
            ({
                "type": "object",
                "properties": {"x": {"type": "string"}},
                "if": {"properties": {"x": {"const": "a"}}},
                "then": {"required": ["x"]},
                "additionalProperties": False,
            }, "/if"),
            ({
                "type": "object",
                "properties": {},
                "patternProperties": {"^x_": {"type": "string"}},
                "additionalProperties": False,
            }, "/patternProperties"),
            ({
                "type": "object",
                "properties": {"a": {"type": "string"}},
                "additionalProperties": True,
            }, "/additionalProperties"),
            ({
                "type": "object",
                "properties": {"a": {"type": "string"}},
                "additionalProperties": {"type": "string"},
            }, "/additionalProperties"),
            # Unsupported keyword hidden inside allOf branch
            ({
                "type": "object",
                "properties": {
                    "x": {"allOf": [{"type": "object", "properties": {"a": {"type": "string"}}, "not": {"required": ["a"]}}]}
                },
                "additionalProperties": False,
            }, "/properties/x/allOf/0/not"),
            # Conflicting additionalProperties: false across sibling allOf branches
            ({
                "type": "object",
                "properties": {
                    "x": {"allOf": [
                        {"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": False},
                        {"type": "object", "properties": {"b": {"type": "integer"}}},
                    ]}
                },
                "additionalProperties": False,
            }, "/properties/x/allOf/0/additionalProperties"),
        ]
        for schema, expected_ptr in rejected_cases:
            with self.subTest(expected_ptr=expected_ptr):
                proj = S.project_strict_schema(schema)
                self.assertEqual(proj.status, "unsupported")
                self.assertEqual(proj.pointer, expected_ptr)
                with self.assertRaises(S.StrictSchemaProjectionError):
                    proj.normalize_arguments({})

        # Depth limit
        deep: dict = {"type": "string"}
        for i in range(6):
            deep = {"type": "object", "properties": {f"k{i}": deep}, "required": [f"k{i}"], "additionalProperties": False}
        proj_deep = S.project_strict_schema(deep, max_depth=4)
        self.assertEqual(proj_deep.status, "unsupported")
        self.assertIn("depth", proj_deep.reason)
        self.assertEqual(proj_deep.pointer, "/properties/k5/properties/k4/properties/k3/properties/k2/properties/k1")

        # Node limit
        proj_nodes = S.project_strict_schema(deep, max_nodes=3)
        self.assertEqual(proj_nodes.status, "unsupported")
        self.assertIn("node limit", proj_nodes.reason)

    def test_convert_mcp_to_openai_schema_strict_fails_closed_before_dispatch(self):
        good_tool = {
            "name": "set_mode",
            "description": "Set mode",
            "inputSchema": {
                "type": "object",
                "properties": {"mode": {"type": "string", "enum": ["fast", "safe"]}},
                "required": [],
                "additionalProperties": False,
            },
        }
        openai_tool, proj = S.convert_mcp_to_openai_schema_strict(good_tool, server_id="ctrl")
        self.assertEqual(openai_tool["function"]["name"], "mcp.ctrl.set_mode")
        self.assertEqual(openai_tool["function"]["parameters"]["properties"]["mode"]["enum"], ["fast", "safe", None])
        self.assertEqual(proj.normalize_and_validate({"mode": None}), {})

        bad_tool = {
            "name": "bad_tool",
            "inputSchema": {
                "type": "object",
                "properties": {"x": {"$ref": "https://example.com/evil.json"}},
                "additionalProperties": False,
            },
        }
        with self.assertRaises(S.StrictSchemaProjectionError) as raised:
            S.convert_mcp_to_openai_schema_strict(bad_tool, server_id="ctrl")
        self.assertEqual(raised.exception.pointer, "/properties/x/$ref")

    def test_pure_python_canonical_validator_fallback_parity(self):
        schema = {
            "type": "object",
            "properties": {
                "mode": {"type": "string", "enum": ["fast", "safe"]},
                "count": {"type": "integer"},
            },
            "required": ["count"],
            "additionalProperties": False,
        }
        S._validate_canonical_fallback({"count": 1}, schema, schema)
        S._validate_canonical_fallback({"count": 1, "mode": "fast"}, schema, schema)
        with self.assertRaises(S.StrictSchemaProjectionError):
            S._validate_canonical_fallback({"count": True}, schema, schema)
        with self.assertRaises(S.StrictSchemaProjectionError):
            S._validate_canonical_fallback({"count": 1, "mode": "turbo"}, schema, schema)
        with self.assertRaises(S.StrictSchemaProjectionError):
            S._validate_canonical_fallback({"count": 1, "extra": 2}, schema, schema)




class ToolConversionTests(unittest.TestCase):
    def test_shape_is_an_openai_function_tool(self):
        out = S.convert_mcp_to_openai_schema({"name": "read", "description": "d",
                                              "inputSchema": {"properties": {"p": {"type": "string"}}}})
        self.assertEqual(out["type"], "function")
        fn = out["function"]
        self.assertEqual(fn["name"], "read")
        self.assertEqual(fn["description"], "d")
        self.assertIs(fn["strict"], True)
        self.assertIs(fn["parameters"]["additionalProperties"], False)

    def test_server_id_namespaces_the_tool_name(self):
        out = S.convert_mcp_to_openai_schema({"name": "read"}, server_id="fs")
        self.assertEqual(out["function"]["name"], "mcp.fs.read")
        self.assertEqual(out["x-mios-mcp-server"], "fs")

    def test_an_already_namespaced_name_is_not_double_prefixed(self):
        self.assertEqual(
            S.convert_mcp_to_openai_schema({"name": "mcp.fs.read"}, server_id="fs")["function"]["name"],
            "mcp.fs.read")
        self.assertEqual(
            S.convert_mcp_to_openai_schema({"name": "mcp.other.read"}, server_id="fs")["function"]["name"],
            "mcp.other.read", "an mcp.* name from another server is left as-is")

    def test_a_missing_description_gets_a_derived_one(self):
        out = S.convert_mcp_to_openai_schema({"name": "read"}, server_id="fs")
        self.assertEqual(out["function"]["description"], "MCP tool mcp.fs.read")

    def test_server_id_falls_back_to_the_tool_payload(self):
        out = S.convert_mcp_to_openai_schema({"name": "read", "server_id": "fs"})
        self.assertEqual(out["x-mios-mcp-server"], "fs")
        self.assertEqual(out["function"]["name"], "read",
                         "the payload's server_id annotates, it does not rename")

    def test_no_server_id_leaves_the_annotation_off(self):
        self.assertNotIn("x-mios-mcp-server", S.convert_mcp_to_openai_schema({"name": "read"}))

    def test_a_missing_input_schema_still_yields_strict_parameters(self):
        params = S.convert_mcp_to_openai_schema({"name": "read"})["function"]["parameters"]
        self.assertEqual(params, {"type": "object", "properties": {}, "required": [],
                                  "additionalProperties": False})

    def test_the_back_compat_aliases_are_the_same_functions(self):
        # mios_mcp.py still imports these names; a rename that dropped them would
        # break at import time in production but pass every test above.
        self.assertIs(S._make_schema_strict, S.make_schema_strict)
        out = S._mcp_tool_to_openai_tool("read", {"description": "d", "server_id": "fs",
                                                  "inputSchema": {"properties": {"p": {"type": "string"}}}})
        self.assertEqual(out["function"]["name"], "mcp.fs.read")
        self.assertEqual(out["function"]["description"], "d")



class NamespaceProjectionTests(unittest.TestCase):
    def body(self):
        return {"tools": [{"type": "namespace", "name": ns, "description": ns + " tools",
                          "tools": [{"type": "function", "name": "search",
                                     "parameters": {"type": "object", "properties": {
                                         "q": {"type": "string"}}, "required": ["q"]}, "strict": False}]}
                         for ns in ("alpha", "beta")],
                "messages": [{"role": "user", "content": "find it"}]}

    def test_same_leaf_has_distinct_stable_names_and_exact_schema(self):
        import copy
        body = self.body()
        saved = copy.deepcopy(body)
        projection = S.ClientToolProjection(body)
        aliases = list(projection.names)
        self.assertEqual(len(aliases), 2)
        self.assertNotEqual(*aliases)
        self.assertTrue(all(len(a) <= 64 for a in aliases))
        self.assertEqual(projection.reverse, S.ClientToolProjection(body).reverse)
        self.assertEqual(body, saved)
        self.assertEqual(projection.body["tools"][0]["function"]["parameters"],
                         body["tools"][0]["tools"][0]["parameters"])
        self.assertIs(projection.body["tools"][0]["function"]["strict"], False)

    def test_semantic_aliases_retain_original_identity_with_bounded_safe_names(self):
        import json
        import re
        names = ["register_session", "lookup.item", "lookup_item", "x" * 127 + "a", "x" * 127 + "b"]
        body = {"tools": [{"type": "namespace", "name": 'remote "quoted"',
                           "description": "Scoped caller operations",
                           "tools": [{"type": "function", "name": name,
                                      "description": "Perform the declared operation",
                                      "parameters": {"type": "object", "properties": {}}}
                                     for name in names]}]}
        projection = S.ClientToolProjection(body)
        self.assertEqual(len(set(projection.names)), len(names))
        for original, tool in zip(names, projection.body["tools"]):
            function = tool["function"]
            alias = function["name"]
            self.assertLessEqual(len(alias), 64)
            self.assertRegex(alias, r"^[a-zA-Z0-9_-]+$")
            self.assertIn(re.sub(r"[^a-zA-Z0-9_-]", "_", original)[:21], alias)
            identity = function["description"].splitlines()[0].removeprefix("Caller tool ")
            self.assertEqual(json.loads(identity), {"namespace": 'remote "quoted"', "name": original})
            restored = projection.restore_call({"id": "actual-call", "type": "function",
                "function": {"name": alias, "arguments": "{}"}})
            self.assertEqual(restored["function"]["name"], original)
            self.assertEqual(restored["namespace"], 'remote "quoted"')
            self.assertEqual(restored["id"], "actual-call")
        self.assertEqual(projection.reverse, S.ClientToolProjection(body).reverse)

    def test_qualified_caller_names_keep_the_semantic_leaf_and_full_reverse_identity(self):
        names = ["mcp__mios_control__mios_agent_register",
                 "mcp__mios_control__mios_agent_receive",
                 "mcp__mios_control__mios_agent_list",
                 "mcp__other_control__mios_agent_list"]
        body = {"tools": [{"type": "function", "name": name,
                           "description": "Declared caller operation",
                           "parameters": {"type": "object", "properties": {}}}
                          for name in names]}
        projection = S.ClientToolProjection(body)
        aliases = list(projection.names)
        self.assertEqual(len(set(aliases)), len(names))
        for name, alias in zip(names, aliases):
            self.assertTrue(alias.startswith("mios_tool_" + name.rsplit("__", 1)[-1] + "_"), alias)
            self.assertNotIn("mcp__mios_control", alias)
            self.assertLessEqual(len(alias), 64)
            call = {"id": "qualified-call", "type": "function",
                    "function": {"name": alias, "arguments": "{}"}}
            restored = projection.restore_call(call)
            self.assertEqual(restored["function"]["name"], name)
            self.assertEqual(restored["id"], "qualified-call")
        namespace_body = {"tools": [{"type": "namespace", "name": "controller",
                                      "tools": body["tools"]}]}
        namespaced = S.ClientToolProjection(namespace_body)
        for name, alias in namespaced.reverse.items():
            restored = namespaced.restore_call({"id": "scoped", "type": "function",
                                               "function": {"name": alias, "arguments": "{}"}})
            self.assertEqual((restored["namespace"], restored["function"]["name"]), name)

    def test_inventory_diagnostic_is_bounded_deduplicated_and_contains_only_identities(self):
        import json
        from unittest import mock
        body = self.body()
        body["messages"][0]["content"] = "PRIVATE_PROMPT_MARKER"
        body["headers"] = {"Authorization": "PRIVATE_HEADER_MARKER"}
        body["tools"][0]["tools"][0]["description"] = "PRIVATE_DESCRIPTION_MARKER"
        body["tools"][0]["tools"][0]["parameters"]["properties"]["PRIVATE_SCHEMA_MARKER"] = {"type": "string"}
        S._CLIENT_TOOL_INVENTORIES.clear()
        with mock.patch.object(S._CLIENT_TOOL_LOG, "isEnabledFor", return_value=True), \
             mock.patch.object(S._CLIENT_TOOL_LOG, "info") as log:
            projection = S.ClientToolProjection(body)
            S.ClientToolProjection(body)
        log.assert_called_once()
        record = json.loads(log.call_args.args[1])
        self.assertEqual(record["declared_count"], 2)
        self.assertEqual(record["engine_offered_count"], 2)
        self.assertEqual(record["tool_choice"], "auto")
        self.assertEqual(record["identity_map"][0]["name"], "search")
        self.assertEqual(record["identity_map"][0]["engine_alias"], next(iter(projection.names)))
        self.assertTrue(record["identity_map"][0]["engine_offered"])
        self.assertNotIn("PRIVATE_", json.dumps(record))
        self.assertFalse(record["truncated"])

    def test_inventory_diagnostic_bounds_catalog_and_namespace_without_changing_tools(self):
        import json
        from unittest import mock
        body = {"tools": [{"type": "namespace", "name": "n" * 200, "tools": [
            {"type": "function", "name": f"verb_{i}"} for i in range(257)]}]}
        S._CLIENT_TOOL_INVENTORIES.clear()
        with mock.patch.object(S._CLIENT_TOOL_LOG, "isEnabledFor", return_value=True), \
             mock.patch.object(S._CLIENT_TOOL_LOG, "info") as log:
            projection = S.ClientToolProjection(body)
        record = json.loads(log.call_args.args[1])
        self.assertEqual(len(projection.body["tools"]), 257)
        self.assertEqual(record["declared_count"], 257)
        self.assertTrue(record["truncated"])
        self.assertEqual(len(record["identity_map"]), 256)
        self.assertEqual(len(record["identity_map"][0]["namespace"]), 128)
        self.assertTrue(record["identity_map"][0]["namespace_truncated"])

    def test_invalid_names_cannot_enter_engine_alias_or_identity_description(self):
        for name in ["line\nbreak", "semi;colon", "space name", "x" * 129, "nonascii-é"]:
            with self.subTest(name=repr(name)), self.assertRaises(S.ClientToolSchemaError):
                S.ClientToolProjection({"tools": [{"type": "function", "name": name}]})

    def test_truncated_identity_hash_collision_fails_instead_of_crossing_calls(self):
        from unittest import mock
        digest = mock.Mock()
        digest.hexdigest.return_value = "0" * 64
        body = {"tools": [{"type": "function", "name": "x" * 127 + suffix}
                          for suffix in ("a", "b")]}
        with mock.patch("hashlib.sha256", return_value=digest):
            with self.assertRaisesRegex(S.ClientToolSchemaError, "identity collision"):
                S.ClientToolProjection(body)

    def test_explicit_choice_and_history_preserve_namespace_and_call_id(self):
        body = self.body()
        body["tool_choice"] = {"type": "function", "function": {"name": "search", "namespace": "beta"}}
        body["messages"] += [
            {"role": "assistant", "tool_calls": [{"id": "call_a", "type": "function",
                "namespace": "alpha", "function": {"name": "search", "arguments": '{"q":"a"}'}}]},
            {"role": "tool", "tool_call_id": "call_a", "content": "result"}]
        p = S.ClientToolProjection(body)
        self.assertEqual(p.body["tool_choice"]["function"]["name"], p.reverse[("beta", "search")])
        call = p.body["messages"][1]["tool_calls"][0]
        self.assertEqual(call["function"]["name"], p.reverse[("alpha", "search")])
        self.assertNotIn("namespace", call)
        self.assertEqual(p.restore_call(call), body["messages"][1]["tool_calls"][0])
        self.assertEqual(p.body["messages"][2], body["messages"][2])

    def test_unknown_or_ambiguous_choice_is_rejected(self):
        for choice in ({"type": "function", "name": "search"},
                       {"type": "function", "name": "search", "namespace": "missing"},
                       {"type": "namespace", "name": "alpha"}):
            body = self.body()
            body["tool_choice"] = choice
            with self.assertRaises(S.ClientToolSchemaError):
                S.ClientToolProjection(body)

    def test_qualified_choice_resolves_exactly_and_allowed_tools_is_preserved(self):
        body = self.body()
        body["tool_choice"] = {"type": "allowed_tools", "allowed_tools": {"mode": "required",
            "tools": [{"type": "function", "function": {"name": "beta.search"}}]}}
        p = S.ClientToolProjection(body)
        self.assertEqual(p.body["tool_choice"]["allowed_tools"]["tools"][0]["function"]["name"],
                         p.reverse[("beta", "search")])

    def test_invalid_schema_and_unsupported_features_fail_before_projection(self):
        for parameters in ("bad", {"type": "wat"}, {"type": "object", "properties": []},
                           {"type": "object", "required": ["undeclared"]}):
            body = self.body()
            body["tools"][0]["tools"][0]["parameters"] = parameters
            with self.assertRaises(S.ClientToolSchemaError):
                S.ClientToolProjection(body)
        body = self.body()
        body["tools"][0]["tools"][0]["defer_loading"] = True
        with self.assertRaises(S.ClientToolSchemaError):
            S.ClientToolProjection(body)

    def test_unknown_backend_function_never_becomes_a_client_call(self):
        p = S.ClientToolProjection(self.body())
        with self.assertRaises(S.ClientToolResponseError):
            p.restore_call({"id": "bad", "type": "function",
                            "function": {"name": "unknown", "arguments": "{}"}})

    def test_fragmented_interleaved_stream_names_map_without_crossing_namespaces(self):
        p = S.ClientToolProjection(self.body())
        aliases = list(p.names)
        first = {"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": i, "id": f"call_{i}", "type": "function",
             "function": {"name": name[:20], "arguments": ""}} for i, name in enumerate(aliases)]},
                              "finish_reason": None}]}
        mapped = p.restore_chunk(first)
        self.assertNotIn("tool_calls", mapped["choices"][0]["delta"])
        second = {"choices": [{"index": 0, "delta": {"tool_calls": [
            {"index": i, "function": {"name": name[20:], "arguments": "{}"}}
            for i, name in enumerate(aliases)]}, "finish_reason": None}]}
        calls = p.restore_chunk(second)["choices"][0]["delta"]["tool_calls"]
        self.assertEqual([c["namespace"] for c in calls], ["alpha", "beta"])
        self.assertEqual([c["function"]["name"] for c in calls], ["search", "search"])
        self.assertEqual([c["id"] for c in calls], ["call_0", "call_1"])



class CustomProjectionTests(unittest.TestCase):
    def body(self, custom_format=None):
        child = {"type": "custom", "name": "transform", "description": "Transform caller text"}
        if custom_format is not None:
            child["format"] = custom_format
        return {"tools": [
            {"type": "namespace", "name": "alpha", "tools": [
                {"type": "function", "name": "transform", "parameters": {"type": "object", "properties": {}}}]},
            {"type": "namespace", "name": "beta", "tools": [child]}],
            "tool_choice": {"type": "custom", "name": "transform", "namespace": "beta"},
            "messages": [{"role": "user", "content": "Transform the text"}]}

    def restore(self, projection, value):
        return projection.restore_call({"id": "caller-owned", "type": "function", "function": {
            "name": projection.reverse[("beta", "transform")],
            "arguments": json.dumps({"input": value}, ensure_ascii=False)}})

    def test_mixed_types_preserve_choice_history_and_raw_unicode(self):
        import copy
        body = self.body()
        value = 'line one\n雪 "quoted" \\ text'
        prior = {"id": "previous", "type": "custom", "namespace": "beta",
                 "custom": {"name": "transform", "input": value}}
        body["messages"] += [{"role": "assistant", "tool_calls": [prior]},
                             {"role": "tool", "tool_call_id": "previous", "content": "caller result"}]
        saved = copy.deepcopy(body)
        p = S.ClientToolProjection(body)
        self.assertEqual(body, saved)
        self.assertNotEqual(p.reverse[("alpha", "transform")], p.reverse[("beta", "transform")])
        self.assertEqual(p.body["tool_choice"]["function"]["name"], p.reverse[("beta", "transform")])
        history = p.body["messages"][1]["tool_calls"][0]
        self.assertEqual(json.loads(history["function"]["arguments"]), {"input": value})
        self.assertEqual(p.restore_call(history), prior)
        self.assertEqual(p.body["messages"][2], body["messages"][2])
        self.assertEqual(self.restore(p, value)["custom"], {"name": "transform", "input": value})

    def test_flat_chat_custom_and_allowed_choice_are_supported(self):
        body = {"tools": [{"type": "custom", "custom": {"name": "transform", "format": {"type": "text"}}}],
                "tool_choice": {"type": "allowed_tools", "mode": "required",
                                "tools": [{"type": "custom", "name": "transform"}]}, "messages": []}
        p = S.ClientToolProjection(body)
        self.assertEqual(p.kinds[p.reverse[(None, "transform")]], "custom")
        self.assertEqual(p.body["tool_choice"]["allowed_tools"]["tools"][0]["type"], "function")
        self.assertEqual(p.body["tools"][0]["function"]["parameters"]["required"], ["input"])

    def test_actual_rust_lark_and_regex_accept_only_matching_input(self):
        formats = [
            {"type": "grammar", "syntax": "lark", "definition": 'start: "hello" /[0-9]+/'},
            {"type": "grammar", "syntax": "regex", "definition": r"hello[0-9]+"},
            {"type": "grammar", "grammar": {"syntax": "regex", "definition": r"hello[0-9]+"}},
        ]
        for value in formats:
            with self.subTest(format=value):
                p = S.ClientToolProjection(self.body(value))
                self.assertEqual(self.restore(p, "hello17")["custom"]["input"], "hello17")
                for bad in ("hello", "hello17!", "nope"):
                    with self.assertRaises(S.ClientToolResponseError):
                        self.restore(p, bad)

    def test_invalid_or_unsupported_formats_fail_before_inference(self):
        invalid = ["bad", {}, {"type": "text", "definition": "ignored"},
            {"type": "grammar", "syntax": "unknown", "definition": "start: x"},
            {"type": "grammar", "syntax": "regex", "definition": "["},
            {"type": "grammar", "syntax": "lark", "definition": "start: missing"},
            {"type": "grammar", "syntax": "regex", "definition": "(?=x)x"},
            {"type": "grammar", "syntax": "regex", "definition": "x", "ignored": True}]
        for value in invalid:
            with self.subTest(format=value), self.assertRaises(S.ClientToolSchemaError):
                S.ClientToolProjection(self.body(value))

    def test_oversized_or_costly_grammars_are_refused(self):
        def refused(*definitions):
            tools = [{"type": "custom", "name": f"t{i}", "format": {
                "type": "grammar", "syntax": "regex", "definition": d}} for i, d in enumerate(definitions)]
            try:
                S.ClientToolProjection({"tools": tools, "messages": []})
            except S.ClientToolSchemaError as exc:
                return str(exc)
            return ""
        self.assertIn("size limit", refused("a?" * 150000))
        self.assertIn("size limit", refused("a" * 9000, "b" * 9000))
        self.assertEqual("", refused("a" * 8000, "b" * 8000))
        self.assertIn("parser limits", refused(r"\w*" * 5000))
        words = "|".join(f"{i * 2654435761 & 0xffffffff:08x}" for i in range(1800))
        self.assertEqual("", refused(words))

    def test_grammars_the_engine_cannot_bound_are_stopped(self):
        # The engine's fuel does not stop these: unlimited, this one runs for minutes.
        costly = "start: T\nT: " + " & ".join(f"/(.*[a-z]){{{i + 3}}}.*/" for i in range(100))
        self.assertLess(len(costly), 3000)
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        start = time.monotonic()
        with self.assertRaisesRegex(S.ClientToolSchemaError, "parser limits"):
            S.ClientToolProjection(self.body({"type": "grammar", "syntax": "lark", "definition": costly}))
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        limits = S._grammar_limits()
        self.assertLess(after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime,
                        limits["client_grammar_cpu_seconds"] + 1)
        self.assertLess(time.monotonic() - start, limits["client_grammar_cpu_seconds"] * 5 + 6)
        self.assertLess(after.ru_maxrss, limits["client_grammar_memory_mb"] * 1024)

    def test_one_request_starts_one_engine_process(self):
        calls = [{"type": "custom", "custom": {"name": f"t{i % 3}", "input": f"x{i}"}} for i in range(30)]
        tools = [{"type": "custom", "name": f"t{i}", "format": {
            "type": "grammar", "syntax": "regex", "definition": "x[0-9]+"}} for i in range(3)]
        body = {"tools": tools, "messages": [{"role": "assistant", "tool_calls": calls}]}
        with mock.patch("subprocess.run", wraps=subprocess.run) as run:
            S.ClientToolProjection(body)
            self.assertEqual(run.call_count, 1)
            S.ClientToolProjection(self.body({"type": "text"}))
            self.assertEqual(run.call_count, 1)
        calls[17]["custom"]["input"] = "y"
        with self.assertRaisesRegex(S.ClientToolSchemaError, "history custom input"):
            S.ClientToolProjection(body)

    def test_invalid_custom_wrapper_never_becomes_a_call(self):
        p = S.ClientToolProjection(self.body())
        with self.assertRaises(S.ClientToolResponseError):
            self.restore(p, "\ud800")
        for arguments in ('{"input":"one","input":"two"}', '{"input":3}', "{}",
                          '{"input":"value","other":true}', '{"input":'):
            with self.subTest(arguments=arguments), self.assertRaises(S.ClientToolResponseError):
                p.restore_call({"id": "bad", "type": "function", "function": {
                    "name": p.reverse[("beta", "transform")], "arguments": arguments}})

    def test_duplicate_names_and_mismatched_choices_are_rejected(self):
        body = self.body()
        body["tools"][1]["tools"].append({"type": "function", "name": "transform", "parameters": {}})
        with self.assertRaises(S.ClientToolSchemaError):
            S.ClientToolProjection(body)
        for choice in ({"type": "custom", "name": "transform"},
                       {"type": "custom", "name": "transform", "namespace": "alpha"},
                       {"type": "function", "name": "transform", "namespace": "beta"}):
            body = self.body()
            body["tool_choice"] = choice
            with self.assertRaises(S.ClientToolSchemaError):
                S.ClientToolProjection(body)

    def test_fragmented_custom_input_is_validated_before_emission(self):
        p = S.ClientToolProjection(self.body())
        alias = p.reverse[("beta", "transform")]
        value = 'line\n雪 "quote" \\ suffix'
        wire = json.dumps({"input": value}, ensure_ascii=False)
        for i, part in enumerate((wire[:5], wire[5:12], wire[12:])):
            call = {"index": 0, "function": {"arguments": part}}
            if i == 0:
                call.update(id="fragmented", type="function")
                call["function"]["name"] = alias[:17]
            elif i == 1:
                call["function"]["name"] = alias[17:]
            out = p.restore_chunk({"choices": [{"index": 0, "delta": {"tool_calls": [call]},
                                                  "finish_reason": None}]})
            self.assertNotIn("tool_calls", out["choices"][0]["delta"])
        out = p.restore_chunk({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})
        call = out["choices"][0]["delta"]["tool_calls"][0]
        self.assertEqual(call, {"index": 0, "id": "fragmented", "type": "custom",
                               "namespace": "beta", "custom": {"name": "transform", "input": value}})
        p.validate_stream_end()


    def test_invalid_history_and_unfinished_calls_are_never_returned(self):
        body = self.body({"type": "grammar", "syntax": "regex", "definition": "hello[0-9]+"})
        body["messages"].append({"role": "assistant", "tool_calls": [{
            "id": "previous", "type": "custom", "namespace": "beta",
            "custom": {"name": "transform", "input": "invalid"}}]})
        with self.assertRaises(S.ClientToolSchemaError):
            S.ClientToolProjection(body)
        p = S.ClientToolProjection(self.body())
        alias = p.reverse[("beta", "transform")]
        partial = {"choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": 0, "id": "partial", "type": "function",
            "function": {"name": alias, "arguments": '{"input":'}}]}, "finish_reason": None}]}
        self.assertNotIn("tool_calls", p.restore_chunk(partial)["choices"][0]["delta"])
        with self.assertRaises(S.ClientToolResponseError):
            p.restore_chunk({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})
        with self.assertRaises(S.ClientToolResponseError):
            p.restore_completion({"choices": [{"finish_reason": "length", "message": {
                "tool_calls": [{"id": "truncated", "type": "function", "function": {
                    "name": alias, "arguments": '{"input":"hello"}'}}]}}]})



    def test_unsupported_tool_type_reports_only_protocol_tag_and_location(self):
        for tools, expected in [
            ([{"type": "web_search", "name": "private-name", "secret": "private-value"}], "tools[0].type"),
            ([{"type": "namespace", "name": "private-space",
               "tools": [{"type": "code_interpreter", "secret": "private-value"}]}],
             "tools[0].tools[0].type"),
        ]:
            with self.subTest(location=expected), self.assertRaises(S.ClientToolSchemaError) as raised:
                S.ClientToolProjection({"tools": tools})
            self.assertEqual(raised.exception.param, expected)
            self.assertNotIn("private", str(raised.exception))
            tag = tools[0].get("tools", tools)[0]["type"]
            self.assertIn(tag, str(raised.exception))

    def test_malformed_type_diagnostic_does_not_echo_field_contents(self):
        value = "private-value\nAuthorization: private-header"
        with self.assertRaises(S.ClientToolSchemaError) as raised:
            S.ClientToolProjection({"tools": [{"type": value, "name": "private-name"}]})
        self.assertEqual(raised.exception.param, "tools[0].type")
        self.assertIn("<invalid>", str(raised.exception))
        self.assertNotIn("private", str(raised.exception))


if __name__ == "__main__":
    unittest.main(verbosity=2)
