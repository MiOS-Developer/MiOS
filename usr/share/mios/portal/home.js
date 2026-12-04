/* AI-hint: GENERATED -- the MiOS Portal home browser bundle, built from usr/lib/mios/ts/portal/{facts.ts,links.ts,desktops.ts,view.ts,styles.ts,render.ts,app.ts} by usr/lib/mios/ts/portal/bundle.ts (types stripped, modules in one IIFE). Do not edit: regenerate with `node usr/lib/mios/ts/portal/bundle.ts`; check_portal_home_bundle diffs it. */
(function () {
"use strict";
// ---- facts.ts
// AI-hint: The MiOS Portal home's data contract: the facts agent-pipe serves at GET /portal/home.json (a whitelisted projection of the layered mios.toml plus live probes) and GET /portal/home/desktops, and the view model the Portal builds from them. Types only, plus the payload object names.
// AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/render.ts, /usr/share/mios/mios.toml [portal.home]
// AI-functions: FACTS_OBJECT, DESKTOPS_OBJECT

const FACTS_OBJECT = "mios.portal.home.facts";
const DESKTOPS_OBJECT = "mios.portal.home.desktops";

/** One [tailscale.serve.routes.<id>] row, credential names and probe lists dropped. */

/** [portal.home] as agent-pipe resolves it from the layered SSOT. */

/** One [[terminal.sessions.peers]] row: identity files and known_hosts paths never leave the server. */

/** One node of `miosd sessions --list` (the global selector's inventory). */

/** The operator's published session inventory: state is ok, stale, absent, refused, corrupt or unavailable. */

/** A credential-free launch target from `miosd remote-session resolve` ([remote.sessions]). */

/** One option of `mios-rdp windows-sessions`: stream first, then RDP as the console user, then other accounts. */

/** How a resolved link reaches its upstream. */

/** One host's IDE (code-server): its tailnet URL, the ssh tunnel and the URL that opens, the phone client's command. */

/** One way to open a desktop session: an app URI, a generated .rdp file or a browser stream. */

// ---- links.ts
// AI-hint: MiOS Portal link resolution: a web app or host surface opens through its tailscale serve route on the node's MagicDNS name when that route is on, else [portal].public_host, else the host:port the client reached the Portal by, else localhost; also each mesh host's Portal root, web terminal and ssh:// link.
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/view.ts, /usr/share/mios/mios.toml [tailscale.serve] [tailscale.services] [ports] [urls] [portal]
// AI-functions: bareDns, isLoopback, hostPart, joinPath, serveHref, parseUrlTemplate, appLinks, portalRoot, webTerminal, sshHref

/** What the Portal knows about where it is answering from. */

/** A MagicDNS name without its trailing root dot; "" for anything that is not a plain DNS name. */
function bareDns(name        )         {
  const s = String(name || "").trim().replace(/\.$/, "");
  return /^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$/.test(s) ? s : "";
}

function isLoopback(host        )          {
  const h = String(host || "").toLowerCase().replace(/^\[|\]$/g, "");
  return h === "" || h === "localhost" || h.endsWith(".localhost") || h === "::1" || /^127\./.test(h) || h === "0.0.0.0";
}

/** A host for a URL authority: IPv6 literals are bracketed; anything with URL syntax in it is refused. */
function hostPart(host        )         {
  const h = String(host || "").trim();
  if (!h || /[\s/@?#\\]/.test(h)) return "";
  if (h.includes(":") && !h.startsWith("[")) return "[" + h + "]";
  return h;
}

/** A route mount path joined with an app path: "/" + "/guacamole/" is "/guacamole/", "/share/" + "/" is "/share/". */
function joinPath(base        , path        )         {
  const b = String(base || "/").replace(/\/+$/, "");
  const p = String(path || "/");
  return b + (p.startsWith("/") ? p : "/" + p);
}

function portSuffix(scheme        , port        )         {
  return (scheme === "https" && port === 443) || (scheme === "http" && port === 80) ? "" : ":" + port;
}

/**
 * The tailnet URL of a serve route on `dns`: a front_door route listens on [ports].tailnet_https under its
 * path; any other https route listens at its upstream's port number. "" when serve or the route is off.
 */
function serveHref(ssot      , routeId        , dns        , appPath        )         {
  const route                    = ssot.serve.routes[routeId];
  const name = bareDns(dns);
  if (!ssot.serve.enabled || !route || !route.enabled || route.proto !== "https" || !name) return "";
  const port = route.front_door ? ssot.ports["tailnet_https"] : ssot.ports[route.upstream];
  if (typeof port !== "number") return "";
  return "https://" + name + portSuffix("https", port) + joinPath(route.path || "/", appPath);
}

/** A [urls] value "scheme://localhost:${MIOS_PORTS_<KEY>}/path" -> its scheme, [ports] key and path. */
function parseUrlTemplate(value        )                                                           {
  const m = /^(https?):\/\/(?:localhost|127\.0\.0\.1):\$\{MIOS_PORTS_([A-Z0-9_]+)\}(\/[^\s]*)?$/.exec(String(value || ""));
  if (!m) return null;
  return { scheme: m[1], portKey: m[2].toLowerCase(), path: m[3] || "/" };
}

/** The named Tailscale Service carrying a route, as svc:<label> at <label>.<tailnet>. */
function serviceHref(ssot      , routeId        , suffix        , appPath        )         {
  const sfx = bareDns(suffix);
  if (!ssot.services.enabled || !sfx) return "";
  const route = ssot.serve.routes[routeId];
  if (!route || route.proto !== "https") return "";
  for (const [label, item] of Object.entries(ssot.services.items)) {
    if (item.enabled && item.routes.includes(routeId) && bareDns(label + "." + sfx)) {
      return "https://" + label + "." + sfx + joinPath(route.front_door ? route.path || "/" : "/", appPath);
    }
  }
  return "";
}

/**
 * Every link of one app, best first. The primary is the serve route on this node's MagicDNS name, else
 * [portal].public_host:port, else the host the client reached the Portal by with the app's port, else
 * localhost. Alternates: the tailnet-wide named service, then agent-pipe's same-origin proxy.
 */
function appLinks(ctx             , app                                                                    )         {
  const { ssot } = ctx;
  const port = ssot.ports[app.portKey];
  const out         = [];
  const serve = app.routeId ? serveHref(ssot, app.routeId, ctx.selfDns, app.path) : "";
  if (serve) out.push({ href: serve, via: "serve" });
  if (typeof port === "number") {
    const pub = hostPart(ssot.public_host);
    const req = hostPart(ctx.requestHost);
    if (pub) out.push({ href: "https://" + pub + ":" + port + app.path, via: "public" });
    else if (req && !isLoopback(ctx.requestHost)) out.push({ href: app.scheme + "://" + req + ":" + port + app.path, via: "host-port" });
    else out.push({ href: app.scheme + "://localhost:" + port + app.path, via: "localhost" });
  }
  const svc = app.routeId ? serviceHref(ssot, app.routeId, ctx.suffix, app.path) : "";
  if (svc) out.push({ href: svc, via: "service" });
  if (typeof port === "number" && ctx.proxyPorts.includes(port)) {
    out.push({ href: "/portal/proxy/" + port + app.path, via: "proxy" });
  }
  return out;
}

/**
 * A mesh host's own Portal root. Every MiOS host resolves the same vendor SSOT, so a peer's Portal answers
 * where this node's does: its MagicDNS root while the portal route is a front door, else agent-pipe's port.
 */
function portalRoot(ssot      , dns        , address        , self         )         {
  if (self) return "/";
  const front = serveHref(ssot, "portal", dns, "/");
  if (front) return front;
  const host = hostPart(bareDns(dns) || address);
  const port = ssot.ports["agent_pipe"];
  return host && typeof port === "number" ? "http://" + host + ":" + port + "/" : "";
}

/**
 * A host's browser terminal: its [tailscale.serve.routes.ttyd_bash] route when on, else the terminal page of
 * its own Portal (the same-origin ttyd bridge; this host's opens inline).
 */
function webTerminal(ssot      , dns        , portal        , self         )         {
  const port = ssot.ports["ttyd_bash"];
  if (typeof port !== "number") return "";
  if (self) return "/portal/terminal/" + port;
  const serve = serveHref(ssot, "ttyd_bash", dns, "/");
  if (serve) return serve;
  return portal ? portal.replace(/\/$/, "") + "/portal/terminal/" + port : "";
}

/** ssh://host:[ports].ssh -- the client's SSH app signs in; the remote logon opens the session selector. */
function sshHref(ssot      , dns        , address        )         {
  const host = hostPart(bareDns(dns) || address);
  const port = ssot.ports["ssh"];
  if (!host || isLoopback(host) || typeof port !== "number") return "";
  return "ssh://" + host + ":" + port;
}

// ---- desktops.ts
// AI-hint: MiOS Portal desktop launch options: turns the [remote.sessions] targets `miosd remote-session resolve` returns (or, without the catalogue, `mios-rdp windows-sessions` options) into ordered open actions -- the client's default app (rdp://, moonlight://, steam://), a generated .rdp file, or a Guacamole browser stream -- with the stream first, the console reconnect next and any option that disconnects someone last, behind its warning; and the host's IDE (code-server) tile.
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/libexec/mios/mios-rdp, /usr/share/mios/mios.toml [remote.sessions] [windows.remote]
// AI-functions: appLabel, rdpFilename, deliveryChoices, desktopOptions, filterDelivery, ideTiles

const APP_LABELS                                  = [
  ["rdp:", "Remote Desktop app"],
  ["moonlight:", "Moonlight"],
  ["steam:", "Steam"],
  ["ssh:", "SSH app"],
  ["vnc:", "VNC app"],
];

/** The button label for an app URI, by scheme. */
function appLabel(uri        )         {
  const lower = String(uri || "").toLowerCase();
  for (const [scheme, label] of APP_LABELS) if (lower.startsWith(scheme)) return label;
  return "Default app";
}

/** A safe download name for a generated .rdp file. */
function rdpFilename(host        , id        )         {
  const stem = (String(host || "host") + "-" + String(id || "session")).replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "");
  return (stem || "session") + ".rdp";
}

/** Only launch schemes a session can use; anything else (javascript:, data:, file:) is dropped. */
function safeUri(uri                           )         {
  const u = String(uri || "");
  return /^(rdp|moonlight|steam|ssh|vnc):\/\//i.test(u) || /^https:\/\//i.test(u) ? u : "";
}

function targetActions(host        , t        )                  {
  const out                  = [];
  const app = safeUri(t.app);
  if (app) out.push({ kind: "app", label: appLabel(app), href: app, file: "", filename: "" });
  if (t.rdp_file) out.push({ kind: "rdp-file", label: ".rdp file", href: "", file: t.rdp_file, filename: rdpFilename(host, t.entry) });
  const browser = /^https:\/\//i.test(String(t.browser || "")) ? String(t.browser) : "";
  if (browser) out.push({ kind: "browser", label: "Browser stream", href: browser, file: "", filename: "" });
  return out;
}

function windowsActions(host        , o               )                  {
  const out                  = [];
  if (o.transport === "moonlight" && o.address) {
    const uri = safeUri("moonlight://" + o.address);
    if (uri) out.push({ kind: "app", label: appLabel(uri), href: uri, file: "", filename: "" });
  }
  if (o.transport === "rdp") {
    const uri = safeUri(o.uri);
    if (uri) out.push({ kind: "app", label: appLabel(uri), href: uri, file: "", filename: "" });
    const file = o.rdp_file;
    if (file) out.push({ kind: "rdp-file", label: ".rdp file", href: "", file, filename: rdpFilename(host, o.id) });
  }
  return out;
}

/** Where graphical sessions may open, from the catalogue's options entry; the first is the default. */
function deliveryChoices(facts              )           {
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const opts = entries.find((e) => e.type === "options");
  const allowed = ["both", "app", "browser"];
  const got = (opts && opts.delivery ? opts.delivery : allowed).filter((d) => allowed.includes(d));
  return got.length ? got : allowed;
}

/**
 * The host's desktop options. Catalogue targets keep catalogue order (entry, then transport); without any,
 * the Windows probe's options keep theirs (stream, console reconnect, other accounts). Either way an option
 * that carries a warning (it disconnects a signed-in user) is moved after every option that does not, and
 * terminal entries are left to the Terminals section.
 */
function desktopOptions(facts              )              {
  const host = facts.host;
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const transports = facts.catalogue ? facts.catalogue.transports : [];
  const entryOf = (id        ) => entries.find((e) => e.id === id);
  const transportLabel = (id               ) => {
    const t = transports.find((x) => x.id === id);
    return t ? t.label : String(id || "");
  };
  const options                  = [];
  const graphical = facts.targets.filter((t) => {
    const e = entryOf(t.entry);
    return t.transport && (!e || e.type === "graphical");
  });
  if (graphical.length) {
    const order = (t        ) => {
      const i = entries.findIndex((e) => e.id === t.entry);
      const e = entries[i];
      const j = e ? e.transports.indexOf(String(t.transport)) : -1;
      return (i < 0 ? 1e6 : i * 100) + (j < 0 ? 99 : j);
    };
    graphical.slice().sort((a, b) => order(a) - order(b)).forEach((t, n) => {
      const e = entryOf(t.entry);
      options.push({
        id: t.entry + ":" + t.transport,
        label: transportLabel(t.transport),
        group: (e && e.label) || t.label || t.entry,
        transport: String(t.transport),
        note: String(t.note || ""),
        warning: String(t.warning || ""),
        isDefault: n === 0,
        actions: targetActions(host, t),
      });
    });
  } else if (facts.windows) {
    for (const o of facts.windows.options) {
      options.push({
        id: o.id,
        label: o.label,
        group: "Windows desktop",
        transport: o.transport,
        note: o.reconnects ? "Reconnects the live console session." : "",
        warning: String(o.warning || ""),
        isDefault: Boolean(o.default),
        actions: windowsActions(host, o),
      });
    }
  }
  const calm = options.filter((o) => !o.warning);
  const warned = options.filter((o) => o.warning);
  return {
    host,
    state: facts.state,
    detail: facts.detail,
    delivery: deliveryChoices(facts),
    options: calm.concat(warned).filter((o) => o.actions.length > 0),
  };
}

/**
 * The host's IDE rows ([remote.sessions] entries of type ide), in catalogue order: the https tailnet URL while its
 * serve route is on, the ssh port forward with the localhost URL it opens, and the phone client's command. Anything
 * else in those fields (another scheme, a command that is no port forward) is dropped, and a row left with no way
 * in is not shown. The delivery choice is for graphical sessions: it never hides the IDE.
 */
function ideTiles(facts              )            {
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const out            = [];
  for (const t of facts.targets) {
    const e = entries.find((x) => x.id === t.entry);
    if (!e || e.type !== "ide" || !t.transport) continue;
    const href = /^https:\/\/[^\s]+$/i.test(String(t.browser || "")) ? String(t.browser) : "";
    const local = /^http:\/\/localhost:[0-9]{1,5}\/$/.test(String(t.local || "")) ? String(t.local) : "";
    const tunnel = /^ssh -L [0-9]{1,5}:[^\s]+:[0-9]{1,5} [^;&|`$<>]+$/.test(String(t.tunnel || "")) ? String(t.tunnel) : "";
    const client = /^[^;&|`$<>]+$/.test(String(t.client || "")) ? String(t.client) : "";
    if (!href && !(tunnel && local)) continue;
    out.push({
      id: t.entry + ":" + t.transport,
      label: e.label || t.label || t.entry,
      href,
      tunnel: tunnel && local ? tunnel : "",
      local: tunnel && local ? local : "",
      client: href || (tunnel && local) ? client : "",
      clientLabel: String(t.client_label || ""),
      note: String(t.note || ""),
    });
  }
  return out;
}

/** Keep only the actions a delivery choice admits: app = app URIs and .rdp files, browser = browser streams. */
function filterDelivery(view             , delivery        )                  {
  const keep = (a               ) => delivery === "both" || (delivery === "browser" ? a.kind === "browser" : a.kind !== "browser");
  return view.options
    .map((o) => ({ ...o, actions: o.actions.filter(keep) }))
    .filter((o) => o.actions.length > 0);
}

// ---- view.ts
// AI-hint: Builds the MiOS Portal home view model from the /portal/home.json facts: mesh hosts (tailnet peers, [[terminal.sessions.peers]] and the global selector's nodes), web apps grouped by [ports.categories] with their resolved links, [units] states, the AI lanes [portal.home].lanes names, tmux sessions across the mesh and the desktop hosts. Pure: no DOM, no fetch.
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/render.ts, /usr/share/mios/mios.toml [portal.home] [ports.categories] [tailscale.serve] [urls] [units] [terminal.sessions]
// AI-functions: titleCase, unitTone, unitRow, hostRows, appGroups, laneRows, unitRows, terminalView, chatHref, stubView, buildView

/** "open_webui" -> "Open Webui": the fallback when [portal.home.labels] names nothing. */
function titleCase(key        )         {
  return String(key || "").split(/[_\-\s]+/).filter(Boolean).map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" ");
}

function unitTone(active        )       {
  if (active === "active") return "ok";
  if (active === "failed") return "bad";
  if (active === "activating" || active === "deactivating" || active === "reloading") return "warn";
  return "muted";
}

function unitRow(f       , key        )                 {
  const unit = f.ssot.units[key];
  if (!unit || unit.includes("${")) return null;
  const st = f.probes.units[unit];
  const active = st ? st.active : "unknown";
  return { key, unit, load: st ? st.load : "unknown", active, sub: st ? st.sub : "", file: st ? st.file : "", tone: unitTone(active) };
}

function lc(s        )         {
  return String(s || "").toLowerCase();
}

function linkContext(f       )              {
  const tn = f.probes.tailnet;
  return {
    ssot: f.ssot,
    selfDns: bareDns(tn && tn.self ? tn.self.dns_name : ""),
    suffix: bareDns(tn ? tn.suffix : ""),
    requestHost: f.request.host,
    requestScheme: f.request.scheme,
    proxyPorts: f.proxy_ports || [],
  };
}

const WINDOWS_BACKENDS = ["windows-interop", "native-windows"];

/**
 * The mesh: this node, every tailnet peer that is a MiOS node ([terminal.sessions].node_os, a
 * [tailscale.services].host_tags tag) or a Windows host, every configured [[terminal.sessions.peers]] row
 * and every node the global selector found. This node first, then online hosts, then by name.
 */
function hostRows(f       )            {
  const { ssot } = f;
  const tn = f.probes.tailnet;
  const rows = new Map                 ();
  const keyOf = (name        , dns        ) => lc(name) || lc(bareDns(dns).split(".")[0]);
  const find = (name        ) => {
    const k = lc(name);
    for (const r of rows.values()) if (lc(r.name) === k || lc(r.dns.split(".")[0]) === k || lc(r.label) === k) return r;
    return undefined;
  };
  const add = (r         ) => {
    const prev = find(r.name);
    if (prev) {
      prev.online = prev.online || r.online;
      prev.configured = prev.configured || r.configured;
      if (!prev.dns && r.dns) prev.dns = r.dns;
      if (!prev.address && r.address) prev.address = r.address;
      if (r.configured && r.label) prev.label = r.label;
      if (r.kind === "windows") prev.kind = "windows";
      return;
    }
    rows.set(keyOf(r.name, r.dns) || String(rows.size), r);
  };
  const blank = (name        )          => ({
    name, label: name, dns: "", address: "", os: "", kind: "mios", tags: [], online: false,
    self: false, configured: false, portal: "", terminal: "", ssh: "",
  });
  const selfName = (tn && tn.self && tn.self.name) || f.probes.host.host || f.request.host || "this host";
  const me = blank(selfName);
  me.self = true;
  me.online = true;
  if (tn && tn.self) {
    me.dns = bareDns(tn.self.dns_name);
    me.address = tn.self.address;
    me.os = tn.self.os;
    me.tags = tn.self.tags || [];
  }
  add(me);
  for (const p of tn ? tn.peers : []) {
    const windows = lc(p.os) === "windows";
    const mios = ssot.node_os.map(lc).includes(lc(p.os)) || (p.tags || []).some((t) => ssot.host_tags.includes(t));
    if (!windows && !mios) continue;
    const r = blank(p.name);
    r.dns = bareDns(p.dns_name);
    r.address = p.address;
    r.os = p.os;
    r.kind = windows ? "windows" : "mios";
    r.tags = p.tags || [];
    r.online = p.online;
    add(r);
  }
  for (const p of ssot.peers) {
    const r = blank(p.node);
    r.label = p.label || p.node;
    r.address = p.address;
    r.kind = WINDOWS_BACKENDS.includes(p.backend) ? "windows" : "mios";
    r.configured = true;
    add(r);
  }
  for (const n of f.probes.sessions.nodes || []) {
    if (n.local) continue;
    const r = blank(n.name);
    r.address = n.address;
    r.online = n.online;
    add(r);
  }
  const out = Array.from(rows.values()).filter((r) => r.self || r.online || ssot.home.hosts_show_offline);
  for (const r of out) {
    if (r.kind === "windows") continue;
    r.portal = portalRoot(ssot, r.dns, r.address, r.self);
    r.terminal = webTerminal(ssot, r.dns, r.portal, r.self);
    r.ssh = sshHref(ssot, r.dns, r.address || (r.self ? f.request.host : ""));
  }
  return out.sort((a, b) => Number(b.self) - Number(a.self) || Number(b.online) - Number(a.online) || lc(a.label).localeCompare(lc(b.label)));
}

/**
 * Every web app and hosted UI the SSOT declares: each https [tailscale.serve.routes.*] row and each [urls]
 * entry that templates a [ports] key, merged on that key, minus [portal.home].hide_apps, grouped by the
 * [ports.categories] table that lists the key (in SSOT order).
 */
function appGroups(f       )             {
  const { ssot } = f;
  const hide = ssot.home.hide_apps;
  const seeds = new Map                 ();
  for (const [routeId, route] of Object.entries(ssot.serve.routes)) {
    if (route.proto !== "https" || hide.includes(routeId) || hide.includes(route.upstream)) continue;
    if (typeof ssot.ports[route.upstream] !== "number") continue;
    seeds.set(route.upstream, { portKey: route.upstream, routeId, urlKey: "", scheme: "http", path: "/" });
  }
  for (const [urlKey, value] of Object.entries(ssot.urls)) {
    const t = parseUrlTemplate(value);
    if (!t || hide.includes(urlKey) || hide.includes(t.portKey) || typeof ssot.ports[t.portKey] !== "number") continue;
    const prev = seeds.get(t.portKey);
    if (prev) {
      prev.urlKey = urlKey;
      prev.scheme = t.scheme;
      prev.path = t.path;
    } else {
      seeds.set(t.portKey, { portKey: t.portKey, routeId: "", urlKey, scheme: t.scheme, path: t.path });
    }
  }
  const ctx = linkContext(f);
  const categoryOf = (key        ) => {
    for (const [name, cat] of Object.entries(ssot.port_categories)) if ((cat.members || []).includes(key)) return name;
    return "other";
  };
  const tiles            = [];
  for (const s of seeds.values()) {
    const path = ssot.home.app_paths[s.portKey] || s.path || "/";
    const links = appLinks(ctx, { portKey: s.portKey, routeId: s.routeId, scheme: s.scheme, path });
    if (!links.length) continue;
    const probe = f.probes.apps[s.portKey];
    const unit = unitRow(f, s.portKey) || (s.routeId ? unitRow(f, s.routeId) : null) || (s.urlKey ? unitRow(f, s.urlKey) : null);
    const labels = ssot.home.labels;
    tiles.push({
      id: s.portKey,
      label: labels[s.portKey] || labels[s.routeId] || labels[s.urlKey] || titleCase(s.routeId || s.urlKey || s.portKey),
      category: categoryOf(s.portKey),
      port: ssot.ports[s.portKey],
      primary: links[0],
      alternates: links.slice(1),
      requireAuth: Boolean(s.routeId && ssot.serve.routes[s.routeId] && ssot.serve.routes[s.routeId].require_auth),
      tone: probe ? (probe.ok ? "ok" : "bad") : "muted",
      ms: probe ? probe.ms : null,
      unit,
    });
  }
  const order = Object.keys(ssot.port_categories).concat(["other"]);
  const groups             = [];
  for (const name of order) {
    const mine = tiles.filter((t) => t.category === name).sort((a, b) => lc(a.label).localeCompare(lc(b.label)));
    if (!mine.length) continue;
    const cat = ssot.port_categories[name];
    groups.push({ category: name, label: ssot.home.category_labels[name] || titleCase(name), doc: cat ? cat.doc : "", tiles: mine });
  }
  return groups;
}

/** The AI lanes [portal.home].lanes names ([ports] keys), probed on their OpenAI /v1. */
function laneRows(f       )            {
  const { ssot } = f;
  return ssot.home.lanes.filter((k) => typeof ssot.ports[k] === "number").map((key) => {
    const probe = f.probes.lanes[key];
    const unit = unitRow(f, key);
    let tone       = "muted";
    if (probe) tone = probe.ok ? "ok" : unit && unit.active !== "active" && unit.active !== "failed" ? "muted" : "bad";
    return {
      key,
      label: ssot.home.labels[key] || titleCase(key),
      port: ssot.ports[key],
      tone,
      ms: probe ? probe.ms : null,
      models: probe && probe.models ? probe.models : [],
      unit,
    };
  });
}

/** Every [units] service with its systemd state (template rows such as user@${MIOS_UID} are skipped). */
function unitRows(f       )            {
  return Object.keys(f.ssot.units).map((k) => unitRow(f, k)).filter((r)               => r !== null);
}

/** tmux-os sessions on every node the global selector reached, with each node's web terminal and ssh link. */
function terminalView(f       , hosts           )                    {
  const snap = f.probes.sessions;
  const byName = (name        ) => hosts.find((h) => lc(h.name) === lc(name) || lc(h.dns.split(".")[0]) === lc(name) || lc(h.label) === lc(name));
  const nodes                 = (snap.nodes || []).map((n) => {
    const h = n.local ? hosts.find((x) => x.self) : byName(n.name);
    return {
      name: n.name,
      online: n.online,
      local: n.local,
      error: n.error || "",
      sessions: n.sessions || [],
      web: h ? h.terminal : "",
      ssh: h ? h.ssh : "",
      portal: h ? h.portal : "",
    };
  });
  const local                  = [];
  for (const key of ["ttyd_bash", "ttyd_powershell"]) {
    const port = f.ssot.ports[key];
    if (typeof port !== "number") continue;
    const unit = unitRow(f, key);
    if (unit && (unit.load === "not-found" || unit.load === "masked")) continue;
    local.push({ key, label: f.ssot.home.labels[key] || titleCase(key), port, embed: "/portal/terminal/" + port, tone: unit ? unit.tone : "muted" });
  }
  return { state: snap.state, detail: snap.detail, age_s: snap.age_s, nodes, local };
}

/**
 * The chat pane's page. Open WebUI loads its code and API from the site root, so it never starts under the
 * Portal's /portal/proxy/<port>/ and opens at its own address. Without it, the Portal's own chat page answers.
 */
function chatHref(groups            )         {
  const owui = groups.flatMap((g) => g.tiles).find((t) => t.id === "open_webui");
  return owui ? owui.primary.href : "/v1";
}

/** What the shell page carries before the first facts arrive (agent-pipe embeds it as #mh-boot). */

/** The empty view the shell renders at once from #mh-boot, so the navigation answers before any probe. */
function stubView(boot      )       {
  const self          = {
    name: boot.host, label: boot.host, dns: "", address: "", os: "", kind: "mios", tags: [], online: true,
    self: true, configured: false, portal: "/", terminal: "", ssh: "",
  };
  return {
    title: boot.title || "MiOS", user: boot.user, self, hosts: [self], nav: boot.nav || [],
    refresh_s: boot.refresh_s, phone_max_px: boot.phone_max_px, host: {}, lanes: [], groups: [], units: [],
    terminals: { state: "loading", detail: "", age_s: null, nodes: [], local: [] },
    desktops: { remote_sessions: true, systems: [], nested: [], hosts: [] }, chat: "",
  };
}

function buildView(f       )       {
  const hosts = hostRows(f);
  const self = hosts.find((h) => h.self) || hosts[0];
  const groups = appGroups(f);
  const home = f.ssot.home;
  return {
    title: home.title || "MiOS",
    user: f.user,
    self,
    hosts,
    nav: home.nav,
    refresh_s: home.refresh_s,
    phone_max_px: home.phone_max_px,
    host: f.probes.host,
    lanes: laneRows(f),
    groups,
    units: unitRows(f),
    terminals: terminalView(f, hosts),
    desktops: {
      remote_sessions: f.ssot.remote_sessions,
      systems: f.probes.sessions.systems || [],
      nested: f.probes.sessions.nested || [],
      hosts,
    },
    chat: chatHref(groups),
  };
}

// ---- styles.ts
// AI-hint: The MiOS Portal home stylesheet: a Cockpit-style shell (left navigation with the host switcher, a top bar, the page area) that becomes a single column with an off-canvas drawer at or below [portal.home].phone_max_px. Colours come only from the [colors] tokens agent-pipe's theme projection puts on :root (--bg, --fg, --panel, --accent, --ok, --bad, --warn, --info, --mut, --subtle, --silver); every other shade is derived from them, never a literal.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_portal_theme_css), /usr/share/mios/mios.toml [colors] [portal.home]
// AI-functions: homeCss

/** The stylesheet for a phone breakpoint; the integer is clamped so a bad SSOT value cannot break the rule. */
function homeCss(phoneMaxPx        )         {
  const phone = Number.isFinite(phoneMaxPx) && phoneMaxPx >= 320 && phoneMaxPx <= 2000 ? Math.round(phoneMaxPx) : 760;
  return `
:root{--mh-side-w:15.5rem;--mh-top-h:3.25rem;--mh-rad:10px;--mh-gap:14px;
--mh-surface:color-mix(in srgb,var(--panel) 20%,var(--bg));
--mh-surface2:color-mix(in srgb,var(--panel) 36%,var(--bg));
--mh-line:color-mix(in srgb,var(--mut) 22%,transparent);
--mh-dim:color-mix(in srgb,var(--fg) 62%,var(--bg));
--mh-side-bg:var(--bg);--mh-shadow:color-mix(in srgb,var(--bg) 70%,transparent);
--mh-sans:-apple-system,"Segoe UI",system-ui,Roboto,sans-serif;--mh-mono:ui-monospace,"Cascadia Code",Consolas,monospace}
@supports (color:oklch(from currentColor l c h)){:root{--mh-side-bg:oklch(from var(--bg) calc(l * .8) c h)}}
*{box-sizing:border-box}
html,body{height:100%}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.45 var(--mh-sans);-webkit-text-size-adjust:100%}
a{color:var(--accent);text-decoration:none}
a:hover{text-decoration:underline}
code,pre{font-family:var(--mh-mono);font-size:12.5px}
.mh-shell{display:grid;grid-template-columns:var(--mh-side-w) minmax(0,1fr);grid-template-rows:var(--mh-top-h) minmax(0,1fr);
grid-template-areas:"side top" "side main";height:100vh;height:100dvh}
.mh-top{grid-area:top;display:flex;align-items:center;gap:12px;padding:0 16px;padding-top:env(safe-area-inset-top);
background:var(--mh-surface);border-bottom:1px solid var(--mh-line);min-width:0}
.mh-brand{font-weight:700;font-size:18px;color:var(--fg);white-space:nowrap}
.mh-brand b{color:var(--accent)}
.mh-crumb{color:var(--mh-dim);font-size:14px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.mh-crumb b{color:var(--fg);font-weight:600}
.mh-spacer{flex:1}
.mh-burger{display:none;align-items:center;justify-content:center;min-width:44px;min-height:44px;margin-left:-8px;
background:transparent;border:0;color:var(--fg);font-size:22px;cursor:pointer}
.mh-search{display:flex;gap:6px}
.mh-search input{width:16rem;max-width:30vw;background:var(--bg);color:var(--fg);border:1px solid var(--mh-line);border-radius:8px;padding:7px 10px;font-size:14px}
.mh-search input:focus{outline:none;border-color:var(--accent)}
.mh-menu{position:relative}
.mh-menu>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:6px;min-height:40px;padding:0 10px;border-radius:8px;color:var(--fg)}
.mh-menu>summary::-webkit-details-marker{display:none}
.mh-menu>summary:hover{background:var(--mh-surface2)}
.mh-menu[open]>summary{background:var(--mh-surface2)}
.mh-drop{position:absolute;right:0;top:calc(100% + 4px);min-width:13rem;z-index:60;background:var(--mh-surface2);
border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:6px;box-shadow:0 12px 32px var(--mh-shadow)}
.mh-drop a,.mh-drop button{display:flex;width:100%;align-items:center;min-height:40px;padding:0 10px;border-radius:7px;
color:var(--fg);background:transparent;border:0;font:inherit;text-align:left;cursor:pointer}
.mh-drop a:hover,.mh-drop button:hover{background:var(--mh-surface);text-decoration:none}
.mh-side{grid-area:side;display:flex;flex-direction:column;min-height:0;overflow-y:auto;background:var(--mh-side-bg);
border-right:1px solid var(--mh-line);padding-bottom:env(safe-area-inset-bottom)}
.mh-hostswitch{position:relative;border-bottom:1px solid var(--mh-line)}
.mh-hostswitch>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:10px;padding:12px 14px;min-height:var(--mh-top-h)}
.mh-hostswitch>summary::-webkit-details-marker{display:none}
.mh-hostswitch>summary:hover{background:var(--mh-surface)}
.mh-hostname{display:flex;flex-direction:column;min-width:0;line-height:1.2}
.mh-hostname b{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-hostname small{color:var(--mh-dim);font-size:11.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-caret{margin-left:auto;color:var(--mh-dim)}
.mh-hostlist{list-style:none;margin:0;padding:4px 6px 8px;background:var(--mh-surface)}
.mh-hostlist a,.mh-hostlist span.mh-host-item{display:flex;align-items:center;gap:8px;min-height:40px;padding:0 10px;border-radius:7px;color:var(--fg)}
.mh-hostlist a:hover{background:var(--mh-surface2);text-decoration:none}
.mh-hostlist .mh-here{background:var(--mh-surface2)}
.mh-hostlist small{color:var(--mh-dim);margin-left:auto;font-size:11.5px}
.mh-filter{padding:10px 12px}
.mh-filter input{width:100%;background:var(--bg);color:var(--fg);border:1px solid var(--mh-line);border-radius:8px;padding:8px 10px;font-size:14px}
.mh-nav{list-style:none;margin:0;padding:4px 0 12px}
.mh-nav-link{display:flex;align-items:center;gap:10px;min-height:42px;padding:0 18px;color:var(--fg);border-left:3px solid transparent}
.mh-nav-link:hover{background:var(--mh-surface);text-decoration:none}
.mh-nav-link.active{background:var(--mh-surface2);border-left-color:var(--accent);font-weight:600}
.mh-nav-count{margin-left:auto;font-size:11.5px;color:var(--mh-dim)}
.mh-scrim{display:none}
.mh-main{grid-area:main;min-width:0;min-height:0;overflow:auto;-webkit-overflow-scrolling:touch;padding:20px 24px 32px}
.mh-page[hidden]{display:none}
.mh-page-head{display:flex;align-items:center;gap:12px;flex-wrap:wrap;margin:0 0 16px}
.mh-page-head h1{margin:0;font-size:22px;font-weight:600}
.mh-page-head .mh-note{color:var(--mh-dim);font-size:13px}
.mh-section{margin:0 0 22px}
.mh-section>h2{font-size:13px;letter-spacing:.06em;text-transform:uppercase;color:var(--silver);margin:0 0 10px;font-weight:600}
.mh-section>p.mh-doc{margin:-4px 0 10px;color:var(--mh-dim);font-size:13px}
.mh-grid{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(250px,1fr));align-items:start}
.mh-card{background:var(--mh-surface);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:14px 16px;min-width:0}
.mh-card.down{border-color:color-mix(in srgb,var(--bad) 45%,var(--mh-line))}
.mh-card.off{opacity:.62}
.mh-card h3{margin:0 0 6px;font-size:15px;display:flex;flex-wrap:wrap;align-items:center;gap:6px 8px;min-width:0}
.mh-card h3 span.mh-t{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-status-row{display:flex;align-items:center;justify-content:space-between;gap:8px;font-weight:600;margin-bottom:6px}
.mh-kv{display:flex;gap:8px;font-size:13px;color:var(--mh-dim);margin:3px 0;min-width:0}
.mh-kv b{color:var(--fg);font-weight:500;min-width:5.5rem}
.mh-kv code{overflow-wrap:anywhere}
.mh-meta{display:flex;flex-wrap:wrap;gap:6px 12px;font-size:12px;color:var(--mh-dim);margin-top:8px}
.mh-badge{display:inline-block;max-width:100%;overflow:hidden;text-overflow:ellipsis;vertical-align:middle;font-size:11px;padding:1px 7px;border-radius:999px;border:1px solid var(--mh-line);color:var(--mh-dim);white-space:nowrap}
.mh-badge.ok{color:var(--ok2);border-color:color-mix(in srgb,var(--ok) 50%,transparent)}
.mh-badge.bad{color:var(--bad);border-color:color-mix(in srgb,var(--bad) 50%,transparent)}
.mh-badge.warn{color:var(--warn);border-color:color-mix(in srgb,var(--warn) 50%,transparent)}
.mh-dot{display:inline-block;width:9px;height:9px;border-radius:50%;flex:0 0 auto;background:var(--mut)}
.mh-dot.ok{background:var(--ok2)}
.mh-dot.bad{background:var(--bad)}
.mh-dot.warn{background:var(--warn)}
.mh-dot.muted{background:color-mix(in srgb,var(--mut) 55%,transparent)}
.mh-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:10px}
.mh-btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;min-height:36px;padding:0 12px;border-radius:8px;
border:1px solid var(--mh-line);background:var(--mh-surface2);color:var(--fg);font:inherit;font-size:13.5px;cursor:pointer;white-space:nowrap}
.mh-btn:hover{border-color:var(--accent);color:var(--accent);text-decoration:none}
.mh-btn.primary{background:var(--accent);border-color:var(--accent);color:var(--bg);font-weight:600}
.mh-btn.primary:hover{background:color-mix(in srgb,var(--accent) 84%,var(--fg));color:var(--bg)}
.mh-btn.danger{border-color:color-mix(in srgb,var(--bad) 60%,transparent)}
.mh-links{display:flex;flex-wrap:wrap;gap:4px 12px;font-size:12px;margin-top:6px}
.mh-links a{color:var(--mh-dim)}
.mh-links a:hover{color:var(--accent)}
.mh-table{width:100%;border-collapse:collapse;font-size:13.5px}
.mh-table th{text-align:left;font-weight:600;color:var(--mh-dim);font-size:12px;padding:6px 8px;border-bottom:1px solid var(--mh-line)}
.mh-table td{padding:8px;border-bottom:1px solid var(--mh-line);vertical-align:middle}
.mh-table td.mh-num{font-variant-numeric:tabular-nums;color:var(--mh-dim)}
.mh-wrap{overflow-x:auto;-webkit-overflow-scrolling:touch}
.mh-sessions{list-style:none;margin:8px 0 0;padding:0}
.mh-sessions li{display:flex;align-items:center;gap:8px;padding:6px 0;border-top:1px solid var(--mh-line);font-size:13.5px;min-width:0}
.mh-sessions li code{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-banner{border:1px solid var(--mh-line);border-left:4px solid var(--warn);background:var(--mh-surface);border-radius:8px;padding:10px 12px;margin:0 0 14px;font-size:13.5px}
.mh-banner.info{border-left-color:var(--info)}
.mh-warning{color:var(--warn);font-size:12.5px;margin-top:6px}
.mh-option{border-top:1px solid var(--mh-line);padding:10px 0}
.mh-option:first-child{border-top:0}
.mh-option-head{display:flex;align-items:center;gap:8px}
.mh-option-head b{min-width:0}
.mh-option-group{font-size:12px;color:var(--mh-dim);margin:12px 0 2px;text-transform:uppercase;letter-spacing:.05em}
.mh-seg{display:inline-flex;border:1px solid var(--mh-line);border-radius:8px;overflow:hidden}
.mh-seg button{min-height:34px;padding:0 12px;background:transparent;border:0;color:var(--fg);font:inherit;font-size:13px;cursor:pointer}
.mh-seg button.active{background:var(--accent);color:var(--bg)}
.mh-hostcard summary{cursor:pointer;list-style:none}
.mh-hostcard summary::-webkit-details-marker{display:none}
.mh-frame{border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden;background:var(--mh-surface)}
.mh-frame iframe{display:block;width:100%;height:calc(100dvh - var(--mh-top-h) - 120px);min-height:420px;border:0;background:var(--bg)}
.mh-dock{display:grid;gap:var(--mh-gap)}
.mh-dock .mh-frame iframe{height:min(70dvh,640px)}
.mh-dock-bar{display:flex;align-items:center;gap:8px;padding:6px 10px;font-size:12.5px;color:var(--mh-dim);border-bottom:1px solid var(--mh-line)}
.mh-dock-bar .mh-spacer{flex:1}
.mh-modal{position:fixed;inset:0;z-index:80;display:none;align-items:center;justify-content:center;padding:16px;background:color-mix(in srgb,var(--bg) 70%,transparent)}
.mh-modal.open{display:flex}
.mh-sheet{width:min(760px,100%);max-height:86dvh;overflow:auto;background:var(--mh-surface2);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:16px}
.mh-sheet pre{white-space:pre-wrap;max-height:50dvh;overflow:auto;background:var(--bg);padding:10px;border-radius:8px}
.mh-form{display:flex;gap:8px;flex-wrap:wrap}
.mh-form input{flex:1;min-width:12rem;background:var(--bg);color:var(--fg);border:1px solid var(--mh-line);border-radius:8px;padding:9px 12px;font-size:15px}
.mh-empty{color:var(--mh-dim);font-size:13.5px}
.mh-toast{position:fixed;left:50%;bottom:calc(18px + env(safe-area-inset-bottom));transform:translateX(-50%);z-index:90;display:none;
background:var(--mh-surface2);border:1px solid var(--mh-line);border-radius:8px;padding:8px 14px;font-size:13.5px}
.mh-foot{color:var(--mh-dim);font-size:12px;margin-top:24px}
@media (max-width:${phone}px){
.mh-shell{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-top{padding-left:12px;padding-right:8px;gap:8px}
.mh-burger{display:inline-flex}
.mh-search{display:none}
.mh-crumb .mh-sep,.mh-crumb [data-crumb]{display:none}
.mh-side{position:fixed;top:0;bottom:0;left:0;z-index:50;width:min(86vw,var(--mh-side-w));padding-top:env(safe-area-inset-top);
transform:translateX(-100%);transition:transform .2s ease;box-shadow:0 0 40px var(--mh-shadow);visibility:hidden}
.mh-shell[data-nav-open="true"] .mh-side{transform:none;visibility:visible}
.mh-scrim{display:block;position:fixed;inset:0;z-index:40;background:color-mix(in srgb,var(--bg) 62%,transparent);opacity:0;pointer-events:none;transition:opacity .2s}
.mh-shell[data-nav-open="true"] .mh-scrim{opacity:1;pointer-events:auto}
.mh-main{padding:14px 12px calc(20px + env(safe-area-inset-bottom))}
.mh-grid{grid-template-columns:minmax(0,1fr)}
.mh-nav-link,.mh-btn,.mh-drop a,.mh-drop button,.mh-seg button{min-height:44px}
.mh-page-head h1{font-size:20px}
.mh-table .mh-hide-phone{display:none}
}
`;
}

// ---- render.ts
// AI-hint: MiOS Portal home HTML renderers (pure strings, every value escaped): the Cockpit-style shell -- host switcher, navigation with the active item marked, top bar with host and user -- and the Overview, Apps & Services, Terminals, Desktops and Hosts sections, plus one host's desktop launch options and its IDE (code-server) tile.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/app.ts
// AI-functions: esc, dot, fmtUptime, renderHostList, renderNav, renderShell, renderOverview, renderApps, renderTerminals, renderDesktops, renderDesktopOptions, renderIdeTiles, renderHosts, renderSection, renderBlockedFrame

function esc(value         )         {
  return String(value == null ? "" : value).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] || c);
}

