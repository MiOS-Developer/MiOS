# AI-hint: Stdlib assert-script for mios_web_research. No network. Drives
# AI-related: ./mios_web_research.py
import asyncio
import contextvars
import json
import os
import re

_here = os.path.dirname(os.path.abspath(__file__))
_toml = "/usr/share/mios/mios.toml"
if not os.path.isfile(_toml):
    _toml = os.path.abspath(os.path.join(_here, "..", "..", "..", "..",
                                         "usr", "share", "mios", "mios.toml"))
if "MIOS_TOML" not in os.environ and os.path.isfile(_toml):
    os.environ["MIOS_TOML"] = _toml

os.environ.setdefault(
    "MIOS_SEARCH_ANCHOR_STOPWORDS",
    "the,and,for,with,from,that,this,are,was,were,has,have,you,your,our",
)

import mios_web_research as W

_routed = contextvars.ContextVar("routed", default=None)
_cenv = contextvars.ContextVar("cenv", default={})
_sources_var = contextvars.ContextVar("sources", default=None)
_conv_key = contextvars.ContextVar("conv_key", default="")
_src_turn = contextvars.ContextVar("src_turn", default=None)

def _url_has_path(u: str) -> bool:
    try:
        tail = u.split("://", 1)[-1]
        path = tail[tail.find("/"):] if "/" in tail else ""
        path = path.split("?", 1)[0].split("#", 1)[0]
        return any(s for s in path.split("/") if s)
    except Exception:
        return False

def _configure(**over):
    kw = dict(
        is_action_domain=lambda d: False,
        current_date_str=lambda: "2026-06-25",
        current_year=lambda: "2026",
        anchor_tokens=lambda t: set(),          # empty -> anchor filter skipped
        shares_anchor=lambda t, a: True,         # degrade-open
        url_has_path=_url_has_path,
        clean_web_text=lambda s: s,              # identity (isolate _strip_nav_chrome)
        routed_domain_var=_routed,
        client_env_var=_cenv,
        sources_var=_sources_var,
        conv_key_var=_conv_key,
        src_turn_var=_src_turn,
        sources_registry={},
        sources_registry_cap=64,
        max_sources=8,
        web_enrich_verbs={"web_search", "web_extract", "crawl"},
        location_sensitive_phrases=(),
        judge_model="judge",
        judge_endpoint="http://127.0.0.1:1/v1",
        web_research_enabled=True,
        web_research_passes=1,
        web_research_results=8,
        web_research_fanout=1,
        web_research_fetch_n=1,
        web_research_fetch_chars=3000,
        web_research_block_chars=1200,
        web_research_search_timeout=5.0,
        web_research_fetch_timeout=5.0,
        web_research_crawl_fallback=False,
        web_research_min_chars=50,
        web_research_crawl_timeout=5.0,
        web_research_crawl_max=6,
        web_research_use_news_category=False,
        web_research_time_range="",
        web_research_max_attempts=2,
    )
    kw.update(over)
    W.configure(**kw)

class _FakeProc:
    def __init__(self, out): self._out = out
    async def communicate(self): return (self._out, b"")
    def kill(self): pass

def _install_exec(router, counter):
    async def _fake_exec(*args, **kw):
        tool = args[0]
        counter[tool] = counter.get(tool, 0) + 1
        payload = router(tool, list(args))
        return _FakeProc(json.dumps(payload).encode("utf-8"))
    asyncio.create_subprocess_exec = _fake_exec

class _FakeResp:
    status_code = 200
    def __init__(self, payload): self._p = payload
    def json(self): return self._p

class _FakeClient:
    def __init__(self, *a, **k): pass
    async def __aenter__(self): return self
    async def __aexit__(self, *a): return False
    async def post(self, url, **k):
        verdict = _JUDGE_QUEUE.pop(0) if _JUDGE_QUEUE else {"answerable": True}
        return _FakeResp({"choices": [{"message": {"content": json.dumps(verdict)}}]})

class _FakeHttpx:
    AsyncClient = _FakeClient

_JUDGE_QUEUE: list = []
_REAL_EXEC = asyncio.create_subprocess_exec
_REAL_HTTPX = W.httpx

LONG = ("This is a real fetched article body with plenty of substantive prose "
        "describing the actual developments the user asked about, well over the "
        "minimum character threshold so it counts as real content. " * 3)

def _router_simple(tool, args):
    if tool == "mios-web-search":
        return {"results": [{"url": "https://example.com/article-one-2026",
                             "title": "Story One", "content": "snippet"}]}
    if tool == "mios-web-extract":
        return {"content": LONG}
    return {"success": False}

def test_judge_gate_loop_vs_stop():
    global _JUDGE_QUEUE
    W.httpx = _FakeHttpx
    try:
        _configure()
        _JUDGE_QUEUE = [{"answerable": True}]
        counter = {}
        _install_exec(_router_simple, counter)
        refined = {"web": True}
        out = asyncio.run(W._web_research_enrich("recent xyz developments", refined))
        assert out.startswith("LIVE WEB RESEARCH"), out[:60]
        assert counter.get("mios-web-search") == 1, counter
        _configure()
        _JUDGE_QUEUE = [{"answerable": False, "better_query": "sharper angle q",
                         "scrape_url": ""},
                        {"answerable": True}]
        counter = {}
        _install_exec(_router_simple, counter)
        out2 = asyncio.run(W._web_research_enrich("recent xyz developments", {"web": True}))
        assert counter.get("mios-web-search") == 2, counter
        assert out2.startswith("LIVE WEB RESEARCH"), out2[:60]
    finally:
        asyncio.create_subprocess_exec = _REAL_EXEC
        W.httpx = _REAL_HTTPX
    print("test_judge_gate_loop_vs_stop OK")

