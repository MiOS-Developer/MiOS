// AI-hint: Unit suite for the MiOS Portal (usr/lib/mios/ts/portal): renders every page from fixture SSOT/catalogue facts with its loading, off, empty and error state, the sidebar, its search and pins, the machine switcher, page addresses and another machine's frame, resolves app links (serve route, public host, host:port, localhost, named service, Portal proxy) and desktop launch targets (stream first, warned options last, .rdp files, browser streams, unsafe schemes dropped), checks the phone-width layout contract and that the stylesheet carries no colour literals, and that the committed bundle matches its sources.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/bundle.ts, /tests/fixtures/portal-home/facts.json, /tests/fixtures/portal-home/desktops.json, /tests/test-portal-home.sh
// AI-functions: facts, desktops, at, hexJson

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import type { DesktopFacts, Facts, SpecNode, View } from "../../usr/lib/mios/ts/portal/facts.ts";
import { appLinks, frameHref, joinPath, parseRoute, parseUrlTemplate, portalRoot, routeHref, serveHref, sshHref, startPlace, webTerminal } from "../../usr/lib/mios/ts/portal/links.ts";
import { actionAddress, clientPlatform, desktopOptions, filterDelivery, fullScreenHref, ideTiles, nativeLinks, rdpFilename, remoteAuthority, sshReach, tailnetOnly } from "../../usr/lib/mios/ts/portal/desktops.ts";
import { appGroups, buildView, hostRows, laneRows, offReason, stubView } from "../../usr/lib/mios/ts/portal/view.ts";
import { drawer, esc, MACHINE_PAGES, renderAccounts, renderApps, renderBlockedFrame, renderChart, renderChatOff, renderAddresses, renderDesktopOptions, renderDesktops, renderFiles, renderHead, renderHomeMore, renderHomeNote, renderHostList, renderHostTitle, renderHosts, renderIdeTiles, renderLog, renderLogPicker, renderMachines, renderModels, renderNav, renderNavSearch, renderNetwork, renderOverview, renderPeer, renderResults, renderServices, renderShell, renderStorage, renderTerminals, renderTracing, renderUpdates, sampleOf, tilesOf } from "../../usr/lib/mios/ts/portal/render.ts";
import { homeCss } from "../../usr/lib/mios/ts/portal/styles.ts";
import { buildBundle } from "../../usr/lib/mios/ts/portal/bundle.ts";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, "../..");
const FIX = join(ROOT, "tests/fixtures/portal-home");

function facts(): Facts {
  return JSON.parse(readFileSync(join(FIX, "facts.json"), "utf8")) as Facts;
}

function desktops(which: "blade" | "windows" | "probe"): DesktopFacts {
  const d = JSON.parse(readFileSync(join(FIX, "desktops.json"), "utf8"));
  return which === "probe" ? d.probe : { ...d[which], catalogue: d.catalogue };
}

/** A place in the Portal: at("storage"), at("storage", "b550"). */
function at(page: string, host = "", item = "") {
  return { host, page, item };
}

function ctx(f: Facts) {
  return { ssot: f.ssot, selfDns: "mios-1.tail1234.ts.net", suffix: "tail1234.ts.net", requestHost: f.request.host, requestScheme: "https", proxyPorts: f.proxy_ports };
}

// ---------------------------------------------------------------- links

test("an enabled serve route wins: front door on 443 under its path, others on the upstream port", () => {
  const f = facts();
  assert.equal(serveHref(f.ssot, "portal", "mios-1.tail1234.ts.net.", "/"), "https://mios-1.tail1234.ts.net/");
  assert.equal(serveHref(f.ssot, "agent_share", "mios-1.tail1234.ts.net", "/"), "https://mios-1.tail1234.ts.net/share/");
  assert.equal(serveHref(f.ssot, "guacamole", "mios-1.tail1234.ts.net", "/guacamole/"), "https://mios-1.tail1234.ts.net:8220/guacamole/");
  assert.equal(serveHref(f.ssot, "code_server", "mios-1.tail1234.ts.net", "/"), "", "a disabled route has no tailnet URL");
  assert.equal(serveHref(f.ssot, "forge_ssh", "mios-1.tail1234.ts.net", "/"), "", "a tcp route is not a web link");
  f.ssot.serve.enabled = false;
  assert.equal(serveHref(f.ssot, "portal", "mios-1.tail1234.ts.net", "/"), "", "serve off turns every route off");
});

test("without a route the app opens on host:port, the public host, or localhost", () => {
  const f = facts();
  const c = ctx(f);
  const code = appLinks(c, { portKey: "code_server", routeId: "code_server", scheme: "http", path: "/" });
  assert.deepEqual(code[0], { href: "http://mios-1.tail1234.ts.net:8900/", via: "host-port" });
  const local = appLinks({ ...c, requestHost: "127.0.0.1" }, { portKey: "code_server", routeId: "", scheme: "http", path: "/" });
  assert.deepEqual(local[0], { href: "http://localhost:8900/", via: "localhost" });
  f.ssot.public_host = "mios.example.test";
  const pub = appLinks(ctx(f), { portKey: "code_server", routeId: "", scheme: "http", path: "/" });
  assert.deepEqual(pub[0], { href: "https://mios.example.test:8900/", via: "public" });
});

test("alternates: the tailnet-wide named service, then the Portal's same-origin proxy", () => {
  const f = facts();
  const owui = appLinks(ctx(f), { portKey: "open_webui", routeId: "open_webui", scheme: "http", path: "/" });
  assert.deepEqual(owui.map((l) => l.via), ["serve", "host-port", "service", "proxy"]);
  assert.equal(owui[0].href, "https://mios-1.tail1234.ts.net:8200/");
  assert.equal(owui[2].href, "https://open-webui.tail1234.ts.net/");
  assert.equal(owui[3].href, "/portal/proxy/8200/");
});

test("the second web app of a named service opens on its own port", () => {
  const f = facts();
  f.ssot.services.items["open-webui"] = { enabled: true, routes: ["open_webui", "guacamole"] };
  f.ssot.services.items["guacamole"] = { enabled: false, routes: ["guacamole"] };
  const links = appLinks(ctx(f), { portKey: "guacamole_web", routeId: "guacamole", scheme: "http", path: "/guacamole/" });
  assert.equal(links.find((l) => l.via === "service")?.href, "https://open-webui.tail1234.ts.net:8220/guacamole/");
});

test("url templates, path joins and refusals", () => {
  assert.deepEqual(parseUrlTemplate("https://localhost:${MIOS_PORTS_COCKPIT}"), { scheme: "https", portKey: "cockpit", path: "/" });
  assert.deepEqual(parseUrlTemplate("http://localhost:${MIOS_PORTS_FORGE_HTTP}/mios/mios.git"), { scheme: "http", portKey: "forge_http", path: "/mios/mios.git" });
  assert.equal(parseUrlTemplate("https://github.com/mios-developer/MiOS.git"), null);
  assert.equal(joinPath("/", "/guacamole/"), "/guacamole/");
  assert.equal(joinPath("/share/", "/"), "/share/");
  const f = facts();
  assert.equal(appLinks({ ...ctx(f), requestHost: "evil.test/x?" }, { portKey: "code_server", routeId: "", scheme: "http", path: "/" })[0].via, "localhost",
    "a Host header with URL syntax is never echoed into a link");
});