function dot(tone      )         {
  return '<span class="mh-dot ' + esc(tone) + '" aria-hidden="true"></span>';
}

function badge(text        , tone            = "")         {
  return '<span class="mh-badge ' + esc(tone) + '">' + esc(text) + "</span>";
}

function fmtUptime(s                    )         {
  if (!s || s < 0) return "-";
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return (d ? d + "d " : "") + (h ? h + "h " : "") + m + "m";
}

/** An outbound link: same-origin paths stay in the tab, anything else opens a new one. */
function anchor(href        , label        , cls = "", extra = "")         {
  if (!href) return "";
  const external = !href.startsWith("/") || href.startsWith("//");
  return '<a class="' + esc(cls) + '" href="' + esc(href) + '"' + (external ? ' target="_blank" rel="noopener"' : "") + extra + ">" + esc(label) + "</a>";
}

const VIA_LABEL                         = {
  serve: "tailnet HTTPS", public: "public host", "host-port": "host:port", localhost: "localhost",
  proxy: "via Portal", service: "mesh service",
};

function kv(k        , v         )         {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null || v === "" ? "-" : v) + "</code></div>";
}

function navCount(view      , id        )         {
  let n = -1;
  if (id === "apps") n = view.groups.reduce((a, g) => a + g.tiles.length, 0);
  else if (id === "terminals") n = view.terminals.nodes.reduce((a, x) => a + x.sessions.length, 0);
  else if (id === "hosts") n = view.hosts.length;
  return n >= 0 ? '<span class="mh-nav-count">' + n + "</span>" : "";
}