def test_step_recording_shape():
    global _JUDGE_QUEUE
    W.httpx = _FakeHttpx
    try:
        _configure(web_research_max_attempts=1)   # no judge call needed
        _JUDGE_QUEUE = []
        counter = {}
        _install_exec(_router_simple, counter)
        captured: list = []
        refined = {"web": True}
        out = asyncio.run(W._web_research_enrich(
            "recent xyz developments", refined, emit=captured.append))
        assert out.startswith("LIVE WEB RESEARCH"), out[:60]
        assert "real fetched article body" in out
        steps = refined.get("_web_steps")
        assert isinstance(steps, list) and steps, steps
        assert all(isinstance(s, dict) and "emoji" in s and "label" in s
                   and "detail" in s for s in steps), steps
        assert any(s["emoji"] == "\U0001F50E" for s in steps), "no search step"
        assert any(s["emoji"] == "\U0001F4D6" for s in steps), "no read step"
        stats = refined.get("_web_stats")
        assert stats and stats["real"] == 1 and stats["sources"] >= 1, stats
        assert refined.get("_web_sources"), "no _web_sources block"
        assert captured == steps, (captured, steps)
    finally:
        asyncio.create_subprocess_exec = _REAL_EXEC
        W.httpx = _REAL_HTTPX
    print("test_step_recording_shape OK")

NAV = ("[Home](https://news.example.com/) [About](https://news.example.com/about) "
       "[Contact](https://news.example.com/contact)")
PROSE = ("Real prose paragraph reporting the substantive facts the user asked "
         "about, with enough words to be retained as body content not chrome. " * 3)
INDEX_MD = NAV + "\n\n" + PROSE
STORY_URL = "https://news.example.com/story-about-the-big-thing-2026-01-02"

def _router_drill(tool, args):
    url = args[-1]
    if tool == "mios-web-search":
        return {"results": [{"url": "https://news.example.com/",
                             "title": "News Home", "content": "x"}]}
    if tool == "mios-web-extract":
        if url == STORY_URL:
            return {"content": "STORY BODY " + LONG}
        return {"content": "thin"}
    if tool == "mios-crawl":
        if url == "https://news.example.com/":
            return {"success": True, "markdown": INDEX_MD,
                    "links": [{"href": STORY_URL}]}
        return {"success": True, "markdown": "STORY BODY " + LONG, "links": []}
    if tool == "mios-firecrawl":
        return {"success": False}
    return {"success": False}

def test_nav_strip_and_two_hop_drill():
    global _JUDGE_QUEUE
    W.httpx = _FakeHttpx
    _orig_port = W._is_port_open
    try:
        _configure(web_research_max_attempts=1, web_research_crawl_fallback=True,
                   web_research_fetch_n=2, web_research_passes=1)
        W._is_port_open = lambda *a, **k: True   # crawl + firecrawl engines "up"
        _JUDGE_QUEUE = []
        counter = {}
        _install_exec(_router_drill, counter)
        refined = {"web": True}
        out = asyncio.run(W._web_research_enrich("the big thing", refined))
        steps = refined.get("_web_steps") or []
        assert any(s.get("label") == "reading the story" for s in steps), steps
        assert "STORY BODY" in out, out[:120]
        assert "/about" not in out and "/contact" not in out, "nav chrome leaked"
    finally:
        asyncio.create_subprocess_exec = _REAL_EXEC
        W.httpx = _REAL_HTTPX
        W._is_port_open = _orig_port
    print("test_nav_strip_and_two_hop_drill OK")

def _capturing_router(sink):
    def _router(tool, args):
        if tool == "mios-web-search":
            sink.append(list(args))
            return {"results": [{"url": "https://example.com/article-one-x",
                                 "title": "Story One", "content": "snippet"}]}
        if tool == "mios-web-extract":
            return {"content": LONG}
        return {"success": False}
    return _router

def test_recency_flag_drives_time_range():
    global _JUDGE_QUEUE
    W.httpx = _FakeHttpx
    try:
        _configure(web_research_max_attempts=1, web_research_recency_range="month")
        _JUDGE_QUEUE = []
        sink_a: list = []
        _install_exec(_capturing_router(sink_a), {})
        out = asyncio.run(W._web_research_enrich("xyz developments", {"news": True}))
        assert out.startswith("DATED SOURCE EVIDENCE") and "insufficient" in out, out[:100]
        assert sink_a, "no search fired"
        a = sink_a[0]
        assert "--time-range" in a and a[a.index("--time-range") + 1] == "month", a
        assert a[-1].endswith("2026"), a[-1]   # current year appended (time-sensitive)

        _configure(web_research_max_attempts=1, web_research_recency_range="month")
        sink_a2: list = []
        _install_exec(_capturing_router(sink_a2), {})
        asyncio.run(W._web_research_enrich(
            "xyz developments", {"web": True, "needs_recency": True}))
        a2 = sink_a2[0]
        assert "--time-range" in a2 and a2[a2.index("--time-range") + 1] == "month", a2

        _configure(web_research_max_attempts=1, web_research_recency_range="week")
        sink_a3: list = []
        _install_exec(_capturing_router(sink_a3), {})
        asyncio.run(W._web_research_enrich("xyz developments", {"news": True}))
        a3 = sink_a3[0]
        assert "--time-range" in a3 and a3[a3.index("--time-range") + 1] == "week", a3

        _configure(web_research_max_attempts=1, web_research_recency_range="month")
        sink_b: list = []
        _install_exec(_capturing_router(sink_b), {})
        asyncio.run(W._web_research_enrich("what happened today", {"web": True}))
        b = sink_b[0]
        assert "--time-range" not in b, b      # no lexical recency from a query word
        assert "2026" not in b[-1], b[-1]      # no year appended without the model flag
    finally:
        asyncio.create_subprocess_exec = _REAL_EXEC
        W.httpx = _REAL_HTTPX
    print("test_recency_flag_drives_time_range OK")