test("host links: each peer's Portal root, web terminal and ssh", () => {
  const f = facts();
  assert.equal(portalRoot(f.ssot, "b550.tail1234.ts.net.", "", false), "https://b550.tail1234.ts.net/");
  assert.equal(portalRoot(f.ssot, "", "100.64.0.3", true), "/");
  assert.equal(webTerminal(f.ssot, "", "/", true), "/portal/terminal/8310");
  assert.equal(webTerminal(f.ssot, "b550.tail1234.ts.net", "https://b550.tail1234.ts.net/", false), "https://b550.tail1234.ts.net:8310/");
  assert.equal(sshHref(f.ssot, "b550.tail1234.ts.net", ""), "ssh://b550.tail1234.ts.net:8100");
  assert.equal(sshHref(f.ssot, "", "127.0.0.1"), "");
  f.ssot.serve.routes.portal.enabled = false;
  f.ssot.serve.routes.ttyd_bash.enabled = false;
  const root = portalRoot(f.ssot, "b550.tail1234.ts.net", "", false);
  assert.equal(root, "http://b550.tail1234.ts.net:8700/");
  assert.equal(webTerminal(f.ssot, "b550.tail1234.ts.net", root, false), "http://b550.tail1234.ts.net:8700/portal/terminal/8310");
});

// ---------------------------------------------------------------- view

test("the mesh: this host first, MiOS peers and Windows hosts, phones left out", () => {
  const rows = hostRows(facts());
  assert.equal(rows[0].name, "mios-1");
  assert.equal(rows[0].self, true);
  const names = rows.map((r) => r.name);
  for (const n of ["MiOS-DEV", "b550", "mios-ps5", "x570"]) assert.ok(names.includes(n), n);
  assert.ok(!names.includes("iphone"), "a phone is not a MiOS host");
  const x570 = rows.find((r) => r.name === "x570");
  assert.ok(x570 && x570.kind === "windows" && x570.configured && x570.label === "X570 (Windows)");
  assert.equal(rows[rows.length - 1].name, "mios-ps5", "offline hosts sort last");
  const dev = rows.find((r) => r.name === "MiOS-DEV");
  assert.equal(dev && dev.portal, "https://mios-dev.tail1234.ts.net/");
  const f = facts();
  f.ssot.home.hosts_show_offline = false;
  assert.ok(!hostRows(f).some((r) => r.name === "mios-ps5"));
});

test("apps: serve routes and [urls] merged on the port key, grouped by [ports.categories], hidden ones out", () => {
  const groups = appGroups(facts());
  assert.deepEqual(groups.map((g) => g.category), ["admin", "webui", "desktop", "forge", "agent", "webtools", "devtools"]);
  const all = groups.flatMap((g) => g.tiles);
  const ids = all.map((t) => t.id).sort();
  assert.deepEqual(ids, ["agent_share", "code_server", "cockpit", "forge_http", "guacamole_web", "hermes_dashboard", "open_webui", "searxng", "ttyd_bash"].sort());
  const guac = all.find((t) => t.id === "guacamole_web");
  assert.equal(guac && guac.primary.href, "https://mios-1.tail1234.ts.net:8220/guacamole/");
  const cockpit = all.find((t) => t.id === "cockpit");
  assert.equal(cockpit && cockpit.primary.href, "https://mios-1.tail1234.ts.net:8110/");
  const searx = all.find((t) => t.id === "searxng");
  assert.ok(searx && searx.primary.via === "host-port" && searx.tone === "bad" && searx.unit && searx.unit.tone === "bad");
  const owui = all.find((t) => t.id === "open_webui");
  assert.ok(owui && owui.label === "Open WebUI" && owui.requireAuth && owui.tone === "ok");
  assert.ok(!ids.includes("chrome_cdp") && !ids.includes("agent_pipe") && !ids.includes("llm_light"), "hide_apps and the portal route itself are not tiles");
});

test("the chat pane opens Open WebUI at its own address, never through the Portal proxy it cannot start under", () => {
  const f = facts();
  assert.equal(buildView(f).chat, "https://mios-1.tail1234.ts.net:8200/", "a serve route wins");
  f.ssot.serve.routes.open_webui.enabled = false;
  assert.ok(f.proxy_ports.includes(8200), "the proxy link exists and is still not used");
  const remote = buildView(f).chat;
  assert.equal(remote, "http://mios-1.tail1234.ts.net:8200/");
  assert.match(renderBlockedFrame(remote, "https:"), /<a [^>]*href="http:\/\/mios-1\.tail1234\.ts\.net:8200\/"/, "an https Portal links to the http page");
  assert.equal(renderBlockedFrame(remote, "http:"), "", "an http Portal frames it");
  assert.equal(renderBlockedFrame("/v1", "https:"), "", "a same-origin page is framed");
  f.request = { ...f.request, host: "localhost", scheme: "http" };
  assert.equal(buildView(f).chat, "http://localhost:8200/");
  f.ssot.home.hide_apps = f.ssot.home.hide_apps.concat("open_webui");
  assert.equal(buildView(f).chat, "/v1", "no Open WebUI on this host");
});

test("AI lanes in [portal.home].lanes order with probe state", () => {
  const lanes = laneRows(facts());
  assert.deepEqual(lanes.map((l) => l.key), ["llm_light", "cpu_node", "llm_heavy", "agent_pipe", "model_router"]);
  assert.deepEqual(lanes.map((l) => l.tone), ["ok", "ok", "bad", "ok", "bad"]);
  assert.deepEqual(lanes[0].models, ["mios-agent-cpu", "nomic-embed-text"]);
});

// ---------------------------------------------------------------- render

test("shell: one page per nav item in SSOT order, search and chat first, the open page marked once", () => {
  const view = buildView(facts());
  const html = renderShell(view, at("files"));
  const order = view.nav.map((n) => html.indexOf('data-nav="' + n.id + '"'));
  assert.ok(order.every((x, i) => x > 0 && (i === 0 || x > order[i - 1])), "nav items render in [portal.home].nav order");
  assert.match(html, /class="mh-nav-link active" href="#\/files" data-nav="files" aria-current="page"/);
  assert.equal((html.match(/aria-current="page"/g) || []).length, 1);
  assert.equal(view.nav[0].id, "home");
  assert.match(html, /<section class="mh-page" data-page="home" hidden><div data-slot="home"><\/div><div class="mh-home"><h1 tabindex="-1">Search the web or ask MiOS AI<\/h1><form class="mh-ask"/,
    "the input is the first thing on the first page");
  assert.match(html, /<summary aria-label="Session">mios /);
  assert.match(html, /data-act="nav-toggle" aria-label="Navigation" aria-expanded="false" aria-controls="mh-side"/);
  for (const n of view.nav) assert.match(html, new RegExp('data-page="' + n.id + '"'));
  assert.match(html, /data-settings/);
  assert.match(html, /<a class="mh-skip" href="#mh-main"/, "the keyboard can skip the sidebar");
});

test("the sidebar groups the pages and keeps the chosen machine", () => {
  const view = buildView(facts());
  const nav = renderNav(view, at("storage", "b550"));
  assert.deepEqual(nav.match(/<h2>[^<]+<\/h2>/g), ["<h2>Pinned</h2>", "<h2>System</h2>", "<h2>Tools</h2>"]);
  assert.match(nav, /href="#\/@b550\/logs" data-nav="logs"/);
});

test("each web service is listed on exactly one page, and the search finds it there", () => {
  const f = facts();
  const view = buildView(f);
  const tiles = tilesOf(view);
  assert.ok(tiles.length > 5);
  const pages: Record<string, (v: View) => string> = { overview: renderOverview, services: renderServices, storage: renderStorage, network: renderNetwork,
    logs: renderTracing, accounts: renderAccounts, terminals: renderTerminals, files: renderFiles, desktops: renderDesktops, apps: renderApps, models: renderModels };
  for (const t of tiles) {
    const shown = Object.entries(pages).filter(([, render]) => render(view).includes('data-app="' + t.id + '"')).map(([id]) => id);
    assert.ok(shown.length <= 1 && (!pages[t.page] || shown[0] === t.page), t.id + " on " + shown);
    assert.ok(renderNavSearch(view, at("home"), t.label).includes('href="' + routeHref("", t.page, t.id) + '"'), "found: " + t.label);
  }
  f.ssot.home.nav = f.ssot.home.nav.map(({ id, label }) => ({ id, label }));
  assert.ok(tilesOf(buildView(f)).every((t) => t.page === "apps"), "a service no page names is on Apps");
});