/** The host switcher's list: every host with a Portal of its own, this one marked. */
function renderHostList(view      )         {
  return view.hosts.filter((h) => h.portal).map((h) => {
    const sub = h.self ? "this host" : h.online ? h.os || "online" : "offline";
    const inner = dot(h.online ? "ok" : "muted") + "<span>" + esc(h.label) + "</span><small>" + esc(sub) + "</small>";
    return h.self
      ? '<li><span class="mh-host-item mh-here" aria-current="true">' + inner + "</span></li>"
      : '<li><a href="' + esc(h.portal) + '">' + inner + "</a></li>";
  }).join("");
}

/** The navigation items in [portal.home].nav order; the active one is highlighted and aria-current. */
function renderNav(view      , active        )         {
  return view.nav.map((n) => {
    const on = n.id === active;
    return '<li><a class="mh-nav-link' + (on ? " active" : "") + '" href="#/' + esc(n.id) + '" data-nav="' + esc(n.id) + '"' +
      (on ? ' aria-current="page"' : "") + ">" + esc(n.label) + navCount(view, n.id) + "</a></li>";
  }).join("");
}

/** The shell: top bar (menu button, brand, host and page, web search, user menu), the left navigation with the host switcher, and one page container per nav item. */
function renderShell(view      , active        )         {
  const self = view.self;
  const label = (view.nav.find((n) => n.id === active) || view.nav[0] || { label: "" }).label;
  const hosts = renderHostList(view);
  const nav = renderNav(view, active);
  const pages = view.nav.map((n) =>
    '<section class="mh-page" data-page="' + esc(n.id) + '"' + (n.id === active ? "" : " hidden") + ">" +
    '<header class="mh-page-head"><h1>' + esc(n.label) + '</h1><span class="mh-note" data-note="' + esc(n.id) + '"></span></header>' +
    '<div data-slot="' + esc(n.id) + '"></div>' + persistent(n.id) + "</section>").join("");
  return '<div class="mh-shell" data-nav-open="false">' +
    '<header class="mh-top">' +
    '<button class="mh-burger" type="button" data-act="nav-toggle" aria-label="Navigation" aria-expanded="false" aria-controls="mh-side">&#9776;</button>' +
    '<a class="mh-brand" href="#/' + esc(view.nav.length ? view.nav[0].id : "") + '">' + esc(view.title).replace(/OS$/, "<b>OS</b>") + "</a>" +
    '<span class="mh-crumb"><b data-crumb-host>' + esc(self ? self.label : "") + '</b><span class="mh-sep"> &rsaquo; </span><span data-crumb>' + esc(label) + "</span></span>" +
    '<span class="mh-spacer"></span>' +
    '<form class="mh-search" data-act="websearch" role="search"><input name="q" type="search" placeholder="Search the web" aria-label="Search the web" autocomplete="off"></form>' +
    '<details class="mh-menu mh-user"><summary aria-label="Session">' + esc(view.user || "user") + ' <span class="mh-caret">&#9662;</span></summary><div class="mh-drop">' +
    '<button type="button" data-act="install">Install app</button>' +
    '<a href="/portal/classic">Classic dashboard</a>' +
    '<a href="/portal/home.json" target="_blank" rel="noopener">Raw facts (JSON)</a>' +
    '<a href="/portal/logout">Log out</a>' +
    "</div></details></header>" +
    '<nav class="mh-side" id="mh-side" aria-label="MiOS Portal">' +
    '<details class="mh-hostswitch"><summary aria-label="Switch host">' + dot("ok") +
    '<span class="mh-hostname"><b>' + esc(self ? self.label : "") + "</b><small>" + esc(self ? self.dns || self.address || "this host" : "") + "</small></span>" +
    '<span class="mh-caret">&#9662;</span></summary><ul class="mh-hostlist">' + hosts + "</ul></details>" +
    '<div class="mh-filter"><input type="search" data-act="nav-filter" placeholder="Search" aria-label="Filter navigation"></div>' +
    '<ul class="mh-nav">' + nav + "</ul></nav>" +
    '<div class="mh-scrim" data-act="nav-close"></div>' +
    '<main class="mh-main" id="mh-main">' + pages + '<div class="mh-foot" data-foot></div></main>' +
    '<div class="mh-modal" data-modal><div class="mh-sheet" data-sheet></div></div><div class="mh-toast" data-toast></div>' +
    "</div>";
}