def test_source_registry_cluster():
    _stop = {"the", "and", "for", "with", "from", "that", "this", "are", "was",
             "were", "has", "have", "you", "your", "our", "what", "about"}
    _configure(
        anchor_tokens=lambda t: {
            w for w in re.findall(r"[a-z0-9]{3,}", (t or "").lower())
            if w not in _stop
        }
    )   # wires _sources_var/_conv_key/_src_turn/_SOURCES_REGISTRY + caps + real anchors

    def _run():
        _conv_key.set("chat-xyz")
        _sources_var.set([])
        W._src_turn_init()
        assert W._src_turn_key() == "chat-xyz"
        W._src_record([
            {"title": "Story One", "url": "https://example.com/article-one"},
            {"title": "Home", "url": "https://example.com/"},          # bare homepage
            {"title": "junk", "url": "not-a-url"},                      # dropped
            {"title": "Story One dup", "url": "https://example.com/article-one"},  # dup url
        ])
        refs = W._src_collected()
        urls = [u for _t, u in refs]
        assert urls == ["https://example.com/article-one"], urls

        md = W._sources_markdown(refs)
        assert "**Sources:**" in md and "https://example.com/article-one" in md
        meta = W._sources_metadata(refs)
        assert meta == [{"n": 1, "title": "Story One",
                         "url": "https://example.com/article-one"}], meta
        text = "see https://example.com/article-one for details"
        ann = W._sources_annotations(refs, text)
        assert ann[0]["type"] == "url_citation"
        assert ann[0]["start_index"] == text.find("https://example.com/article-one")

        kept = W._filter_relevant_sources(refs, "a Story about One")
        assert kept == refs, kept
        kept_none = W._filter_relevant_sources(refs, "completely unrelated zzzz")
        assert kept_none == [], f"off-topic sources must be dropped, got {kept_none}"

        # F20 regression: stopword/unrelated AI-privacy links must never survive a weather/PC query
        off_topic = [
            ("Don't let Claude use your actual computer from the CLI - Reddit",
             "https://www.reddit.com/r/ClaudeAI/comments/abc/dont_let_claude_use_your_actual_computer/"),
            ("AI Privacy Risks: How AI Uses Personal Data",
             "https://www.privacyglobal.org/blog/ai-and-privacy-how-ai-uses-personal-data/"),
            ("Google's AI Has Access to More Than You Think - PCMag",
             "https://www.pcmag.com/explainers/google-has-access-to-more-than-you-think"),
        ]
        filtered_weather = W._filter_relevant_sources(
            off_topic,
            "Current weather could not be retrieved from the search query.",
            "what is the weather today",
        )
        assert filtered_weather == [], f"off-topic sources survived: {filtered_weather}"
        filtered_bypass = W._filter_relevant_sources(
            off_topic,
            "As an AI, I respect your personal privacy and your computer data from Google.",
            "what's the weather",
        )
        assert filtered_bypass == [], f"answer-overlap bypass survived: {filtered_bypass}"
        qparam_poison = [
            ("AI Privacy Risks: How AI Uses Personal Data",
             "https://www.privacyglobal.org/blog/ai-privacy?ref=weather#forecast"),
        ]
        assert W._filter_relevant_sources(
            qparam_poison,
            "Privacy risks are documented here.",
            "what's the weather",
        ) == [], "query/fragment parameter should not spoof topical overlap"
        assert W._filter_relevant_sources(
            off_topic,
            "As an AI, I respect your personal privacy and your computer data from Google.",
            "what is this?",
        ) == [], "stopword-only query must not degrade open to answer-only tokens"
        weather_refs = off_topic + [("Toronto Current Weather", "https://www.theweathernetwork.com/en/city/ca/ontario/toronto/current")]
        filtered_loc = W._filter_relevant_sources(
            weather_refs,
            "Toronto current weather is 13 C and clear.",
            "weather Toronto",
        )
        assert [u for _, u in filtered_loc] == ["https://www.theweathernetwork.com/en/city/ca/ontario/toronto/current"], filtered_loc

    import contextvars as _cv
    _cv.copy_context().run(_run)
    print("test_source_registry_cluster OK")

def test_src_record_from_text_harvest():
    _configure()

    def _run():
        _conv_key.set("chat-harvest")
        _sources_var.set([])
        W._src_turn_init()
        W._src_record_from_text(
            "answer body\n\n**Sources:**\n1. Title A — https://site.test/a\n"
            "2. Title B — https://site.test/b\n")
        urls = [u for _t, u in W._src_collected()]
        assert "https://site.test/a" in urls and "https://site.test/b" in urls, urls

        _sources_var.set([])
        W._SOURCES_REGISTRY[W._src_turn_key()] = []
        W._harvest_sub_sources({"mios_sources": [
            {"title": "Struct", "url": "https://site.test/structured"}]}, "ignored")
        urls2 = [u for _t, u in W._src_collected()]
        assert "https://site.test/structured" in urls2, urls2

    import contextvars as _cv
    _cv.copy_context().run(_run)
    print("test_src_record_from_text_harvest OK")

