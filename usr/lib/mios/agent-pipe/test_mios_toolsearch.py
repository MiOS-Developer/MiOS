# AI-hint: Stdlib unit test for mios_toolsearch -- the embedding tool/app semantic-search core extracted from server.py (refactor R10).
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Offline unit tests for mios_toolsearch (no network, no DB, no subprocess)."""

import asyncio
import json
import time
import math
import os
import sys
import atexit
import shutil
import tempfile
import types

import mios_toolsearch as ts

def _run(coro):
    return asyncio.run(coro)

def _cos(a, b):
    if not a or not b or len(a) != len(b):
        return 0.0
    dot = sum(x * y for x, y in zip(a, b))
    na = math.sqrt(sum(x * x for x in a))
    nb = math.sqrt(sum(y * y for y in b))
    if na == 0.0 or nb == 0.0:
        return 0.0
    return dot / (na * nb)

_QVEC = {"find on the web": [1.0, 0.0], "": None}

def _embed_stub(text, prefix=None, **_kw):
    async def _inner():
        return _QVEC.get(text, [1.0, 0.0])
    return _inner()

_TMP = tempfile.mkdtemp(prefix='mios-ts-test-')
atexit.register(shutil.rmtree, _TMP, True)

def _reset(*, verb_emb=None, mcp_emb=None, catalog=None, mcp_tools=None,
           embed_one=_embed_stub):
    ts.configure(
        embed_one=embed_one,
        verb_catalog=catalog if catalog is not None else {},
        mcp_client_tools=mcp_tools if mcp_tools is not None else {},
    )
    ts._VERB_EMBEDDINGS.clear()
    ts._VERB_EMBEDDINGS.update(verb_emb or {})
    ts._MCP_EMBEDDINGS.clear()
    ts._MCP_EMBEDDINGS.update(mcp_emb or {})
    ts._MCP_EMBED_CACHE.clear()
    ts._MCP_EMBED_CACHE_LOADED = False
    ts._MCP_EMBED_PERSIST = os.path.join(_TMP, "mcp-embeddings.json")
    if os.path.exists(ts._MCP_EMBED_PERSIST):
        os.unlink(ts._MCP_EMBED_PERSIST)
    ts._embed_cooldown_until = 0.0

_CATALOG = {
    "web_search": {"tier": "core", "sig": "web_search(q)", "desc": "search the web"},
    "read_file": {"tier": "common", "sig": "read_file(p)", "desc": "read a file"},
    "reboot": {"tier": "rare", "sig": "reboot()", "desc": "reboot the host"},
}
_VERB_EMB = {"web_search": [1.0, 0.0], "read_file": [0.0, 1.0]}

def test_tool_search_ranks_and_caps():
    _reset(verb_emb=_VERB_EMB, catalog=_CATALOG)
    resp = _run(ts.tool_search_logic(query="find on the web", limit=1))
    data = json.loads(resp.body)
    assert data["embedded"] is True, data
    assert len(data["hits"]) == 1, data
    assert data["hits"][0]["name"] == "web_search", data
    assert data["hits"][0]["score"] >= 0.99, data

def test_tool_search_filters_and_detail():
    _reset(verb_emb=_VERB_EMB, catalog=_CATALOG)
    resp = _run(ts.tool_search_logic(query="find on the web", limit=5,
                                     tier="common", detail_level="names"))
    data = json.loads(resp.body)
    names = [h["name"] for h in data["hits"]]
    assert names == ["read_file"], data
    assert set(data["hits"][0].keys()) == {"name", "score"}, data["hits"][0]

def test_tool_search_includes_mcp():
    mcp_tools = {"mcp.srv.query": {"namespace": "duckdb_", "tier": "rare",
                                   "description": "run a SQL query"}}
    _reset(verb_emb=_VERB_EMB, mcp_emb={"mcp.srv.query": [1.0, 0.0]},
           catalog=_CATALOG, mcp_tools=mcp_tools)
    resp = _run(ts.tool_search_logic(query="find on the web", limit=5))
    data = json.loads(resp.body)
    names = [h["name"] for h in data["hits"]]
    assert "mcp.srv.query" in names, data
    resp2 = _run(ts.tool_search_logic(query="find on the web", limit=5,
                                      namespace="duckdb_"))
    names2 = [h["name"] for h in json.loads(resp2.body)["hits"]]
    assert names2 == ["mcp.srv.query"], names2

def test_tool_search_substring_fallback():
    def _none(_t, *args, **kwargs):
        async def _inner():
            return None
        return _inner()
    _reset(verb_emb=_VERB_EMB, catalog=_CATALOG, embed_one=_none)
    resp = _run(ts.tool_search_logic(query="file", limit=5))
    data = json.loads(resp.body)
    assert data["embedded"] is False, data
    names = [h["name"] for h in data["hits"]]
    assert "read_file" in names and "web_search" not in names, data

def test_tool_embedding_lookup():
    _reset(verb_emb={"a": [1.0]}, mcp_emb={"mcp.x.y": [2.0]})
    assert ts._tool_embedding("a") == [1.0]
    assert ts._tool_embedding("mcp.x.y") == [2.0]
    assert ts._tool_embedding("missing") is None

def test_app_search_ranks():
    _reset()
    ts._APP_EMBEDDINGS.clear()
    ts._APP_EMBEDDINGS.update({
        "cat::Browser::b": {"vec": [1.0, 0.0],
                            "record": {"name": "Browser", "description": "surf the web",
                                       "category": "cat", "launch": "b"}},
        "cat::Editor::e": {"vec": [0.0, 1.0],
                           "record": {"name": "Editor", "description": "edit text",
                                      "category": "cat", "launch": "e"}},
    })

    async def _noop(force=False):
        return None
    orig = ts._refresh_app_inventory
    ts._refresh_app_inventory = _noop
    try:
        resp = _run(ts.app_search_logic(query="find on the web", limit=1))
    finally:
        ts._refresh_app_inventory = orig
    data = json.loads(resp.body)
    assert data["embedded"] is True, data
    assert len(data["hits"]) == 1 and data["hits"][0]["name"] == "Browser", data
    assert data["inventory_size"] == 2, data

def test_app_search_never_waits_on_the_inventory():
    """A refresh that yields to chats (up to 30 s an app) runs beside the search, never in front of it."""
    _reset()
    ts._APP_EMBEDDINGS.clear()
    ts._APP_EMBEDDINGS["cat::Browser::b"] = {"vec": [1.0, 0.0], "record": {
        "name": "Browser", "description": "surf the web", "category": "cat", "launch": "b"}}
    calls = []

    async def _slow(force=False, background=True):
        calls.append(background)
        await asyncio.sleep(30)
    orig = ts._refresh_app_inventory
    ts._refresh_app_inventory = _slow
    ts._APP_REFRESH_TASK = None

    async def go():
        t0 = time.monotonic()
        resp = await ts.app_search_logic(query="find on the web", limit=1)
        spent = time.monotonic() - t0
        await asyncio.sleep(0.05)
        ts._APP_REFRESH_TASK.cancel()
        return resp, spent
    try:
        resp, spent = _run(go())
    finally:
        ts._refresh_app_inventory = orig
        ts._APP_REFRESH_TASK = None
    assert spent < 2, spent
    assert calls == [True], calls
    assert json.loads(resp.body)["hits"][0]["name"] == "Browser"

def test_cosine_known_vectors():
    assert ts._cosine([1.0, 0.0], [1.0, 0.0]) == 1.0
    assert ts._cosine([1.0, 0.0], [0.0, 1.0]) == 0.0
    assert abs(ts._cosine([1.0, 0.0], [-1.0, 0.0]) + 1.0) < 1e-9
    assert abs(ts._cosine([2.0, 0.0], [5.0, 0.0]) - 1.0) < 1e-9
    assert abs(ts._cosine([3.0, 4.0], [3.0, 4.0]) - _cos([3.0, 4.0], [3.0, 4.0])) < 1e-9
    assert ts._cosine([], [1.0]) == 0.0
    assert ts._cosine([1.0, 2.0], [1.0]) == 0.0
    assert ts._cosine([0.0, 0.0], [1.0, 1.0]) == 0.0

def test_verb_embed_text_shapes():
    txt = ts._verb_embed_text("web_search",
                              {"model_name": "search_the_web", "desc": "search the web",
                               "examples": ["find news", " ", "look it up"]})
    assert txt == ("search_the_web: search the web\n"
                   "Example requests: find news | look it up"), txt
    assert ts._verb_embed_text("reboot", {"desc": "reboot the host"}) == "reboot: reboot the host"

def test_verb_embed_fingerprint_deterministic_and_stale():
    cat = {
        "web_search": {"tier": "core", "desc": "search the web"},
        "read_file": {"tier": "common", "desc": "read a file"},
        "reboot": {"tier": "rare", "desc": "reboot the host"},
    }
    _reset(catalog=cat)
    fp1 = ts._verb_embed_fingerprint()
    assert ts._verb_embed_fingerprint() == fp1
    assert isinstance(fp1, str) and len(fp1) == 64  # sha256 hexdigest
    cat2 = {**cat, "reboot": {"tier": "rare", "desc": "totally different"}}
    _reset(catalog=cat2)
    assert ts._verb_embed_fingerprint() == fp1
    cat3 = {**cat, "read_file": {"tier": "common", "desc": "read a file slowly"}}
    _reset(catalog=cat3)
    assert ts._verb_embed_fingerprint() != fp1

def test_verb_embed_fingerprint_and_persisted_cache_golden():
    catalog = {
        "web_search": {"tier": "core", "desc": "search the web"},
        "read_file": {"tier": "common", "desc": "read a file"},
        "reboot": {"tier": "rare", "desc": "reboot the host"},
    }

    async def _fixture_embed(text, prefix=None, **_kwargs):
        return {"read_file: read a file": [0.0, 1.0],
                "web_search: search the web": [0.25, 0.5]}[text]

    async def _no_database(*_args, **_kwargs):
        return None

    fake_pg = types.ModuleType("mios_pg")
    fake_pg.execute = _no_database
    previous_pg = sys.modules.get("mios_pg")
    previous_persist = ts._VERB_EMBED_PERSIST
    previous_embedder = ts._embed_one
    previous_catalog = ts._VERB_CATALOG
    previous_embeddings = dict(ts._VERB_EMBEDDINGS)
    try:
        sys.modules["mios_pg"] = fake_pg
        _reset(verb_emb={}, catalog=catalog, embed_one=_fixture_embed)
        with tempfile.TemporaryDirectory(prefix="mios-toolsearch-golden-") as tmp:
            path = os.path.join(tmp, "verb-embeddings.json")
            ts._VERB_EMBED_PERSIST = path
            fp = ts._verb_embed_fingerprint()
            assert fp == "319f8a51b044a5b73ca8379357fac419049a5f9b94b0216242cec4c5fedcb391", fp
            _run(ts._ensure_verb_embeddings())
            expected = (
                b'{"__fingerprint__": "319f8a51b044a5b73ca8379357fac419049a5f9b94b0216242cec4c5fedcb391", '
                b'"web_search": [0.25, 0.5], "read_file": [0.0, 1.0]}'
            )
            with open(path, "rb") as stream:
                assert stream.read() == expected
            assert ts._load_persisted_embeddings(path) == {
                "__fingerprint__": fp,
                "web_search": [0.25, 0.5],
                "read_file": [0.0, 1.0],
            }
            assert not os.path.exists(path + ".tmp")
    finally:
        if previous_pg is None:
            sys.modules.pop("mios_pg", None)
        else:
            sys.modules["mios_pg"] = previous_pg
        ts._VERB_EMBED_PERSIST = previous_persist
        ts._embed_one = previous_embedder
        ts._VERB_CATALOG = previous_catalog
        ts._VERB_EMBEDDINGS.clear()
        ts._VERB_EMBEDDINGS.update(previous_embeddings)

def test_embedding_prefix_hygiene():
    embedded_calls = []

    async def _embed_tracker(text, prefix=None, **_kw):
        embedded_calls.append((text, prefix))
        return [1.0, 0.0]

    mcp_tools = {"mcp.srv.query": {"namespace": "duckdb_", "tier": "rare",
                                   "description": "run a SQL query"}}
    _reset(verb_emb={}, mcp_emb={}, catalog=_CATALOG, mcp_tools=mcp_tools, embed_one=_embed_tracker)

    _run(ts.tool_search_logic(query="find on the web"))
    assert any(prefix == "search_query: " for _, prefix in embedded_calls), embedded_calls

    _run(ts._mcp_embed_new_tools())
    assert any(prefix == "search_document: " for _, prefix in embedded_calls), embedded_calls

def test_mcp_embeds_persist_and_failures_stop_the_pass():
    calls = []

    async def _ok(text, prefix=None, **_kw):
        calls.append(text)
        return [1.0, 0.0]

    tools = {f"mcp.srv.t{i}": {"namespace": "srv_", "tool": f"t{i}",
                               "description": f"tool {i}"} for i in range(3)}
    _reset(mcp_tools=tools, embed_one=_ok)
    _run(ts._mcp_embed_new_tools())
    assert len(calls) == 3 and len(ts._MCP_EMBEDDINGS) == 3, (calls, ts._MCP_EMBEDDINGS)
    assert os.path.exists(ts._MCP_EMBED_PERSIST)

    # A restart (empty memory, cache file kept) re-embeds nothing.
    persisted = ts._MCP_EMBED_PERSIST
    ts._MCP_EMBEDDINGS.clear(); ts._MCP_EMBED_CACHE.clear(); ts._MCP_EMBED_CACHE_LOADED = False
    calls.clear()
    _run(ts._mcp_embed_new_tools())
    assert calls == [] and len(ts._MCP_EMBEDDINGS) == 3, calls
    assert ts._MCP_EMBED_PERSIST == persisted

    # A failing lane is tried once per pass, then the cooldown holds later probes off.
    fails = []

    async def _down(text, prefix=None, **_kw):
        fails.append(text)
        return None

    _reset(mcp_tools=tools, embed_one=_down)
    _run(ts._mcp_embed_new_tools())
    _run(ts._mcp_embed_new_tools())
    assert len(fails) == 1, fails
    assert ts._MCP_EMBEDDINGS == {}

if __name__ == "__main__":
    fns = [v for k, v in sorted(globals().items()) if k.startswith("test_")]
    for fn in fns:
        fn()
        print("ok", fn.__name__)
    print(f"all {len(fns)} tests passed")
