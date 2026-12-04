// AI-hint: Unit suite for the MiOS Portal home (usr/lib/mios/ts/portal): renders every section from fixture SSOT/catalogue facts, resolves app links (serve route, public host, host:port, localhost, named service, Portal proxy) and desktop launch targets (stream first, warned options last, .rdp files, browser streams, unsafe schemes dropped), checks the phone-width layout contract and that the stylesheet carries no colour literals, and that the committed bundle matches its sources.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/bundle.ts, /tests/fixtures/portal-home/facts.json, /tests/fixtures/portal-home/desktops.json, /tests/test-portal-home.sh
// AI-functions: facts, desktops

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import type { DesktopFacts, Facts } from "../../usr/lib/mios/ts/portal/facts.ts";
import { appLinks, joinPath, parseUrlTemplate, portalRoot, serveHref, sshHref, webTerminal } from "../../usr/lib/mios/ts/portal/links.ts";
import { desktopOptions, filterDelivery, ideTiles, rdpFilename } from "../../usr/lib/mios/ts/portal/desktops.ts";
import { appGroups, buildView, hostRows, laneRows, stubView } from "../../usr/lib/mios/ts/portal/view.ts";
import { esc, renderApps, renderBlockedFrame, renderDesktopOptions, renderDesktops, renderHosts, renderIdeTiles, renderOverview, renderShell, renderTerminals } from "../../usr/lib/mios/ts/portal/render.ts";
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

test("shell: host switcher, nav in SSOT order with the active item marked, top bar host and user", () => {
  const view = buildView(facts());
  const html = renderShell(view, "apps");
  const order = view.nav.map((n) => html.indexOf('data-nav="' + n.id + '"'));
  assert.ok(order.every((x, i) => x > 0 && (i === 0 || x > order[i - 1])), "nav items render in [portal.home].nav order");
  assert.match(html, /class="mh-nav-link active" href="#\/apps" data-nav="apps" aria-current="page"/);
  assert.equal((html.match(/aria-current="page"/g) || []).length, 1);
  assert.match(html, /<a href="https:\/\/b550\.tail1234\.ts\.net\/">/, "the host switcher links each peer's Portal root");
  assert.match(html, /mh-here" aria-current="true"/);
  assert.match(html, /data-crumb-host>mios-1</);
  assert.match(html, /<summary aria-label="Session">mios /);
  assert.match(html, /data-act="nav-toggle" aria-label="Navigation" aria-expanded="false" aria-controls="mh-side"/);
  for (const n of view.nav) assert.match(html, new RegExp('data-page="' + n.id + '"'));
  assert.match(html, /data-frame="settings"/);
  assert.match(html, /href="\/portal\/classic"/, "the classic dashboard stays reachable");
});

test("overview, apps, terminals, desktops and hosts render from the fixture", () => {
  const view = buildView(facts());
  const ov = renderOverview(view);
  assert.match(ov, /Light lane/);
  assert.match(ov, /4 \/ 5 online/);
  assert.match(ov, /data-fill="config"/);
  assert.match(ov, /data-fill="swarm"/);
  const apps = renderApps(view);
  assert.match(apps, /<h2>Web apps<\/h2>/);
  assert.match(apps, /href="https:\/\/mios-1\.tail1234\.ts\.net:8200\/" target="_blank" rel="noopener">Open</);
  assert.match(apps, /mios-searxng\.service failed/);
  assert.ok(!apps.includes("user@${MIOS_UID}"), "template unit rows are skipped");
  const term = renderTerminals(view);
  assert.match(term, /<code>tmux-os-2<\/code>/);
  assert.match(term, /data-act="term-embed" data-src="\/portal\/terminal\/8310"/);
  assert.match(term, /href="https:\/\/b550\.tail1234\.ts\.net:8310\/"/);
  assert.match(term, /href="ssh:\/\/b550\.tail1234\.ts\.net:8100"/);
  assert.match(term, /ssh: connect timed out/);
  assert.ok(!term.includes("PowerShell"), "a not-found terminal unit is not offered");
  const desk = renderDesktops(view);
  assert.match(desk, /data-desktop-host="x570"/);
  assert.match(desk, /MiOS desktop \(seat0\)/);
  const hosts = renderHosts(view);
  assert.match(hosts, /<h2>Windows hosts<\/h2>/);
  assert.match(hosts, /mios-dev\.tail1234\.ts\.net/);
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
  const html = renderShell(view, "overview") + renderApps(view) + renderHosts(view);
  assert.ok(!html.includes("<img src=x") && !html.includes("<script>"));
  assert.equal(esc(`a&"'<>`), "a&amp;&quot;&#39;&lt;&gt;");
});

test("the boot view renders the shell before any facts", () => {
  const html = renderShell(stubView({ title: "MiOS", user: "mios", host: "mios-1", nav: facts().ssot.home.nav, phone_max_px: 760, refresh_s: 15 }), "overview");
  assert.match(html, /data-page="desktops" hidden/);
  assert.match(html, /aria-current="page">Overview/);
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
  // A browser row opens its own Guacamole connection (<session>@<host>), never the bare home page.
  assert.match(view.options[3].actions[0].href, /\/guacamole\/#\/client\/[A-Za-z0-9%]+$/);
  assert.ok(filterDelivery(view, "app").every((o) => o.actions.every((a) => a.kind !== "browser")));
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
  assert.ok(!/\.mh-crumb\{display:none/.test(phone), "the phone top bar still names the host");
  assert.match(phone, /\.mh-crumb \.mh-sep,\.mh-crumb \[data-crumb\]\{display:none\}/);
  assert.match(css, /\.mh-main\{grid-area:main;min-width:0/, "the page column can shrink below its content");
  assert.match(homeCss(Number.NaN), /@media \(max-width:760px\)/, "a bad breakpoint falls back");
  assert.match(homeCss(414), /@media \(max-width:414px\)/);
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