def test_web_text_anchor_helpers_native():

    assert W._url_has_path("https://x.com/") is False
    assert W._url_has_path("https://x.com") is False
    assert W._url_has_path("https://x.com/aaa/bbb/ccc/ddd") is True

    raw = ("* [Navlbl](https://s.test/)\n"
           "Prose Zzqqx with an [Anchortxt](https://s.test/x) retained.\n"
           "![Imgalt](https://s.test/img.png)\n\n\n\nTailz.")
    cleaned = W._clean_web_text(raw)
    assert "https://s.test/x" not in cleaned          # inline URL flattened away
    assert "Anchortxt" in cleaned                      # anchor text retained
    assert "](https://s.test/)" not in cleaned         # nav bullet line dropped
    assert "![Imgalt]" not in cleaned                  # image stripped
    assert "\n\n\n" not in cleaned                      # blank runs collapsed
    assert W._clean_web_text("") == ""

    toks = W._anchor_tokens("Zorptel ab Quibblers")
    assert "zorptel" in toks                            # alpha-initial, len>=3, lowercased
    assert "quibbler" in toks                           # 'Quibblers' (len>=5, -s) folded
    assert "ab" not in toks                             # len<3 dropped
    _sw = next((w for w in W._ANCHOR_STOPWORDS if len(w) >= 3 and w.isalpha()), None)
    assert _sw is not None
    assert _sw not in W._anchor_tokens(f"Zorptel {_sw} Quibblers")

    anchor = W._anchor_tokens("Zorptel Quibblers Frobnak")
    assert len(anchor) >= 2
    assert W._shares_anchor("brand Zorptel item", anchor) is True
    assert W._shares_anchor("aaaa bbbb cccc", anchor) is False
    assert W._shares_anchor("whatever", {"single"}) is False
    assert W._shares_anchor("whatever", set()) is True
    assert W._shares_anchor("Claude Code Privacy Guide", W._anchor_tokens("weather")) is False
    assert W._shares_anchor("Toronto Current Weather", W._anchor_tokens("weather")) is True
    print("test_web_text_anchor_helpers_native OK")

def test_link_rank_scorer_ssot():
    d = W._LINK_RANK_DEFAULTS
    src = "https://syn.invalid/"                       # the index page itself (skipped)

    _slug = ("a" * d["slug_min_len"]) + "-z"           # has '-', len >= slug_min_len
    _slug_digit = ("a" * d["slug_min_len"]) + "-7"     # same, but carries a digit
    _long_anchor = "h" * d["anchor_min_len"]           # len >= anchor_min_len
    rich = "https://syn.invalid/sec/" + _slug_digit
    medium = "https://syn.invalid/" + _slug
    weak = "https://syn.invalid/ab"
    cands = [(_long_anchor, rich), ("", medium), ("", weak)]

    rich_score = (d["seg_base"] * 2 + d["slug_weight"]
                  + d["digit_weight"] + d["anchor_weight"])
    medium_score = d["seg_base"] * 1 + d["slug_weight"]
    weak_score = d["seg_base"] * 1
    assert weak_score < d["min_score"]                 # weak below the drop cutoff
    assert medium_score >= d["min_score"] and rich_score > medium_score

    ranked = W._rank_links_by_structure(cands, src, set())
    assert ranked == [rich, medium], ranked

    over_top = {**d, "top_n": 1}                        # keep only the top result
    assert W._rank_links_by_structure(cands, src, set(), cfg=over_top) == [rich], "top_n"
    over_min = {**d, "min_score": rich_score}           # raise cutoff -> medium drops
    assert W._rank_links_by_structure(cands, src, set(), cfg=over_min) == [rich], "min_score"
    over_slug = {**d, "slug_weight": 0}                 # zero the slug bonus -> medium falls
    assert medium not in W._rank_links_by_structure(cands, src, set(), cfg=over_slug), "slug_weight"

    _orig = W._toml_section
    try:
        W._toml_section = lambda name: ({"top_n": 1, "slug_weight": 9}
                                        if name == "web_research" else {})
        cfg = W._link_rank_cfg()
        assert cfg["top_n"] == 1 and cfg["slug_weight"] == 9, cfg
        assert cfg["anchor_min_len"] == d["anchor_min_len"], cfg   # omitted -> default
        assert cfg["link_rank_mode"] == d["link_rank_mode"], cfg

        def _boom(name):
            raise RuntimeError("malformed config")
        W._toml_section = _boom
        assert W._link_rank_cfg() == d, "raise -> defaults"
        W._toml_section = lambda name: ["not", "a", "table"]   # non-dict section
        assert W._link_rank_cfg() == d, "non-dict -> defaults"
        W._toml_section = lambda name: {"slug_weight": "NaN", "top_n": 2}  # garbage value
        cfg_bad = W._link_rank_cfg()
        assert cfg_bad["slug_weight"] == d["slug_weight"], cfg_bad   # bad key keeps default
        assert cfg_bad["top_n"] == 2, cfg_bad                        # good key still applies
    finally:
        W._toml_section = _orig

    over_embed = {**d, "link_rank_mode": "embed"}
    assert (W._rank_links(cands, src, set(), cfg=over_embed)
            == W._rank_links_by_structure(cands, src, set(), cfg=d)), "embed degrade-open"
    print("test_link_rank_scorer_ssot OK")



