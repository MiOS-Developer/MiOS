// AI-hint: Unit suite for the MiOS Portal (usr/lib/mios/ts/portal): the Overview of every machine (mesh.ts: aggregate figures with off and silent machines left out, the stream picker that never embeds an option with a warning, checked and escaped foreign stats, the SSOT thresholds and the literal-free sheet, both sides); renders every page from fixture SSOT/catalogue facts with its loading, off, empty and error state, the sidebar, its search and pins, the machine switcher, page addresses and another machine's frame, resolves app links (serve route, public host, host:port, localhost, named service, Portal proxy) and desktop launch targets (stream first, warned options last, .rdp files, browser streams, unsafe schemes dropped), checks the phone-width layout contract and that the stylesheet carries no colour literals, and that the committed bundle matches its sources.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/bundle.ts, /tests/fixtures/portal-home/facts.json, /tests/fixtures/portal-home/desktops.json, /src/mios-rs/mios-tests/src/portal/build_and_launch.rs, /usr/lib/mios/ts/portal/mesh.ts
// AI-functions: renderHosts, facts, desktops, at, answered

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import type { DesktopFacts, Facts, SpecNode, View } from "../../usr/lib/mios/ts/portal/facts.ts";
import { appLinks, DEVICE_FRAME_ALLOW, deviceFrameHref, frameHref, joinPath, nanokvmCaptureMode, nanokvmStreamPath, nanokvmVideoMode, openTarget, parseRoute, peerDesktopHref, parseUrlTemplate, portalJoinHref, portalRoot, routeHref, serveHref, sshHref, startPlace, webTerminal } from "../../usr/lib/mios/ts/portal/links.ts";
import { desktopOptions, filterDelivery, ideTiles, rdpFilename } from "../../usr/lib/mios/ts/portal/desktops.ts";
import { appGroups, buildView, hostRows, laneRows, offReason, stubView } from "../../usr/lib/mios/ts/portal/view.ts";
import { drawer, esc, MACHINE_PAGES, renderAccounts, renderApps, renderBlockedFrame, renderChart, renderChatOff, renderDesktopLaunch, renderDesktopOptions, renderDesktops, renderFiles, renderHead, renderHomeMore, renderHomeNote, renderHostList, renderHostTitle, renderIdeTiles, renderJoin, renderLog, renderLogPicker, renderMachines, renderModels, renderNav, renderNavSearch, renderNetwork, renderOverview, renderPeer, renderResults, renderServices, renderShell, renderStorage, renderTerminals, renderTracing, renderUpdates, sampleOf, tilesOf } from "../../usr/lib/mios/ts/portal/render.ts";
import { applicationGlyph } from "../../usr/lib/mios/ts/portal/application-glyphs-generated.ts";
import { homeCss, styleOf, styleVars, withVendorStyle } from "../../usr/lib/mios/ts/portal/styles.ts";
import { aggregate, answerState, embedHref, gb, keepOf, meshCss, nextLive, renderBand, parseStats, renderLiveDesktops, renderMachineCard, renderMeshOverview, renderMeshStrip, selfStats, statsUrl, streamOf, STATS_OBJECT } from "../../usr/lib/mios/ts/portal/mesh.ts";
import type { HostLive, MeshStats } from "../../usr/lib/mios/ts/portal/mesh.ts";
import { glassCss } from "../../usr/lib/mios/ts/portal/styles.ts";
import { limitsOf, staleStyleNotice } from "../../usr/lib/mios/ts/portal/view.ts";
import { parseToml } from "../../usr/lib/mios/ts/portal/toml.ts";
import { buildBundle, vendorStyle, vendorStylePrelude } from "../../usr/lib/mios/ts/portal/bundle.ts";
import { bootPortalHome, desktopNavigation, fetchLatestFeed, peerUsesFrame } from "../../usr/lib/mios/ts/portal/app.ts";
import { El, openPage } from "./page.ts";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, "../..");
const FIX = join(ROOT, "tests/fixtures/portal-home");

test("page feeds ignore stale successes and failures without affecting other endpoints", async () => {
  const generations = new Map<string, number>();
  const received: unknown[] = [];
  const apply = (value: unknown) => { received.push(value); };
  const staleSuccess = Promise.withResolvers<Record<string, unknown>>();
  const staleFailure = Promise.withResolvers<Record<string, unknown>>();

  const earlier = fetchLatestFeed(generations, "/portal/stats", () => staleSuccess.promise, apply);
  const previous = fetchLatestFeed(generations, "/portal/stats", () => staleFailure.promise, apply);
  await fetchLatestFeed(generations, "/portal/swarm", async () => ({ feed: "swarm" }), apply);
  await fetchLatestFeed(generations, "/portal/stats", async () => ({ feed: "stats" }), apply);
  staleSuccess.resolve({ feed: "stale" });
  staleFailure.reject(new Error("outdated request failed"));
  await Promise.all([earlier, previous]);
  assert.deepEqual(received, [{ feed: "swarm" }, { feed: "stats" }]);

  await fetchLatestFeed(generations, "/portal/stats", async () => { throw new Error("latest request failed"); }, apply);
  assert.deepEqual(received, [{ feed: "swarm" }, { feed: "stats" }, null]);
});
/** The vendor [theme.portal_style]: every size of the stylesheet. */
const VENDOR = parseToml(readFileSync(join(ROOT, "usr/share/mios/mios.toml"), "utf8")).root as Record<string, unknown>;
const STYLE = styleOf(VENDOR);

/** Overview with all machines and nothing asked yet. */
function renderHosts(view: View): string {
  return renderMeshOverview(view, {}, {}, [], view.limits);
}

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

test("an app opens at its shared address when that answers, whatever this machine offers, else at this machine's own", () => {
  const f = facts();
  const app = { portKey: "open_webui", routeId: "open_webui", scheme: "http", path: "/" };
  assert.equal(appLinks(ctx(f), app)[0].via, "service", "nothing asked: the setting decides");
  f.ssot.services.items["open-webui"].enabled = false;
  const own = appLinks(ctx(f), app);
  assert.equal(own[0].via, "serve");
  const up = appLinks({ ...ctx(f), live: { "open-webui": { ok: true, ms: 1 } } }, app);
  assert.deepEqual(up, [{ href: "https://open-webui.tail1234.ts.net/", via: "service" }, ...own], "another machine serves it");
  f.ssot.services.items["open-webui"].enabled = true;
  assert.deepEqual(appLinks({ ...ctx(f), live: { "open-webui": { ok: false, ms: 1 } } }, app), own, "nobody serves it now");
});