/** A browser refuses to show an http page inside an https one, so the pane links to it instead; "" when it may be framed. */
function renderBlockedFrame(src        , pageProtocol        )         {
  if (pageProtocol !== "https:" || !src.startsWith("http:")) return "";
  return '<p class="mh-empty" style="padding:14px">This page opens in its own tab. ' +
    '<a class="mh-btn primary" href="' + esc(src) + '" target="_blank" rel="noopener">Open</a></p>';
}

/** Containers a refresh never re-renders: the status view, live embeds and frames keep their state. */
function persistent(id        )         {
  if (id === "overview") return '<section class="mh-section" data-keep="status" hidden><h2>Status and goals <span class="mh-badge" data-status-note></span></h2><div class="mh-grid" data-status-grid></div></section>';
  if (id === "apps") return '<div class="mh-section" data-keep="services"></div><div class="mh-section" data-keep="appsearch"></div>';
  if (id === "terminals") return '<div class="mh-dock" data-dock="terminals"></div>';
  if (id === "chat" || id === "settings") return '<div class="mh-frame" data-frame="' + id + '"></div>';
  return "";
}

function renderSection(title        , body        , doc = "")         {
  return '<section class="mh-section"><h2>' + esc(title) + "</h2>" + (doc ? '<p class="mh-doc">' + esc(doc) + "</p>" : "") + body + "</section>";
}