# ==============================================================================
# Consolidated from test_mios_applet_webresearch.py (task_1006)
# ==============================================================================
# AI-hint: Isolation tests for the web-research SSE applet (mios_pipe.routing.applet_webresearch).
# AI-related: mios_pipe.routing
# AI-functions: check, _events, main

"""Isolation tests for the web-research SSE applet (mios_pipe.routing.applet_webresearch)."""
import asyncio
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_pipe.routing import applet_webresearch as wr  # noqa: E402

_fails_applet_webresearch = 0

def _check_applet_webresearch(cond, msg):
    global _fails_applet_webresearch
    print(("[PASS] " if cond else "[FAIL] ") + msg)
    if not cond:
        _fails_applet_webresearch += 1

async def _collect(query, dispatch, **kw):
    frames = []
    async for f in wr.stream_webresearch(query, dispatch, **kw):
        frames.append(f)
    return frames

def _events(frames):
    return [f.split("\n", 1)[0].replace("event: ", "") for f in frames]

async def _main_async_applet_webresearch():
    async def d_ok(tool, args):
        _check_applet_webresearch(tool == "web_search", "dispatch invoked with web_search verb")
        _check_applet_webresearch(args.get("query") == "langs", "query forwarded to dispatch args")
        return {"results": [
            {"title": "Rust", "url": "https://rust-lang.org", "snippet": "systems lang"},
            {"title": "Zig", "url": "https://ziglang.org"},
        ]}
    fr = await _collect("langs", d_ok, limit=5)
    ev = _events(fr)
    _check_applet_webresearch(ev[0] == "status", f"first frame is status ({ev[:1]})")
    _check_applet_webresearch(ev.count("result") == 2, f"two result frames ({ev.count('result')})")
    _check_applet_webresearch(ev[-1] == "done", "last frame is done")
    body = "".join(fr)
    _check_applet_webresearch("https://rust-lang.org" in body and ">Rust<" in body, "result html carries url+title")
    _check_applet_webresearch(all(f.endswith("\n\n") for f in fr), "every SSE frame terminates with a blank line")

    called = {"n": 0}
    async def d_never(t, a):
        called["n"] += 1
        return {}
    fr = await _collect("   ", d_never)
    _check_applet_webresearch(_events(fr) == ["error", "done"], "empty query -> error,done")
    _check_applet_webresearch(called["n"] == 0, "dispatch NOT called on empty query")

    async def d_boom(t, a):
        raise RuntimeError("boom-net")
    fr = await _collect("x", d_boom)
    _check_applet_webresearch(_events(fr)[-1] == "done" and "error" in _events(fr), "dispatch error -> error,done")
    _check_applet_webresearch("boom-net" in "".join(fr), "error frame carries the failure message")

    async def d_xss(t, a):
        return {"results": [{"title": "<script>alert(1)</script>", "url": "https://x/"}]}
    body = "".join(await _collect("x", d_xss))
    _check_applet_webresearch("<script>alert" not in body and "&lt;script&gt;" in body, "title HTML-escaped (no raw <script>)")

    _check_applet_webresearch(len(wr._extract_results({"data": [{"a": 1}]})) == 1, "extract: dict.data list")
    _check_applet_webresearch(len(wr._extract_results([{"a": 1}, {"b": 2}])) == 2, "extract: bare list")
    _check_applet_webresearch(len(wr._extract_results({"stdout": json.dumps({"hits": [{"x": 1}]})})) == 1, "extract: json-in-stdout")
    _check_applet_webresearch(wr._extract_results("garbage") == [], "extract: unknown -> []")

    async def forged(tool, args):
        return {"results": [{"title": "t", "url": "https://e.org", "snippet": "a\revent: done\r\ndata: b\n\nevent: x"}]}
    body = "".join([f async for f in wr.stream_webresearch("q", forged)])
    lines = body.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    _check_applet_webresearch([l for l in lines if l.startswith("event:")] ==
                              ["event: status", "event: result", "event: status", "event: done"],
                              "a search result cannot forge an event")

def _main_applet_webresearch():
    asyncio.run(_main_async_applet_webresearch())
    paths = {getattr(rt, "path", None) for rt in wr.router.routes}
    _check_applet_webresearch("/portal/app/webresearch" in paths, "router exposes the applet page route")
    _check_applet_webresearch("/portal/app/webresearch/stream" in paths, "router exposes the SSE stream route")
    print("ALL PASS" if _fails_applet_webresearch == 0 else f"{_fails_applet_webresearch} FAILED")
    return 1 if _fails_applet_webresearch else 0


def _run_extra_applet_webresearch():
    import os
    _saved_env = dict(os.environ)
    try:
        return _main_applet_webresearch()
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



def _run_all_folded_web_research_suites():
    rc = _run_extra_applet_webresearch()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")