test("every service with a shared address opens there from every page, pin and list: never at one machine's address", () => {
  const f = facts();
  // The vendor's own catalogue, with every route on and every name answering.
  const ts = VENDOR.tailscale as Record<string, any>;
  f.ssot.ports = Object.fromEntries(Object.entries(VENDOR.ports as Record<string, any>).filter(([, v]) => v && v.raw).map(([k, v]) => [k, Number(v.raw)]));
  f.ssot.serve = { enabled: true, routes: Object.fromEntries(Object.entries(ts.serve.routes as Record<string, any>).map(([id, r]) => [id, { enabled: true,
    proto: r.proto || ts.serve.defaults.proto, path: r.path || ts.serve.defaults.path, front_door: r.front_door === true, upstream: r.upstream, require_auth: false }])) };
  f.ssot.urls = VENDOR.urls as Record<string, string>;
  f.ssot.home.hide_apps = ((VENDOR.portal as any).home as any).hide_apps;
  const names = Object.entries(ts.services as Record<string, any>).filter(([, v]) => v && Array.isArray(v.routes));
  f.ssot.services = { enabled: true, items: Object.fromEntries(names.map(([k, v]) => [k, { enabled: false, routes: v.routes }])) };
  f.probes.services = Object.fromEntries(names.map(([k]) => [k, { ok: true, ms: 1 }]));
  const shared = new Set(names.flatMap(([, v]) => v.routes as string[]).filter((id) => f.ssot.serve.routes[id].proto === "https"));
  const keys = new Set([...shared].flatMap((id) => [id, f.ssot.serve.routes[id].upstream]));
  f.probes.apps = Object.fromEntries(Object.keys(f.ssot.ports).map((k) => [k, { ok: true, ms: 1 }]));
  const view = buildView(f);
  const tiles = tilesOf(view).filter((t) => keys.has(t.id));
  assert.ok(["code_server", "forge_http", "open_webui", "cockpit"].every((k) => tiles.some((t) => t.id === k)), tiles.map((t) => t.id).join());
  for (const t of tiles) {
    if (t.id === "guacamole_web") continue;
    assert.match(t.primary.href, /^https:\/\/[a-z-]+\.tail1234\.ts\.net\//, t.id);
    assert.ok(!t.primary.href.includes("mios-1."), t.id + " opens one machine: " + t.primary.href);
  }
  view.pins = tiles.map((t) => t.id);
  const pinned = renderHomeMore(view, []) + renderNav(view, at("home"));
  for (const t of tiles) if (t.id !== "guacamole_web") assert.ok(pinned.includes('href="' + t.primary.href + '"'), t.id);
  assert.ok(!/href="https?:\/\/mios-1\./.test(pinned), "no pin opens one machine");
  for (const id of shared) assert.ok(!view.published.some((p) => p.href === serveHref(f.ssot, id, "mios-1.tail1234.ts.net", "/")), id);
});

test("on the Portal's shared name an app of this machine alone opens at this machine, not at a port of that name", () => {
  const f = facts();
  const code = appLinks({ ...ctx(f), proxyPorts: [], requestHost: "portal.tail1234.ts.net" }, { portKey: "searxng", routeId: "", scheme: "http", path: "/" });
  assert.deepEqual(code[0], { href: "http://mios-1.tail1234.ts.net:8800/", via: "host-port" });
  assert.equal(appLinks({ ...ctx(f), proxyPorts: [], requestHost: "192.0.2.7" }, { portKey: "searxng", routeId: "", scheme: "http", path: "/" })[0].href, "http://192.0.2.7:8800/");
});

test("an app without a name of its own opens at the shared Portal, behind its login", () => {
  const f = facts();
  const c = { ...ctx(f), proxyPorts: [8800, 8900], live: { portal: { ok: true, ms: 1 } } };
  const app = { portKey: "searxng", routeId: "searxng", scheme: "http", path: "/" };
  assert.deepEqual(appLinks(c, app)[0], { href: "https://portal.tail1234.ts.net/portal/proxy/8800/", via: "service" });
  assert.notEqual(appLinks({ ...c, proxyPorts: [] }, app)[0].via, "service", "the Portal does not proxy it");
  assert.notEqual(appLinks({ ...c, live: { portal: { ok: false, ms: 1 } } }, app)[0].via, "service", "nobody serves the Portal's name");
  f.ssot.services.items["code-server"] = { enabled: true, routes: ["code_server"] };
  const ide = appLinks({ ...c, live: { ...c.live, "code-server": { ok: false, ms: 1 } } }, { portKey: "code_server", routeId: "code_server", scheme: "http", path: "/" });
  assert.notEqual(ide[0].via, "service", "the IDE has its own name and cannot start under the proxy");
});

test("a desktop icon's #/open/<app> names an app and nothing else", () => {
  assert.equal(openTarget("#/open/code_server"), "code_server");
  for (const bad of ["", "#/open/", "#/open/a/b", "#/open/https://x", "#/files/code_server"]) assert.equal(openTarget(bad), "", bad);
});

test("the shared address first, this machine's own next, the Portal's same-origin proxy last", () => {
  const f = facts();
  const owui = appLinks(ctx(f), { portKey: "open_webui", routeId: "open_webui", scheme: "http", path: "/" });
  assert.deepEqual(owui.map((l) => l.via), ["service", "serve", "host-port", "proxy"]);
  assert.equal(owui[1].href, "https://mios-1.tail1234.ts.net:8200/");
  assert.equal(owui[0].href, "https://open-webui.tail1234.ts.net/");
  assert.equal(owui[3].href, "/portal/proxy/8200/");
});

test("the second web app of a named service opens on its own port", () => {
  const f = facts();
  f.ssot.services.items["open-webui"] = { enabled: true, routes: ["open_webui", "guacamole"] };
  f.ssot.services.items["guacamole"] = { enabled: false, routes: ["guacamole"] };
  const links = appLinks(ctx(f), { portKey: "guacamole_web", routeId: "guacamole", scheme: "http", path: "/guacamole/" });
  assert.equal(links.find((l) => l.via === "service")?.href, "https://open-webui.tail1234.ts.net:8220/guacamole/");
});

test("the desktop gateway opens the Portal's own desktop page first; Guacamole's own page stays a fallback", () => {
  const f = facts();
  const app = { portKey: "guacamole_web", routeId: "guacamole", scheme: "http", path: "/guacamole/" };
  const port = f.ssot.ports["guacamole_web"] as number;
  const proxied = appLinks({ ...ctx(f), proxyPorts: [port] }, app);
  assert.deepEqual(proxied[0], { href: "/portal/desktop", via: "desktop" });
  assert.ok(proxied.slice(1).some((l) => l.via === "proxy" && l.href === "/portal/proxy/" + port + "/guacamole/"), "the raw page stays a fallback");
  const bare = appLinks({ ...ctx(f), proxyPorts: [] }, app);
  assert.ok(bare.every((l) => l.via !== "desktop"), "no proxy, no desktop page: it frames the stream through the proxy");
  assert.ok(appLinks({ ...ctx(f), proxyPorts: [f.ssot.ports["code_server"] as number] }, { portKey: "code_server", routeId: "", scheme: "http", path: "/" }).every((l) => l.via !== "desktop"));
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
  assert.equal(sshHref(f.ssot, "b550.tail1234.ts.net", "", "kabu"), "ssh://kabu@b550.tail1234.ts.net:8100");
  assert.equal(sshHref(f.ssot, "", "127.0.0.1", "kabu"), "");
  assert.equal(sshHref(f.ssot, "b550.tail1234.ts.net", "", "gaboo"), "ssh://gaboo@b550.tail1234.ts.net:8100");
  for (const user of ["", "root@other.example", "a:b", "a b", "-oProxyCommand", "a%40b"]) {
    assert.equal(sshHref(f.ssot, "b550.tail1234.ts.net", "", user), "");
  }
  const ports = { ...f.ssot.ports, ssh: 8100, ssh_wsl: 22 };
  assert.equal(sshHref({ ...f.ssot, ports }, "b550.tail1234.ts.net", "", "kabu"), "ssh://kabu@b550.tail1234.ts.net:8100");
  for (const invalid of [0, -1, 65536, 8100.5, NaN]) {
    assert.equal(sshHref({ ...f.ssot, ports: { ...ports, ssh: invalid } }, "b550.tail1234.ts.net", "", "kabu"), "",
      "an invalid native port must not fall back to the mesh SSH port");
  }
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
  assert.ok(searx && searx.primary.href === "https://portal.tail1234.ts.net/portal/proxy/8800/" && searx.tone === "bad" && searx.unit && searx.unit.tone === "bad");
  const owui = all.find((t) => t.id === "open_webui");
  assert.ok(owui && owui.label === "Open WebUI" && owui.requireAuth && owui.tone === "ok");
  assert.ok(!ids.includes("chrome_cdp") && !ids.includes("agent_pipe") && !ids.includes("llm_light"), "hide_apps and the portal route itself are not tiles");
});


test("a shared cluster service stays up from its catalog address when this machine's loopback is down", () => {
  const f = facts();
  f.ssot.cluster = { workloads: { "open-webui": { tailscale_service: "open-webui", port_key: "open_webui", class: "K" } }, per_blade: { cockpit: "the console of the Blade it runs on" } };
  f.probes.apps.open_webui = { ok: false, ms: 1 };
  f.probes.services = { "open-webui": { ok: true, ms: 4 } };
  const owui = appGroups(f).flatMap((g) => g.tiles).find((t) => t.id === "open_webui")!;
  assert.equal(owui.primary.via, "service");
  assert.equal(owui.primary.href, "https://open-webui.tail1234.ts.net/");
  assert.equal(owui.requireAuth, true);
  assert.equal(owui.tone, "ok", "the shared name answered");
  assert.equal(owui.ms, 4);
  f.probes.services = { "open-webui": { ok: false, ms: 4 } };
  const down = appGroups(f).flatMap((g) => g.tiles).find((t) => t.id === "open_webui")!;
  assert.notEqual(down.primary.via, "service", "nobody serves the shared name: this machine's own route");
});

test("the chat pane opens Open WebUI at its own address, never through the Portal proxy it cannot start under", () => {
  const f = facts();
  assert.equal(buildView(f).chat, "https://open-webui.tail1234.ts.net/", "its shared address wins");
  f.probes.services = { "open-webui": { ok: false, ms: 1 } };
  assert.equal(buildView(f).chat, "https://mios-1.tail1234.ts.net:8200/", "then this machine's serve route");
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
  const all = renderHosts(view);
  assert.match(all, /X570 \(Windows\)<\/span><span class="mh-badge ">Windows<\/span>/);
  assert.match(all, /<b>Off\.<\/b> It is switched off or out of reach/);
  assert.match(renderMachines(stubView({ title: "MiOS", user: "mios", host: "mios-1", nav: facts().ssot.home.nav, phone_max_px: 760, refresh_s: 15 }), "overview"), /data-state="loading"/);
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
  assert.match(why("x570", "desktops"), /data-desktop-host="x570"/);
  assert.equal(peerUsesFrame(view.hosts.find(h => h.name === "b550")!, "desktops"), false);
  assert.equal(peerUsesFrame(view.hosts.find(h => h.name === "b550")!, "storage"), true);
  const selectedDesktop = why("b550", "desktops", "https://b550.tail1234.ts.net/#/desktops");
  assert.match(selectedDesktop, /data-desktop-host="b550"[^]*data-desktop-slot="b550"/);
  assert.doesNotMatch(selectedDesktop, /<iframe|data-desktop-host="x570"/);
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
  // The same rule for a machine's desktop on top of this page: its own page only, never a link this tailnet does not own.
  const desk = (link: string, at = here) => peerDesktopHref(link, at, "tail1234.ts.net");
  assert.equal(desk("https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops"), "https://mios-b550.tail1234.ts.net/portal/desktop?own=1");
  for (const bad of ["https://evil.example/#/@mios-b550/desktops", "http://mios-b550.tail1234.ts.net/#/@mios-b550/desktops",
    "https://mios-b550.tail1234.ts.net/x#/@mios-b550/desktops", "/portal/desktop?c=a", "javascript:alert(1)"]) assert.equal(desk(bad), "", bad);
  assert.equal(desk("https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops", { protocol: "http:", hostname: "localhost" }), "");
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
  const view = buildView(facts(), undefined, undefined, STYLE);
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
  assert.match(net, /<span>Portal<\/span><a class="" href="https:\/\/portal\.tail1234\.ts\.net\/"/);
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
  assert.match(term, /href="ssh:\/\/mios@b550\.tail1234\.ts\.net:8100"/);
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
  assert.match(rdp.note, /save and select your MiOS user account/);
  assert.doesNotMatch(view.options.find(o => o.id === "gnome:rdp")!.note, /Ask when required/);
  assert.equal(view.options[1].actions[0].href, "moonlight://mios-1.tail1234.ts.net:47989/Desktop");
  assert.match(view.options[1].note, /start pairing it, then enter the PIN Moonlight shows/);
  assert.equal(view.options[2].actions[0].label, "Steam");
  assert.match(view.options[2].note, /Remote Play/);
  assert.equal(view.options[3].actions[0].kind, "browser");
  assert.deepEqual(view.delivery, ["both", "app", "browser"]);
  assert.deepEqual(filterDelivery(view, "browser").map((o) => o.id), ["mios:guacamole-browser", "gnome:guacamole-browser"]);
  // A browser row opens its own Guacamole connection (<session>@<host>), never the bare home page.
  assert.match(view.options[3].actions[0].href, /\/guacamole\/#\/client\/[A-Za-z0-9%]+$/);
  assert.ok(filterDelivery(view, "app").every((o) => o.actions.every((a) => a.kind !== "browser")));
});

test("every device joins by the Portal's service name: join address, QR code and absolute desktop links", () => {
  const f = facts();
  const here = { protocol: "https:", host: "mios-1.tail1234.ts.net" };
  assert.equal(portalJoinHref(f.ssot, "tail1234.ts.net.", here), "https://portal.tail1234.ts.net/", "the svc:portal name, not this node's");
  assert.equal(buildView(f, null, here).join, "https://portal.tail1234.ts.net/");
  f.ssot.services.items["portal"].enabled = false;
  assert.equal(portalJoinHref(f.ssot, "tail1234.ts.net", here), "https://mios-1.tail1234.ts.net/", "no service name: this page's https origin");
  assert.equal(portalJoinHref(f.ssot, "tail1234.ts.net", { protocol: "http:", host: "localhost:8700" }), "", "never a plain-http or loopback join address");
  const join = renderJoin("https://portal.tail1234.ts.net/");
  assert.match(join, /<svg class="mh-qr"[^>]*aria-label="QR code of the Portal address"/);
  assert.match(join, /data-act="copy" data-value="https:\/\/portal\.tail1234\.ts\.net\/"/);
  assert.match(join, /tailnet only/);
  assert.equal((join.match(/<svg/g) || []).length, 1, "one QR code: the address row does not repeat it");
  assert.equal(renderJoin(""), "");
  const v = buildView(facts(), null, here);
  assert.doesNotMatch(renderDesktops(v), /Join from another device|data-delivery/);
  assert.doesNotMatch(renderDesktops({ ...v, join: "" }), /Join from another device/);
  // The desktop rows: a same-origin page becomes absolute on the join name; native clients get host:port to copy or scan.
  const d = desktops("blade");
  const target = d.targets.find(t => t.entry === "mios" && t.transport === "guacamole-browser")!;
  target.browser = "/portal/desktop?c=abc";
  const opts = desktopOptions(d, "https://portal.tail1234.ts.net/").options;
  const full = opts.find(o => o.id === "mios:guacamole-browser")!.addresses;
  assert.deepEqual(full.map(a => [a.label, a.value, a.tailnet]), [["Full-screen link", "https://portal.tail1234.ts.net/portal/desktop?c=abc", true]]);
  assert.deepEqual(opts.find(o => o.id === "mios:rdp")!.addresses.map(a => a.value), ["mios-1.tail1234.ts.net:8300"]);
  assert.deepEqual(opts.find(o => o.id === "mios:sunshine")!.addresses.map(a => [a.label, a.value]), [["Moonlight host", "mios-1.tail1234.ts.net:47989"]]);
  assert.deepEqual(opts.find(o => o.id === "mios:steam")!.addresses, [], "Steam has no address");
  assert.deepEqual(desktopOptions(d).options.find(o => o.id === "mios:guacamole-browser")!.addresses, [], "no join name: no relative link offered");
  const html = renderDesktopOptions(opts, "ok", "");
  assert.match(html, /<ul class="mh-addrs"[\s\S]*Full-screen link[\s\S]*<details class="mh-qrbox"><summary>QR code<\/summary><svg/);
  // Label, then one chip row of value, badge and Copy: never run together as one line of text.
  assert.match(html, /<li><b>Full-screen link<\/b><span class="mh-addr"><code>[^<]+<\/code>(<span class="mh-badge[^"]*">tailnet only<\/span>)?<button class="mh-btn mh-copy"[^>]*>Copy<\/button><\/span>/);
});

test("a private remote desktop handoff opens the destination's Portal", () => {
  const f = desktops("blade");
  const target = f.targets.find(t => t.entry === "mios" && t.transport === "guacamole-browser")!;
  target.browser = "https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops";
  const option = desktopOptions(f).options.find(o => o.id === "mios:guacamole-browser")!;
  assert.deepEqual(option.actions.map(a => [a.label, a.href]), [["Open on host Portal", target.browser]]);
});

test("Remote desktops page has exactly one direct primary, alternatives collapsed, no duplicate copy or QR", () => {
  const f = desktops("blade");
  const t = f.targets.find(t => t.entry === "mios" && t.transport === "guacamole-browser")!;
  t.browser = "/portal/desktop?c=generated-test";
  const options = desktopOptions(f).options;
  const html = renderDesktopLaunch(options, "ok", "", []);
  const main = html.split("<details data-desktop-other>")[0];
  assert.match(main, /href="\/portal\/desktop\?c=generated-test" data-act="desktop-launch">Open desktop<\/a>/);
  const nav: string[] = [];
  const here = { location: { origin: "https://portal.tail1234.ts.net", assign: (p: string) => nav.push(p) } } as unknown as Window;
  Object.defineProperty(here, "top", { value: here });
  assert.equal(desktopNavigation(here, "/portal/desktop?c=generated-test"), true);
  assert.deepEqual(nav, ["/portal/desktop?c=generated-test"]);
  const otherOrigin = { location: { origin: "https://peer.tail1234.ts.net", assign: (p: string) => nav.push(p) } } as unknown as Window;
  const foreign = { location: here.location, top: otherOrigin } as unknown as Window;
  assert.equal(desktopNavigation(foreign, "/portal/desktop?c=generated-test"), false);
  assert.equal(desktopNavigation(here, "https://peer.tail1234.ts.net/portal/desktop?c=generated-test"), false);
  assert.equal(nav.length, 1);
  assert.equal((html.match(/mh-btn primary/g) || []).length, 1);
  assert.doesNotMatch(main, /Moonlight|Steam|GNOME|\.rdp|Copy|QR code/);
  assert.match(html, /<details data-desktop-other><summary>Other connection options/);
  assert.doesNotMatch(html, /Full-screen link|QR code|data-act="copy"/);
  assert.equal((html.match(/generated-test/g) || []).length, 1);
  t.browser = "https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops";
  const peer = renderDesktopLaunch(desktopOptions(f).options, "ok", "", []);
  assert.match(peer.split("<details data-desktop-other>")[0], /href="https:\/\/mios-b550\.tail1234\.ts\.net\/#\/@mios-b550\/desktops" target="_top" rel="noopener" data-act="desktop-over">Open desktop<\/a>/);
  const duplicate = [...options, options.find(o => o.id === "mios:guacamole-browser")!];
  const ambiguous = renderDesktopLaunch(duplicate, "ok", "", []);
  assert.match(ambiguous, /ambiguous connection inventory/);
  assert.doesNotMatch(ambiguous, /mh-btn primary|generated-test/);
  const different = [...options, { ...options.find(o => o.id === "mios:guacamole-browser")!,
    actions: [{ ...options.find(o => o.id === "mios:guacamole-browser")!.actions[0], href: "/portal/desktop?c=different-test" }] }];
  assert.doesNotMatch(renderDesktopLaunch(different, "ok", "", []), /generated-test|different-test|mh-btn primary/);
  const repeatedNative = renderDesktopLaunch([...options, options[0]], "ok", "", []);
  assert.equal((repeatedNative.match(/data-name="mios-1-mios.rdp"/g) || []).length, 1);
  const page = renderDesktops(buildView(facts()));
  assert.match(page, /data-desktop-host="mios-ps5"[^>]*>[^]*?<p class="mh-empty" data-state="off">Offline<\/p>/);
  assert.doesNotMatch(page, /data-desktop-slot="mios-ps5"/);
  assert.match(page, /data-desktop-host="x570"[^]*?data-desktop-slot="x570"/);
  const local = buildView(facts());
  const selectedLocal = renderDesktops(local, local.self.name);
  assert.ok(selectedLocal.includes('data-desktop-host="' + local.self.name + '"'));
  assert.doesNotMatch(selectedLocal, /data-desktop-host="x570"|data-desktop-host="b550"/);

  t.browser = "javascript:alert(1)";
  assert.match(renderDesktopLaunch(desktopOptions(f).options, "ok", "", []), /Fullscreen browser desktop unavailable/);
  assert.doesNotMatch(renderDesktopLaunch(desktopOptions(f).options, "ok", "", []), /mh-btn primary/);
  assert.doesNotMatch(renderDesktopLaunch(options, "unavailable", "Offline", []), /href=|data-act="launch"/);
});
test("the portrait profile is an optional separate download for native MiOS RDP only", () => {
  const f = desktops("blade");
  const profile = "full address:s:mios-1.tail1234.ts.net:8300\r\ndesktopwidth:i:720\r\ndesktopheight:i:1280\r\n";
  for (const target of f.targets) target.rdp_file_mobile = profile;
  const view = desktopOptions(f);
  const phone = view.options.flatMap((o) => o.actions.filter((a) => a.label === "Phone portrait .rdp").map((a) => [o.id, a.filename, a.file]));
  assert.deepEqual(phone, [["mios:rdp", "mios-1-mios-phone.rdp", profile]]);
  const native = view.options.find((o) => o.id === "mios:rdp")!;
  assert.ok(native.actions.some((a) => a.filename === "mios-1-mios.rdp"));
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

/** A [nanokvm].devices host's desktops, as portal_home.nanokvm_desktops returns them. */
function kvmDesktops(): DesktopFacts {
  const note = "mios-nanokvm-pro uses a self-signed certificate: the browser asks once to trust it for this address.";
  const row = (transport: string, label: string, web: string) => ({ entry: "nanokvm", label, transport, host: "mios-nanokvm-pro", note, web });
  return {
    object: "mios.portal.home.desktops", host: "mios-nanokvm-pro", state: "ok", detail: "", windows: null,
    catalogue: { entries: [{ id: "nanokvm", label: "NanoKVM", type: "graphical", transports: ["ai-mode", "viewer"] }],
      transports: [{ id: "ai-mode", label: "MiOS AI Mode" }, { id: "viewer", label: "NanoKVM viewer" }] },
    targets: [row("ai-mode", "MiOS AI Mode", "https://100.64.0.77:5000/"), row("viewer", "NanoKVM viewer", "https://100.64.0.77/")],
  };
}

test("a NanoKVM: its AI Mode and viewer pages are web actions every delivery choice keeps; an unsafe page is dropped", () => {
  const view = desktopOptions(kvmDesktops());
  assert.deepEqual(view.options.map((o) => [o.group, o.label, o.isDefault]), [["NanoKVM", "MiOS AI Mode", true], ["NanoKVM", "NanoKVM viewer", false]]);
  assert.deepEqual(view.options.map((o) => o.actions.map((a) => [a.kind, a.label, a.href])),
    [[["web", "MiOS AI Mode", "https://100.64.0.77:5000/"]], [["web", "NanoKVM viewer", "https://100.64.0.77/"]]]);
  for (const d of ["both", "app", "browser"]) assert.equal(filterDelivery(view, d).length, 2, d);
  const html = renderDesktopOptions(view.options, view.state, view.detail);
  assert.match(html, /<a class="mh-btn primary" href="https:\/\/100\.64\.0\.77:5000\/" target="_blank" rel="noopener" data-act="launch">MiOS AI Mode<\/a>/);
  assert.match(html, /self-signed certificate/);
  const bad = kvmDesktops();
  bad.targets[0].web = "javascript:alert(1)";
  bad.targets[1].web = "http://100.64.0.77/";
  assert.deepEqual(desktopOptions(bad).options, [], "only https pages open");
  // A MiOS host's targets never grow a web action.
  assert.ok(desktopOptions(desktops("blade")).options.every((o) => o.actions.every((a) => a.kind !== "web")));
});

test("the mesh lists each [nanokvm] device as a KVM with no Portal, terminal or ssh; other peers are unchanged", () => {
  const f = facts();
  const before = hostRows(facts());
  f.ssot.nanokvm = { title: "MiOS AI Mode", port: 5000, devices: ["mios-nanokvm-pro", "kvm-away"] };
  f.probes.tailnet!.peers.push({ name: "mios-nanokvm-pro", dns_name: "", os: "linux", tags: [], online: true, address: "100.64.0.77" });
  const rows = hostRows(f);
  const kvm = rows.find((r) => r.name === "mios-nanokvm-pro")!;
  assert.deepEqual([kvm.kind, kvm.online, kvm.address, kvm.portal, kvm.terminal, kvm.ssh], ["device", true, "100.64.0.77", "", "", ""]);
  assert.deepEqual(rows.find((r) => r.name === "kvm-away")!.kind, "device", "a device off the tailnet is still listed");
  assert.deepEqual(rows.filter((r) => r.kind !== "device").map((r) => [r.name, r.kind, r.portal]), before.map((r) => [r.name, r.kind, r.portal]));
  const view = buildView(f);
  assert.match(renderDesktops(view), /data-desktop-host="mios-nanokvm-pro"[^]*?<span class="mh-badge ">NanoKVM<\/span>/);
  assert.match(renderHosts(view), /mios-nanokvm-pro<\/span><span class="mh-badge ">NanoKVM<\/span>/);
  assert.match(renderPeer(view, at("desktops", "mios-nanokvm-pro"), ""), /data-desktop-slot="mios-nanokvm-pro"/);
});

test("a served [nanokvm] device opens full-bleed in the Portal frame; unserved or off-tailnet it keeps its desktops card", () => {
  const f = facts();
  f.ssot.nanokvm = { title: "MiOS AI Mode", port: 5000, embedded: true, viewer_port: 8443, devices: ["mios-nanokvm-pro"] };
  f.probes.tailnet!.peers.push({ name: "mios-nanokvm-pro", dns_name: "mios-nanokvm-pro.tail1234.ts.net.", os: "linux", tags: [], online: true, address: "100.64.0.77" });
  const view = buildView(f);
  const kvm = hostRows(f).find((r) => r.name === "mios-nanokvm-pro")!;
  assert.equal(kvm.portal, "https://mios-nanokvm-pro.tail1234.ts.net:8443/");
  const here = { protocol: "https:", hostname: "portal.tail1234.ts.net" };
  const src = deviceFrameHref(kvm.portal, here, "tail1234.ts.net");
  assert.equal(src, kvm.portal, "the page itself, no Portal route appended");
  assert.equal(renderPeer(view, at("desktops", "mios-nanokvm-pro"), src), "", "framed: no card over it");
  assert.equal(deviceFrameHref(kvm.portal, { protocol: "http:", hostname: "portal.tail1234.ts.net" }, "tail1234.ts.net"), "");
  assert.equal(deviceFrameHref(kvm.portal, { protocol: "https:", hostname: "localhost" }, "tail1234.ts.net"), "");
  assert.equal(deviceFrameHref("https://evil.example/", here, "tail1234.ts.net"), "");
  assert.equal(deviceFrameHref("javascript:alert(1)", here, "tail1234.ts.net"), "");
  assert.match(renderPeer(view, at("desktops", "mios-nanokvm-pro"), ""), /data-desktop-slot="mios-nanokvm-pro"/);
  // no viewer port: no page to frame
  f.ssot.nanokvm = { title: "MiOS AI Mode", port: 5000, devices: ["mios-nanokvm-pro"] };
  assert.equal(hostRows(f).find((r) => r.name === "mios-nanokvm-pro")!.portal, "");
  assert.equal(deviceFrameHref("https://100.64.0.77/", here, "tail1234.ts.net"), "", "a bare tailnet IP is refused: the KVM CSP allows only *.<tailnet>");
});

test("NanoKVM video modes: native H.264/direct, MJPEG and WebRTC, and capture-safe HDMI", () => {
  assert.equal(nanokvmVideoMode("H264"), "h264");
  assert.equal(nanokvmVideoMode("direct"), "direct");
  assert.equal(nanokvmVideoMode("mjpeg"), "mjpeg");
  assert.equal(nanokvmVideoMode("webrtc"), "webrtc");
  assert.equal(nanokvmVideoMode("vp9"), "direct", "an unknown mode falls back to native H.264");
  assert.equal(nanokvmStreamPath("direct"), "/api/stream/h264/direct");
  assert.equal(nanokvmStreamPath("h264"), "/api/stream/h264/direct");
  assert.equal(nanokvmStreamPath("mjpeg"), "/api/stream/mjpeg");
  assert.equal(nanokvmStreamPath("webrtc"), "/api/stream/h264/webrtc");
  const capture = ["1920x1080@60", "2560x1440@60"];
  assert.equal(nanokvmCaptureMode("1920x1080@60.00Hz", capture), true);
  assert.equal(nanokvmCaptureMode("2560x1440@59.95", capture), true);
  assert.equal(nanokvmCaptureMode("2560x1440@143.99", capture), false, "1440p144 is not a capture lock");
  assert.equal(nanokvmCaptureMode("3840x2160@60", capture), false);
  assert.match(DEVICE_FRAME_ALLOW, /autoplay/);
  const hdmi = (VENDOR.nanokvm as Record<string, any>).hdmi;
  assert.deepEqual(hdmi.capture_modes, capture);
  assert.deepEqual(hdmi.video_modes, ["direct", "h264", "mjpeg", "webrtc"]);
  assert.equal(Number(hdmi.passthrough_vrr.raw ?? hdmi.passthrough_vrr), 0);
  assert.equal(hdmi.preferred, "1920x1080@60");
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

// ---------------------------------------------------------------- layout

test("phone width: at or below [portal.home].phone_max_px the sidebar is an off-canvas drawer over one column", () => {
  const css = homeCss(760, undefined, STYLE);
  const m = /@media \(max-width:760px\)\{([\s\S]*)\}\s*$/.exec(css);
  assert.ok(m, "one phone media block at the SSOT breakpoint");
  const phone = m![1];
  assert.match(phone, /\.mh-shell\{grid-template-columns:minmax\(0,1fr\);grid-template-areas:"top" "main"\}/);
  assert.match(phone, /\.mh-side\{position:fixed;[^}]*transform:translateX\(-100%\)/);
  assert.match(phone, /\.mh-shell\[data-nav-open="true"\] \.mh-side\{transform:none/);
  assert.match(phone, /\.mh-burger\{display:inline-flex\}/);
  assert.match(applicationGlyph("menu"), /^<svg /, "the menu icon needs no special font");
  assert.ok(css.includes(".mh-burger svg{") && css.includes(".mh-caret{flex:none"), "menu icons need no special font");
  assert.ok(phone.includes(':is(.mh-top,.mh-main){filter:blur(var(--mh-inset))}'), "no legible text through the open drawer");
  assert.match(phone, /min-height:var\(--mh-touch\)/, "touch targets are the SSOT touch size");
  assert.match(css, /--mh-touch:44px;/, "... which is at least 44px");
  assert.match(phone, /\.mh-grid\{grid-template-columns:minmax\(0,1fr\)\}/);
  assert.ok(!/\.mh-hostswitch\{[^}]*display:none/.test(phone), "the phone top bar still names the machine");
  assert.match(phone, /\.mh-home\{padding-top:var\(--mh-home-top-short\)/, "the search input is at the top of the screen");
  assert.match(css, /\.mh-main\{grid-area:main;min-width:0/, "the page column can shrink below its content");
  for (const rule of ["mh-home", "mh-ask"]) assert.match(css, new RegExp("\\." + rule + "\\{[^}]*grid-template-columns:minmax\\(0,1fr\\)"), "the search row never runs past a narrow screen");
  assert.match(homeCss(Number.NaN, undefined, STYLE), /@media \(max-width:760px\)/, "a bad breakpoint falls back");
  assert.match(homeCss(414, undefined, STYLE), /@media \(max-width:414px\)/);
  assert.match(homeCss(760, { radius: 12, inset: 4, fill: 30, outline: 10 }), /--mh-rad:12px;--mh-inset:4px/, "the glass tokens reach the page");
  assert.match(homeCss(760, { radius: 1e9, inset: -1, fill: Number.NaN, outline: 200 }), /--mh-rad:20px;--mh-inset:6px/, "a bad token cannot break a rule");
  assert.match(css, /:root\[data-theme=light\]\{color-scheme:light;--c-page:var\(--fg\);--c-text:var\(--bg\)/, "light mode swaps the same two tokens");
});


test("native launcher glass keeps html and body transparent, including reduced motion", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(css, /:root\[data-mios-native-backdrop="true"\],:root\[data-mios-native-backdrop="true"\] body\{background:transparent;background-image:none\}/);
  assert.match(css, /@media \(prefers-reduced-motion:reduce\)\{\s*:root\[data-mios-native-backdrop="true"\],:root\[data-mios-native-backdrop="true"\] body\{background:transparent;background-image:none\}/);
  assert.doesNotMatch(css, /prefers-reduced-motion:reduce\)\{\s*:root\[data-mios-native-backdrop="true"\] body\{background:var\(--mh-backdrop\)\}/);
  assert.match(css, /prefers-reduced-transparency:reduce/);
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

// ---------------------------------------------------------------- Overview of every machine (mesh.ts)

const LIMITS = { warn: 90, bad: 95 };

/** A machine that answered twice: 10 s apart, cpu_ticks busy 40 of 100. */
function answered(stats: MeshStats, state: "ok" | "self" = "ok"): HostLive {
  const a = nextLive(undefined, state, { ...stats, ts: 100, cpu_ticks: [1000, 10000] }, 100);
  return nextLive(a, state, { ...stats, ts: 110, cpu_ticks: [1040, 10100] }, 110);
}

test("positive: the mesh's figures add the machines that answer; streams and a NanoKVM viewer are desktops", () => {
  const f = facts();
  f.ssot.nanokvm = { title: "MiOS AI Mode", port: 5000, viewer_port: 8443, devices: ["kvm"] };
  f.probes.tailnet!.peers.push({ name: "kvm", dns_name: "kvm.tail1234.ts.net.", os: "linux", tags: [], online: true, address: "100.64.0.77" });
  const view = buildView(f, undefined, undefined, STYLE);
  const live: Record<string, HostLive> = {
    "mios-1": answered({ cpu: 16, mem_used_pct: 50, mem_total_gb: 64, disk_pct: 93, failed: 2, containers: [5, 7] }, "self"),
    b550: answered({ cpu: 8, mem_used_pct: 25, mem_total_gb: 32, disk_pct: 40, failed: 0, containers: [3, 3] }),
    "MiOS-DEV": nextLive(undefined, "signin", null, 110),
  };
  const t = aggregate(view.hosts, live, { b550: "/portal/desktop?c=YQ" }, LIMITS);
  assert.deepEqual([t.online, t.total, t.reporting, t.cpus, t.cpuAvg, t.cpuPeak], [5, 6, 2, 24, 40, 40]);
  assert.deepEqual([t.memUsedGb, t.memTotalGb, t.disksWarn, t.failed, t.running, t.containers, t.desktops], [40, 96, 1, 2, 8, 10, 2]);
  const html = renderMeshOverview(view, live, { b550: "/portal/desktop?c=YQ" }, [], LIMITS);
  assert.match(html, /<details[^>]+data-destination="b550"[^>]*><summary>/);
  assert.doesNotMatch(html, /<iframe|data-src=|href="[^"]*\/portal\/desktop\?c=/, "a destination card never attaches a launch URL as a preview");
  assert.match(html, /Machines on<\/b><span class="mh-fig">5<small> of 6/);
  assert.match(html, /<meter class="ok" min="0" max="100" value="40" low="90" high="95" optimum="0" aria-label="CPU use">/);
  assert.match(html, /data-destination="MiOS-DEV" data-live-state="signin"[^]*?Metrics unavailable for this sign-in/);
  assert.match(html, /data-host="mios-ps5" data-destination="mios-ps5" data-live-state="off"/);
  assert.match(html, /data-host="kvm" data-destination="kvm" data-live-state="none"[^]*?href="https:\/\/kvm\.tail1234\.ts\.net:8443\/"[^>]*>Viewer</);
  assert.match(renderMeshStrip(view, live, {}, [], LIMITS), /mh-band compact[^]*href="#\/overview">All machines</);
});

test("negative: a machine that is off, or answers no more, is left out of the figures", () => {
  const view = buildView(facts(), undefined, undefined, STYLE);
  const big = answered({ cpu: 128, mem_used_pct: 99, mem_total_gb: 1024, disk_pct: 99, failed: 9, containers: [9, 9] });
  const base = aggregate(view.hosts, {}, {}, LIMITS);
  // mios-ps5 is off: its last answer counts for nothing.
  assert.deepEqual(aggregate(view.hosts, { "mios-ps5": big }, {}, LIMITS), base);
  // b550 answered once, then its Portal stopped answering.
  const gone = nextLive(big, "error", null, 200);
  assert.deepEqual(aggregate(view.hosts, { b550: gone }, {}, LIMITS), base);
  assert.equal(gone.samples.length, 1, "the samples stay for when it answers again");
  assert.notDeepEqual(aggregate(view.hosts, { b550: big }, {}, LIMITS), base, "the same answer from a machine that is on counts");
  assert.equal(base.cpuAvg, null);
  assert.match(renderMachineCard(view.hosts.find((h) => h.name === "b550")!, gone, "", LIMITS), /<b>No figures\.<\/b> Its Portal does not answer/);
});

test("the usage thresholds are the SSOT's: [theme.portal_style].warn_at_pct and bad_at_pct", () => {
  const lim = limitsOf(STYLE);
  assert.deepEqual(lim, { warn: STYLE!.warn_at_pct, bad: STYLE!.bad_at_pct });
  const host = buildView(facts(), undefined, undefined, STYLE).hosts.find((h) => h.name === "b550")!;
  const card = (l: typeof lim) => renderMachineCard(host, answered({ cpu: 4, mem_used_pct: 92, mem_total_gb: 8, disk_pct: 10 }), "", l);
  assert.match(card({ warn: 90, bad: 95 }), /<meter class="warn"[^>]*aria-label="Memory">/);
  assert.match(card({ warn: 80, bad: 91 }), /<meter class="bad"[^>]*aria-label="Memory">/);
  assert.match(card({ warn: Infinity, bad: Infinity }), /<meter class="ok"[^>]*aria-label="Memory">/, "without the tokens nothing warns");
  assert.match(renderOverview(buildView(facts(), undefined, undefined, { ...STYLE, warn_at_pct: 90 })), /\/var\/lib\/models is 93% full/);
  assert.doesNotMatch(renderOverview(buildView(facts(), undefined, undefined, { ...STYLE, warn_at_pct: 94 })), /is 93% full/, "a raised threshold drops the notice");
});

test("positive: a stream to watch is a /portal/desktop?c= browser target without a warning, framed view-only", () => {
  const base = desktops("blade");
  const ok = { entry: "gnome", label: "GNOME", transport: "guacamole-browser", host: "b550", browser: "/portal/desktop?c=Z25vbWU" };
  assert.equal(streamOf({ ...base, targets: [...base.targets, ok] }), "/portal/desktop?c=Z25vbWU");
  assert.equal(embedHref("/portal/desktop?c=Z25vbWU"), "/portal/desktop?c=Z25vbWU&embed=1");
  const view = buildView(facts());
  const html = renderLiveDesktops(view.hosts, { b550: "/portal/desktop?c=Z25vbWU" }, true, 360, [220, 960], false);
  assert.match(html, /<iframe data-src="\/portal\/desktop\?c=Z25vbWU&amp;embed=1" title="Desktop of b550, view only" loading="lazy"/);
  assert.ok(!/<iframe[^>]* src=/.test(html), "a frame connects only when app.ts sees it on screen");
  assert.match(html, /data-act="live-toggle" checked/);
  assert.match(html, /type="range" data-act="live-size" min="220" max="960" value="360"/);
  assert.doesNotMatch(renderLiveDesktops(view.hosts, { b550: "/portal/desktop?c=Z25vbWU" }, false, 360, [220, 960], false), /<iframe/, "switched off: no stream at all");
});

test("negative: an option with a warning is never embedded, nor a Guacamole page of its own or another site", () => {
  const base = desktops("blade");
  const warned = { entry: "console", label: "Console", transport: "guacamole-browser", host: "x570", browser: "/portal/desktop?c=Y29uc29sZQ", warning: "This disconnects the signed-in user." };
  assert.equal(streamOf({ ...base, targets: [warned] }), "");
  assert.equal(streamOf({ ...base, targets: [warned, { ...warned, warning: null, browser: "/portal/desktop?c=b2s" }] }), "/portal/desktop?c=b2s", "the calm one after it is taken");
  assert.equal(streamOf(base), "", "the blade's own Guacamole address is not framed");
  assert.equal(streamOf({ ...base, targets: [{ ...warned, warning: null, browser: "https://evil.example/portal/desktop?c=x" }] }), "");
  assert.equal(streamOf({ ...base, targets: [{ ...warned, warning: null, browser: "/portal/desktop?c=x\"><script>" }] }), "");
  assert.equal(embedHref("javascript:alert(1)"), "");
  const view = buildView(facts());
  assert.match(renderLiveDesktops(view.hosts, { x570: streamOf({ ...base, targets: [warned] }) }, true, 360, [220, 960], false), /No machine offers a desktop to watch/);
});

test("a machine's stats come from its own Portal over https; a foreign answer is checked and escaped", () => {
  const view = buildView(facts());
  const b550 = view.hosts.find((h) => h.name === "b550")!;
  assert.equal(statsUrl(b550, "https:"), "https://b550.tail1234.ts.net/portal/home/stats");
  assert.equal(statsUrl(view.self, "https:"), "", "this machine uses its own facts");
  assert.equal(statsUrl(view.hosts.find((h) => h.name === "MiOS-DEV")!, "https:"), "", "its Portal does not answer");
  assert.equal(statsUrl({ ...b550, portal: "http://b550.tail1234.ts.net:8700/" }, "https:"), "", "an https page cannot ask an http one");
  assert.equal(statsUrl({ ...b550, portal: "http://b550.tail1234.ts.net:8700/" }, "http:"), "http://b550.tail1234.ts.net:8700/portal/home/stats");
  assert.equal(parseStats({ object: "something.else", cpu: 4 }), null);
  const got = parseStats({ object: STATS_OBJECT, ts: 5, cpu: 4, os: "<img src=x onerror=alert(1)>", mem_used_pct: 400, load: ["0.5", "<b>", "1.25"],
    containers: [1, -2], cpu_ticks: [1, 2], disk_pct: 50 })!;
  assert.deepEqual([got.cpu, got.mem_used_pct, got.load, got.containers, got.cpu_ticks, got.disk_pct], [4, undefined, ["0.5", "1.25"], null, [1, 2], 50]);
  const card = renderMachineCard(b550, nextLive(undefined, "ok", got, 5), "", LIMITS);
  assert.ok(card.includes("&lt;img src=x") && !card.includes("<img"), "the other machine's text is escaped");
  assert.deepEqual([answerState(401, null), answerState(200, got), answerState(200, null), answerState(500, got), answerState(0, null)],
    ["signin", "ok", "error", "error", "error"], "only a 401 asks to sign in; a foreign or broken answer is no figures");
  const me = selfStats(buildView(facts()));
  assert.equal(typeof me.failed, "number");
});

test("the Overview's sheet is all SSOT tokens: no literal sizes, no property the tokens do not define", () => {
  const src = readFileSync(join(ROOT, "usr/lib/mios/ts/portal/mesh.ts"), "utf8").split("export function meshCss")[1];
  const allowed = new Set(["0px", "1px", "50%", "100%"]);
  const lits = (x: string) => [...x.matchAll(/-?(?<![\w.#-])\d*\.?\d+(?:px|%|rem|em|vh|vw|dvh|lvh|svh|ch|pt)(?![\w-])/g)].map((m) => m[0]).filter((v) => !allowed.has(v));
  assert.deepEqual(lits(src), []);
  assert.deepEqual(lits(src + ".x{width:30vw}"), ["30vw"], "negative: a literal brought back is found");
  const undef = (css: string) => {
    const defined = new Set([...css.matchAll(/(--mh-[a-z0-9-]+)\s*:/g)].map((m) => m[1]));
    return [...new Set([...css.matchAll(/var\((--mh-[a-z0-9-]+)/g)].map((m) => m[1]))].filter((v) => !defined.has(v));
  };
  assert.deepEqual(undef(glassCss(undefined, STYLE) + meshCss(STYLE)), []);
  const less = { ...STYLE };
  delete less.desk_tile_px;
  delete less.desk_aspect;
  assert.deepEqual(undef(glassCss(undefined, less) + meshCss(less)).sort(), ["--mh-desk-aspect", "--mh-desk-tile"], "negative: a missing token is seen");
  assert.match(glassCss(undefined, { ...STYLE, desk_tile_px: 480 }), /--mh-desk-tile:480px/);
  assert.match(meshCss(STYLE), new RegExp("@container card \\(max-width:" + STYLE!.narrow_at_px + "px\\)\\{\\.mh-figs"));
  assert.doesNotMatch(meshCss({ ...STYLE, narrow_at_px: "x" }), /@container card/);
  assert.match(meshCss(STYLE), /\.mh-desk-view iframe\{[^}]*pointer-events:none/, "a live desktop takes no input");
});

test("both sides at the edges: this machine is never asked, thresholds without tokens, a disk at the line, the history cap", () => {
  const view = buildView(facts(), undefined, undefined, STYLE);
  const b550 = view.hosts.find((h) => h.name === "b550")!;
  // This machine reads its own facts, even when it has an https Portal address like the others.
  assert.equal(statsUrl({ ...view.self, portal: "https://mios-1.tail1234.ts.net/" }, "https:"), "");
  assert.equal(statsUrl({ ...view.self, self: false, portal: "https://mios-1.tail1234.ts.net/" }, "https:"), "https://mios-1.tail1234.ts.net/portal/home/stats", "the same row as another machine is asked");
  // Without (or with out-of-range) [theme.portal_style] thresholds nothing warns.
  assert.deepEqual(limitsOf(undefined), { warn: Infinity, bad: Infinity });
  assert.deepEqual(limitsOf({ ...STYLE, warn_at_pct: 150, bad_at_pct: -1 }), { warn: Infinity, bad: Infinity });
  assert.deepEqual(limitsOf({ ...STYLE, warn_at_pct: 70, bad_at_pct: 80 }), { warn: 70, bad: 80 });
  // A disk exactly at warn_at_pct is a full disk; one point under is not.
  const at = (pct: number) => aggregate(view.hosts, { b550: answered({ cpu: 4, disk_pct: pct }) }, {}, LIMITS).disksWarn;
  assert.deepEqual([at(LIMITS.warn), at(LIMITS.warn - 1)], [1, 0]);
  // A NanoKVM is a desktop only with a viewer address.
  const kvm = { ...b550, name: "kvm", kind: "device" as const };
  assert.equal(aggregate([{ ...kvm, portal: "https://kvm.tail1234.ts.net:8443/" }], {}, {}, LIMITS).desktops, 1);
  assert.equal(aggregate([{ ...kvm, portal: "" }], {}, {}, LIMITS).desktops, 0);
  // A machine that is up but asks for a sign-in warns; one that answers is ok.
  assert.match(renderMachineCard(b550, nextLive(undefined, "signin", null, 1), "", LIMITS), /<summary><span class="mh-dot warn"/);
  assert.match(renderMachineCard(b550, answered({ cpu: 4, failed: 0 }), "", LIMITS), /<summary><span class="mh-dot ok"/);
  // The history of one machine is bounded by [portal.home].mesh_limits[1], not a literal.
  const keep = Number((VENDOR.portal as { home: { mesh_limits: { raw: string }[] } }).home.mesh_limits[1].raw);
  const run = (n: number | undefined) => {
    let l: HostLive | undefined;
    for (let i = 0; i < 300; i++) l = nextLive(l, "ok", { cpu: 4, ts: i * 10, cpu_ticks: [i * 10, i * 100] }, i * 10, n);
    return l!.samples.length;
  };
  assert.ok(keep >= 2 && keep < 299, "the vendor keeps a bounded history: " + keep);
  assert.equal(run(keep), keep);
  assert.equal(run(7), 7, "a changed SSOT value is what is kept");
  for (const bad of [undefined, 1, 0, -5, 2.5, NaN]) assert.equal(run(bad), 2, "a missing or bad value keeps the two a line needs: " + bad);
  assert.equal(keepOf(keep), keep);
  // This machine's Usage card follows bad_at_pct, not a literal.
  const f = facts();
  f.probes.host.mem_used_pct = 92;
  const usage = (style: typeof STYLE) => renderOverview(buildView(f, undefined, undefined, style));
  assert.match(usage({ ...STYLE, warn_at_pct: 80, bad_at_pct: 91 }), /<div class="mh-meter bad"><b>Memory/);
  assert.match(usage({ ...STYLE, warn_at_pct: 90, bad_at_pct: 95 }), /<div class="mh-meter warn"><b>Memory/);
  assert.match(usage({ ...STYLE, warn_at_pct: 93, bad_at_pct: 99 }), /<div class="mh-meter"><b>Memory/);
});

// ---------------------------------------------------------------- wave 2: phone option heads, ultrawide grids, figures

/** The mesh's figures for these totals, with no history. */
function renderBandOf(t: Parameters<typeof renderBand>[0]): string {
  return renderBand(t, [], LIMITS);
}

/** The body of one rule of a sheet: rule(css, ".a{") -> "x:y;z:w". */
function rule(css: string, head: string): string {
  const at = css.indexOf(head);
  assert.ok(at >= 0, "no rule " + head);
  return css.slice(at + head.length, css.indexOf("}", at));
}

test("positive: a desktop option's head wraps, so its default badge moves to the next line whole on a phone", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(rule(css, ".mh-option-head{"), /display:flex;flex-wrap:wrap/);
  assert.match(rule(css, ".mh-option-head .mh-badge{"), /flex:none;max-width:none/);
  assert.match(rule(css, ".mh-option-head b{"), /min-width:0;overflow-wrap:anywhere/);
  const html = renderDesktopOptions([{ id: "a", label: "guacamole-browser-remote-desktop", group: "GNOME", transport: "x", note: "", warning: "", isDefault: true, actions: [], addresses: [] }] as unknown as Parameters<typeof renderDesktopOptions>[0], "ok", "");
  assert.match(html, /<div class="mh-option-head"><span class="mh-dot ok"[^>]*><\/span><b>guacamole-browser-remote-desktop<\/b><span class="mh-badge ok">default<\/span><\/div>/);
});

test("negative: other badges still clip their text, and the option head is not a single nowrap line", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(rule(css, ".mh-badge{"), /max-width:100%;overflow:hidden;text-overflow:ellipsis/);
  assert.doesNotMatch(rule(css, ".mh-option-head{"), /nowrap/);
});

test("positive: the Overview's grids fit their columns to the cards they hold (auto-fit, SSOT minimums)", () => {
  const css = meshCss(STYLE);
  assert.match(rule(css, ".mh-machines{"), /grid-template-columns:repeat\(auto-fit,minmax\(min\(100%,var\(--mh-card-min\)\),1fr\)\)/);
  assert.match(rule(css, ".mh-desks{"), /grid-template-columns:repeat\(auto-fit,minmax\(min\(100%,var\(--mh-desk-tile\)\),1fr\)\)/);
  assert.match(rule(css, ".mh-band{"), /grid-template-columns:repeat\(auto-fit,minmax\(min\(100%,var\(--mh-stat-min\)\),1fr\)\)/);
});

test("negative: no Overview grid leaves empty columns (auto-fill) or a literal minimum", () => {
  const css = meshCss(STYLE);
  assert.doesNotMatch(css, /auto-fill/);
  assert.doesNotMatch(css, /minmax\(min\(100%,\d/);
});

test("positive: a size and its unit stay together (no-break space) and the figure wraps only between words", () => {
  assert.equal(gb(93.9), "93.9 GB");
  const t = { online: 2, total: 2, reporting: 2, cpus: 8, cpuAvg: 10, cpuPeak: 12, peakHost: "b550", memUsedGb: 45.4, memTotalGb: 93.9, disksWarn: 0, failed: 0, running: 1, containers: 1, desktops: 0 };
  const html = renderBandOf(t);
  assert.match(html, /<span class="mh-fig">45\.4 GB<small> of 93\.9 GB<\/small><\/span>/);
  assert.match(rule(meshCss(STYLE), ".mh-fig{"), /font-variant-numeric:tabular-nums;overflow-wrap:break-word/);
});

test("negative: no plain space splits a memory figure from its unit, and figures never break inside a word", () => {
  const html = renderBandOf({ online: 1, total: 1, reporting: 1, cpus: 4, cpuAvg: 5, cpuPeak: 5, peakHost: "a", memUsedGb: 45.4, memTotalGb: 93.9, disksWarn: 0, failed: 0, running: 0, containers: 0, desktops: 0 });
  assert.doesNotMatch(html, /\d GB/);
  assert.doesNotMatch(rule(meshCss(STYLE), ".mh-fig{"), /anywhere/);
});

test("positive: this machine's Usage card keeps its memory size and unit together", () => {
  const f = facts();
  f.probes.host.mem_used_pct = 40;
  f.probes.host.mem_total_gb = 93.9;
  assert.match(renderOverview(buildView(f)), /40% of 93\.9 GB/);
});

test("negative: no plain space splits the Usage card's memory size from its unit", () => {
  const f = facts();
  f.probes.host.mem_used_pct = 40;
  f.probes.host.mem_total_gb = 93.9;
  assert.doesNotMatch(renderOverview(buildView(f)), /93\.9 GB/);
});

test("positive: every history the page keeps is cut by keepOf([portal.home].mesh_limits[1]))", () => {
  const app = readFileSync(join(ROOT, "usr/lib/mios/ts/portal/app.ts"), "utf8");
  const cuts = app.match(/\.slice\(-[^)]*\)?\)/g) || [];
  assert.ok(cuts.length >= 2, "the page's own and the mesh's history: " + cuts);
  for (const c of cuts) assert.match(c, /^\.slice\(-(keep|keepOf\(s\.facts\.ssot\.home\.history_samples\))\)$/, c);
  const calls = app.match(/nextLive\([^;]*\);/g) || [];
  assert.equal(calls.filter((c) => !/, null, now\);$/.test(c)).length, 2, "an answer and this machine's own figures");
  for (const call of calls) {
    if (!/, null, now\);$/.test(call)) assert.match(call, /, (keep|keepOf\([^)]*\))\);$/, "an answer keeps the SSOT's history: " + call);
  }
});

test("negative: no literal sample cap is left in the page or the Overview", () => {
  for (const f of ["app.ts", "mesh.ts"]) {
    const src = readFileSync(join(ROOT, "usr/lib/mios/ts/portal", f), "utf8");
    assert.doesNotMatch(src, /\.slice\(-\d/, f);
    assert.doesNotMatch(src, /SAMPLES_MAX/, f);
  }
});

test("the authenticated home checks for a fresh worker when it returns to foreground", () => {
  const app = readFileSync(join(ROOT, "usr/lib/mios/ts/portal/app.ts"), "utf8");
  const focus = app.match(/document\.addEventListener\("visibilitychange",\s*\(\)\s*=>\s*\{([\s\S]*?)\n  \}\);/);
  assert.ok(focus, "the home has a visibility handler");
  assert.match(focus![1], /if\s*\(!document\.hidden\)/,
    "updates are checked only when the tab returns to foreground");
  assert.match(focus![1], /void tick\(s\)/,
    "returning to the tab refreshes live data");
  assert.match(focus![1], /getRegistration\("\/"\)\.then\(\(r\)\s*=>\s*r\?\.update\(\)\)/,
    "returning to the tab asks the current registration to check for a new worker");
  assert.match(app, /serviceWorker\.register\("\/sw\.js",\s*\{\s*updateViaCache:\s*"none"\s*\}\)/,
    "the existing same-origin worker registration is preserved");
  assert.doesNotMatch(app, /serviceWorker\.addEventListener\(\s*["']controllerchange["']/,
    "worker activation does not force a page reload that could disturb the signed-in session");
  assert.match(app, /fetch\(url,\s*\{\s*credentials:\s*"same-origin",\s*cache:\s*"no-store"\s*\}\)/,
    "authenticated Portal API reads retain same-origin credentials and no-store caching");
});

// ---------------------------------------------------------------- stale vendor mios.toml (build-time style snapshot)

/** The MIOS_VENDOR_STYLE line of a bundle, parsed. */
function snapshotOf(bundle: string): Record<string, unknown> {
  const line = bundle.split("\n").find((l) => l.startsWith("const MIOS_VENDOR_STYLE = "));
  assert.ok(line, "home.js declares MIOS_VENDOR_STYLE");
  return JSON.parse(line!.slice("const MIOS_VENDOR_STYLE = ".length, -1));
}

test("home.js carries the vendor [theme.portal_style] of mios.toml as its fallback, never a hand-kept copy", () => {
  const home = readFileSync(join(ROOT, "usr/share/mios/portal/home.js"), "utf8");
  assert.deepEqual(snapshotOf(home), STYLE, "the snapshot is the SSOT table");
  assert.ok(Object.keys(STYLE!).length > 20);
  // Negative: a snapshot that drifted from mios.toml is not the build, so the bundle check fails.
  const drifted = home.replace(/"gap_px":\d+/, '"gap_px":999');
  assert.notEqual(drifted, home);
  assert.notEqual(drifted, buildBundle(ROOT), "a drifted snapshot is caught by the bundle check");
  assert.notDeepEqual(snapshotOf(drifted), STYLE);
  assert.throws(() => vendorStyle("[theme]\nmode = \"dark\"\n"), /no \[theme.portal_style\]/, "a build without the table refuses");
  assert.ok(vendorStylePrelude(ROOT).endsWith(";\n"));
  assert.ok(!buildBundle(ROOT, ["facts.ts", "qr.ts", "links.ts", "styles.ts"], "").includes("MIOS_VENDOR_STYLE ="), "only home.js gets it");
});

test("withVendorStyle: a stale boot style (empty or partial) is filled key by key; a valid boot value wins", () => {
  const vendor = STYLE!;
  const vars = styleVars(vendor);
  assert.equal(styleVars(withVendorStyle({}, vendor)), vars, "an empty table: every --mh-* var with the vendor value");
  assert.equal(styleVars(withVendorStyle(undefined, vendor)), vars);
  const partial = Object.fromEntries(Object.entries(vendor).slice(0, 5));
  assert.deepEqual(Object.keys(withVendorStyle(partial, vendor)), Object.keys(vendor), "missing keys filled");
  // An overlay value the page takes still wins; one it cannot take falls back.
  const won = withVendorStyle({ gap_px: 7 }, vendor);
  assert.equal(won.gap_px, 7);
  assert.equal(withVendorStyle({ gap_px: -1 }, vendor).gap_px, vendor.gap_px);
  assert.equal(withVendorStyle({ gap_px: "x;}" }, vendor).gap_px, vendor.gap_px);
  assert.ok(homeCss(760, undefined, withVendorStyle({}, vendor)).includes("--mh-gap:"), "the sheet has the tokens");
  // Without a build snapshot (a module loaded on its own) nothing is invented.
  assert.deepEqual(withVendorStyle({ gap_px: 7 }), { gap_px: 7 });
});

test("the bundle's own withVendorStyle reads MIOS_VENDOR_STYLE", () => {
  const home = readFileSync(join(ROOT, "usr/share/mios/portal/home.js"), "utf8");
  const probe = home.replace(/\}\)\(\);\n$/, "return withVendorStyle({});\n})();\n").replace("(function () {", "return (function () {");
  assert.deepEqual(new Function(probe)(), STYLE, "an empty boot style gets the whole vendor table");
});

test("staleStyleNotice: names the file and the missing keys; nothing when the table is whole", () => {
  assert.deepEqual(staleStyleNotice(undefined), []);
  assert.deepEqual(staleStyleNotice({ file: "/usr/share/mios/mios.toml", missing: [] }), []);
  const [n] = staleStyleNotice({ file: "/usr/share/mios/mios.toml", missing: ["gap_px", "font", "a", "b", "c", "d"] });
  assert.equal(n.tone, "warn");
  assert.equal(n.page, "overview");
  assert.match(n.text, /^\/usr\/share\/mios\/mios\.toml is older than this Portal: \[theme\.portal_style\] lacks gap_px, font, a, b and 2 more\./);
  const view = stubView({ title: "MiOS", user: "u", host: "h", nav: [], phone_max_px: 760, refresh_s: 5, style_stale: { file: "/f", missing: ["gap_px"] } });
  assert.ok(view.notices.some((x) => x.text.startsWith("/f is older")), "the boot view shows it");
  const built = buildView(facts(), null, undefined, STYLE, { file: "/f", missing: ["gap_px"] });
  assert.ok(built.notices.some((x) => x.text.includes("gap_px")), "and the Overview after facts");
  assert.ok(renderOverview(built).includes("/f is older than this Portal"));
  assert.ok(!buildView(facts(), null, undefined, STYLE).notices.some((x) => x.text.includes("older than this Portal")));
});

test("the Overview loads status.js and shows its status grid in the Portal's own classes, once it has an answer", async () => {
  const status = { object: "mios.portal.status", ts: Date.now() / 1000, refresh_s: 30, stale_after_s: 90, node: "mios-1",
    nodes: [{ name: "mios-1", local: true, state: "ok" }, { name: "b550", state: "failed" }] };
  let answer = (): void => undefined;
  const asked = new Promise<void>((go) => { answer = go; });
  const before = Object.fromEntries(["document", "window", "fetch", "MutationObserver", "getComputedStyle", "matchMedia"].map((k) => [k, Object.getOwnPropertyDescriptor(globalThis, k)]));
  const { box } = openPage({ hash: "#/overview", pathname: "/portal", protocol: "https:", hostname: "mios-1", origin: "https://mios-1" });
  try {
    const boot = { title: "MiOS", user: "mios", host: "mios-1", nav: facts().ssot.home.nav, phone_max_px: 760, refresh_s: 15, mode: "dark" };
    const page = document as unknown as Record<string, unknown> & { body: El };
    const root = new El("div"), facts_ = new El("script");
    root.id = "mh-root";
    facts_.id = "mh-boot";
    facts_.textContent = JSON.stringify(boot);
    box.appendChild(root);
    box.appendChild(facts_);
    const media = () => ({ matches: false, addEventListener: () => undefined });
    // Hidden: no poll of either page starts, so nothing outlives the test.
    Object.assign(page, { hidden: true, referrer: "", readyState: "complete", addEventListener: () => undefined, querySelector: (s: string) => page.body.querySelector(s), querySelectorAll: (s: string) => page.body.querySelectorAll(s) });
    Object.assign(window, { matchMedia: media, clearTimeout: () => undefined, localStorage: { getItem: () => "", setItem: () => undefined }, history: { replaceState: () => undefined } });
    (window as unknown as Record<string, unknown>).parent = window;
    Object.assign(globalThis, {
      matchMedia: media, getComputedStyle: () => ({ getPropertyValue: () => "" }), MutationObserver: class { observe(): void { /* nothing changes */ } },
      fetch: async (url: string) => { if (url !== "/portal/status") return { ok: false, status: 404 }; await asked; return { ok: true, status: 200, json: async () => status }; },
    });
    bootPortalHome();
    const script = page.body.querySelectorAll("script").find((x) => (x as unknown as { src?: string }).src) as El & { src: string; onload: () => void };
    assert.equal(script.src, "/portal/status.js");
    const section = page.body.querySelector('[data-keep="status"]') as El & { hidden?: boolean };
    const grid = page.body.querySelector("[data-status-grid]") as El;
    assert.ok(section.hasAttribute("hidden"));
    script.onload();
    assert.equal(grid.nodes.length, 0, "a script that did not define its renderer mounts nothing");
    new Function(readFileSync(join(ROOT, "usr/share/mios/portal/status.js"), "utf8"))();
    script.onload();
    await new Promise((go) => setTimeout(go, 5));
    assert.notEqual(section.hidden, false, "nothing to show before the first answer");
    answer();
    await new Promise((go) => setTimeout(go, 5));
    assert.equal(section.hidden, false);
    const cards = grid.querySelectorAll(".mh-card");
    assert.deepEqual(cards.slice(0, 2).map((c) => [c.querySelector(".mh-status-row")?.querySelector(".mh-t")?.textContent, c.matches(".down")]), [["mios-1 (this node)", false], ["b550", true]]);
    assert.ok(cards[0].querySelector(".mh-dot") && cards[0].querySelector(".mh-kv")?.textContent === "Stateok");
    assert.match((page.body.querySelector("[data-status-note]") as El).textContent, /^mios-1 · /);
  } finally {
    for (const [k, d] of Object.entries(before)) if (d) Object.defineProperty(globalThis, k, d); else delete (globalThis as Record<string, unknown>)[k];
  }
});