test("sidebar search: pages, services and machines, and a plain answer when nothing fits", () => {
  const view = buildView(facts());
  const found = renderNavSearch(view, at("home"), "b550");
  assert.match(found, /<h2>Machines<\/h2><ul><li><a class="mh-nav-link" href="#\/@b550\/overview">/);
  assert.match(renderNavSearch(view, at("home"), "log"), /<h2>Pages<\/h2>.*Logs/);
  assert.match(renderNavSearch(view, at("home"), "<zz>"), /data-state="empty">Nothing is called &ldquo;&lt;zz&gt;&rdquo;/);
});

test("pinned services: in the sidebar and on Home; an off one leads to its reason", () => {
  const view = buildView(facts());
  view.pins = ["forge_http", "searxng", "gone"];
  const nav = renderNav(view, at("home"));
  assert.match(nav, /mh-pinned" href="https:\/\/mios-1\.tail1234\.ts\.net:8400\/" target="_blank"/);
  assert.match(nav, /mh-pinned" href="#\/home\/searxng">/);
  const home = renderHomeMore(view, []);
  assert.match(home, />SearXNG \(off\)</);
  assert.match(home, /data-state="empty">Your searches and chats/);
  assert.match(renderFiles(view), /data-act="pin" data-id="forge_http" aria-pressed="true" aria-label="Pin Forge">Pinned</);
});

// ---------------------------------------------------------------- machines

test("machine switcher: all machines first, then each machine with its state, staying on the page", () => {
  const view = buildView(facts());
  const list = renderHostList(view, at("storage"));
  assert.match(list, /^<li><a class="mh-host-item" href="#\/storage" aria-current="true">.*?All machines<\/span><small>4 of 5 on/);
  assert.match(list, /href="#\/@mios-1\/storage">.*?<small>this machine</);
  assert.match(list, /href="#\/@b550\/storage">.*?<small>on</);
  assert.match(list, /href="#\/@MiOS-DEV\/storage">.*?<small>Portal off</);
  assert.match(list, /href="#\/@x570\/storage">.*?<small>Windows</);
  assert.match(list, /href="#\/@mios-ps5\/storage">.*?<small>off</);
  assert.equal((renderHostList(view, at("storage", "B550")).match(/aria-current/g) || []).length, 1, "a machine is found whatever the case");
  assert.match(renderHostTitle(view, at("storage", "b550")), /<b>b550<\/b><small>b550\.tail1234\.ts\.net/);
  assert.match(renderHostTitle(view, at("storage")), /<b>All machines<\/b>/);
});

test("all machines: Overview lists them, the other machine pages ask for one", () => {
  const view = buildView(facts());
  const all = renderMachines(view, "overview");
  assert.match(all, /<h2>Windows machines<\/h2>/);
  assert.match(all, /<b>Off\.<\/b> It is switched off or out of reach/);
  for (const page of MACHINE_PAGES.slice(1)) {
    const html = renderMachines(view, page);
    assert.match(html, /data-state="empty"><h3>Choose a machine/);
    assert.ok(html.includes('href="' + routeHref("b550", page) + '"') && !html.includes("mios-ps5"), page);
  }
});

test("another machine's page: its own Portal in a frame, or why not and what is left", () => {
  const view = buildView(facts());
  const why = (host: string, page = "storage", frame = "") => renderPeer(view, at(page, host), frame);
  assert.equal(why("b550", "storage", "https://b550.tail1234.ts.net/#/storage"), "");
  assert.match(why("b550"), /data-state="empty"><h3>b550 opens in its own tab.*href="https:\/\/b550\.tail1234\.ts\.net\/#\/storage" target="_blank"/);
  assert.match(why("MiOS-DEV"), /data-state="off"><h3>The Portal on MiOS-DEV does not answer/);
  assert.match(why("mios-ps5"), /data-state="off"><h3>mios-ps5 is off/);
  assert.match(why("x570"), /data-state="off"><h3>Storage is not available on X570/);
  assert.match(why("x570", "desktops"), /data-desktop-host="x570" open/);
  assert.match(why("<gone>"), /data-state="error" role="alert"><h3>No machine is called \u201c&lt;gone&gt;/);
});

test("a frame opens only https names of one tailnet, and carries no session", () => {
  const here = { protocol: "https:", hostname: "mios-1.tail1234.ts.net" };
  const frame = (portal: string, at = here) => frameHref(portal, "storage", at, "tail1234.ts.net");
  assert.equal(frame("https://b550.tail1234.ts.net/"), "https://b550.tail1234.ts.net/#/storage");
  assert.equal(frame("http://b550.tail1234.ts.net:8700/"), "");
  assert.equal(frame("https://b550.tail9999.ts.net/"), "");
  assert.equal(frame("https://eviltail1234.ts.net/"), "");
  assert.equal(frame("https://b550.tail1234.ts.net/", { protocol: "http:", hostname: "localhost" }), "");
  assert.equal(frameHref("https://b550.tail1234.ts.net/", "storage", here, ""), "");
});

test("page addresses: a tab, a machine and a service; the last place comes back, search and chat after signing in", () => {
  const pages = facts().ssot.home.nav.map((n) => n.id);
  assert.equal(routeHref("b550", "files", "forge_http"), "#/@b550/files/forge_http");
  assert.deepEqual(parseRoute("#/@b550/files/forge_http", pages), at("files", "b550", "forge_http"));
  assert.deepEqual(parseRoute("#/storage", pages), at("storage"));
  for (const bad of ["", "#/", "#/nope", "#/%E0%A4%A"]) assert.equal(parseRoute(bad, pages), null, bad);
  const start = (hash: string, saved: string, signedIn: boolean, path = "/") => startPlace(hash, path, saved, signedIn, pages);
  assert.deepEqual(start("", "", false), at("home"));
  assert.deepEqual(start("", "#/@b550/storage", false), at("storage", "b550"));
  assert.deepEqual(start("", "#/@b550/storage", true), at("home", "b550"));
  assert.deepEqual(start("#/logs", "#/@b550/storage", true), at("logs"), "a link wins");
  assert.deepEqual(start("", "#/@b550/storage", false, "/configure"), at("settings"));
});

test("phone drawer: it covers a page that takes no input; on a wide screen the sidebar folds away", () => {
  assert.deepEqual(drawer(true, true), { navOpen: true, navHidden: false, pageInert: true });
  assert.deepEqual(drawer(true, false), { navOpen: false, navHidden: false, pageInert: false });
  assert.deepEqual(drawer(false, false), { navOpen: false, navHidden: true, pageInert: false });
  assert.deepEqual(drawer(false, true), { navOpen: false, navHidden: false, pageInert: false });
  assert.match(renderShell(buildView(facts()), at("home")), /<div class="mh-scrim" data-act="nav-close">/, "a tap beside it closes it");
});

// ---------------------------------------------------------------- home

test("home: an off search or chat says so and offers the other one", () => {
  const f = facts();
  const off = renderHomeNote(buildView(f), "web");
  assert.match(off, /data-state="off"><h3>Web search is off on mios-1\.<\/h3><p>Stopped with an error \(exit-code\)\./);
  assert.match(off, /data-act="ask-mode" data-value="ai"/);
  assert.equal(renderHomeNote(buildView(f), "ai"), "");
  f.probes.apps.searxng = { ok: true, ms: 9 };
  f.probes.lanes.agent_pipe = { ok: false, ms: 9 };
  assert.equal(renderHomeNote(buildView(f), "web"), "");
  assert.match(renderHomeNote(buildView(f), "ai"), /data-state="off"><h3>MiOS AI is off on mios-1/);
  assert.equal(renderChatOff(buildView(f)), "");
  f.probes.apps.open_webui = { ok: false, ms: 9 };
  f.probes.units["mios-open-webui.service"].active = "inactive";
  assert.match(renderChatOff(buildView(f)), /data-state="off"><h3>Open WebUI is off\.<\/h3><p>Stopped\./);
  f.ssot.home.hide_apps = f.ssot.home.hide_apps.concat("searxng");
  assert.match(renderHomeNote(buildView(f), "web"), /not installed on this machine/);
});

test("home: web results are links to web pages only, with a loading, empty and error state", () => {
  const ok = renderResults({ state: "ok", q: "a b", results: [{ title: "T<b>", url: "https://example.org/x?y", content: "c" }, { title: "bad", url: "javascript:alert(1)", content: "" }] });
  assert.match(ok, /<a class="" href="https:\/\/example\.org\/x\?y" target="_blank" rel="noopener">T&lt;b&gt;<\/a><small>example\.org</);
  assert.ok(!ok.includes("javascript:"));
  assert.match(ok, /href="\/portal\/search\?q=a%20b"/);
  assert.match(renderResults({ state: "loading", q: "a", results: [] }), /data-state="loading"/);
  assert.match(renderResults({ state: "error", q: "a", results: [] }), /data-state="error"/);
  assert.match(renderResults({ state: "ok", q: "a", results: [] }), /data-state="empty"/);
  assert.match(renderHomeMore(buildView(facts()), [{ kind: "ai", q: "Why?" }]), /data-act="recent" data-index="0"><small>Chat<\/small><span>Why\?/);
});

// ---------------------------------------------------------------- pages

test("every page renders from the fixture", () => {
  const view = buildView(facts());
  const ov = renderOverview(view);
  assert.match(ov, /2 services have stopped with an error: mios-searxng\.service, sample-backup\.service\.<\/span><a class="" href="#\/@mios-1\/services">Show/);
  assert.match(ov, /Storage \/var\/lib\/models is 93% full\./);
  assert.match(ov, /Sample 16-Core Processor/);
  assert.match(ov, /data-fill="config"/);
  const svc = renderServices(view);
  assert.match(svc, /mios-searxng\.service<\/code><\/td>.*?failed.*?Stopped with an error/);
  assert.match(svc, /mios-ttyd-powershell\.service<\/code><\/td>.*?off.*?Not installed on this machine\./);
  assert.match(svc, /sample-backup\.service/);
  assert.match(svc, /off \(exited\)/);
  assert.ok(!svc.includes("user@${MIOS_UID}"), "template unit rows are skipped");
  assert.match(renderStorage(view), /\/mnt\/shared<\/b><\/td><td data-label="Used">network storage/);
  const net = renderNetwork(view);
  assert.match(net, /tailscale0/);
  assert.match(net, /<span>Portal<\/span><a class="" href="https:\/\/mios-1\.tail1234\.ts\.net\/"/);
  assert.match(renderAccounts(view), /<b>mios<\/b> <span class="mh-badge ok">you/);
  const models = renderModels(view);
  assert.match(models, /Light lane.*?Nothing answers on port 8520/);
  assert.match(models, /data-fill="swarm"/);
  const files = renderFiles(view);
  assert.match(files, /href="https:\/\/mios-1\.tail1234\.ts\.net:8400\/" target="_blank" rel="noopener">Open</);
  assert.match(files, /<b>Off\.<\/b> Not used on this machine: PathExists=\/srv\/mios\/code is not met\..*?>Try it anyway</, "an off service stays listed with its reason");
  const term = renderTerminals(view);
  assert.match(term, /<code>tmux-os-2<\/code>/);
  assert.match(term, /data-act="term-embed" data-src="\/portal\/terminal\/8310"/);
  assert.match(term, /href="https:\/\/b550\.tail1234\.ts\.net:8310\/"/);
  assert.match(term, /href="ssh:\/\/b550\.tail1234\.ts\.net:8100"/);
  assert.match(term, /ssh: connect timed out/);
  assert.match(term, /PowerShell<\/span><\/h3><p class="mh-off"><b>Off\.<\/b> Not installed/);
  const desk = renderDesktops(view);
  assert.match(desk, /data-desktop-host="x570"/);
  assert.match(desk, /MiOS desktop \(seat0\)/);
  assert.match(renderHosts(view), /mios-dev\.tail1234\.ts\.net/);
});

test("Cockpit is one step away from the machine pages, or says why it is off", () => {
  const f = facts();
  assert.match(renderHead(buildView(f), at("chat")), /Open WebUI<\/span>.*data-id="open_webui" aria-pressed="true".*>Open in a new tab</);
  assert.match(renderHead(buildView(f), at("logs", "mios-1")), /href="https:\/\/mios-1\.tail1234\.ts\.net:8110\/system\/logs" target="_blank"/);
  assert.ok(!renderHead(buildView(f), at("logs")).includes("Cockpit"), "not while all machines are chosen");
  f.probes.apps.cockpit = { ok: false, ms: 1 };
  assert.match(renderHead(buildView(f), at("logs", "mios-1")), /Cockpit is off: Nothing answers on port 8110\./);
});

test("every page has a loading, an empty and an error state", () => {
  const boot = stubView({ title: "MiOS", user: "mios", host: "mios-1", nav: facts().ssot.home.nav, phone_max_px: 760, refresh_s: 15 });
  const pages = { renderOverview, renderServices, renderStorage, renderNetwork, renderAccounts, renderUpdates, renderModels, renderFiles, renderApps, renderTerminals, renderDesktops, renderHosts };
  for (const [name, render] of Object.entries(pages)) assert.match(render(boot), /data-state="loading"/, name + " while loading");
  assert.match(renderPeer(boot, at("storage", "b550"), ""), /data-state="loading"/);
  const lists = { volumes: renderStorage, network: renderNetwork, containers: renderServices, accounts: renderAccounts } as const;
  for (const [key, render] of Object.entries(lists)) {
    const f = facts();
    (f.probes as Record<string, unknown>)[key] = null;
    assert.match(render(buildView(f)), /data-state="error" role="alert"/, key + " without an answer");
    (f.probes as Record<string, unknown>)[key] = [];
    assert.match(render(buildView(f)), /data-state="empty"/, key + " with nothing in it");
  }
  const f = facts();
  f.ssot.urls = {};
  f.ssot.serve.routes = {};
  f.ssot.home.lanes = [];
  f.probes.sessions = { state: "ok", detail: "", age_s: 1, nodes: [], systems: [], nested: [] };
  const bare = buildView(f);
  for (const render of [renderFiles, renderModels, renderTerminals, renderDesktops, renderNetwork]) assert.match(render(bare), /data-state="empty"/, render.name);
  assert.match(renderLogPicker(null, ""), /data-state="loading"/);
  assert.match(renderLogPicker([], ""), /data-state="empty"/);
  assert.match(renderLogPicker([{ name: "Forge", port: 8400, container: "c", ok: false }], "8400"), /value="8400" selected>Forge \(off\)/);
  assert.match(renderLog("idle"), /data-state="empty"/);
  assert.match(renderLog("error"), /data-state="error"/);
  assert.match(renderLog("ok", { name: "Cockpit", ok: true }), /data-state="empty"><h3>This service keeps no container log/);
});

test("updates: waiting, up to date, not an image, unreadable", () => {
  const spec = (over: Partial<SpecNode>): SpecNode => ({ local: true, state: "ok", mios_version: "1", os_version: "x", image_ref: "i", bootc_state: "booted", booted_image: "i:1",
    booted_digest: "d", staged_image: null, rollback_image: null, git_head: null, git_branch: null, ...over });
  const show = (s: SpecNode | null) => renderUpdates(buildView(facts(), s));
  assert.match(show(spec({ staged_image: "i:2" })), /An update is ready/);
  assert.match(renderOverview(buildView(facts(), spec({ staged_image: "i:2" }))), /An update is ready/);
  assert.match(show(spec({})), /No update is waiting.*There is no earlier version/);
  assert.match(show(spec({ bootc_state: "not-bootc" })), /does not update as an image/);
  assert.match(show(null), /data-state="error"/);
});

test("a service that is off has its reason in words", () => {
  const st = (over: object) => offReason({ load: "loaded", active: "inactive", sub: "dead", file: "enabled", ...over });
  assert.equal(st({ active: "active" }), "");
  assert.equal(st({ load: "not-found" }), "Not installed on this machine.");
  assert.equal(st({ file: "masked" }), "Switched off on this machine (masked).");
  assert.equal(st({ active: "failed", result: "timeout" }), "Stopped with an error (timeout).");
  assert.equal(st({ unmet: ["PathExists=/x"] }), "Not used on this machine: PathExists=/x is not met.");
  assert.equal(st({ file: "disabled" }), "Not set to start on this machine.");
  assert.equal(st({}), "Stopped.");
  assert.equal(offReason(undefined), "systemd did not answer.");
});

test("graphs: two readings make one value; a graph needs two values and says each in words", () => {
  const h = { cpu_ticks: [100, 1000] as [number, number], mem_used_pct: 40, net_bytes: [0, 0] as [number, number], disk_bytes: [0, 0] as [number, number] };
  const next = { ...h, cpu_ticks: [350, 2000] as [number, number], net_bytes: [10000, 5000] as [number, number] };
  assert.equal(sampleOf(null, 10, h), null);
  assert.equal(sampleOf({ t: 10, h: next }, 20, h), null, "a restart resets the counters");
  const s = sampleOf({ t: 10, h }, 20, next)!;
  assert.deepEqual(s, { t: 20, cpu: 25, mem: 40, net: 1500, disk: 0 });
  assert.match(renderChart("Processor", [s], "cpu"), /25%.*data-state="loading"/);
  assert.match(renderChart("Network", [s, { ...s, t: 80, net: 3000 }], "net"), /role="img" aria-label="Network, last 1 minutes: now 3\.0 kB\/s, highest 3\.0 kB\/s"/);
});

test("a stale or missing session inventory says so", () => {
  const f = facts();
  f.probes.sessions = { state: "absent", detail: "no snapshot", age_s: null, nodes: [], systems: [], nested: [] };
  assert.match(renderTerminals(buildView(f)), /mios-portal-sessions\.timer/);
});

test("every SSOT value is escaped", () => {
  const f = facts();
  f.ssot.home.labels.open_webui = '<img src=x onerror="alert(1)">';
  f.probes.tailnet!.peers[1].name = "b550<script>";
  const view = buildView(f);
  const place = at("storage", '"><script>');
  const html = renderShell(view, place) + renderNavSearch(view, place, "open") + renderHomeMore(view, [{ kind: "web", q: "<script>" }]) + renderPeer(view, place, "") + renderHosts(view);
  assert.ok(!html.includes("<img src=x") && !html.includes("<script>"));
  assert.equal(esc(`a&"'<>`), "a&amp;&quot;&#39;&lt;&gt;");
});

test("the boot view renders the shell before any facts", () => {
  const html = renderShell(stubView({ title: "MiOS", user: "mios", host: "mios-1", nav: facts().ssot.home.nav, phone_max_px: 760, refresh_s: 15 }), at("overview"));
  assert.match(html, /data-page="desktops" hidden/);
  assert.match(html, /aria-current="page">Overview/);
  assert.match(html, /<b>All machines<\/b><small>loading/);
});

// ---------------------------------------------------------------- desktops

test("blade desktops: catalogue order, terminals and unsafe schemes left out, app/.rdp/browser actions", () => {
  const view = desktopOptions(desktops("blade"));
  assert.deepEqual(view.options.map((o) => o.id),
    ["mios:rdp", "mios:sunshine", "mios:steam", "mios:guacamole-browser", "gnome:rdp", "gnome:guacamole-browser"]);
  const rdp = view.options[0];
  assert.equal(rdp.isDefault, true);
  assert.deepEqual(rdp.actions.map((a) => a.kind), ["app", "rdp-file"]);
  assert.match(rdp.actions[0].href, /^rdp:\/\/full%20address=s:mios-1\.tail1234\.ts\.net:8300/);
  assert.equal(rdp.actions[1].filename, "mios-1-mios.rdp");
  assert.equal(view.options[1].actions[0].href, "moonlight://mios-1.tail1234.ts.net:47989/Desktop");
  assert.match(view.options[1].note, /start pairing it, then enter the PIN Moonlight shows/);
  assert.equal(view.options[2].actions[0].label, "Steam");
  assert.match(view.options[2].note, /Remote Play/);
  assert.equal(view.options[3].actions[0].kind, "browser");
  assert.deepEqual(view.delivery, ["both", "app", "browser"]);
  assert.deepEqual(filterDelivery(view, "browser").map((o) => o.id), ["mios:guacamole-browser", "gnome:guacamole-browser"]);
  // A browser row opens its own Guacamole connection (<session>@<host>), never the bare home page: first over the whole
  // screen through the Portal, then Guacamole's own page.
  assert.deepEqual(view.options[3].actions.map((a) => [a.kind, a.label]), [["browser", "Full screen"], ["browser", "Browser stream"]]);
  assert.equal(view.options[3].actions[0].href, "/portal/desktop?c=bWlvc0BtaW9zLTEAYwBkZWZhdWx0");
  assert.match(view.options[3].actions[1].href, /\/guacamole\/#\/client\/[A-Za-z0-9%]+$/);
  assert.ok(filterDelivery(view, "app").every((o) => o.actions.every((a) => a.kind !== "browser")));
});

test("the full-screen page takes only a Guacamole client id, and leaves another machine's frame for the whole window", () => {
  assert.equal(fullScreenHref("https://mios-1.tail1234.ts.net:8220/guacamole/#/client/Z25vbWVAbWlvcy0xAGMAZGVmYXVsdA%3D%3D"),
    "/portal/desktop?c=Z25vbWVAbWlvcy0xAGMAZGVmYXVsdA%3D%3D");
  for (const bad of ["", "https://mios-1.tail1234.ts.net:8220/guacamole/", "https://x/#/client/a&b=c", "javascript:x/#/client/abc",
    "https://x/#/client/abc\"onload=\"x", "http://x/#/client/abc"]) assert.equal(fullScreenHref(bad), "", bad);
  const view = desktopOptions(desktops("blade"));
  const html = renderDesktopOptions(view.options, view.state, view.detail);
  assert.match(html, /<a class="mh-btn" href="\/portal\/desktop\?c=bWlvc0BtaW9zLTEAYwBkZWZhdWx0" data-act="launch" target="_top">Full screen<\/a>/);
  // On every device (owner, 5 December 16:25): a computer with a mouse gets the Full screen button too.
  assert.ok(!html.includes("mh-touch"));
  assert.ok(!/pointer:fine/.test(homeCss(760)), "no rule hides a desktop action from a mouse");
});

test("every way in is listed with its address: full-screen link, browser stream, RDP, VNC and Moonlight host:port", () => {
  const origin = "https://mios-1.tail1234.ts.net";
  const view = desktopOptions(desktops("blade"), origin);
  const by = (id: string) => view.options.find((o) => o.id === id)!;
  assert.deepEqual(by("mios:rdp").addresses.map((x) => [x.label, x.value, x.tailnet]), [["RDP address", "mios-1.tail1234.ts.net:8300", true]]);
  assert.deepEqual(by("gnome:rdp").addresses.map((x) => x.value), ["mios-1.tail1234.ts.net:8340"]);
  assert.deepEqual(by("mios:sunshine").addresses.map((x) => [x.label, x.value]), [["Moonlight host", "mios-1.tail1234.ts.net:47989"]]);
  assert.deepEqual(by("mios:steam").addresses, []);
  assert.deepEqual(by("mios:guacamole-browser").addresses.map((x) => [x.label, x.value]), [
    ["Full-screen link", origin + "/portal/desktop?c=bWlvc0BtaW9zLTEAYwBkZWZhdWx0"],
    ["Browser stream link", "https://mios-1.tail1234.ts.net:8220/guacamole/#/client/bWlvc0BtaW9zLTEAYwBkZWZhdWx0"]]);
  // Without the Portal's own https origin the full-screen link is left out rather than given relative.
  assert.deepEqual(desktopOptions(desktops("blade")).options.find((o) => o.id === "mios:guacamole-browser")!.addresses.map((x) => x.label), ["Browser stream link"]);
  // The delivery choice hides an address together with its action.
  assert.ok(filterDelivery(view, "app").every((o) => o.addresses.every((x) => x.kind !== "browser")));
  assert.deepEqual(filterDelivery(view, "browser").find((o) => o.id === "mios:guacamole-browser")!.addresses.length, 2);
  // Windows: the address without a port is still the RDP address (3389 by the client's default).
  assert.deepEqual(desktopOptions(desktops("windows"), origin).options.find((o) => o.id === "windows:rdp")!.addresses.map((x) => x.value), ["x570.tail1234.ts.net"]);
  const html = renderDesktopOptions(view.options, view.state, view.detail);
  assert.match(html, /<li><b>RDP address<\/b><code>mios-1\.tail1234\.ts\.net:8300<\/code><span class="mh-badge[^"]*">tailnet only<\/span><button class="mh-btn mh-copy" type="button" data-act="copy" data-value="mios-1\.tail1234\.ts\.net:8300"/);
  assert.match(html, /data-act="copy" data-value="https:\/\/mios-1\.tail1234\.ts\.net\/portal\/desktop\?c=bWlvc0BtaW9zLTEAYwBkZWZhdWx0"/);
});

test("addresses: tailnet-only marking, odd values dropped, everything escaped", () => {
  for (const h of ["mios-b550.taildd86d0.ts.net", "rdp-gnome.taildd86d0.ts.net.", "100.125.31.103", "100.64.0.1"]) assert.equal(tailnetOnly(h), true, h);
  for (const h of ["example.com", "192.168.1.5", "100.63.0.1", "100.128.0.1", ""]) assert.equal(tailnetOnly(h), false, h);
  const act = (href: string, kind: "app" | "rdp-file" | "browser" = "app", file = "") => ({ kind, label: "", href, file, filename: "" });
  assert.equal(actionAddress(act("vnc://mios-1.tail1234.ts.net:8350"), "")!.value, "mios-1.tail1234.ts.net:8350");
  assert.equal(actionAddress(act("vnc://h.example:8350"), "")!.tailnet, false);
  assert.equal(actionAddress(act("rdp://full%20address=s:a%20b:1"), ""), null, "a host with a space is no address");
  assert.equal(actionAddress(act("rdp://full%20address=s:%E0%A4%A"), ""), null, "bad percent-encoding");
  assert.equal(actionAddress(act("steam://open/bigpicture"), ""), null);
  assert.equal(actionAddress(act("/portal/desktop?c=x", "browser"), "javascript:alert(1)"), null);
  assert.equal(actionAddress(act("https://[x", "browser"), ""), null, "an unparsable stream link");
  // One malformed browser target leaves the other sessions' addresses in place instead of throwing.
  const blade = desktops("blade");
  const bad = { ...blade, targets: blade.targets.map((t) => t.transport === "guacamole-browser" ? { ...t, browser: "https://[x" } : t) };
  const got = desktopOptions(bad, "https://mios-1.tail1234.ts.net").options;
  assert.deepEqual(got.find((o) => o.id === "mios:rdp")!.addresses.map((x) => x.value), ["mios-1.tail1234.ts.net:8300"]);
  assert.equal(actionAddress(act("", "rdp-file", "screen mode id:i:2\r\n"), ""), null);
  const html = renderAddresses([{ kind: "browser", label: "<b>", value: 'https://x/"><script>', tailnet: false }]);
  assert.ok(!html.includes("<script>") && !html.includes("<b><b>") && !html.includes("tailnet only"));
  assert.equal(renderAddresses([]), "");
});

test("windows desktops: stream first, console reconnect next, another user last behind its warning", () => {
  const view = desktopOptions(desktops("windows"));
  assert.deepEqual(view.options.map((o) => o.id),
    ["windows:sunshine", "windows:guacamole-browser", "windows:rdp", "windows-admin:rdp"]);
  assert.equal(view.options[0].isDefault, true);
  assert.match(view.options[2].note, /RDP reconnects to it/);
  assert.match(view.options[3].warning, /disconnects the console session/);
  const html = renderDesktopOptions(view.options, view.state, view.detail);
  assert.match(html, /data-act="launch" data-confirm="Signing in as \.\\admin disconnects/);
  assert.match(html, /data-act="rdp-file" data-file="full address:s:x570\.tail1234\.ts\.net/);
  assert.ok(html.indexOf("Windows RDP as another user") > html.indexOf("Windows desktop (console user)"));
});

test("without the catalogue a Windows host falls back to mios-rdp windows-sessions in its order", () => {
  const view = desktopOptions(desktops("probe"));
  assert.deepEqual(view.options.map((o) => o.id), ["stream", "rdp-console", "rdp-admin"]);
  assert.equal(view.options[0].actions[0].href, "moonlight://x570:47989");
  assert.deepEqual(view.options[1].actions.map((a) => a.kind), ["app", "rdp-file"]);
  assert.match(view.options[2].warning, /disconnects the active console session of user/);
  assert.equal(rdpFilename("x570", "rdp/../admin"), "x570-rdp-..-admin.rdp");
});

test("each host's IDE tile: the ssh tunnel while the route is off, the tailnet URL once it is on, unsafe values dropped", () => {
  const d = desktops("blade");
  const tiles = ideTiles(d);
  assert.equal(tiles.length, 1);
  assert.deepEqual([tiles[0].href, tiles[0].local, tiles[0].client],
    ["", "http://localhost:8900/", "code http://localhost:8900/"]);
  assert.equal(tiles[0].tunnel, "ssh -L 8900:127.0.0.1:8900 -p 8100 user@mios-1.tail1234.ts.net");
  assert.ok(!desktopOptions(d).options.some((o) => o.id.startsWith("ide:")), "the IDE is no graphical session");
  assert.ok(!filterDelivery(desktopOptions(d), "app").some((o) => o.id.startsWith("ide:")));
  const html = renderIdeTiles(tiles);
  assert.match(html, /<div class="mh-option-group">IDE \(code-server\)<\/div>/);
  assert.match(html, /<b>Blink Shell<\/b><code>code http:\/\/localhost:8900\/<\/code>/);
  assert.match(html, /<b>ssh tunnel<\/b><code>ssh -L 8900:127\.0\.0\.1:8900 -p 8100 user@mios-1\.tail1234\.ts\.net<\/code>/);
  assert.match(html, /href="http:\/\/localhost:8900\/" target="_blank" rel="noopener">Open the tunnel end</);
  assert.ok(!html.includes("Open IDE"), "no tailnet link while the route is off");
  const on = { ...d, targets: d.targets.map((t) => t.entry === "ide"
    ? { ...t, browser: "https://mios-1.tail1234.ts.net:8900/", client: "code https://mios-1.tail1234.ts.net:8900/" } : t) };
  const live = ideTiles(on)[0];
  assert.equal(live.href, "https://mios-1.tail1234.ts.net:8900/");
  assert.match(renderIdeTiles([live]), /href="https:\/\/mios-1\.tail1234\.ts\.net:8900\/" target="_blank" rel="noopener">Open IDE</);
  const bad = { ...d, targets: d.targets.map((t) => t.entry === "ide"
    ? { ...t, browser: "javascript:alert(1)", tunnel: "ssh -L 1:x:1 h; rm -rf /", local: "file:///etc/passwd" } : t) };
  assert.equal(ideTiles(bad).length, 0, "an unsafe link or a command that is no port forward is dropped");
});

const UA = {
  windows: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
  mac: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
  linux: "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
  iphone: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
  android: "Mozilla/5.0 (Linux; Android 14; Pixel 7 Pro) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
  cros: "Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
};

function hexJson(hex: string): unknown {
  return JSON.parse(Buffer.from(hex, "hex").toString("utf8"));
}

test("the device's platform: the client hint first, else the user agent; an iPad that calls itself a Mac is iOS", () => {
  assert.equal(clientPlatform(UA.windows), "windows");
  assert.equal(clientPlatform(UA.mac), "macos");
  assert.equal(clientPlatform(UA.mac, "", 5), "ios", "iPadOS asks for the desktop site but has a touch screen");
  assert.equal(clientPlatform(UA.linux), "linux");
  assert.equal(clientPlatform(UA.iphone), "ios");
  assert.equal(clientPlatform(UA.android), "android", "Android's agent also says Linux");
  assert.equal(clientPlatform(UA.cros), "other");
  assert.equal(clientPlatform("", "Windows"), "windows");
  assert.equal(clientPlatform("", "macOS"), "macos");
  assert.equal(clientPlatform("", "Android"), "android");
  assert.equal(clientPlatform("", ""), "other");
});

test("the editor's ssh-remote host comes from the IDE target's ssh tunnel: user, MagicDNS name and port, hex-encoded JSON", () => {
  const reach = sshReach("ssh -L 8900:127.0.0.1:8900 -p 8100 user@mios-1.tail1234.ts.net");
  assert.deepEqual(reach, { user: "user", host: "mios-1.tail1234.ts.net", port: 8100 });
  assert.deepEqual(hexJson(remoteAuthority(reach!)), { hostName: "mios-1.tail1234.ts.net", user: "user", port: 8100 });
  assert.match(remoteAuthority(reach!), /^[0-9a-f]+$/, "lower-case hex: nothing in the link needs escaping");
  assert.deepEqual(sshReach("ssh -L 8900:127.0.0.1:8900 -p 22 mios-dev.tail1234.ts.net"), { user: "", host: "mios-dev.tail1234.ts.net", port: 22 });
  assert.equal(sshReach("ssh -L 8900:127.0.0.1:8900 -p 8100 user@h; rm -rf /"), null);
  assert.equal(sshReach("ssh -L 8900:127.0.0.1:8900 user@h"), null, "no port, no link");
});

test("Open in IDE on a desktop: the editor's native ssh-remote link to the host's workspace, the browser beside it", () => {
  const d = desktops("blade");
  const f = facts();
  const [tile] = ideTiles(d, f.ssot.ide_open, clientPlatform(UA.windows));
  assert.deepEqual(tile.native.map((n) => [n.id, n.target]), [["vscode", "This machine"], ["vscodium", "This machine"], ["vscode", "IDE container"], ["vscodium", "IDE container"]],
    "[portal.home.ide_open].platforms.windows in its order, for each of its targets, the machine first");
  const want = { hostName: "mios-1.tail1234.ts.net", user: "user", port: 8100 };
  const m = /^vscode:\/\/vscode-remote\/ssh-remote\+([0-9a-f]+)\/mios\.code-workspace$/.exec(tile.native[0].href);
  assert.ok(m, tile.native[0].href);
  assert.deepEqual(hexJson(m![1]), want);
  assert.match(tile.native[1].href, /^vscodium:\/\/vscode-remote\/ssh-remote\+[0-9a-f]+\/mios\.code-workspace$/);
  assert.equal(tile.ssh, "user@mios-1.tail1234.ts.net:8100");
  const html = renderIdeTiles([tile]);
  assert.match(html, /<a class="mh-btn primary" href="vscode:\/\/vscode-remote\/ssh-remote\+[0-9a-f]+\/mios\.code-workspace" data-act="launch">Open in VS Code \(This machine\)<\/a>/,
    "the main button is the native link, opened in place (no empty tab)");
  assert.match(html, /<a class="mh-btn" href="vscodium:[^"]+" data-act="launch">Open in VSCodium \(This machine\)<\/a>/);
  assert.match(html, /href="http:\/\/localhost:8900\/" target="_blank" rel="noopener">Open in browser instead</);
  assert.match(html, /<b>ssh tunnel<\/b><code>ssh -L 8900:127\.0\.0\.1:8900 -p 8100 user@mios-1\.tail1234\.ts\.net<\/code><button class="mh-btn mh-copy" type="button" data-act="copy" data-value="ssh -L 8900:127\.0\.0\.1:8900 -p 8100 user@mios-1\.tail1234\.ts\.net"/);
  assert.match(html, /<b>Blink Shell<\/b><code>code http:\/\/localhost:8900\/<\/code><button [^>]*data-act="copy" data-value="code http:\/\/localhost:8900\/"/);
  assert.ok(!html.includes(">Open IDE<"), "Open IDE in a browser tab is no longer the main button");
  for (const p of ["macos", "linux"]) assert.equal(ideTiles(d, f.ssot.ide_open, p)[0].native[0].href, tile.native[0].href, p);
  const on = { ...d, targets: d.targets.map((t) => t.entry === "ide" ? { ...t, browser: "https://mios-1.tail1234.ts.net:8900/" } : t) };
  assert.match(renderIdeTiles(ideTiles(on, f.ssot.ide_open, "windows")), /href="https:\/\/mios-1\.tail1234\.ts\.net:8900\/" target="_blank" rel="noopener">Open in browser instead</,
    "the tailnet URL is the browser fallback while its route is on");
});

test("Open in IDE offers both targets: the machine over its sshd and the IDE container over [ports].ide_ssh, each with its workspace", () => {
  const d = desktops("blade");
  const open = facts().ssot.ide_open!;
  const native = ideTiles(d, open, "linux")[0].native;
  const at = (id: string, target: string) => native.find((n) => n.id === id && n.target === target)!;
  for (const id of ["vscode", "vscodium"]) {
    const host = /ssh-remote\+([0-9a-f]+)(\/.*)$/.exec(at(id, "This machine").href)!;
    const box = /ssh-remote\+([0-9a-f]+)(\/.*)$/.exec(at(id, "IDE container").href)!;
    assert.deepEqual([hexJson(host[1]), host[2]], [{ hostName: "mios-1.tail1234.ts.net", user: "user", port: 8100 }, "/mios.code-workspace"], id);
    assert.deepEqual([hexJson(box[1]), box[2]], [{ hostName: "mios-1.tail1234.ts.net", user: "user", port: 8920 }, "/workspaces/MiOS/mios.code-workspace"],
      id + ": the same user and MagicDNS name, the IDE container's ssh port, the workspace as the container has it");
    assert.match(at(id, "IDE container").href, id === "vscode" ? /^vscode:\/\// : /^vscodium:\/\//);
  }
  const html = renderIdeTiles(ideTiles(d, open, "linux"));
  assert.match(html, /data-act="launch">Open in VS Code \(IDE container\)<\/a>/);
  assert.match(html, /<b>Signs in as \(This machine\)<\/b>[^]*user@mios-1\.tail1234\.ts\.net:8100/);
  assert.match(html, /<b>Signs in as \(IDE container\)<\/b>[^]*user@mios-1\.tail1234\.ts\.net:8920/);
  assert.deepEqual(ideTiles(d, open, "ios")[0].native.map((n) => n.id), ["blink"], "the phone client's copy link is offered once, for no target");
  const older = { ...open, targets: undefined };
  assert.deepEqual(ideTiles(d, older, "linux")[0].native.map((n) => [n.id, n.target]), [["vscode", ""], ["vscodium", ""]], "an older Portal server: the machine alone");
  const one = { ...open, targets: open.targets!.slice(0, 1) };
  assert.match(renderIdeTiles(ideTiles(d, one, "linux")), /data-act="launch">Open in VS Code<\/a>/, "one target: no target in the button");
});

test("Open in IDE on an iPhone or iPad: copy the phone client's command and open the app, no key in the page", () => {
  const d = desktops("blade");
  const open = facts().ssot.ide_open;
  const [tile] = ideTiles(d, open, clientPlatform(UA.iphone));
  assert.deepEqual(tile.native.map((n) => [n.id, n.href, n.copy, n.open]), [["blink", "", "code http://localhost:8900/", "blinkshell://run"]]);
  const html = renderIdeTiles([tile]);
  assert.match(html, /<button class="mh-btn primary" type="button" data-act="ide-app" data-value="code http:\/\/localhost:8900\/" data-open="blinkshell:\/\/run">Open in Blink Shell<\/button>/);
  assert.match(html, /href="http:\/\/localhost:8900\/" target="_blank" rel="noopener">Open in browser instead</, "the browser stays beside it");
  assert.ok(!/key=|type="password"|data-act="ide-key/.test(html), "no app key is asked for, kept or put in a link");
});

test("no native link carries a secret: a template with any placeholder but {authority}, {path} and {command} is dropped", () => {
  const d = desktops("blade");
  const open = structuredClone(facts().ssot.ide_open!);
  open.targets = open.targets!.slice(0, 1);
  open.links[2] = { id: "blink", label: "Blink Shell", template: "blinkshell://run?key={key}&cmd={command}", copy: false };
  open.links[0] = { id: "vscode", label: "VS Code", template: "vscode://vscode-remote/ssh-remote+{authority}{path}?tkn={password}", copy: false };
  assert.deepEqual(ideTiles(d, open, "ios")[0].native, []);
  assert.deepEqual(ideTiles(d, open, "windows")[0].native.map((n) => n.id), ["vscodium"]);
  const ssot = JSON.stringify(facts().ssot.ide_open);
  for (const t of ideTiles(d, facts().ssot.ide_open, "windows")[0].native) {
    const json = JSON.stringify(hexJson(/ssh-remote\+([0-9a-f]+)/.exec(t.href)![1]));
    assert.ok(!/pass|token|key/i.test(json + t.href), t.href);
  }
  assert.ok(!/\{key\}|password|token/i.test(ssot), "the vendor table names no secret");
});

test("Open in IDE where no editor takes the link (Android, ChromeOS, an older Portal server): the IDE in the browser", () => {
  const d = desktops("blade");
  const open = facts().ssot.ide_open;
  for (const [p, o] of [["android", open], ["other", open], ["windows", undefined]] as const) {
    const [tile] = ideTiles(d, o, p);
    assert.deepEqual(tile.native, [], p);
    assert.match(renderIdeTiles([tile]), /href="http:\/\/localhost:8900\/" target="_blank" rel="noopener">Open the tunnel end</, p);
  }
});

test("every scheme, label and path of a native link is the SSOT's; a web or script scheme and a link without its values are dropped", () => {
  const d = desktops("blade");
  const open = structuredClone(facts().ssot.ide_open!);
  open.links[0] = { id: "vscode", label: "Editor", template: "editor-x://open/{authority}{path}", copy: false };
  open.targets = [{ ...open.targets![0], path: "/srv/work space/a.code-workspace" }];
  const [tile] = ideTiles(d, open, "linux");
  assert.match(tile.native[0].href, /^editor-x:\/\/open\/[0-9a-f]+\/srv\/work%20space\/a\.code-workspace$/);
  assert.equal(tile.native[0].label, "Editor");
  open.links[0].template = "javascript://x/{authority}";
  open.links[1].template = "https://evil.example/{authority}";
  assert.deepEqual(ideTiles(d, open, "linux")[0].native, []);
  const noTunnel = { ...d, targets: d.targets.map((t) => t.entry === "ide" ? { ...t, tunnel: null, local: null, browser: "https://mios-1.tail1234.ts.net:8900/" } : t) };
  assert.deepEqual(ideTiles(noTunnel, facts().ssot.ide_open, "windows")[0].native, [], "no ssh reach, no ssh-remote link");
  assert.deepEqual(nativeLinks(undefined, "windows", "", ""), []);
});

// ---------------------------------------------------------------- layout

test("phone width: at or below [portal.home].phone_max_px the sidebar is an off-canvas drawer over one column", () => {
  const css = homeCss(760);
  const m = /@media \(max-width:760px\)\{([\s\S]*)\}\s*$/.exec(css);
  assert.ok(m, "one phone media block at the SSOT breakpoint");
  const phone = m![1];
  assert.match(phone, /\.mh-shell\{grid-template-columns:minmax\(0,1fr\);grid-template-areas:"top" "main"\}/);
  assert.match(phone, /\.mh-side\{position:fixed;[^}]*transform:translateX\(-100%\)/);
  assert.match(phone, /\.mh-shell\[data-nav-open="true"\] \.mh-side\{transform:none/);
  assert.match(phone, /\.mh-burger\{display:inline-flex\}/);
  assert.match(phone, /min-height:44px/, "touch targets are at least 44px");
  assert.match(phone, /\.mh-grid\{grid-template-columns:minmax\(0,1fr\)\}/);
  assert.ok(!/\.mh-hostswitch\{[^}]*display:none/.test(phone), "the phone top bar still names the machine");
  assert.match(phone, /\.mh-home\{padding-top:2vh/, "the search input is at the top of the screen");
  assert.match(css, /\.mh-main\{grid-area:main;min-width:0/, "the page column can shrink below its content");
  for (const rule of ["mh-home", "mh-ask"]) assert.match(css, new RegExp("\\." + rule + "\\{[^}]*grid-template-columns:minmax\\(0,1fr\\)"), "the search row never runs past a narrow screen");
  assert.match(homeCss(Number.NaN), /@media \(max-width:760px\)/, "a bad breakpoint falls back");
  assert.match(homeCss(414), /@media \(max-width:414px\)/);
  assert.match(homeCss(760, { radius: 12, inset: 4, fill: 30, outline: 10 }), /--mh-rad:12px;--mh-inset:4px/, "the glass tokens reach the page");
  assert.match(homeCss(760, { radius: 1e9, inset: -1, fill: Number.NaN, outline: 200 }), /--mh-rad:20px;--mh-inset:6px/, "a bad token cannot break a rule");
  assert.match(css, /:root\[data-theme=light\]\{color-scheme:light;--c-page:var\(--fg\);--c-text:var\(--bg\)/, "light mode swaps the same two tokens");
});

test("the stylesheet uses only the [colors] tokens: no colour literals", () => {
  const css = homeCss(760);
  assert.ok(!/#[0-9a-fA-F]{3,8}\b/.test(css), "hex colour");
  assert.ok(!/\b(?:rgba?|hsla?|hwb|lab|lch)\(/.test(css), "functional colour literal");
  const named = /(?:^|[\s:,(])(?:black|white|red|green|blue|gray|grey|orange|yellow|purple|navy|silver|maroon)(?=[\s;,)}])/;
  assert.ok(!named.test(css.replace(/var\(--[a-z0-9-]+\)/g, "")), "named colour");
  for (const token of ["--bg", "--fg", "--panel", "--accent", "--ok", "--bad", "--warn", "--mut"]) assert.ok(css.includes("var(" + token + ")"), token);
});

// ---------------------------------------------------------------- bundle

test("the committed bundle is the build of these sources, and is inert without a document", () => {
  const built = buildBundle(ROOT);
  assert.equal(readFileSync(join(ROOT, "usr/share/mios/portal/home.js"), "utf8"), built, "regenerate: node usr/lib/mios/ts/portal/bundle.ts");
  assert.ok(!/^\s*(?:import|export)\b/m.test(built));
  assert.doesNotThrow(() => new Function(built)());
});