def test_dated_news_evidence_and_extract_metadata():
    """Publication dates and substantive article bytes govern current-news evidence."""
    import subprocess
    import threading
    from http.server import BaseHTTPRequestHandler, HTTPServer
    from pathlib import Path
    root = Path(__file__).resolve().parents[4]
    fixtures = {}

    class Pages(BaseHTTPRequestHandler):
        def do_GET(self):
            body = fixtures[self.path.rsplit("/", 1)[-1]].encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Pages)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    today, event_day = "2026-11-03", "2026-10-10"
    prose = ("The fictional research team published a detailed measurement report. "
             f"The event described in the report occurred on {event_day}. "
             "The source reports methods, observations and limitations without making a new event claim. " * 3)
    def article(url, published, *, modified="", event="", body=prose):
        schema = {"@type": "NewsArticle", "mainEntityOfPage": {"@id": url},
                  "headline": "Synthetic dated measurement report", "datePublished": published,
                  "dateModified": modified}
        if event:
            schema["about"] = {"@type": "Event", "startDate": event}
        return ('<html><head><script type="application/ld+json">' + json.dumps(schema)
                + '</script></head><body><article><p>' + body + '</p></article></body></html>')
    urls = {kind: f"http://127.0.0.1:{server.server_port}/reports/{kind}" for kind in
            ("verified", "old", "index", "loading", "event-only", "future")}
    fixtures |= {
        "verified": article(urls["verified"], today, event="2026-10-10"),
        "old": article(urls["old"], "2024-01-02", modified=today, event=today),
        "index": '<html><head><meta property="og:type" content="website"></head><main><p>'
                 + prose + '</p><a href="/reports/verified">story</a></main></html>',
        "loading": '<html><head><meta property="og:type" content="article">'
                   '<meta property="article:published_time" content="' + today + '"></head>'
                   '<main><div role="progressbar" aria-busy="true">' + ("Loading " * 120)
                   + '</div></main></html>',
        "event-only": article(urls["event-only"], "", event=today),
        "future": article(urls["future"], "2026-11-04", event=today),
    }
    documents = {}
    try:
        for kind, url in urls.items():
            done = subprocess.run([str(root / "tools/lib/miosd.sh"), "mios-web-extract", "--limit", "3000", url],
                                  capture_output=True, text=True, timeout=30)
            if done.returncode == 127:
                print("SKIP test_dated_news_evidence_and_extract_metadata: " + done.stderr.strip())
                return
            documents[kind] = json.loads(done.stdout)
            # The research stages must reject a page on its metadata, not for lack of text.
            documents[kind]["content"] = prose
    finally:
        server.shutdown()
        server.server_close()
    assert documents["verified"]["published_date"] == today
    assert documents["verified"]["event_dates"] == ["2026-10-10"]
    assert documents["old"]["published_date"] == "2024-01-02" and documents["old"]["modified_date"] == today
    assert documents["loading"]["article_text"] == ""
    assert documents["index"]["document_type"] == "unverified"
    assert documents["event-only"]["published_date"] == ""
    print("article metadata keeps publication, modification and event dates separate: OK")
    from mios_verity import _news_article_evidence
    timed = dict(documents["verified"], published_date="2026-11-03T00:15:00Z",
                 fetched_at="2026-11-03T03:00:00Z")
    local, reason = _news_article_evidence({"url": urls["verified"]}, timed,
        today="2026-11-02", timezone="America/New_York", time_range="day",
        min_chars=300, block_chars=300)
    assert not reason and local["published_date"] == "2026-11-02"
    assert local["published_at"] == "2026-11-03T00:15:00Z" and local["event_dates"] == ["2026-10-10"]
    stale = dict(documents["old"], fetched_at="2026-11-03T03:00:00Z")
    rejected, _ = _news_article_evidence({"url": urls["old"]}, stale,
        today=today, timezone="America/New_York", time_range="day", min_chars=300, block_chars=300)
    assert rejected is None
    print("caller date/timezone governs publication day; retrieval timestamp never refreshes an old article: OK")


    def router(kinds, sink):
        def run(tool, args):
            if tool == "mios-web-search":
                sink.append(args)
                return {"results": [{"url": urls[k], "title": "Synthetic " + k,
                    "publishedDate": today, "content": "Search result only; not article proof."} for k in kinds]}
            if tool == "mios-web-extract":
                kind = args[-1].rsplit("/", 1)[-1]
                return documents[kind]
            return {"success": False}
        return run
    saved_httpx = W.httpx
    token = _sources_var.set([])
    try:
        _configure(current_date_str=lambda: today, web_research_fetch_n=6,
                   web_research_passes=1, web_research_min_chars=300,
                   web_research_recency_range="day", web_research_crawl_max=0,
                   web_research_use_news_category=True)
        # No judge is allowed to certify these synthetic fixtures.
        W.httpx = type("NoJudge", (), {"AsyncClient": lambda *a, **k:
                    (_ for _ in ()).throw(AssertionError("news evidence must not depend on a model judge"))})
        sink = []
        _install_exec(router(list(fixtures), sink), {})
        refined = {"intent": "chat", "news": True}
        out = asyncio.run(W._web_research_enrich("synthetic current reports", refined))
        assert out.startswith("DATED SOURCE EVIDENCE")
        assert len(refined["_news_evidence"]) == 1, refined
        evidence = refined["_news_evidence"][0]
        assert evidence["url"] == urls["verified"] and evidence["event_dates"] == ["2026-10-10"]
        assert refined["_web_stats"]["real"] == 1 and refined["_web_stats"]["rejected"] == 5
        answer = refined["_news_answer"]
        assert "published " + today in answer and "2026-10-10" in answer
        assert "do not establish when" in answer
        assert all(urls[k] not in refined["_web_sources"] for k in fixtures if k != "verified")
        assert "--news" in sink[0] and sink[0][sink[0].index("--time-range") + 1] == "day"
        assert W._src_collected() == [(evidence["title"], urls["verified"])], W._src_collected()
        print("old/index/loading/event-only/future news fixtures are excluded; dated article is quoted: OK")
        _configure(current_date_str=lambda: today, web_research_fetch_n=6,
                   web_research_passes=1, web_research_min_chars=300,
                   web_research_recency_range="day", web_research_crawl_max=0)
        _install_exec(router(["old", "index", "loading"], []), {})
        absent = {"intent": "chat", "news": True}
        asyncio.run(W._web_research_enrich("synthetic reports", absent))
        assert absent["_news_evidence"] == [] and absent["_web_stats"]["real"] == 0
        assert "couldn't verify" in absent["_news_answer"] and absent["_web_sources"] == ""
        print("insufficient dated evidence yields an explicit gap rather than invented current facts: OK")
    finally:
        _sources_var.reset(token)
        asyncio.create_subprocess_exec = _REAL_EXEC
        W.httpx = saved_httpx