function unitBadge(u                )         {
  if (!u) return "";
  return badge(u.unit + " " + (u.active === "unknown" ? "?" : u.active + (u.sub && u.sub !== u.active ? "/" + u.sub : "")), u.tone);
}

function renderOverview(view      )         {
  const h = view.host;
  const health = '<div class="mh-card"><h3>' + dot("ok") + '<span class="mh-t">' + esc(view.self ? view.self.label : h.host || "") + "</span></h3>" +
    kv("Load", h.load ? h.load.join(" ") : "") + kv("CPUs", h.cpu) +
    kv("Memory", h.mem_used_pct != null ? h.mem_used_pct + "% of " + (h.mem_total_gb != null ? h.mem_total_gb + " GB" : "?") : "") +
    kv("Uptime", fmtUptime(h.uptime_s)) + kv("Address", view.self ? view.self.dns || view.self.address : "") + "</div>";
  const lanes = view.lanes.length
    ? '<div class="mh-wrap"><table class="mh-table"><thead><tr><th>Lane</th><th>State</th><th class="mh-hide-phone">Port</th><th class="mh-hide-phone">Models</th><th>ms</th></tr></thead><tbody>' +
      view.lanes.map((l) => "<tr><td>" + dot(l.tone) + " " + esc(l.label) + "</td><td>" +
        badge(l.tone === "ok" ? "up" : l.unit && l.unit.active !== "unknown" ? l.unit.active : l.tone === "bad" ? "down" : "unknown", l.tone) +
        '</td><td class="mh-num mh-hide-phone">' + esc(l.port) + '</td><td class="mh-hide-phone"><code>' + esc(l.models.slice(0, 4).join(", ") || "-") +
        '</code></td><td class="mh-num">' + esc(l.ms == null ? "-" : l.ms) + "</td></tr>").join("") + "</tbody></table></div>"
    : '<p class="mh-empty">No AI lanes are named in [portal.home].lanes.</p>';
  const up = view.hosts.filter((x) => x.online).length;
  const mesh = '<div class="mh-card"><h3>' + dot(up ? "ok" : "muted") + '<span class="mh-t">Mesh</span><span class="mh-badge">' + up + " / " + view.hosts.length + " online</span></h3>" +
    '<ul class="mh-sessions">' + view.hosts.map((x) => "<li>" + dot(x.online ? "ok" : "muted") + "<span>" + esc(x.label) + "</span>" +
      (x.self ? badge("this host") : "") + '<span class="mh-spacer"></span>' + (x.portal && !x.self ? anchor(x.portal, "Portal") : "") + "</li>").join("") + "</ul></div>";
  const search = '<form class="mh-form" data-act="websearch" role="search"><input name="q" type="search" placeholder="Search the web with SearXNG" aria-label="Search the web"><button class="mh-btn primary" type="submit">Search</button></form>';
  return renderSection("Search", search) +
    renderSection("Host", '<div class="mh-grid">' + health + mesh + '<div class="mh-card" data-fill="config"><h3>' + dot("muted") + '<span class="mh-t">Configuration</span></h3><p class="mh-empty">loading</p></div></div>') +
    renderSection("AI lanes", lanes) +
    renderSection("Agents and nodes", '<div class="mh-grid" data-fill="swarm"><p class="mh-empty">loading</p></div>');
}