def test_empty_host_urls_rejected():
    assert W._is_valid_http_url("https://example.org/weather") is True
    assert W._is_valid_http_url("http://example.org/a") is True
    assert W._is_valid_http_url("http:///go/v1/broken") is False
    assert W._is_valid_http_url("https:///path") is False
    assert W._is_valid_http_url("javascript:alert(1)") is False
    token = _sources_var.set([])
    try:
        W._src_record([
            {"title": "Broken", "url": "http:///go/v1/bad"},
            {"title": "Good", "url": "https://example.org/good"},
        ])
        assert W._src_collected() == [("Good", "https://example.org/good")], W._src_collected()
    finally:
        _sources_var.reset(token)
    print("test_empty_host_urls_rejected OK")


def test_web_readers_open_public_pages_only():
    import contextlib, http.server, socket, subprocess, threading, urllib.error
    from pathlib import Path
    from unittest import mock
    import mios_public_web as P
    for address, public in {"1.1.1.1": True, "2606:4700:4700::1111": True, "127.0.0.1": False, "::1": False,
                            "10.0.0.1": False, "192.168.1.1": False, "169.254.169.254": False, "100.65.1.1": False,
                            "0.0.0.0": False, "224.0.0.1": False, "fe80::1%2": False, "fd00::1": False,
                            "::ffff:10.0.0.1": False, "64:ff9b::a00:1": False, "2002:a00:1::": False}.items():
        assert P._public(address) is public, address
    hits = []
    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            hits.append(self.path)
            self.send_response(302 if self.path.startswith("/to/") else 200)
            if self.path.startswith("/to/"):
                self.send_header("Location", self.path[4:])
            self.end_headers()
            self.wfile.write(b"<main><p>secret</p></main>")
        def log_message(self, *_a):
            pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    port, real = server.server_address[1], socket.getaddrinfo
    clean = {k: v for k, v in os.environ.items() if not k.lower().endswith("_proxy")}

    @contextlib.contextmanager
    def public_name():      # public.example resolves to a public address that is this test's server
        def lookup(host, *a, **k):
            return real("127.0.0.1" if host == "public.example" else host, *a, **k)
        with mock.patch.object(P.socket, "getaddrinfo", lookup), \
             mock.patch.object(P, "_excepted", lambda host: host == "public.example"):
            yield

    def get(url):
        try:
            return P.open_public(url, 5).read()
        except (PermissionError, urllib.error.URLError) as exc:
            return str(exc)
    try:
        # a browser reads each of these as 127.0.0.1
        for odd in ("http:///127.0.0.1/", "http://%3127.0.0.1/", "http://127.0.0.1\\@1.1.1.1/", "http://127.0.0.1./", "http://2130706433/",
                    "http://foo.localhost:8700/", "http:/\t/127.0.0.1\\@1.1.1.1/", "h\nttp:/\t/017700000001\\x",
                    "chrome-error://chromewebdata/"):
            try:
                P.check(odd)
            except PermissionError:
                continue
            raise AssertionError(odd)
        P.check("https://1.1.1.1/a%20b?c=\\d")
        with mock.patch.dict(os.environ, clean, clear=True):
            assert "inside this machine" in get(f"http://127.0.0.1:{port}/a") and not hits, hits
            with public_name():
                assert b"secret" in get(f"http://public.example:{port}/b")
                assert "inside this machine" in get(f"http://public.example:{port}/to/http://127.0.0.1:{port}/c")
                assert "unknown url type" in get(f"http://public.example:{port}/to/ftp://127.0.0.1/c")
            assert not any(path == "/c" for path in hits), hits
            os.environ["http_proxy"] = os.environ["https_proxy"] = f"http://127.0.0.1:{port}"       # a local proxy may be used, but not to go inside
            assert b"secret" in get("http://1.1.1.1/d")
            assert "Tunnel connection failed" in get("https://1.1.1.1/d")
            assert "inside this machine" in get("https://169.254.169.254/e")
            assert "inside this machine" in get("http://169.254.169.254/e") and hits[-1].endswith("/d")
        tools = Path(__file__).resolve().parents[4] / "usr/libexec/mios"
        for tool in ("mios-web-extract", "mios-crawl", "mios-firecrawl"):
            count = len(hits)
            out = subprocess.run([sys.executable, str(tools / tool), f"http://127.0.0.1:{port}/f"],
                                 capture_output=True, text=True, env=clean, timeout=60)
            answer = json.loads(out.stdout)
            assert answer["success"] is False and "inside this machine" in answer["error"], answer
            assert len(hits) == count, hits
    finally:
        server.shutdown()
        server.server_close()
    print("test_web_readers_open_public_pages_only OK")


def test_pictures_and_crawled_pages_stay_outside():
    import asyncio, importlib.util, types
    from pathlib import Path
    from unittest import mock
    import httpx
    import mios_public_web as P
    asked, routes = [], {
        "https://1.1.1.1/pic": (302, {"location": "http://127.0.0.1:8700/x"}, b""), "https://1.1.1.1/ok": (302, {"location": "/end"}, b""),
        "https://1.1.1.1/end": (200, {}, b"end"), "http://10.0.0.5/a": (302, {"location": "http://10.0.0.6/b"}, b""),
        "http://10.0.0.6/b": (200, {}, b"own")}

    def answer(request):
        url = str(request.url.copy_with(userinfo=b""))
        asked.append(url)
        status, headers, body = routes[url]
        return httpx.Response(status, headers=headers, content=body)

    async def get(url):
        async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as client:
            try:
                return (await P.get_following(client, url))[0].content
            except PermissionError:
                return None
    assert asyncio.run(get("https://1.1.1.1/pic")) is None and asked == ["https://1.1.1.1/pic"], asked
    assert asyncio.run(get("https://a%20b@1.1.1.1/pic")) is None and len(asked) == 1, asked     # a login part is no way to count as inside
    assert asyncio.run(get("https://1.1.1.1/ok")) == b"end"
    assert asyncio.run(get("http://10.0.0.5/a")) == b"own"      # the person's own picture server
    assert [P.on_this_machine(u) for u in ("http://127.0.0.1:8700/v1", "http://localhost/", "http://169.254.169.254/", "http://100.64.0.9/", "https://1.1.1.1/")] \
        == [True, True, True, False, False]

    from mios_pipe.federation import a2a
    posted = []

    class Client:
        async def post(self, url, **_k):
            posted.append(url)
    async def client():
        return Client()
    hooks = {"t": {n: {"url": u} for n, u in enumerate(("http://127.0.0.1:8700/v1/x", "http://100.64.0.9/hook"))}}
    with mock.patch.object(a2a, "_get_client", client), mock.patch.dict(a2a._A2A_PUSH_CONFIGS, hooks):
        asyncio.run(a2a._a2a_fire_push_notifications({"id": "t"}))
    assert posted == ["http://100.64.0.9/hook"], posted

    from mios_pipe.routing import vision
    routes["https://1.1.1.1/page"] = 200, {"content-type": "text/html"}, b'<meta property="og:image" content="http://127.0.0.1:8700/x">'
    asked.clear()

    async def see():
        async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as web:
            async def its():
                return web
            with mock.patch.object(vision, "_get_client", its):
                return await vision._vision_inline_remote_images(
                    [{"content": [{"type": "image_url", "image_url": {"url": "https://1.1.1.1/page"}}]}])
    assert asyncio.run(see()) is False and asked == ["https://1.1.1.1/page"], asked

    names = {name: mock.MagicMock() for name in ("crawl4ai", "fastapi", "pydantic")}
    names["pydantic"].BaseModel = object
    names["fastapi"].FastAPI.return_value.get = names["fastapi"].FastAPI.return_value.post = lambda _path: lambda f: f
    path = Path(__file__).resolve().parents[1] / "crawl4ai/mios-crawl4ai-service.py"
    spec = importlib.util.spec_from_file_location("crawl_service", path)
    service = importlib.util.module_from_spec(spec)
    with mock.patch.dict(sys.modules, names):
        spec.loader.exec_module(service)

    class Page:
        main_frame = object()

        def __init__(self, *steps):
            self.steps = steps

        def on(self, _event, seen):
            self.seen = seen

        async def goto(self, *_a, **_k):
            for url, address, frame in self.steps:
                async def at(address=address):
                    return address and {"ipAddress": address, "port": 80}
                self.seen(types.SimpleNamespace(url=url, server_addr=at, frame=frame or self.main_frame,
                                                request=types.SimpleNamespace(is_navigation_request=lambda: True)))

        async def content(self):
            return "<p>page</p>"

        async def title(self):
            return "t"
    public, inside = ("https://a.example/", "1.1.1.1", None), ("http://b.example/", "127.0.0.1", None)
    for steps, hosts, opens in (((public,), [], True), ((public, inside), [], False), ((public, inside), ["b.example"], True),
                                ((public, ("http://[::1]/", "::ffff:10.0.0.1", None)), [], False),
                                ((public, ("http://127.0.0.1/", "", None)), [], False),
                                ((public, ("http://ad.example/", "10.0.0.1", object())), [], True)):
        try:
            got = asyncio.run(service._open(Page(*steps), "https://a.example/", hosts, 1)) == ("<p>page</p>", "t")
        except PermissionError:
            got = False
        assert got is opens, (steps, hosts)
    print("test_pictures_and_crawled_pages_stay_outside OK")


if __name__ == "__main__":
    _run_all_folded_web_research_suites()
    test_web_readers_open_public_pages_only()
    test_pictures_and_crawled_pages_stay_outside()
    test_web_text_anchor_helpers_native()
    test_link_rank_scorer_ssot()
    test_judge_gate_loop_vs_stop()
    test_step_recording_shape()
    test_nav_strip_and_two_hop_drill()
    test_recency_flag_drives_time_range()
    test_source_registry_cluster()
    test_src_record_from_text_harvest()
    test_dated_news_evidence_and_extract_metadata()
    test_empty_host_urls_rejected()
    print("ALL mios_web_research tests passed")