function linkLabel(l      )         {
  return VIA_LABEL[l.via] || l.via;
}

function tile(t         )         {
  const extra = t.alternates.map((l) => anchor(l.href, linkLabel(l))).join("");
  return '<div class="mh-card' + (t.tone === "bad" ? " down" : "") + '" data-app="' + esc(t.id) + '"><h3>' + dot(t.tone) + '<span class="mh-t">' + esc(t.label) + "</span></h3>" +
    '<div class="mh-meta"><span>:' + esc(t.port) + "</span>" + badge(linkLabel(t.primary)) + (t.requireAuth ? badge("login") : "") +
    (t.ms != null ? "<span>" + esc(t.ms) + " ms</span>" : "") + unitBadge(t.unit) + "</div>" +
    '<div class="mh-actions">' + anchor(t.primary.href, "Open", "mh-btn primary") + "</div>" +
    (extra ? '<div class="mh-links">' + extra + "</div>" : "") + "</div>";
}

function renderApps(view      )         {
  const groups = view.groups.length
    ? view.groups.map((g) => renderSection(g.label, '<div class="mh-grid">' + g.tiles.map(tile).join("") + "</div>", g.doc)).join("")
    : '<p class="mh-empty">The SSOT declares no web apps on this host.</p>';
  const units = view.units.length
    ? '<div class="mh-wrap"><table class="mh-table"><thead><tr><th>Service</th><th>Unit</th><th>State</th><th class="mh-hide-phone">Enabled</th></tr></thead><tbody>' +
      view.units.map((u) => "<tr><td>" + dot(u.tone) + " " + esc(u.key) + "</td><td><code>" + esc(u.unit) + "</code></td><td>" +
        badge(u.active === "unknown" ? "unknown" : u.active + (u.sub ? " (" + u.sub + ")" : ""), u.tone) + '</td><td class="mh-hide-phone">' + esc(u.file || "-") + "</td></tr>").join("") +
      "</tbody></table></div>"
    : '<p class="mh-empty">No [units] rows.</p>';
  return groups + renderSection("Units", units);
}

function snapshotBanner(view      )         {
  const t = view.terminals;
  if (t.state === "ok") return "";
  const why                         = {
    absent: "No session inventory is published for this account yet: mios-portal-sessions.timer (a user unit) publishes it.",
    stale: "The session inventory is stale; mios-portal-sessions.timer last published it " + (t.age_s == null ? "a while" : Math.round(t.age_s) + " s") + " ago.",
  };
  return '<div class="mh-banner">' + esc(why[t.state] || "Session inventory " + t.state + ": " + t.detail) + "</div>";
}

function renderTerminals(view      )         {
  const t = view.terminals;
  const local = t.local.length
    ? '<div class="mh-grid">' + t.local.map((x) => '<div class="mh-card"><h3>' + dot(x.tone) + '<span class="mh-t">' + esc(x.label) + "</span></h3>" +
      '<div class="mh-meta"><span>:' + esc(x.port) + "</span></div>" +
      '<div class="mh-actions"><button class="mh-btn primary" type="button" data-act="term-embed" data-src="' + esc(x.embed) + '" data-title="' + esc(x.label) + '">Open here</button>' +
      anchor(x.embed, "New tab", "mh-btn", ' target="_blank" rel="noopener"') + "</div></div>").join("") + "</div>"
    : '<p class="mh-empty">No browser terminal is declared on this host.</p>';
  const nodes = t.nodes.length
    ? '<div class="mh-grid">' + t.nodes.map((n) => '<div class="mh-card' + (n.online ? "" : " off") + '"><h3>' + dot(n.online ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span>" +
      (n.local ? badge("this host") : "") + badge(n.sessions.length + (n.sessions.length === 1 ? " session" : " sessions")) + "</h3>" +
      (n.error ? '<div class="mh-warning">' + esc(n.error) + "</div>" : "") +
      (n.sessions.length ? '<ul class="mh-sessions">' + n.sessions.map((s) => "<li>" + dot(s.unavailable ? "muted" : s.attached ? "ok" : "warn") +
        "<code>" + esc(s.name) + "</code>" + badge(s.windows + (s.windows === 1 ? " window" : " windows")) + (s.attached ? badge("attached", "ok") : "") +
        (s.unavailable ? badge(s.unavailable) : "") + "</li>").join("") + "</ul>" : '<p class="mh-empty">No tmux-os sessions.</p>') +
      '<div class="mh-actions">' + (n.local && n.web ? '<button class="mh-btn primary" type="button" data-act="term-embed" data-src="' + esc(n.web) + '" data-title="' + esc(n.name) + '">Web terminal</button>' : anchor(n.web, "Web terminal", "mh-btn primary")) +
      anchor(n.ssh, "SSH app", "mh-btn") + (n.local ? "" : anchor(n.portal, "Portal", "mh-btn")) + "</div></div>").join("") + "</div>"
    : '<p class="mh-empty">The global session selector reported no nodes.</p>';
  return snapshotBanner(view) +
    renderSection("This host", local, "A browser terminal opens the remote logon, then the MiOS session selector (tmux-os sessions, apps and TUIs on every node).") +
    renderSection("tmux-os across the mesh", nodes, "Sessions the global selector (miosd sessions) lists on each node; attach from that node's web terminal or SSH.");
}

function renderDesktops(view      )         {
  const d = view.desktops;
  const sys = d.systems.length || d.nested.length
    ? '<div class="mh-grid">' + d.systems.map((s) => '<div class="mh-card' + (s.ready ? "" : " off") + '"><h3>' + dot(s.ready ? "ok" : "muted") + '<span class="mh-t">' + esc(s.label) + "</span></h3>" +
        '<div class="mh-meta">' + (s.remote ? badge("remote") : badge("local")) + (s.operator ? badge("operator") : "") + "</div>" + (s.error ? '<div class="mh-warning">' + esc(s.error) + "</div>" : "") + "</div>").join("") +
      d.nested.map((n) => '<div class="mh-card"><h3>' + dot("ok") + '<span class="mh-t">' + esc(n.seat) + "</span>" + badge(n.user) + "</h3>" + kv("Target", n.target) + kv("Sessions", n.sessions.map((s) => s.name).join(", ")) + "</div>").join("") + "</div>"
    : '<p class="mh-empty">The session inventory lists no desktop systems on this host.</p>';
  const note = d.remote_sessions ? "" : '<div class="mh-banner info">The [remote.sessions] catalogue is not on this host: Windows hosts still offer their live console stream and RDP options.</div>';
  const hosts = d.hosts.map((h) => '<details class="mh-card mh-hostcard' + (h.online ? "" : " off") + '" data-desktop-host="' + esc(h.name) + '"' + (h.self ? " open" : "") + ">" +
    "<summary><h3>" + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" + badge(h.kind === "windows" ? "Windows" : h.self ? "this host" : "MiOS") + "</h3>" +
    '<div class="mh-meta"><span>' + esc(h.dns || h.address || "") + "</span></div></summary>" +
    '<div data-desktop-slot="' + esc(h.name) + '"><p class="mh-empty">' + (h.self ? "loading" : "Open to list its sessions.") + "</p></div></details>").join("");
  return note + renderSection("Sessions on this host", sys) +
    renderSection("Graphical sessions", '<div class="mh-actions" data-delivery></div><div class="mh-grid">' + hosts + "</div>",
      "Each opens in its default app (Remote Desktop, Moonlight, Steam) or as a Guacamole browser stream, and each MiOS host's IDE (code-server) on the tailnet or through an ssh tunnel. A target never carries a password: the remote side asks for it.");
}

/** One host's desktop options; an option with a warning asks before it opens. */
function renderDesktopOptions(options                 , state        , detail        )         {
  if (!options.length) return '<p class="mh-empty">' + esc(state === "ok" ? "No graphical session is offered on this host." : detail || state) + "</p>";
  let group = "";
  return options.map((o) => {
    const head = o.group !== group ? '<div class="mh-option-group">' + esc((group = o.group)) + "</div>" : "";
    const confirm = o.warning ? ' data-confirm="' + esc(o.warning) + '"' : "";
    const acts = o.actions.map((a) => a.kind === "rdp-file"
      ? '<button class="mh-btn" type="button" data-act="rdp-file" data-file="' + esc(a.file) + '" data-name="' + esc(a.filename) + '"' + confirm + ">" + esc(a.label) + "</button>"
      : anchor(a.href, a.label, "mh-btn" + (o.isDefault && a.kind === "app" ? " primary" : "") + (o.warning ? " danger" : ""), ' data-act="launch"' + confirm)).join("");
    return head + '<div class="mh-option"><div class="mh-option-head">' + dot(o.warning ? "warn" : "ok") + "<b>" + esc(o.label) + "</b>" + (o.isDefault ? badge("default", "ok") : "") + "</div>" +
      (o.note ? '<div class="mh-kv">' + esc(o.note) + "</div>" : "") + (o.warning ? '<div class="mh-warning">' + esc(o.warning) + "</div>" : "") +
      '<div class="mh-actions">' + acts + "</div></div>";
  }).join("");
}

/** One host's IDE tiles: open it on the tailnet, the phone client's command, the ssh tunnel and the URL it opens. */
function renderIdeTiles(tiles           )         {
  return tiles.map((t) => '<div class="mh-option-group">' + esc(t.label) + "</div>" +
    '<div class="mh-option" data-ide="' + esc(t.id) + '"><div class="mh-option-head">' + dot(t.href ? "ok" : "warn") + "<b>" +
    esc(t.href ? "On the tailnet" : "Through an ssh tunnel") + "</b></div>" +
    (t.client ? kv(t.clientLabel || "Phone", t.client) : "") + (t.tunnel ? kv("ssh tunnel", t.tunnel) : "") +
    (t.note ? '<div class="mh-kv">' + esc(t.note) + "</div>" : "") +
    '<div class="mh-actions">' + anchor(t.href, "Open IDE", "mh-btn primary") + anchor(t.local, "Open the tunnel end", "mh-btn" + (t.href ? "" : " primary")) +
    "</div></div>").join("");
}

function hostCard(h         )         {
  return '<div class="mh-card' + (h.online ? "" : " off") + '"><h3>' + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" +
    (h.self ? badge("this host", "ok") : "") + badge(h.kind === "windows" ? "Windows" : "MiOS") + "</h3>" +
    kv("MagicDNS", h.dns) + kv("Address", h.address) + kv("OS", h.os) + (h.tags.length ? kv("Tags", h.tags.join(" ")) : "") +
    '<div class="mh-actions">' + (h.self ? "" : anchor(h.portal, "Portal", "mh-btn primary")) + anchor(h.terminal, "Terminal", "mh-btn") + anchor(h.ssh, "SSH", "mh-btn") + "</div></div>";
}

function renderHosts(view      )         {
  const mios = view.hosts.filter((h) => h.kind === "mios");
  const win = view.hosts.filter((h) => h.kind === "windows");
  return renderSection("MiOS Blades and nodes", mios.length ? '<div class="mh-grid">' + mios.map(hostCard).join("") + "</div>" : '<p class="mh-empty">No MiOS hosts.</p>',
    "Every host serves its own Portal at its MagicDNS root.") +
    (win.length ? renderSection("Windows hosts", '<div class="mh-grid">' + win.map(hostCard).join("") + "</div>") : "");
}

// ---- app.ts
// AI-hint: MiOS Portal home browser entry: renders the shell at once from #mh-boot, polls GET /portal/home.json every [portal.home].refresh_s (paused while hidden), routes #/<nav id> (and /configure) to its page, opens the phone drawer, and keeps the existing Portal features -- status and goals (status.js), configuration and swarm cards, discovered services with details and logs, installed-app and web search, inline ttyd terminals, Open WebUI chat, the configurator, PWA install and logout.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/share/mios/portal/home.js
// AI-functions: bootPortalHome

const RENDERERS                                      = {
  overview: renderOverview,
  apps: renderApps,
  terminals: renderTerminals,
  desktops: renderDesktops,
  hosts: renderHosts,
};

function q(sel        , root             = document)                     {
  return root.querySelector(sel)                      ;
}

function store(key        , value         )         {
  try {
    if (value !== undefined) window.localStorage.setItem("mios.portal." + key, value);
    return window.localStorage.getItem("mios.portal." + key) || "";
  } catch (_e) {
    return "";
  }
}

function toast(text        )       {
  const t = q("[data-toast]");
  if (!t) return;
  t.textContent = text;
  t.style.display = "block";
  window.setTimeout(() => { t.style.display = "none"; }, 1800);
}

async function getJson(url        )                                          {
  const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
  if (r.status === 401) {
    window.location.href = "/login";
    return null;
  }
  return r.ok ? ((await r.json())                           ) : null;
}

function activeFromLocation(view      )         {
  const ids = view.nav.map((n) => n.id);
  const id = window.location.hash.replace(/^#\/?/, "");
  if (ids.includes(id)) return id;
  if (window.location.pathname === "/configure" && ids.includes("settings")) return "settings";
  return ids[0] || "";
}

function setStyle(px        )       {
  let el = document.getElementById("mh-style");
  if (!el) {
    el = document.createElement("style");
    el.id = "mh-style";
    document.head.appendChild(el);
  }
  const css = homeCss(px);
  if (el.textContent !== css) el.textContent = css;
}

function setDrawer(open         )       {
  const shell = q(".mh-shell");
  if (!shell) return;
  shell.setAttribute("data-nav-open", open ? "true" : "false");
  const b = q("[data-act=nav-toggle]");
  if (b) b.setAttribute("aria-expanded", open ? "true" : "false");
}

function renderChrome(s           )       {
  const nav = q(".mh-nav");
  if (nav) nav.innerHTML = renderNav(s.view, s.active);
  const list = q(".mh-hostlist");
  if (list) list.innerHTML = renderHostList(s.view);
  const name = q(".mh-hostname b");
  if (name) name.textContent = s.view.self ? s.view.self.label : "";
  const sub = q(".mh-hostname small");
  if (sub && s.view.self) sub.textContent = s.view.self.dns || s.view.self.address || "this host";
  const crumbHost = q("[data-crumb-host]");
  if (crumbHost && s.view.self) crumbHost.textContent = s.view.self.label;
  const crumb = q("[data-crumb]");
  const item = s.view.nav.find((n) => n.id === s.active);
  if (crumb) crumb.textContent = item ? item.label : "";
  document.title = (s.view.self ? s.view.self.label + " - " : "") + s.view.title;
}

function renderPage(s           , id        )       {
  const slot = q('[data-slot="' + id + '"]');
  const fn = RENDERERS[id];
  if (!slot || !fn) return;
  const main = q(".mh-main") || document.body;
  const scroll = main.scrollTop;
  const open = Array.from(slot.querySelectorAll("details[data-desktop-host][open]")).map((d) => d.getAttribute("data-desktop-host"));
  slot.innerHTML = fn(s.view);
  main.scrollTop = scroll;
  if (id === "overview") { fillConfig(s); fillSwarm(s); }
  if (id === "desktops") {
    slot.querySelectorAll("details[data-desktop-host]").forEach((d) => {
      const host = d.getAttribute("data-desktop-host") || "";
      if (open.includes(host)) d.setAttribute("open", "");
      paintDesktops(s, host);
    });
    renderDelivery(s);
  }
}

/** Status and goals: status.js's own renderer, mounted on this shell's classes. */
function mountStatus()       {
  const sec = q('[data-keep="status"]');
  const grid = q("[data-status-grid]");
  const api = (window                                                                                ).MiosStatus;
  if (!sec || !grid || !api) return;
  api.mount({
    grid, note: q("[data-status-note]"), ver: null,
    reveal: () => { sec.hidden = false; },
    cls: { card: "mh-card", up: "", down: "down", row: "mh-status-row", name: "mh-t", dot: "mh-dot", kv: "mh-kv", meta: "mh-meta" },
  });
}

function show(s           , id        )       {
  s.active = id;
  document.querySelectorAll(".mh-page").forEach((p) => {
    (p               ).hidden = p.getAttribute("data-page") !== id;
  });
  renderChrome(s);
  renderPage(s, id);
  setDrawer(false);
  if (id === "chat") openFrame("chat", s.view.chat, "Loading MiOS AI...");
  if (id === "settings") openFrame("settings", "/portal/configurator", "");
  if (id === "apps") { fillServices(s); fillAppSearch(); }
  if (id === "desktops") {
    const self = s.view.hosts.find((h) => h.self);
    if (self) loadDesktops(s, self.name);
    Object.keys(s.desktops).forEach((h) => paintDesktops(s, h));
  }
}

function openFrame(name        , src        , empty        )       {
  const box = q('[data-frame="' + name + '"]');
  if (!box || box.getAttribute("data-src") === src) return;
  box.setAttribute("data-src", src);
  if (!src) {
    box.innerHTML = '<p class="mh-empty" style="padding:14px">' + esc(empty) + "</p>";
    return;
  }
  const blocked = renderBlockedFrame(src, window.location.protocol);
  if (blocked) {
    box.innerHTML = blocked;
    return;
  }
  const f = document.createElement("iframe");
  f.title = name;
  f.src = src;
  f.setAttribute("allow", "clipboard-read; clipboard-write; microphone");
  box.textContent = "";
  box.appendChild(f);
}

function fillConfig(s           )       {
  const card = q('[data-fill="config"]');
  if (!card) return;
  const j = s.config;
  if (!j || j.error) {
    card.innerHTML = "<h3>" + dot("muted") + '<span class="mh-t">Configuration</span></h3><p class="mh-empty">config status unavailable</p>';
    return;
  }
  const theme = String(j.theme || "unknown");
  const kvs                           = [["User", j.user], ["Version", j.version], ["Sections", j.sections], ["Override", j.override ? "present" : "none"], ["Theme", theme]];
  card.innerHTML = "<h3>" + dot(theme === "PASS" ? "ok" : theme === "FAIL" ? "bad" : "muted") + '<span class="mh-t">Configuration</span></h3>' +
    kvs.map(([k, v]) => '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null ? "?" : v) + "</code></div>").join("") +
    '<div class="mh-actions"><a class="mh-btn" href="#/settings">Edit in Settings</a></div>';
}

function fillSwarm(s           )       {
  const grid = q('[data-fill="swarm"]');
  if (!grid) return;
  const agents = (s.swarm && Array.isArray(s.swarm.agents) ? s.swarm.agents : [])                                  ;
  if (!agents.length) {
    grid.innerHTML = '<p class="mh-empty">' + (s.swarm ? "No agents are registered." : "loading") + "</p>";
    return;
  }
  grid.innerHTML = agents.map((n) => {
    const live = Array.isArray(n.live_models) && n.live_models.length ? (n.live_models            ).join(", ") : String(n.model || "-");
    return '<div class="mh-card' + (n.reachable ? "" : " off") + '"><h3>' + dot(n.reachable ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span></h3>" +
      '<div class="mh-kv"><b>Models</b><code>' + esc(live) + "</code></div>" +
      '<div class="mh-meta"><span class="mh-badge">' + esc(n.lane || n.role || "node") + "</span><span>" + esc(n.reachable ? n.ms + " ms" : "down") + "</span></div></div>";
  }).join("");
}

function fillServices(s           )       {
  const box = q('[data-keep="services"]');
  if (!box) return;
  const list = (s.stats && Array.isArray(s.stats.services) ? s.stats.services : [])                                  ;
  const items = list.filter((x) => x.kind !== "terminal");
  const up = items.filter((x) => x.ok).length;
  box.innerHTML = "<h2>Discovered services <span class=\"mh-badge\">" + up + " / " + items.length + " up</span></h2>" +
    '<p class="mh-doc">Quadlet openInBrowser labels and the host services, probed by agent-pipe.</p>' +
    (items.length ? '<div class="mh-grid">' + items.map((x) => '<div class="mh-card' + (x.ok ? "" : " down") + '"><h3>' + dot(x.ok ? "ok" : "bad") +
      '<span class="mh-t">' + esc(x.name) + "</span></h3>" +
      '<div class="mh-meta"><span>:' + esc(x.port) + "</span><span>" + esc(x.ok ? x.ms + " ms" : "down") + "</span>" + (x.state ? '<span class="mh-badge">' + esc(x.state) + "</span>" : "") + "</div>" +
      '<div class="mh-actions"><a class="mh-btn primary" href="' + esc(x.url) + '" target="_blank" rel="noopener">Open</a>' +
      (x.embeddable !== false && x.embed_url ? '<a class="mh-btn" href="' + esc(x.embed_url) + '" target="_blank" rel="noopener">Via Portal</a>' : "") +
      '<button class="mh-btn" type="button" data-act="svc-detail" data-port="' + esc(x.port) + '">Details</button></div></div>').join("") + "</div>"
      : '<p class="mh-empty">' + (s.stats ? "No discovered services." : "loading") + "</p>");
}

function fillAppSearch()       {
  const box = q('[data-keep="appsearch"]');
  if (!box || box.childElementCount) return;
  box.innerHTML = "<h2>Installed apps</h2>" +
    '<form class="mh-form" data-act="appsearch"><input name="q" type="search" placeholder="Search installed apps (browser, htop, steam)" aria-label="Search installed apps"><button class="mh-btn" type="submit">Search</button></form>' +
    '<div class="mh-grid" data-appsearch-results style="margin-top:12px"></div>';
}

async function appSearch(query        )                {
  const out = q("[data-appsearch-results]");
  if (!out) return;
  out.innerHTML = '<p class="mh-empty">searching</p>';
  try {
    const j = await getJson("/v1/app-search?limit=12&query=" + encodeURIComponent(query));
    const hits = (j && Array.isArray(j.hits) ? j.hits : [])                                  ;
    out.innerHTML = hits.length ? hits.map((a) => '<div class="mh-card"><div class="mh-meta">' + esc(a.category || "app") + "</div><h3><span class=\"mh-t\">" + esc(a.name) + "</span></h3>" +
      (a.description ? '<div class="mh-kv">' + esc(a.description) + "</div>" : "") + (a.launch ? "<code>" + esc(a.launch) + "</code>" : "") + "</div>").join("")
      : '<p class="mh-empty">no matches</p>';
  } catch (_e) {
    out.innerHTML = '<p class="mh-empty">app search unavailable</p>';
  }
}

async function serviceDetail(port        )                {
  const modal = q("[data-modal]");
  const sheet = q("[data-sheet]");
  if (!modal || !sheet) return;
  const d = await getJson("/portal/service/" + encodeURIComponent(port));
  if (!d) return;
  const kv = (k        , v         ) => (v ? '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v) + "</code></div>" : "");
  sheet.innerHTML = '<div class="mh-page-head"><h1>' + esc(d.name) + "</h1>" + dot(d.ok ? "ok" : "bad") + '<span class="mh-spacer"></span><button class="mh-btn" type="button" data-act="modal-close">Close</button></div>' +
    kv("URL", d.url) + kv("Internal", d.internal) + kv("Container", d.container) + kv("State", d.state) + kv("Image", d.image) +
    (d.logs ? "<pre>" + esc(d.logs) + "</pre>" : '<p class="mh-empty">no container logs</p>');
  modal.classList.add("open");
}

function embedTerminal(src        , title        )       {
  const dock = q('[data-dock="terminals"]');
  if (!dock || !src) return;
  const existing = Array.from(dock.querySelectorAll("[data-term]")).find((el) => el.getAttribute("data-term") === src);
  if (existing) {
    existing.scrollIntoView({ behavior: "smooth", block: "start" });
    return;
  }
  const box = document.createElement("div");
  box.className = "mh-frame";
  box.setAttribute("data-term", src);
  box.innerHTML = '<div class="mh-dock-bar"><b>' + esc(title) + '</b><span class="mh-spacer"></span><a href="' + esc(src) + '" target="_blank" rel="noopener">New tab</a>' +
    '<button class="mh-btn" type="button" data-act="term-close">Close</button></div>';
  const f = document.createElement("iframe");
  f.title = title;
  f.src = src;
  box.appendChild(f);
  dock.appendChild(box);
  box.scrollIntoView({ behavior: "smooth", block: "start" });
}

function downloadRdp(text        , name        )       {
  const blob = new Blob([text], { type: "application/x-rdp" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = name || "session.rdp";
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 4000);
}

function renderDelivery(s           )       {
  const box = q("[data-delivery]");
  if (!box) return;
  const any = Object.values(s.desktops)[0];
  const choices = any ? desktopOptions(any).delivery : ["both", "app", "browser"];
  if (!choices.includes(s.delivery)) s.delivery = choices[0];
  const label                         = { both: "App and browser", app: "Default app", browser: "Browser" };
  box.innerHTML = '<span class="mh-seg" role="group" aria-label="Open sessions in">' + choices.map((c) =>
    '<button type="button" data-act="delivery" data-value="' + esc(c) + '" class="' + (c === s.delivery ? "active" : "") + '" aria-pressed="' + (c === s.delivery) + '">' + esc(label[c] || c) + "</button>").join("") + "</span>";
}

function paintDesktops(s           , host        )       {
  const slot = Array.from(document.querySelectorAll("[data-desktop-slot]")).find((el) => el.getAttribute("data-desktop-slot") === host)                           ;
  const facts = s.desktops[host];
  if (!slot || !facts) return;
  const dv = desktopOptions(facts);
  slot.innerHTML = renderIdeTiles(ideTiles(facts)) + renderDesktopOptions(filterDelivery(dv, s.delivery), dv.state, dv.detail);
}

async function loadDesktops(s           , host        )                {
  if (s.pending[host]) return;
  if (s.desktops[host]) { paintDesktops(s, host); return; }
  s.pending[host] = true;
  try {
    const j = (await getJson("/portal/home/desktops?host=" + encodeURIComponent(host)))                       ;
    if (j && j.object === DESKTOPS_OBJECT) {
      s.desktops[host] = j;
      renderDelivery(s);
      paintDesktops(s, host);
    }
  } catch (_e) {
    const slot = Array.from(document.querySelectorAll("[data-desktop-slot]")).find((el) => el.getAttribute("data-desktop-slot") === host);
    if (slot) slot.innerHTML = '<p class="mh-empty">desktop sessions unavailable</p>';
  } finally {
    s.pending[host] = false;
  }
}

function confirmed(el         )          {
  const warning = el.getAttribute("data-confirm");
  return !warning || window.confirm(warning + "\n\nContinue?");
}

function wire(s           )       {
  document.addEventListener("click", (e) => {
    const t = e.target           ;
    const act = t.closest("[data-act]");
    const name = act ? act.getAttribute("data-act") : "";
    if (name === "nav-toggle") { setDrawer(q(".mh-shell")?.getAttribute("data-nav-open") !== "true"); return; }
    if (name === "nav-close") { setDrawer(false); return; }
    if (name === "term-embed" && act) { e.preventDefault(); embedTerminal(act.getAttribute("data-src") || "", act.getAttribute("data-title") || "Terminal"); return; }
    if (name === "term-close" && act) { act.closest(".mh-frame")?.remove(); return; }
    if (name === "rdp-file" && act) { if (confirmed(act)) downloadRdp(act.getAttribute("data-file") || "", act.getAttribute("data-name") || ""); return; }
    if (name === "launch" && act) { if (!confirmed(act)) e.preventDefault(); return; }
    if (name === "svc-detail" && act) { void serviceDetail(act.getAttribute("data-port") || ""); return; }
    if (name === "modal-close") { q("[data-modal]")?.classList.remove("open"); return; }
    if (name === "delivery" && act) {
      s.delivery = store("delivery", act.getAttribute("data-value") || "both");
      renderDelivery(s);
      Object.keys(s.desktops).forEach((h) => paintDesktops(s, h));
      return;
    }
    if (name === "install") {
      if (s.installPrompt) s.installPrompt.prompt();
      else toast("Browser menu: Install app / Add to Home Screen");
      return;
    }
    if (t.matches("[data-modal]")) q("[data-modal]")?.classList.remove("open");
    if (t.closest(".mh-nav-link")) setDrawer(false);
    document.querySelectorAll("details.mh-menu[open]").forEach((d) => { if (!d.contains(t)) d.removeAttribute("open"); });
  });
  document.addEventListener("submit", (e) => {
    const form = e.target                   ;
    const act = form.getAttribute("data-act");
    const input = form.querySelector("input[name=q]")                           ;
    const value = input ? input.value.trim() : "";
    if (act !== "websearch" && act !== "appsearch") return;
    e.preventDefault();
    if (!value) return;
    if (act === "websearch") window.open("/portal/search?q=" + encodeURIComponent(value), "_blank", "noopener");
    else void appSearch(value);
  });
  document.addEventListener("input", (e) => {
    const t = e.target                    ;
    if (t.getAttribute("data-act") !== "nav-filter") return;
    const needle = t.value.trim().toLowerCase();
    document.querySelectorAll(".mh-nav li").forEach((li) => {
      (li               ).hidden = Boolean(needle) && !(li.textContent || "").toLowerCase().includes(needle);
    });
  });
  document.addEventListener("toggle", (e) => {
    const d = e.target               ;
    const host = d.getAttribute && d.getAttribute("data-desktop-host");
    if (host && (d                      ).open) void loadDesktops(s, host);
  }, true);
  window.addEventListener("hashchange", () => show(s, activeFromLocation(s.view)));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") { setDrawer(false); q("[data-modal]")?.classList.remove("open"); }
  });
  window.addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    s.installPrompt = e                                     ;
  });
}

async function tick(s           )                {
  window.clearTimeout(s.timer);
  try {
    const j = await getJson("/portal/home.json");
    if (j && j.object === FACTS_OBJECT) {
      s.facts = j                    ;
      s.view = buildView(s.facts);
      setStyle(s.view.phone_max_px);
      renderChrome(s);
      renderPage(s, s.active);
      if (s.active === "chat") openFrame("chat", s.view.chat, "Loading MiOS AI...");
      const foot = q("[data-foot]");
      if (foot) foot.textContent = "Refreshed " + new Date(s.facts.ts * 1000).toLocaleTimeString() + " - " + s.view.hosts.length + " hosts";
    }
  } catch (_e) {
    const foot = q("[data-foot]");
    if (foot) foot.textContent = "Facts unavailable; retrying";
  }
  void getJson("/portal/config/status").then((j) => { s.config = j; if (s.active === "overview") fillConfig(s); }).catch(() => { s.config = null; });
  void getJson("/portal/swarm").then((j) => { s.swarm = j; if (s.active === "overview") fillSwarm(s); }).catch(() => undefined);
  void getJson("/portal/stats").then((j) => { s.stats = j; if (s.active === "apps") fillServices(s); }).catch(() => undefined);
  const every = Math.max(5, s.view.refresh_s || 15) * 1000;
  if (!document.hidden) s.timer = window.setTimeout(() => void tick(s), every);
}

/** Boot: shell from #mh-boot now, facts and the existing Portal feeds next. */
function bootPortalHome()       {
  const root = document.getElementById("mh-root");
  const bootEl = document.getElementById("mh-boot");
  if (!root || !bootEl) return;
  let boot      ;
  try {
    boot = JSON.parse(bootEl.textContent || "{}")        ;
  } catch (_e) {
    return;
  }
  const view = stubView(boot);
  const s            = {
    view, facts: null, active: "", timer: 0, delivery: store("delivery") || "both", desktops: {}, pending: {},
    stats: null, config: null, swarm: null, installPrompt: null,
  };
  s.active = activeFromLocation(view);
  setStyle(boot.phone_max_px);
  root.innerHTML = renderShell(view, s.active);
  wire(s);
  show(s, s.active);
  const status = document.createElement("script");
  status.src = "/portal/status.js";
  status.onload = mountStatus;
  document.body.appendChild(status);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) void tick(s); });
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js", { updateViaCache: "none" }).catch(() => undefined);
  void tick(s);
}

if (typeof document !== "undefined") bootPortalHome();
})();
