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

/** One [portal.home].nav page: its sidebar group, the [ports] keys whose web app lives there, its Cockpit page. */

/** The glass tokens of [theme.shell] and the window rounding, as the page uses them. */

/** [portal.home] as agent-pipe resolves it from the layered SSOT. */

/** One [[terminal.sessions.peers]] row: identity files and known_hosts paths never leave the server. */

/** A mounted file system; size_gb and used_pct are null for a network one (a dead server would hang the probe). */

/** One node of `miosd sessions --list` (the global selector's inventory). */

/** The operator's published session inventory: state is ok, stale, absent, refused, corrupt or unavailable. */

/** What GET /portal/status tells the Updates page about this machine's image. */

/** A credential-free launch target from `miosd remote-session resolve` ([remote.sessions]). */

/** One option of `mios-rdp windows-sessions`: stream first, then RDP as the console user, then other accounts. */

/** How a resolved link reaches its upstream. */

/** Something on this machine a person should know about, with the page that shows more. */

/** One host's IDE (code-server): its tailnet URL, the ssh tunnel and the URL that opens, the phone client's command. */

/** One way to open a desktop session: an app URI, a generated .rdp file or a browser stream. */

// ---- links.ts
// AI-hint: MiOS Portal link resolution: a web app or host surface opens through its tailscale serve route on the node's MagicDNS name when that route is on, else [portal].public_host, else the host:port the client reached the Portal by, else localhost; also each mesh host's Portal root, web terminal and ssh:// link, and the Portal's own page addresses (#/page, #/@machine/page).
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/view.ts, /usr/share/mios/mios.toml [tailscale.serve] [tailscale.services] [ports] [urls] [portal]
// AI-functions: bareDns, isLoopback, hostPart, joinPath, serveHref, parseUrlTemplate, appLinks, portalRoot, webTerminal, sshHref, routeHref, parseRoute, startPlace, frameHref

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

/**
 * The named Tailscale Service carrying a route, as svc:<label> at <label>.<tailnet>: the first https route of a
 * service under a path answers on the bare name, a later one on its upstream's port (mios-tailscale-sync).
 */
function serviceHref(ssot      , routeId        , suffix        , appPath        )         {
  const sfx = bareDns(suffix);
  if (!ssot.services.enabled || !sfx) return "";
  const route = ssot.serve.routes[routeId];
  if (!route || route.proto !== "https") return "";
  for (const [label, item] of Object.entries(ssot.services.items)) {
    if (item.enabled && item.routes.includes(routeId) && bareDns(label + "." + sfx)) {
      const before = item.routes.slice(0, item.routes.indexOf(routeId)).map((id) => ssot.serve.routes[id]);
      const taken = before.some((r) => r && r.proto === "https" && (r.path || "/") === (route.path || "/"));
      const port = taken ? ssot.ports[route.upstream] : 443;
      if (typeof port !== "number") return "";
      return "https://" + label + "." + sfx + portSuffix("https", port) + joinPath(route.front_door ? route.path || "/" : "/", appPath);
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

/** Where the Portal stands: a machine ("" = all machines), a page, and one service on it. */

/** "#/storage", "#/@mios-b550/storage", "#/files/forge_http". */
function routeHref(host        , page        , item = "")         {
  return "#/" + [host ? "@" + encodeURIComponent(host) : "", encodeURIComponent(page), encodeURIComponent(item)].filter(Boolean).join("/");
}

/** A page address back to its parts; null for no address, an unknown page or a broken escape. */
function parseRoute(hash        , pages          )               {
  const parts = String(hash || "").replace(/^#\/?/, "").split("/").filter(Boolean);
  try {
    const host = parts.length && parts[0].startsWith("@") ? decodeURIComponent(String(parts.shift()).slice(1)) : "";
    const page = decodeURIComponent(parts[0] || "");
    return pages.includes(page) ? { host, page, item: decodeURIComponent(parts[1] || "") } : null;
  } catch (_e) {
    return null;
  }
}

/**
 * The first page: the address in the link, else the last page and machine of someone who comes back. Right after
 * signing in it is the first page (search and chat), still for the chosen machine.
 */
function startPlace(hash        , pathname        , saved        , signedIn         , pages          )        {
  const linked = parseRoute(hash, pages);
  if (linked) return linked;
  const last = parseRoute(saved, pages) || { host: "", page: pages[0] || "", item: "" };
  if (pathname === "/configure" && pages.includes("settings")) return { host: "", page: "settings", item: "" };
  return signedIn ? { host: last.host, page: pages[0] || "", item: "" } : last;
}

/**
 * Another machine's page inside this one, or "" when the browser would not keep its sign-in there: both pages must be
 * https names of the same tailnet. That machine signs the person in itself; no session is passed on.
 */
function frameHref(portal        , page        , here                                        , suffix        )         {
  const tail = "." + bareDns(suffix).toLowerCase();
  const m = /^https:\/\/([A-Za-z0-9.-]+)(?::[0-9]+)?\/$/.exec(portal);
  if (!m || tail === "." || here.protocol !== "https:" || !here.hostname.toLowerCase().endsWith(tail) || !m[1].toLowerCase().endsWith(tail)) return "";
  return portal + routeHref("", page);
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
// AI-functions: titleCase, unitTone, offReason, unitRow, hostRows, pageOf, appGroups, laneRows, unitRows, terminalView, chatHref, noticesFor, stubView, buildView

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

/** Why a service is off on this machine, in words a person can act on; "" while it runs or starts. */
function offReason(st                       )         {
  if (!st) return "systemd did not answer.";
  if (["active", "activating", "reloading"].includes(st.active)) return "";
  if (st.load === "not-found") return "Not installed on this machine.";
  if (st.load === "masked" || st.file === "masked") return "Switched off on this machine (masked).";
  if (st.active === "failed") return "Stopped with an error" + (st.result && st.result !== "success" ? " (" + st.result + ")" : "") + ".";
  if (st.unmet && st.unmet.length) return "Not used on this machine: " + st.unmet.join(", ") + " is not met.";
  if (st.file === "disabled") return "Not set to start on this machine.";
  return "Stopped.";
}

function unitRow(f       , key        )                 {
  const unit = f.ssot.units[key];
  if (!unit || unit.includes("${")) return null;
  const st = f.probes.units[unit];
  const active = st ? st.active : "unknown";
  return { key, unit, load: st ? st.load : "unknown", active, sub: st ? st.sub : "", file: st ? st.file : "", tone: unitTone(active),
    desc: (st && st.desc) || "", reason: offReason(st) };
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
    self: false, configured: false, portal: "", terminal: "", ssh: "", portalUp: null,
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
    const probe = (f.probes.portals || {})[r.dns || r.address];
    r.portalUp = !r.self && probe ? probe.ok : null;
  }
  return out.sort((a, b) => Number(b.self) - Number(a.self) || Number(b.online) - Number(a.online) || lc(a.label).localeCompare(lc(b.label)));
}

/** The page that lists a web app: the one [portal.home].nav names it on, else Apps. */
function pageOf(nav           , portKey        )         {
  const owner = nav.find((n) => (n.services || []).includes(portKey));
  return owner ? owner.id : "apps";
}

/** Why a web app is off: its unit's reason, its container's state, or that nothing answers. */
function appOff(f       , port        , ok                , unit                )         {
  if (ok !== false) return "";
  if (unit && unit.reason) return unit.reason;
  const box = (f.probes.containers || []).find((c) => c.ports.includes(port) && c.state !== "running");
  if (box) return "Its container " + box.name + " is " + box.state + ".";
  return unit ? "It is running but does not answer yet." : "Nothing answers on port " + port + ".";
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
      page: pageOf(ssot.home.nav, s.portKey),
      off: appOff(f, ssot.ports[s.portKey], probe ? probe.ok : null, unit),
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
    local.push({ key, label: f.ssot.home.labels[key] || titleCase(key), port, embed: "/portal/terminal/" + port,
      tone: unit ? unit.tone : "muted", off: unit && unit.active !== "unknown" ? unit.reason : "" });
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

/** What a person should know about this machine, worst first. */
function noticesFor(f       , lanes           , spec                             )           {
  const out           = [];
  const p = f.probes;
  const failed = p.failed_units || [];
  if (failed.length) {
    out.push({ tone: "bad", page: "services", text: (failed.length === 1 ? "A service has" : failed.length + " services have") +
      " stopped with an error: " + failed.slice(0, 3).join(", ") + (failed.length > 3 ? " and more" : "") + "." });
  }
  for (const v of p.volumes || []) {
    if (v.used_pct == null || v.used_pct < 90) continue;
    out.push({ tone: v.used_pct >= 95 ? "bad" : "warn", page: "storage", text: "Storage " + v.mount + " is " + v.used_pct + "% full." });
  }
  if ((p.host.mem_used_pct || 0) >= 95) out.push({ tone: "warn", page: "overview", text: "Memory is " + p.host.mem_used_pct + "% used." });
  if (!p.tailnet) out.push({ tone: "warn", page: "network", text: "Tailscale does not answer, so other machines are not listed." });
  if (lanes.length && lanes.every((l) => l.tone !== "ok")) out.push({ tone: "warn", page: "models", text: "No AI model answers on this machine." });
  if (spec && spec.staged_image) out.push({ tone: "warn", page: "updates", text: "An update is ready. It starts with the next restart." });
  return out.sort((a, b) => Number(b.tone === "bad") - Number(a.tone === "bad"));
}

/** What the shell page carries before the first facts arrive (agent-pipe embeds it as #mh-boot). */

/** The empty view the shell renders at once from #mh-boot, so the navigation answers before any probe. */
function stubView(boot      )       {
  const self          = {
    name: boot.host, label: boot.host, dns: "", address: "", os: "", kind: "mios", tags: [], online: true,
    self: true, configured: false, portal: "/", terminal: "", ssh: "", portalUp: null,
  };
  return {
    title: boot.title || "MiOS", user: boot.user, self, hosts: [self], nav: boot.nav || [],
    refresh_s: boot.refresh_s, phone_max_px: boot.phone_max_px, host: {}, lanes: [], groups: [], units: [],
    pins: boot.pins || [], volumes: null, network: null, containers: null, accounts: null, failed: null, notices: [], published: [],
    spec: undefined, ready: false, suffix: "",
    terminals: { state: "loading", detail: "", age_s: null, nodes: [], local: [] },
    desktops: { remote_sessions: true, systems: [], nested: [], hosts: [] }, chat: "",
  };
}

function buildView(f       , spec                  )       {
  const hosts = hostRows(f);
  const self = hosts.find((h) => h.self) || hosts[0];
  const groups = appGroups(f);
  const home = f.ssot.home;
  const lanes = laneRows(f);
  const published = Object.entries(f.ssot.serve.routes)
    .map(([id, r]) => ({ label: home.labels[id] || (!r.front_door && home.labels[r.upstream]) || titleCase(id), href: serveHref(f.ssot, id, self.dns, "/") }))
    .filter((r) => r.href);
  return {
    title: home.title || "MiOS",
    user: f.user,
    self,
    hosts,
    nav: home.nav,
    refresh_s: home.refresh_s,
    phone_max_px: home.phone_max_px,
    host: f.probes.host,
    lanes,
    groups,
    units: unitRows(f),
    pins: home.pins || [],
    volumes: f.probes.volumes || null,
    network: f.probes.network || null,
    containers: f.probes.containers || null,
    accounts: f.probes.accounts || null,
    failed: f.probes.failed_units || null,
    notices: noticesFor(f, lanes, spec),
    published,
    spec,
    ready: true,
    suffix: bareDns(f.probes.tailnet ? f.probes.tailnet.suffix : ""),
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
// AI-hint: The MiOS Portal stylesheet, laid out like Cockpit: a top bar over a sidebar and the page area, one column with an off-canvas drawer at or below [portal.home].phone_max_px. Dark and light come only from the [colors] tokens agent-pipe's theme projection puts on :root (--bg, --fg, --panel, --accent, --ok, --bad, --warn, --info, --mut); every other shade is derived from them, never a literal. Corners, padding and glass opacity are the [theme.shell] tokens of the boot data.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_portal_theme_css), /usr/share/mios/mios.toml [colors] [theme.shell] [portal.home]
// AI-functions: homeCss

function bounded(n                    , low        , high        , fallback        )         {
  return typeof n === "number" && Number.isFinite(n) && n >= low && n <= high ? Math.round(n) : fallback;
}

/** The stylesheet for a phone breakpoint and the glass tokens; each is bounded so a bad SSOT value cannot break a rule. */
function homeCss(phoneMaxPx        , glass        )         {
  const phone = bounded(phoneMaxPx, 320, 2000, 760);
  const rad = bounded(glass && glass.radius, 0, 40, 20), inset = bounded(glass && glass.inset, 0, 24, 6);
  const fill = bounded(glass && glass.fill, 0, 100, 22), line = bounded(glass && glass.outline, 0, 100, 14);
  return `
:root{color-scheme:dark;--mh-side-w:16rem;--mh-top-h:3.5rem;--mh-rad:${rad}px;--mh-inset:${inset}px;--mh-gap:16px;
--c-page:var(--bg);--c-text:var(--fg);--c-tint:var(--panel);--c-link:color-mix(in srgb,var(--accent) 62%,var(--fg));
--c-ok:var(--ok2,var(--ok));--c-bad:color-mix(in srgb,var(--bad) 62%,var(--fg));--c-warn:var(--warn);
--c-glow:color-mix(in srgb,var(--accent) 13%,transparent);--c-shade:color-mix(in srgb,var(--bg) 60%,transparent)}
:root[data-theme=light]{color-scheme:light;--c-page:var(--fg);--c-text:var(--bg);--c-tint:var(--c-page);--c-link:var(--panel);
--c-ok:color-mix(in srgb,var(--ok) 82%,var(--bg));--c-bad:color-mix(in srgb,var(--bad) 78%,var(--bg));--c-warn:color-mix(in srgb,var(--warn) 58%,var(--bg));
--c-glow:color-mix(in srgb,var(--info) 14%,transparent);--c-shade:color-mix(in srgb,var(--bg) 16%,transparent)}
@supports (color:oklch(from currentColor l c h)){:root[data-theme=light]{--c-page:oklch(from var(--fg) .94 calc(c*.6) h);--c-tint:oklch(from var(--fg) .995 calc(c*.2) h)}}
:root{--mh-glass:color-mix(in srgb,var(--c-tint) ${fill + 12}%,transparent);--mh-solid:color-mix(in srgb,var(--c-tint) 34%,var(--c-page));
--mh-hover:color-mix(in srgb,var(--c-text) 9%,transparent);--mh-line:color-mix(in srgb,var(--c-text) ${line}%,transparent);
--mh-dim:color-mix(in srgb,var(--c-text) 74%,var(--c-page));--mh-shadow:var(--c-shade);
--mh-sans:-apple-system,"Segoe UI",system-ui,Roboto,sans-serif;--mh-mono:ui-monospace,"Cascadia Code",Consolas,monospace}
*{box-sizing:border-box}
html,body{height:100%}
*{scrollbar-width:thin;scrollbar-color:color-mix(in srgb,var(--c-text) 30%,transparent) transparent}
::placeholder{color:var(--mh-dim);opacity:1}
body{margin:0;background:radial-gradient(60rem 30rem at 12% -8%,var(--c-glow),transparent 65%),radial-gradient(54rem 34rem at 100% 0%,color-mix(in srgb,var(--panel) 30%,transparent),transparent 62%),var(--c-page);
color:var(--c-text);font:15px/1.5 var(--mh-sans);-webkit-text-size-adjust:100%}
:root[data-embed] body{background:none}
h1,h2,h3,p{margin:0}
a{color:var(--c-link);text-decoration:none}
a:hover{text-decoration:underline}
:focus-visible{outline:2px solid var(--c-link);outline-offset:2px}
h1:focus,main:focus{outline:none}
[hidden]{display:none!important}
code,pre{font-family:var(--mh-mono);font-size:12.5px;overflow-wrap:anywhere}
.mh-shell{display:grid;grid-template-columns:var(--mh-side-w) minmax(0,1fr);grid-template-rows:auto minmax(0,1fr);
grid-template-areas:"top top" "side main";height:100vh;height:100dvh}
.mh-shell[data-nav-hidden="true"],.mh-shell[data-embed="true"]{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-shell[data-nav-hidden="true"] .mh-side,.mh-shell[data-embed="true"] :is(.mh-top,.mh-side,.mh-scrim,.mh-page-head){display:none}
.mh-shell[data-embed="true"]{grid-template-rows:0 minmax(0,1fr)}
.mh-skip{position:fixed;left:12px;top:-60px;z-index:99;padding:10px 14px;background:var(--c-page);border-radius:8px}
.mh-skip:focus{top:8px}
.mh-top{grid-area:top;display:flex;align-items:center;gap:8px;min-height:var(--mh-top-h);padding:env(safe-area-inset-top) 12px 0 8px;
border-bottom:1px solid var(--mh-line);background:var(--mh-glass);min-width:0;position:relative;z-index:60}
.mh-brand{font-weight:700;font-size:18px;color:var(--c-text);white-space:nowrap;padding-right:8px}
.mh-brand b{color:var(--accent)}
.mh-spacer{flex:1}
.mh-burger{display:inline-flex;align-items:center;justify-content:center;min-width:44px;min-height:44px;background:transparent;border:0;border-radius:999px;color:var(--c-text);font-size:20px;cursor:pointer}
.mh-burger:hover,.mh-menu>summary:hover,.mh-menu[open]>summary{background:var(--mh-hover)}
.mh-menu{position:relative;min-width:0}
.mh-menu>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:8px;min-height:44px;padding:0 12px;border-radius:999px}
.mh-menu>summary::-webkit-details-marker,.mh-hostcard>summary::-webkit-details-marker{display:none}
.mh-drop{position:absolute;right:0;top:calc(100% + 6px);min-width:15rem;max-height:75dvh;overflow:auto;z-index:70;background:var(--mh-solid);
border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:calc(var(--mh-inset) + 2px);box-shadow:0 14px 36px var(--mh-shadow)}
.mh-hostswitch .mh-drop{left:0;right:auto;width:21rem;max-width:calc(100vw - 24px)}
.mh-drop h2{font-size:12.5px;font-weight:600;color:var(--mh-dim);padding:6px 10px}
.mh-drop>a,.mh-drop>button{display:flex;width:100%;align-items:center;min-height:42px;padding:0 12px;border-radius:calc(var(--mh-rad) - var(--mh-inset));color:var(--c-text);background:transparent;border:0;font:inherit;cursor:pointer}
.mh-drop>a:hover,.mh-drop>button:hover{background:var(--mh-hover);text-decoration:none}
.mh-drop .mh-seg{margin:2px 4px 8px}
.mh-hostname{display:flex;flex-direction:column;min-width:0;line-height:1.2}
.mh-hostname :is(b,small){white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-hostname small,.mh-hostlist small,.mh-caret,.mh-nav-link small{color:var(--mh-dim);font-size:12px}
.mh-hostlist,.mh-nav ul,.mh-sessions,.mh-notices,.mh-recent,.mh-results{list-style:none;margin:0;padding:0}
.mh-host-item{display:flex;align-items:center;gap:10px;min-height:44px;padding:0 12px;border-radius:calc(var(--mh-rad) - var(--mh-inset));color:var(--c-text)}
.mh-host-item:hover{background:var(--mh-hover);text-decoration:none}
.mh-host-item[aria-current]{background:var(--mh-hover);font-weight:600}
.mh-host-item small{margin-left:auto;font-weight:400}
.mh-side{grid-area:side;display:flex;flex-direction:column;min-height:0;overflow-y:auto;border-right:1px solid var(--mh-line);background:var(--mh-glass);padding-bottom:env(safe-area-inset-bottom)}
.mh-filter{padding:14px 12px 6px;position:sticky;top:0}
.mh-filter input,.mh-form input,.mh-form select{width:100%;min-height:40px;background:var(--c-page);color:var(--c-text);border:1px solid var(--mh-line);border-radius:999px;padding:0 16px;font:inherit;font-size:14px}
.mh-nav{padding:4px 8px 16px}
.mh-nav-group{margin-top:10px}
.mh-nav-group h2{font-size:12.5px;font-weight:600;color:var(--mh-dim);padding:6px 12px 4px}
.mh-nav-link{display:flex;align-items:center;gap:10px;min-height:36px;padding:0 12px;color:var(--c-text);border-radius:999px}
.mh-nav-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-nav-link.active{background:color-mix(in srgb,var(--accent) 26%,transparent);font-weight:600}
.mh-nav-link small{margin-left:auto}
.mh-scrim{display:none}
.mh-main{grid-area:main;min-width:0;min-height:0;overflow:auto;-webkit-overflow-scrolling:touch;padding:24px 28px 36px}
.mh-page[data-all] [data-self]{display:none}
.mh-page-head{display:flex;align-items:center;gap:6px 14px;flex-wrap:wrap;margin:0 0 18px}
.mh-page-head h1{font-size:26px;font-weight:600;line-height:1.2}
.mh-head{display:contents}
.mh-note{color:var(--mh-dim);font-size:14px}
.mh-section{margin:0 0 26px}
.mh-section>h2{font-size:17px;font-weight:600;margin:0 0 10px}
.mh-doc{margin:-6px 0 12px;color:var(--mh-dim);font-size:13.5px;max-width:75ch}
.mh-grid{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(min(100%,300px),1fr));align-items:start}
.mh-grid.wide{grid-template-columns:repeat(auto-fit,minmax(min(100%,400px),1fr));align-items:stretch}
.mh-grid+.mh-section,.mh-actions+.mh-grid{margin-top:26px}
.mh-actions+.mh-grid{margin-top:14px;align-items:start}
.mh-card{background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:16px 18px;min-width:0}
.mh-card.full{grid-column:1/-1}
.mh-card>h2{font-size:17px;font-weight:600;margin:0 0 12px}
.mh-card.down{border-color:color-mix(in srgb,var(--c-bad) 45%,var(--mh-line))}
.mh-card.off :is(h3,.mh-kv,.mh-meta){opacity:.75}
.mh-card.mh-hit{outline:2px solid var(--accent);outline-offset:2px}
.mh-card h3,.mh-status-row{margin:0 0 6px;font-size:15.5px;font-weight:600;display:flex;align-items:center;gap:8px;min-width:0}
.mh-t{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-pin{margin-left:auto;min-height:30px;padding:0 10px;border:0;border-radius:999px;background:transparent;color:var(--mh-dim);font:inherit;font-size:12.5px;font-weight:400;cursor:pointer}
.mh-pin:hover,.mh-pin[aria-pressed=true]{background:var(--mh-hover);color:var(--c-text)}
.mh-off{font-size:14px;margin:4px 0;color:var(--mh-dim)}
.mh-off b,.mh-warning{color:var(--c-bad)}
.mh-warning{font-size:13px;margin-top:6px}
.mh-kv{display:flex;gap:10px;font-size:14px;margin:5px 0;min-width:0}
.mh-kv b{font-weight:400;color:var(--mh-dim);min-width:7rem;flex:none}
.mh-kv code{font-family:inherit;font-size:inherit}
.mh-meta{display:flex;flex-wrap:wrap;align-items:center;gap:6px 12px;font-size:12.5px;color:var(--mh-dim);margin-top:6px}
.mh-badge{display:inline-block;max-width:100%;overflow:hidden;text-overflow:ellipsis;vertical-align:middle;font-size:12px;font-weight:400;padding:1px 9px;border-radius:999px;border:1px solid var(--mh-line);color:var(--mh-dim);white-space:nowrap}
.mh-badge.ok{color:var(--c-ok)}
.mh-badge.bad{color:var(--c-bad)}
.mh-badge.warn{color:var(--c-warn)}
.mh-dot{display:inline-block;width:9px;height:9px;border-radius:50%;flex:0 0 auto;background:var(--mut)}
.mh-dot.ok{background:var(--c-ok)}
.mh-dot.bad{background:var(--c-bad)}
.mh-dot.warn{background:var(--c-warn)}
.mh-dot.muted{background:transparent;border:2px solid var(--mh-dim)}
.mh-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:12px}
.mh-btn{display:inline-flex;align-items:center;justify-content:center;min-height:38px;padding:0 16px;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:14px;cursor:pointer;white-space:nowrap}
.mh-btn:hover{border-color:var(--c-link);text-decoration:none}
.mh-btn.primary{background:var(--accent);border-color:var(--accent);color:var(--bg);font-weight:600}
.mh-btn.primary:hover{background:color-mix(in srgb,var(--accent) 82%,var(--fg))}
.mh-btn.danger{border-color:var(--c-bad)}
.mh-links{display:flex;flex-wrap:wrap;gap:4px 14px;font-size:12.5px;margin-top:10px}
.mh-state{border:1px dashed var(--mh-line);border-radius:var(--mh-rad);padding:18px 20px;font-size:14px;color:var(--mh-dim)}
.mh-state h3{font-size:15.5px;font-weight:600;color:var(--c-text)}
.mh-state p{margin-top:4px}
.mh-state:is(.off,.error){border-style:solid;border-color:color-mix(in srgb,var(--c-bad) 45%,var(--mh-line))}
.mh-card .mh-state,.mh-foot .mh-state{padding:0;border:0}
.mh-wrap{position:relative;overflow-x:auto;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
.mh-table{width:100%;border-collapse:collapse;font-size:14px}
.mh-table th{text-align:left;font-weight:600;color:var(--mh-dim);font-size:13px;padding:10px 16px}
.mh-table td{padding:10px 16px;border-top:1px solid var(--mh-line);vertical-align:middle;font-variant-numeric:tabular-nums}
.mh-notices li,.mh-sessions li{display:flex;align-items:center;gap:10px;padding:8px 0;border-top:1px solid var(--mh-line);font-size:14px;min-width:0}
.mh-notices li:first-child{border-top:0}
.mh-notices li span:not(.mh-dot){flex:1}
.mh-ok{display:flex;align-items:center;gap:10px}
.mh-meter{display:grid;grid-template-columns:1fr auto;gap:4px 10px;font-size:14px;margin:0 0 10px}
.mh-meter b{font-weight:400;color:var(--mh-dim)}
.mh-meter b:empty{display:none}
.mh-meter progress{grid-column:1/-1;width:100%;min-width:7rem;height:8px;appearance:none;border:0;border-radius:4px;overflow:hidden;background:var(--mh-hover)}
.mh-meter progress::-webkit-progress-bar{background:var(--mh-hover)}
.mh-meter progress::-webkit-progress-value{background:var(--c-ok);border-radius:4px}
.mh-meter progress::-moz-progress-bar{background:var(--c-ok);border-radius:4px}
.mh-meter.warn progress::-webkit-progress-value{background:var(--c-warn)}
.mh-meter.warn progress::-moz-progress-bar{background:var(--c-warn)}
.mh-meter.bad progress::-webkit-progress-value{background:var(--c-bad)}
.mh-meter.bad progress::-moz-progress-bar{background:var(--c-bad)}
.mh-charts{display:grid;gap:18px 28px;grid-template-columns:repeat(auto-fit,minmax(min(100%,220px),1fr))}
.mh-chart-head{display:flex;justify-content:space-between;gap:10px;font-size:14px;margin-bottom:4px;font-variant-numeric:tabular-nums}
.mh-chart-head b{font-weight:400;color:var(--mh-dim)}
.mh-chart svg{display:block;width:100%;height:76px;border-bottom:1px solid var(--mh-line)}
.mh-line{fill:none;stroke:var(--c-link);stroke-width:2;vector-effect:non-scaling-stroke;stroke-linejoin:round}
.mh-area{fill:var(--c-link);opacity:.14}
.mh-banner{border:1px solid var(--mh-line);background:var(--mh-glass);border-radius:var(--mh-rad);padding:12px 16px;margin:0 0 16px;font-size:14px}
.mh-option{border-top:1px solid var(--mh-line);padding:10px 0}
.mh-option-head{display:flex;align-items:center;gap:8px}
.mh-option-group{font-size:13px;font-weight:600;color:var(--mh-dim);margin:12px 0 4px}
.mh-seg{display:inline-flex;border:1px solid var(--mh-line);border-radius:999px;padding:3px;background:var(--mh-glass)}
.mh-seg :is(button,span){display:flex;align-items:center;min-height:34px;padding:0 16px;border:0;border-radius:999px;background:transparent;color:var(--c-text);font:inherit;font-size:14px;cursor:pointer}
.mh-seg :is([aria-pressed=true],input:checked+span){background:var(--c-text);color:var(--c-page)}
.mh-seg input{position:absolute;opacity:0;pointer-events:none}
.mh-seg input:focus-visible+span{outline:2px solid var(--c-link);outline-offset:2px}
.mh-hostcard>summary{cursor:pointer;list-style:none}
.mh-hostcard>summary h3::after{content:"\\25BE";margin-left:auto;color:var(--mh-dim)}
.mh-hostcard[open]>summary h3::after{content:"\\25B4"}
.mh-frame{border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden;background:var(--mh-glass)}
.mh-frame iframe{display:block;width:100%;height:min(52dvh,520px);border:0}
.mh-frame.tall iframe{height:calc(100dvh - var(--mh-top-h) - 130px);min-height:420px}
.mh-page[data-framed] [data-peer-frame]{border:0;border-radius:0;background:none;margin:0 -28px -36px}
.mh-page[data-framed] iframe{height:calc(100dvh - var(--mh-top-h) - 78px)}
.mh-dock{display:grid;gap:var(--mh-gap)}
.mh-dock-bar{display:flex;align-items:center;gap:10px;padding:8px 14px;font-size:13.5px;border-bottom:1px solid var(--mh-line)}
.mh-card pre{white-space:pre-wrap;max-height:55dvh;overflow:auto;background:var(--c-page);padding:12px 14px;border-radius:calc(var(--mh-rad) - var(--mh-inset));margin:12px 0 0}
.mh-form{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin:0 0 16px}
.mh-form :is(input,select){flex:1;min-width:12rem;max-width:34rem}
.mh-empty{color:var(--mh-dim);font-size:14px}
.mh-home{max-width:46rem;margin:0 auto;padding-top:9vh;display:grid;gap:18px}
.mh-home h1{font-size:30px;font-weight:600;line-height:1.2;text-align:center;text-wrap:balance}
.mh-ask{display:grid;gap:14px;justify-items:center}
.mh-ask-row{display:flex;gap:8px;width:100%;padding:8px;border:1px solid var(--mh-line);border-radius:999px;background:var(--mh-solid);box-shadow:0 12px 34px var(--mh-shadow)}
.mh-ask-row:focus-within{border-color:var(--c-link)}
.mh-ask-row input{flex:1;min-width:0;min-height:48px;padding:0 18px;border:0;background:transparent;color:var(--c-text);font:inherit;font-size:18px;outline:none}
.mh-ask-row .mh-btn{min-height:48px;padding:0 24px;font-size:16px}
.mh-chips{display:flex;flex-wrap:wrap;gap:8px}
.mh-chip{display:inline-flex;align-items:center;min-height:40px;padding:0 16px;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-glass);color:var(--c-text);font-size:14px}
.mh-chip.off{color:var(--mh-dim)}
.mh-recent button{display:flex;align-items:center;gap:12px;width:100%;min-height:44px;padding:0 12px;border:0;border-radius:12px;background:transparent;color:var(--c-text);font:inherit;text-align:left;cursor:pointer}
.mh-recent button:hover{background:var(--mh-hover)}
.mh-recent small{color:var(--mh-dim);min-width:3.4rem}
.mh-recent span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-results li{padding:12px 0;border-top:1px solid var(--mh-line)}
.mh-results a{font-size:16.5px}
.mh-results small{display:block;color:var(--mh-dim)}
.mh-results p{font-size:14px;margin-top:2px}
.mh-toast{position:fixed;left:50%;bottom:calc(18px + env(safe-area-inset-bottom));transform:translateX(-50%);z-index:90;opacity:0;pointer-events:none;
background:var(--mh-solid);border:1px solid var(--mh-line);border-radius:999px;padding:9px 18px;font-size:14px}
.mh-toast.open{opacity:1}
.mh-main:has([data-framed]:not([hidden])) .mh-foot{display:none}
.mh-foot{color:var(--mh-dim);font-size:12.5px;margin-top:24px}
@supports (backdrop-filter:blur(1px)){.mh-top,.mh-side{backdrop-filter:blur(18px)}}
@media (prefers-reduced-motion:no-preference){.mh-toast{transition:opacity .2s}.mh-side{transition:transform .2s ease}}
@media (max-width:${phone}px){
.mh-shell{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-top{padding-left:4px;padding-right:6px;gap:2px}
.mh-burger{display:inline-flex}
.mh-brand{display:none}
.mh-hostswitch{flex:1}
.mh-top>.mh-spacer{display:none}
.mh-user>summary{max-width:8rem}
.mh-side{position:fixed;top:0;bottom:0;left:0;z-index:80;width:min(86vw,20rem);padding-top:env(safe-area-inset-top);
transform:translateX(-100%);visibility:hidden;background:var(--mh-solid);box-shadow:0 0 40px var(--mh-shadow)}
.mh-shell[data-nav-open="true"] .mh-side{transform:none;visibility:visible}
.mh-shell[data-nav-open="true"] .mh-scrim{display:block;position:fixed;inset:0;z-index:75;background:color-mix(in srgb,var(--bg) 62%,transparent)}
.mh-main{padding:16px 14px calc(24px + env(safe-area-inset-bottom))}
.mh-grid{grid-template-columns:minmax(0,1fr)}
.mh-nav-link,.mh-btn,.mh-drop>a,.mh-drop>button,.mh-pin,.mh-seg :is(button,span){min-height:44px}
.mh-page-head h1{font-size:23px}
.mh-home{padding-top:2vh;gap:14px}
.mh-home h1{font-size:23px}
.mh-ask-row .mh-btn{padding:0 18px}
.mh-table thead{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
.mh-table :is(tr,td){display:block}
.mh-table tr{padding:10px 14px;border-top:1px solid var(--mh-line)}
.mh-table td{padding:3px 0;border:0}
.mh-table td:empty{display:none}
.mh-table td+td:not(:empty){display:flex;flex-wrap:wrap;align-items:center;gap:0 10px}
.mh-table td+td::before{content:attr(data-label);color:var(--mh-dim);min-width:6rem}
.mh-page[data-framed] [data-peer-frame]{margin:0 -14px -24px}
}
`;
}

// ---- render.ts
// AI-hint: MiOS Portal HTML renderers (pure strings, every value escaped), laid out like Cockpit: top bar with the machine switcher, sidebar with search and pinned services, cards and tables, and one clear state (loading, off, empty, error) for every page. Home is web search and AI chat; every other page is a topic ([portal.home].nav) and lists the services that belong to it.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/app.ts
// AI-functions: esc, dot, fmtUptime, fmtBytes, renderState, MACHINE_PAGES, findHost, tilesOf, renderHostList, drawer, renderNav, renderNavSearch, renderHead, renderShell, renderHomeNote, renderHomeMore, hitsOf, renderResults, renderChart, renderOverview, renderServices, renderStorage, renderNetwork, renderLogPicker, renderLog, renderTracing, renderAccounts, renderUpdates, renderModels, renderFiles, renderApps, renderTerminals, renderDesktops, renderDesktopOptions, renderIdeTiles, renderHosts, renderMachines, renderPeer, renderSection, renderBlockedFrame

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

function fmtBytes(n        )         {
  const units = ["B", "kB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
  return (n < 10 && i ? n.toFixed(1) : Math.round(n)) + " " + units[i];
}

/** An outbound link: same-origin paths and pages stay in the tab, anything else opens a new one. */
function anchor(href        , label        , cls = "", extra = "")         {
  if (!href) return "";
  const external = !/^(\/(?!\/)|#)/.test(href);
  return '<a class="' + esc(cls) + '" href="' + esc(href) + '"' + (external ? ' target="_blank" rel="noopener"' : "") + extra + ">" + esc(label) + "</a>";
}

/** The one way a page says it has nothing to show, and why. */
function renderState(kind                                       , title        , text = "", actions = "")         {
  return '<div class="mh-state ' + kind + '" data-state="' + kind + '"' + (kind === "error" ? ' role="alert"' : "") + '><h3>' + esc(title) + "</h3>" +
    (text ? "<p>" + esc(text) + "</p>" : "") + (actions ? '<div class="mh-actions">' + actions + "</div>" : "") + "</div>";
}

const VIA_LABEL                         = {
  serve: "tailnet HTTPS", public: "public host", "host-port": "host:port", localhost: "localhost",
  proxy: "via Portal", service: "mesh service",
};

function kv(k        , v         )         {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null || v === "" ? "-" : v) + "</code></div>";
}

/** The rows of a list from a probe: null means it did not answer, which is not the same as none. */
function table   (view      , rows            , what        , empty        , heads          , row                    )         {
  if (!rows) {
    return view.ready ? renderState("error", "The list of " + what + " could not be read.", "This machine did not answer in time. The page tries again by itself.")
      : renderState("loading", "Loading " + what + "...");
  }
  if (!rows.length) return renderState("empty", empty);
  return '<div class="mh-wrap"><table class="mh-table"><thead><tr>' + heads.map((h) => '<th scope="col">' + esc(h) + "</th>").join("") + "</tr></thead><tbody>" +
    rows.map((r) => "<tr>" + row(r).map((c, i) => '<td data-label="' + esc(heads[i]) + '">' + c + "</td>").join("") + "</tr>").join("") + "</tbody></table></div>";
}

/** The pages that show one machine; the others show the whole mesh. */
const MACHINE_PAGES = ["overview", "services", "storage", "network", "logs", "accounts", "updates"];

function findHost(view      , name        )                      {
  const k = name.toLowerCase();
  return view.hosts.find((h) => [h.name, h.label, h.dns.split(".")[0]].some((x) => x.toLowerCase() === k));
}

function tilesOf(view      , page = "")            {
  return view.groups.flatMap((g) => g.tiles).filter((t) => !page || t.page === page);
}

// ---------------------------------------------------------------- shell

/** The machine switcher's list: all machines, then every machine, the chosen one marked. */
function renderHostList(view      , place       )         {
  const row = (host        , on         , tone      , label        , sub        ) =>
    '<li><a class="mh-host-item" href="' + esc(routeHref(host, place.page)) + '"' + (on ? ' aria-current="true"' : "") + ">" + dot(tone) +
    "<span>" + esc(label) + "</span><small>" + esc(sub) + "</small></a></li>";
  const up = view.hosts.filter((h) => h.online).length;
  const chosen = place.host ? findHost(view, place.host) : undefined;
  return row("", !place.host, up ? "ok" : "muted", "All machines", up + " of " + view.hosts.length + " on") +
    view.hosts.map((h) => row(h.name, h === chosen, h.online ? (h.portalUp === false ? "warn" : "ok") : "muted", h.label,
      h.self ? "this machine" : !h.online ? "off" : h.kind === "windows" ? "Windows" : h.portalUp === false ? "Portal off" : "on")).join("");
}

/** What the menu button does: on a phone the sidebar is a drawer over the page, which then takes no input; else it folds away. */
function drawer(phone         , open         )                                                               {
  return { navOpen: phone && open, navHidden: !phone && !open, pageInert: phone && open };
}

function navLink(href        , label        , on = false, extra = "", cls = "")         {
  return '<li><a class="mh-nav-link' + cls + (on ? " active" : "") + '" href="' + esc(href) + '"' + extra + (on ? ' aria-current="page"' : "") + ">" + label + "</a></li>";
}

function navGroup(title        , items        )         {
  return items ? '<section class="mh-nav-group">' + (title ? "<h2>" + esc(title) + "</h2>" : "") + "<ul>" + items + "</ul></section>" : "";
}

/** A pinned service opens itself while it is up, else the page that says why it is off. */
function pinLink(t         )         {
  return t.off ? routeHref("", t.page, t.id) : t.primary.href;
}

/** The sidebar: pinned services, then the pages of [portal.home].nav under their groups, the open one marked. */
function renderNav(view      , place       )         {
  const pins = view.pins.map((id) => tilesOf(view).find((t) => t.id === id)).filter((t)               => Boolean(t));
  const groups           = [];
  for (const n of view.nav) if (!groups.includes(n.group || "")) groups.push(n.group || "");
  const section = (g        ) => navGroup(g, view.nav.filter((n) => (n.group || "") === g).map((n) =>
    navLink(routeHref(place.host, n.id), esc(n.label), n.id === place.page, ' data-nav="' + esc(n.id) + '"')).join(""));
  const pinned = navGroup("Pinned", pins.map((t) => navLink(pinLink(t), dot(t.off ? "bad" : t.tone) + esc(t.label), false,
    t.off ? "" : ' target="_blank" rel="noopener"', " mh-pinned")).join(""));
  return groups.map((g, i) => section(g) + (i ? "" : pinned)).join("");
}

/** What the sidebar search finds: pages, services (each on its own page) and machines. */
function renderNavSearch(view      , place       , query        )         {
  const q = query.trim().toLowerCase();
  const has = (...words          ) => words.join(" ").toLowerCase().includes(q);
  const label = (id        ) => (view.nav.find((n) => n.id === id) || { label: "" }).label;
  const out = navGroup("Pages", view.nav.filter((n) => has(n.label, n.id)).map((n) => navLink(routeHref(place.host, n.id), esc(n.label), n.id === place.page)).join("")) +
    navGroup("Services", tilesOf(view).filter((t) => has(t.label, t.id)).map((t) =>
      navLink(routeHref("", t.page, t.id), dot(t.off ? "bad" : t.tone) + esc(t.label) + "<small>" + esc(label(t.page)) + "</small>")).join("")) +
    navGroup("Machines", view.hosts.filter((h) => has(h.label, h.name, h.dns)).map((h) => navLink(routeHref(h.name, "overview"), dot(h.online ? "ok" : "muted") + esc(h.label))).join(""));
  return out || '<p class="mh-empty" data-state="empty">Nothing is called &ldquo;' + esc(query.trim()) + "&rdquo;.</p>";
}

function pinButton(view      , t                     )         {
  const on = Boolean(t && view.pins.includes(t.id));
  return t ? '<button class="mh-pin" type="button" data-act="pin" data-id="' + esc(t.id) + '" aria-pressed="' + on + '" aria-label="Pin ' + esc(t.label) + '">' + (on ? "Pinned" : "Pin") + "</button>" : "";
}

/** The page's machine and its way into Cockpit, which goes deeper; for AI chat, the chat itself. */
function renderHead(view      , place       )         {
  const n                      = view.nav.find((x) => x.id === place.page);
  if (n && n.id === "chat") {
    return tilesOf(view, "chat").map((t) => '<span class="mh-note">' + esc(t.label + (t.off ? " is off: " + t.off : "")) + '</span><span class="mh-spacer"></span>' + pinButton(view, t) + (t.off ? "" : anchor(t.primary.href, "Open in a new tab", "mh-btn"))).join("");
  }
  if (!n || !MACHINE_PAGES.concat("terminals", "files").includes(n.id)) return "";
  const self = onSelf(view, place);
  const cockpit = tilesOf(view).find((t) => t.id === "cockpit");
  let more = "";
  if (self && n.cockpit && cockpit) {
    more = cockpit.off ? '<small class="mh-note">Cockpit is off: ' + esc(cockpit.off) + "</small>"
      : anchor(cockpit.primary.href.replace(/\/$/, "") + n.cockpit, "Open in Cockpit", "mh-btn");
  }
  return '<span class="mh-note">' + esc(self ? view.self.label : "All machines") + '</span><span class="mh-spacer"></span>' + more;
}

/** Is this page about this machine? "All machines" of a lone machine is that machine. */
function onSelf(view      , place       )          {
  const h = place.host ? findHost(view, place.host) : undefined;
  return h ? h.self : !place.host && view.ready && view.hosts.length === 1;
}

function hostTitle(view      , place       )                                            {
  const up = view.hosts.filter((x) => x.online).length;
  if (!place.host) return { name: "All machines", sub: view.ready ? up + " of " + view.hosts.length + " on" : "loading", tone: up ? "ok" : "muted" };
  const h = findHost(view, place.host);
  return { name: h ? h.label : place.host, sub: h ? (h.online ? h.dns || h.address || "this machine" : "off") : "unknown", tone: h && h.online ? "ok" : "muted" };
}

/** The switcher button: which machine the pages show. */
function renderHostTitle(view      , place       )         {
  const t = hostTitle(view, place);
  return dot(t.tone) + '<span class="mh-hostname"><b>' + esc(t.name) + "</b><small>" + esc(t.sub) + '</small></span><span class="mh-caret" aria-hidden="true">&#9662;</span>';
}

/** The shell: top bar (menu button, machine switcher, session menu), the sidebar and one container per page. */
function renderShell(view      , place       )         {
  const pages = view.nav.map((n, i) => '<section class="mh-page" data-page="' + esc(n.id) + '"' + (n.id === place.page ? "" : " hidden") + ">" +
    (i ? '<header class="mh-page-head"><h1 tabindex="-1">' + esc(n.label) + '</h1><span class="mh-head" data-head="' + esc(n.id) + '"></span></header>' : "") +
    (n.id === "logs" ? persistent(n.id) : "") + '<div data-slot="' + esc(n.id) + '"></div>' + (n.id === "logs" ? "" : persistent(n.id)) + "</section>").join("");
  return '<div class="mh-shell" data-nav-open="false" data-nav-hidden="false"><a class="mh-skip" href="#mh-main" data-act="skip">Skip to the page</a>' +
    '<header class="mh-top">' +
    '<button class="mh-burger" type="button" data-act="nav-toggle" aria-label="Navigation" aria-expanded="false" aria-controls="mh-side">&#9776;</button>' +
    '<a class="mh-brand" href="' + esc(routeHref(place.host, view.nav.length ? view.nav[0].id : "")) + '">' + esc(view.title).replace(/OS$/, "<b>OS</b>") + "</a>" +
    '<details class="mh-menu mh-hostswitch"><summary data-host-title>' + renderHostTitle(view, place) + "</summary>" +
    '<div class="mh-drop"><h2>Show the pages of</h2><ul class="mh-hostlist">' + renderHostList(view, place) + "</ul></div></details>" +
    '<span class="mh-spacer"></span>' +
    '<details class="mh-menu mh-user"><summary aria-label="Session">' + esc(view.user || "user") + ' <span class="mh-caret" aria-hidden="true">&#9662;</span></summary><div class="mh-drop">' +
    '<div class="mh-seg" role="group" aria-label="Colors">' + [["dark", "Dark"], ["light", "Light"], ["auto", "Device"]].map(([v, l]) =>
      '<button type="button" data-act="mode" data-value="' + v + '" aria-pressed="false">' + l + "</button>").join("") + "</div>" +
    '<button type="button" data-act="install">Install app</button>' +
    '<a href="/portal/classic">Classic dashboard</a>' +
    '<a href="/portal/home.json" target="_blank" rel="noopener">Raw facts (JSON)</a>' +
    '<a href="/portal/logout" data-act="logout">Log out</a>' +
    "</div></details></header>" +
    '<nav class="mh-side" id="mh-side" aria-label="MiOS Portal">' +
    '<div class="mh-filter"><input type="search" data-act="nav-filter" placeholder="Search" aria-label="Search pages, services and machines" autocomplete="off"></div>' +
    '<div class="mh-nav">' + renderNav(view, place) + "</div></nav>" +
    '<div class="mh-scrim" data-act="nav-close"></div>' +
    '<main class="mh-main" id="mh-main" tabindex="-1">' + pages +
    '<section class="mh-page" data-page="@peer" hidden><header class="mh-page-head"><h1 tabindex="-1" data-peer-title></h1><span class="mh-head" data-peer-head></span></header>' +
    '<div data-peer-state></div><div class="mh-frame" data-peer-frame hidden></div></section>' +
    '<div class="mh-foot" data-foot></div></main>' +
    '<div class="mh-toast" data-toast role="status"></div></div>';
}

/** A browser refuses to show an http page inside an https one, so the pane links to it instead; "" when it may be framed. */
function renderBlockedFrame(src        , pageProtocol        )         {
  if (pageProtocol !== "https:" || !src.startsWith("http:")) return "";
  return renderState("empty", "This page opens in its own tab.", "It has no secure address on this machine, so the Portal cannot show it here.",
    '<a class="mh-btn primary" href="' + esc(src) + '" target="_blank" rel="noopener">Open</a>');
}

/** Containers a refresh never re-renders: typed text, live embeds and frames keep their state. */
function persistent(id        )         {
  if (id === "home") return HOME;
  if (id === "overview") return '<section class="mh-section" data-keep="status" data-self hidden><h2>Status and goals <span class="mh-badge" data-status-note></span></h2><div class="mh-grid" data-status-grid></div></section>';
  if (id === "logs") return '<div data-self><div data-log-pick></div><div data-log></div></div>';
  if (id === "apps") return '<div class="mh-section" data-keep="services"></div><div class="mh-section" data-keep="appsearch"></div>';
  if (id === "terminals") return '<div class="mh-dock" data-dock="terminals"></div>';
  if (id === "chat" || id === "settings") return '<div class="mh-frame tall" data-frame="' + id + '"></div>';
  return "";
}

function renderSection(title        , body        , doc = "")         {
  return '<section class="mh-section"><h2>' + esc(title) + "</h2>" + (doc ? '<p class="mh-doc">' + esc(doc) + "</p>" : "") + body + "</section>";
}

// ---------------------------------------------------------------- home: web search and AI chat

const HOME = '<div class="mh-home"><h1 tabindex="-1">Search the web or ask MiOS AI</h1>' +
  '<form class="mh-ask" data-act="ask" role="search"><div class="mh-seg" role="radiogroup" aria-label="Search the web or ask MiOS AI">' +
  '<label><input type="radio" name="mode" value="web" checked><span>Web search</span></label><label><input type="radio" name="mode" value="ai"><span>MiOS AI</span></label></div>' +
  '<div class="mh-ask-row"><input name="q" type="text" enterkeyhint="search" autocomplete="off" aria-label="Search the web"><button class="mh-btn primary" type="submit">Search</button></div></form>' +
  '<div data-home-note role="status"></div><div data-home-out hidden></div><div class="mh-frame" data-home-chat hidden></div><div data-home-more></div></div>';

/** Why the chosen way to ask is off, with the other one in reach; "" while it works. */
function renderHomeNote(view      , mode        )         {
  if (!view.ready) return "";
  if (mode === "ai") {
    const pipe = view.lanes.find((l) => l.key === "agent_pipe");
    return pipe && pipe.tone === "bad" ? renderState("off", "MiOS AI is off on " + view.self.label + ".", (pipe.unit && pipe.unit.reason) || "It does not answer.",
      '<button class="mh-btn" type="button" data-act="ask-mode" data-value="web">Search the web instead</button>' + anchor(routeHref(view.self.name, "models"), "AI models", "mh-btn")) : "";
  }
  const search = tilesOf(view).find((t) => t.id === "searxng");
  if (search && !search.off) return "";
  return renderState("off", "Web search is off on " + view.self.label + ".", search ? search.off : "It is not installed on this machine.",
    '<button class="mh-btn" type="button" data-act="ask-mode" data-value="ai">Ask MiOS AI instead</button>' + anchor(routeHref(view.self.name, "services"), "Services", "mh-btn"));
}

/** Under the input: pinned services, then what was asked before. */
function renderHomeMore(view      , recent          )         {
  const pins = view.pins.map((id) => tilesOf(view).find((t) => t.id === id)).filter((t)               => Boolean(t));
  return (pins.length ? renderSection("Pinned", '<div class="mh-chips">' + pins.map((t) => anchor(pinLink(t), t.label + (t.off ? " (off)" : ""), "mh-chip" + (t.off ? " off" : ""))).join("") + "</div>") : "") +
    '<section class="mh-section"><h2>Recent</h2>' + (recent.length ? '<ul class="mh-recent">' + recent.map((r, i) =>
      '<li><button type="button" data-act="recent" data-index="' + i + '"><small>' + (r.kind === "ai" ? "Chat" : "Search") + "</small><span>" + esc(r.q) + "</span></button></li>").join("") + "</ul>" +
      '<div class="mh-actions"><button class="mh-btn" type="button" data-act="recent-clear">Clear</button>' + anchor(routeHref("", "chat"), "All chats", "mh-btn") + "</div>"
      : '<p class="mh-empty" data-state="empty">Your searches and chats in this browser will be listed here.</p>') + "</section>";
}

/** The results a person can open: http(s) addresses only. */
function hitsOf(o               )                           {
  return o.results.filter((r) => /^https?:\/\//i.test(String(r.url || ""))).slice(0, 10);
}

function renderResults(o               )         {
  const all = "/portal/search?q=" + encodeURIComponent(o.q);
  if (o.state === "loading") return renderState("loading", "Searching the web...");
  if (o.state === "error") return renderState("error", "The web search did not answer.", "Try again in a moment.", anchor(routeHref("", "services"), "Services", "mh-btn"));
  const hits = hitsOf(o);
  if (!hits.length) return renderState("empty", "Nothing was found for “" + o.q + "”.", "Try other words.");
  return '<section class="mh-section"><h2>Results for ' + esc(o.q) + '</h2><ol class="mh-results">' + hits.map((r) =>
    "<li>" + anchor(r.url, r.title || r.url) + "<small>" + esc(String(r.url).replace(/^https?:\/\//i, "").split(/[/?#]/)[0]) + "</small>" + (r.content ? "<p>" + esc(r.content) + "</p>" : "") + "</li>").join("") +
    '</ol><div class="mh-actions"><a class="mh-btn" href="' + esc(all) + '" target="_blank" rel="noopener">All results</a></div></section>';
}

// ---------------------------------------------------------------- services

function linkLabel(l      )         {
  return VIA_LABEL[l.via] || l.via;
}

function tile(view      , t         )         {
  const extra = t.alternates.map((l) => anchor(l.href, linkLabel(l))).join("");
  return '<div class="mh-card' + (t.off ? " down" : "") + '" data-app="' + esc(t.id) + '"><h3>' + dot(t.off ? "bad" : t.tone) + '<span class="mh-t">' + esc(t.label) + "</span>" + pinButton(view, t) + "</h3>" +
    (t.off ? '<p class="mh-off"><b>Off.</b> ' + esc(t.off) + "</p>" : "") +
    '<div class="mh-meta"><span>:' + esc(t.port) + "</span>" + badge(linkLabel(t.primary)) + (t.requireAuth ? badge("login") : "") +
    (t.ms != null && !t.off ? "<span>" + esc(t.ms) + " ms</span>" : "") + "</div>" +
    '<div class="mh-actions">' + anchor(t.primary.href, t.off ? "Try it anyway" : "Open", t.off ? "mh-btn" : "mh-btn primary") + "</div>" +
    (extra && !t.off ? '<div class="mh-links">' + extra + "</div>" : "") + "</div>";
}

/** The services that live on this page. */
function placed(view      , page        , title        )         {
  const mine = tilesOf(view, page);
  return mine.length ? renderSection(title, '<div class="mh-grid">' + mine.map((t) => tile(view, t)).join("") + "</div>") : "";
}

function renderApps(view      )         {
  if (!view.ready) return renderState("loading", "Loading apps...");
  return view.groups.map((g) => ({ ...g, tiles: g.tiles.filter((t) => t.page === "apps") })).filter((g) => g.tiles.length)
    .map((g) => renderSection(g.label, '<div class="mh-grid">' + g.tiles.map((t) => tile(view, t)).join("") + "</div>", g.doc)).join("");
}

function renderFiles(view      )         {
  if (!view.ready) return renderState("loading", "Loading files and repositories...");
  return placed(view, "files", "Files, code and repositories") || renderState("empty", "No file or code service is set up on this machine.");
}

// ---------------------------------------------------------------- one machine

/** Counters between two facts as one sample: CPU %, memory %, and bytes per second; null without a usable pair. */
function sampleOf(prev                                    , t        , h           )                {
  const dt = prev ? t - prev.t : 0;
  const a = prev ? prev.h : {};
  if (dt <= 0 || !a.cpu_ticks || !h.cpu_ticks || h.cpu_ticks[1] <= a.cpu_ticks[1]) return null;
  const rate = (x                   , y                   ) => (x && y ? Math.max(0, y[0] + y[1] - x[0] - x[1]) / dt : 0);
  const cpu = (100 * (h.cpu_ticks[0] - a.cpu_ticks[0])) / (h.cpu_ticks[1] - a.cpu_ticks[1]);
  return { t, cpu: Math.round(Math.min(100, Math.max(0, cpu))), mem: h.mem_used_pct || 0,
    net: rate(a.net_bytes, h.net_bytes), disk: rate(a.disk_bytes, h.disk_bytes) };
}

/** One measure over time: a line from zero, its value now in words, and each value for the pointer. */
function renderChart(title        , samples          , key                                )         {
  const pct = key === "cpu" || key === "mem";
  const fmt = (n        ) => (pct ? n + "%" : fmtBytes(n) + "/s");
  const head = (now        ) => '<div class="mh-chart-head"><b>' + esc(title) + "</b><span data-readout>" + esc(now) + "</span></div>";
  if (samples.length < 2) return '<div class="mh-chart">' + head(samples.length ? fmt(samples[0][key]) : "") + '<p class="mh-empty" data-state="loading">The graph starts with the next update.</p></div>';
  const v = samples.map((s) => s[key]);
  const top = pct ? 100 : Math.max(1, ...v) * 1.1;
  const t0 = samples[0].t, span = samples[samples.length - 1].t - t0 || 1;
  const pts = samples.map((s) => (((s.t - t0) / span) * 300).toFixed(1) + "," + (58 - (s[key] / top) * 54).toFixed(1));
  const now = fmt(v[v.length - 1]);
  return '<div class="mh-chart" data-now="' + esc(now) + '" data-values="' + esc(samples.map((s) => fmt(s[key]) + " at " + new Date(s.t * 1000).toTimeString().slice(0, 5)).join("|")) + '">' + head(now) +
    '<svg viewBox="0 0 300 60" preserveAspectRatio="none" role="img" aria-label="' + esc(title + ", last " + Math.max(1, Math.round(span / 60)) + " minutes: now " + now + ", highest " + fmt(Math.max(...v))) + '">' +
    '<path class="mh-area" d="M0,58L' + pts.join("L") + 'L300,58Z"></path><path class="mh-line" d="M' + pts.join("L") + '"></path></svg></div>';
}

function meter(label        , pct                           , text        )         {
  if (pct == null) return '<div class="mh-meter"><b>' + esc(label) + "</b><span>" + esc(text) + "</span></div>";
  const tone = pct >= 95 ? " bad" : pct >= 90 ? " warn" : "";
  return '<div class="mh-meter' + tone + '"><b>' + esc(label) + "</b><span>" + esc(text) + '</span><progress max="100" value="' + esc(pct) + '" aria-label="' + esc(label) + '">' + esc(pct) + "%</progress></div>";
}

function renderOverview(view      , samples           = [])         {
  if (!view.ready) return renderState("loading", "Loading this machine...");
  const h = view.host;
  const health = view.notices.length
    ? '<ul class="mh-notices">' + view.notices.map((n) => "<li>" + dot(n.tone) + "<span>" + esc(n.text) + "</span>" + (n.page === "overview" ? "" : anchor(routeHref(view.self.name, n.page), "Show")) + "</li>").join("") + "</ul>"
    : '<p class="mh-ok">' + dot("ok") + "This machine is running well.</p>";
  const card = (title        , body        , wide = "") => '<section class="mh-card' + wide + '"><h2>' + esc(title) + "</h2>" + body + "</section>";
  return '<div class="mh-grid wide">' + card("Health", health) +
    card("Usage", meter("Memory", h.mem_used_pct, h.mem_used_pct != null ? h.mem_used_pct + "% of " + (h.mem_total_gb != null ? h.mem_total_gb + " GB" : "?") : "not known") +
      (h.swap_used_pct ? meter("Swap", h.swap_used_pct, h.swap_used_pct + "%") : "") + meter("Load", null, h.load ? h.load.join(" ") + (h.cpu ? " on " + h.cpu + " CPUs" : "") : "not known")) +
    card("System information", kv("Name", view.self.label) + kv("Address", view.self.dns || view.self.address) + kv("Model", h.model) + kv("Processor", h.cpu_model) +
      kv("System", h.os) + kv("Kernel", h.kernel) + kv("Running for", fmtUptime(h.uptime_s))) +
    '<section class="mh-card" data-fill="config"><h2>Configuration</h2>' + renderState("loading", "Loading...") + "</section>" +
    card("Graphs", '<div class="mh-charts">' + renderChart("Processor", samples, "cpu") + renderChart("Memory", samples, "mem") +
      renderChart("Network", samples, "net") + renderChart("Disk", samples, "disk") + "</div>", " full") + "</div>" + placed(view, "overview", "Administration");
}

/** Every [units] service, off ones with their reason, then the containers. */
function renderServices(view      )         {
  const rest = (view.failed || []).filter((u) => !view.units.some((r) => r.unit === u));
  const rank = (u         ) => ["bad", "warn", "ok", "muted"].indexOf(u.tone);
  const units = view.units.slice().sort((a, b) => rank(a) - rank(b));
  const state = (tone      , text        ) => dot(tone) + " " + badge(text, tone);
  return (rest.length ? renderSection("Stopped with an error", '<ul class="mh-notices">' + rest.map((u) => "<li>" + dot("bad") + "<code>" + esc(u) + "</code></li>").join("") + "</ul>") : "") +
    renderSection("Services", table(view, view.ready ? units : null, "services", "No service is listed in the MiOS configuration.", ["Service", "State", "Details"], (u) =>
      ["<b>" + esc(u.key.replace(/_/g, " ")) + "</b><br><code>" + esc(u.unit) + "</code>", state(u.tone, u.reason && u.tone !== "bad" ? "off" : u.active === "failed" ? "failed" : u.active), esc(u.reason || u.desc)])) +
    renderSection("Containers", table(view, view.containers, "containers", "No containers run on this machine.", ["Container", "State", "Image", "Ports"], (c) =>
      ["<b>" + esc(c.name) + "</b>", state(c.state === "running" ? "ok" : "muted", c.state === "running" ? "running" : "off (" + (c.state || "unknown") + ")"), "<code>" + esc(c.image) + "</code>", esc(c.ports.join(", ") || "-")])) +
    placed(view, "services", "Tools");
}

function renderStorage(view      )         {
  return renderSection("File systems", table(view, view.volumes, "file systems", "No file system is listed.", ["Mounted at", "Used", "Size", "Device"], (v) =>
    ["<b>" + esc(v.mount) + "</b>", v.used_pct == null ? (v.network ? "network storage" : "-") : meter("", v.used_pct, v.used_pct + "%"), v.size_gb == null ? "-" : esc(v.size_gb) + " GB",
      "<code>" + esc(v.source) + "</code> " + badge(v.type)])) + placed(view, "storage", "Shared storage");
}

function renderNetwork(view      )         {
  return renderSection("Interfaces", table(view, view.network, "network interfaces", "No network interface is listed.", ["Interface", "State", "Addresses", "Received", "Sent"], (n) =>
    ["<b>" + esc(n.name) + "</b>", dot(n.state === "up" ? "ok" : "muted") + " " + esc(n.state) + (n.speed_mbps ? ", " + esc(n.speed_mbps) + " Mb/s" : ""),
      n.addresses.map((a) => "<code>" + esc(a) + "</code>").join("<br>") || "-", esc(fmtBytes(n.rx)), esc(fmtBytes(n.tx))])) +
    renderSection("Published on the tailnet", view.published.length ? '<ul class="mh-notices">' + view.published.map((p) => "<li>" + dot("ok") + "<span>" + esc(p.label) + "</span>" + anchor(p.href, p.href.replace("https://", "")) + "</li>").join("") + "</ul>"
      : view.ready ? renderState("empty", "This machine publishes no page on the tailnet.") : renderState("loading", "Loading..."), "Addresses other machines can open.") + placed(view, "network", "Network services");
}

/** The services whose log can be read; null while they load. */
function renderLogPicker(list                    , port        )         {
  if (!list) return renderState("loading", "Loading the list of services...");
  if (!list.length) return renderState("empty", "No service on this machine keeps a log the Portal can read.");
  return '<label class="mh-form">Service <select data-act="log-pick"><option value="">Choose a service</option>' + list.map((s) =>
    '<option value="' + esc(s.port) + '"' + (String(s.port) === port ? " selected" : "") + ">" + esc(s.name + (s.ok ? "" : " (off)")) + "</option>").join("") + "</select></label>";
}

function renderLog(state                                     , d                          = {})         {
  if (state === "idle") return renderState("empty", "Choose a service to read its latest log lines.");
  if (state === "loading") return renderState("loading", "Reading the log...");
  if (state === "error") return renderState("error", "The log could not be read.", "Choose the service again to try once more.");
  const about = kv("Address", d.url) + kv("Container", d.container) + kv("State", d.state) + kv("Image", d.image);
  return '<section class="mh-card full"><h2>' + dot(d.ok ? "ok" : "bad") + " " + esc(d.name) + "</h2>" + about +
    (d.logs ? '<pre tabindex="0" aria-label="Log">' + esc(d.logs) + "</pre>" : renderState("empty", "This service keeps no container log.", d.container ? "" : "It is not a container. Its log is in the system journal, which Cockpit shows.")) + "</section>";
}

function renderTracing(view      )         {
  return placed(view, "logs", "Tracing");
}

function renderAccounts(view      )         {
  return renderSection("Accounts", table(view, view.accounts, "accounts", "No account is listed.", ["Account", "Name", "May administer", "Use"], (a) =>
    ["<b>" + esc(a.name) + "</b>" + (a.name === view.user ? " " + badge("you", "ok") : ""), esc(a.full || "-"), a.admin ? "Yes" : "No", esc(a.role)]), "Who can sign in to this machine.") +
    placed(view, "accounts", "Sign-in");
}

function renderUpdates(view      )         {
  const s = view.spec;
  if (s === undefined) return renderState("loading", "Loading the installed version...");
  if (s === null) return renderState("error", "The installed version could not be read.", "The page tries again by itself.");
  const card = (title        , body        ) => '<section class="mh-card"><h2>' + esc(title) + "</h2>" + body + "</section>";
  const next = s.staged_image ? "<p>" + dot("warn") + " An update is ready. It starts with the next restart.</p>" + kv("Image", s.staged_image)
    : s.bootc_state === "booted" ? '<p class="mh-ok">' + dot("ok") + "No update is waiting.</p>"
    : renderState("empty", "This machine does not update as an image.", "Its state is: " + s.bootc_state + ".");
  return '<div class="mh-grid wide">' + card("Updates", next) +
    card("Installed now", kv("MiOS", s.mios_version) + kv("System", s.os_version) + kv("Image", s.booted_image || s.image_ref) + kv("Digest", s.booted_digest) + kv("Source", (s.git_branch ? s.git_branch + " " : "") + (s.git_head || "").slice(0, 12))) +
    card("Version to go back to", s.rollback_image ? kv("Image", s.rollback_image) : renderState("empty", "There is no earlier version on this machine.")) + "</div>" + placed(view, "updates", "Tools");
}

function renderModels(view      )         {
  return renderSection("AI models on this machine", table(view, view.ready ? view.lanes : null, "AI models", "No AI lane is set up in the MiOS configuration.", ["Lane", "State", "Models", "Answers in"], (l) =>
    ["<b>" + esc(l.label) + "</b>", dot(l.tone) + " " + badge(l.tone === "ok" ? "on" : "off", l.tone) + (l.tone !== "ok" ? " " + esc((l.unit && l.unit.reason) || "Nothing answers on port " + l.port + ".") : ""),
      "<code>" + esc(l.models.slice(0, 4).join(", ") || "-") + "</code>", l.ms == null || l.tone !== "ok" ? "-" : esc(l.ms) + " ms"])) +
    renderSection("Agents and nodes", '<div class="mh-grid" data-fill="swarm">' + renderState("loading", "Loading agents...") + "</div>") + placed(view, "models", "Dashboards");
}

// ---------------------------------------------------------------- terminals and desktops

function snapshotBanner(view      )         {
  const t = view.terminals;
  if (t.state === "ok" || t.state === "loading") return "";
  const why                         = {
    absent: "No session inventory is published for this account yet: mios-portal-sessions.timer (a user unit) publishes it.",
    stale: "The session inventory is stale; mios-portal-sessions.timer last published it " + (t.age_s == null ? "a while" : Math.round(t.age_s) + " s") + " ago.",
  };
  return '<div class="mh-banner">' + esc(why[t.state] || "Session inventory " + t.state + ": " + t.detail) + "</div>";
}

function renderTerminals(view      )         {
  if (!view.ready) return renderState("loading", "Loading terminals...");
  const t = view.terminals;
  const local = t.local.length
    ? '<div class="mh-grid">' + t.local.map((x) => '<div class="mh-card' + (x.off ? " down" : "") + '" data-app="' + esc(x.key) + '"><h3>' + dot(x.off ? "muted" : x.tone) + '<span class="mh-t">' + esc(x.label) + "</span>" +
      pinButton(view, tilesOf(view).find((p) => p.id === x.key)) + "</h3>" +
      (x.off ? '<p class="mh-off"><b>Off.</b> ' + esc(x.off) + "</p></div>" : '<div class="mh-meta"><span>:' + esc(x.port) + "</span></div>" +
      '<div class="mh-actions"><button class="mh-btn primary" type="button" data-act="term-embed" data-src="' + esc(x.embed) + '" data-title="' + esc(x.label) + '">Open here</button>' +
      anchor(x.embed, "New tab", "mh-btn", ' target="_blank" rel="noopener"') + "</div></div>")).join("") + "</div>"
    : renderState("empty", "No browser terminal is declared on this machine.");
  const nodes = t.nodes.length
    ? '<div class="mh-grid">' + t.nodes.map((n) => '<div class="mh-card' + (n.online ? "" : " off") + '"><h3>' + dot(n.online ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span>" +
      (n.local ? badge("this machine") : "") + badge(n.sessions.length + (n.sessions.length === 1 ? " session" : " sessions")) + "</h3>" +
      (n.error ? '<div class="mh-warning">' + esc(n.error) + "</div>" : "") +
      (n.sessions.length ? '<ul class="mh-sessions">' + n.sessions.map((s) => "<li>" + dot(s.unavailable ? "muted" : s.attached ? "ok" : "warn") +
        "<code>" + esc(s.name) + "</code>" + badge(s.windows + (s.windows === 1 ? " window" : " windows")) + (s.attached ? badge("attached", "ok") : "") +
        (s.unavailable ? badge(s.unavailable) : "") + "</li>").join("") + "</ul>" : '<p class="mh-empty">No tmux-os sessions.</p>') +
      '<div class="mh-actions">' + (n.local && n.web ? '<button class="mh-btn primary" type="button" data-act="term-embed" data-src="' + esc(n.web) + '" data-title="' + esc(n.name) + '">Web terminal</button>' : anchor(n.web, "Web terminal", "mh-btn primary")) +
      anchor(n.ssh, "SSH app", "mh-btn") + (n.local ? "" : anchor(n.portal, "Portal", "mh-btn")) + "</div></div>").join("") + "</div>"
    : renderState("empty", "No terminal session is listed on any machine.");
  return snapshotBanner(view) +
    renderSection("This machine", local, "A browser terminal opens the remote logon, then the MiOS session selector (tmux-os sessions, apps and TUIs on every machine).") +
    renderSection("Sessions on all machines", nodes, "tmux-os sessions the global selector lists on each machine; attach from that machine's web terminal or SSH.");
}

function desktopHost(h         , open         )         {
  return '<details class="mh-card mh-hostcard' + (h.online ? "" : " off") + '" data-desktop-host="' + esc(h.name) + '"' + (open ? " open" : "") + ">" +
    "<summary><h3>" + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" + badge(h.kind === "windows" ? "Windows" : h.self ? "this machine" : "MiOS") + "</h3>" +
    '<div class="mh-meta"><span>' + esc(h.dns || h.address || "") + "</span></div></summary>" +
    '<div data-desktop-slot="' + esc(h.name) + '"><p class="mh-empty" data-state="loading">' + (open ? "Loading sessions..." : "Open to list its sessions.") + "</p></div></details>";
}

function renderDesktops(view      )         {
  if (!view.ready) return renderState("loading", "Loading desktops...");
  const d = view.desktops;
  const sys = d.systems.length || d.nested.length
    ? '<div class="mh-grid">' + d.systems.map((s) => '<div class="mh-card' + (s.ready ? "" : " off") + '"><h3>' + dot(s.ready ? "ok" : "muted") + '<span class="mh-t">' + esc(s.label) + "</span></h3>" +
        '<div class="mh-meta">' + (s.remote ? badge("remote") : badge("local")) + (s.operator ? badge("operator") : "") + "</div>" + (s.error ? '<div class="mh-warning">' + esc(s.error) + "</div>" : "") + "</div>").join("") +
      d.nested.map((n) => '<div class="mh-card"><h3>' + dot("ok") + '<span class="mh-t">' + esc(n.seat) + "</span>" + badge(n.user) + "</h3>" + kv("Target", n.target) + kv("Sessions", n.sessions.map((s) => s.name).join(", ")) + "</div>").join("") + "</div>"
    : renderState("empty", "No desktop session is listed on this machine.");
  const note = d.remote_sessions ? "" : '<div class="mh-banner info">The [remote.sessions] catalogue is not on this host: Windows hosts still offer their live console stream and RDP options.</div>';
  return note + renderSection("Open a desktop", '<div class="mh-actions" data-delivery></div><div class="mh-grid wide">' + d.hosts.map((h) => desktopHost(h, h.self)).join("") + "</div>",
    "Each opens in its default app (Remote Desktop, Moonlight, Steam) or in the browser. The other machine asks for the password.") +
    renderSection("Sessions on this machine", sys) + placed(view, "desktops", "Desktop gateway");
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
    (h.self ? badge("this machine", "ok") : "") + "</h3>" +
    (h.online ? "" : '<p class="mh-off"><b>Off.</b> It is switched off or out of reach.</p>') +
    (h.portalUp === false ? '<p class="mh-off"><b>Portal off.</b> Its Portal does not answer.</p>' : "") +
    kv("Address", h.dns || h.address) + kv("System", h.os) +
    '<div class="mh-actions">' + anchor(routeHref(h.name, h.kind === "windows" ? "desktops" : "overview"), "Show", "mh-btn primary", ' aria-label="Show ' + esc(h.label) + '"') +
    (h.online ? anchor(h.terminal, "Terminal", "mh-btn") + anchor(h.ssh, "SSH", "mh-btn") : "") + "</div></div>";
}

function renderHosts(view      )         {
  if (!view.ready) return renderState("loading", "Loading machines...");
  const mios = view.hosts.filter((h) => h.kind === "mios");
  const win = view.hosts.filter((h) => h.kind === "windows");
  return renderSection("Blades and nodes", mios.length ? '<div class="mh-grid">' + mios.map(hostCard).join("") + "</div>" : renderState("empty", "No MiOS machine is listed.")) +
    (win.length ? renderSection("Windows machines", '<div class="mh-grid">' + win.map(hostCard).join("") + "</div>") : "");
}

/** A machine page while all machines are chosen: the machines themselves, or the choice of one. */
function renderMachines(view      , page        )         {
  if (page === "overview" || !view.ready) return renderHosts(view);
  const label = (view.nav.find((n) => n.id === page) || { label: page }).label;
  return renderState("empty", "Choose a machine", label + " shows one machine at a time.",
    view.hosts.filter((h) => h.kind === "mios" && h.online).map((h) => anchor(routeHref(h.name, page), h.label, "mh-btn")).join(""));
}

/** Another machine's page: why it cannot be shown and the ways left, or "" when that machine's own Portal shows it here. */
function renderPeer(view      , place       , frame        )         {
  const h = findHost(view, place.host);
  const label = (view.nav.find((n) => n.id === place.page) || { label: place.page }).label;
  if (!view.ready) return renderState("loading", "Loading " + place.host + "...");
  const back = anchor(routeHref("", "overview"), "All machines", "mh-btn");
  if (!h) return renderState("error", "No machine is called “" + place.host + "”.", "It may have been renamed or taken out of the network.", back);
  if (!h.online) return renderState("off", h.label + " is off.", "It is switched off or out of reach. Its pages come back when it does.", back);
  if (h.kind === "windows") {
    return place.page === "desktops" ? '<div class="mh-actions" data-delivery></div>' + desktopHost(h, true)
      : renderState("off", label + " is not available on " + h.label + ".", "It runs Windows, without a MiOS Portal of its own.", anchor(routeHref(h.name, "desktops"), "Remote desktops", "mh-btn primary") + back);
  }
  const ways = anchor(h.terminal, "Terminal", "mh-btn") + anchor(h.ssh, "SSH", "mh-btn");
  if (h.portalUp === false) return renderState("off", "The Portal on " + h.label + " does not answer.", "The machine is on. Sign in to it another way, or wait until its Portal is back.", ways + back);
  if (frame) return "";
  return renderState("empty", h.label + " opens in its own tab.", "Its pages can be shown here when both Portals are opened by their tailnet name over https.",
    anchor(h.portal ? h.portal + routeHref("", place.page) : "", "Open " + label, "mh-btn primary") + ways);
}

// ---- app.ts
// AI-hint: MiOS Portal browser entry: renders the shell at once from #mh-boot, polls GET /portal/home.json every [portal.home].refresh_s (paused while hidden) and shows the page in the address (#/page, #/@machine/page): search and chat on Home (/portal/search, the /v1 chat pane), one topic per page, another machine's own Portal in a frame. Keeps the last page, machine, pins, colors and recent questions in this browser, and the existing Portal features: status.js, configuration, agents, logs, app search, terminals, Open WebUI, the configurator, PWA install, logout.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/share/mios/portal/home.js
// AI-functions: bootPortalHome

const RENDERERS                                                   = {
  overview: renderOverview, services: renderServices, storage: renderStorage, network: renderNetwork, logs: renderTracing, accounts: renderAccounts,
  updates: renderUpdates, files: renderFiles, models: renderModels, apps: renderApps, terminals: renderTerminals, desktops: renderDesktops,
};
const FOCUSABLE = "a[href],button,summary,select,input,[tabindex]";
const RECENT_MAX = 8;
/** Shown inside another machine's Portal: that one has the bar, the sidebar and the memory. */
const embedded = typeof window !== "undefined" && window.parent !== window;

function q(sel        , root             = document)                     {
  return root.querySelector(sel)                      ;
}

function store(key        , value         )         {
  try {
    if (value !== undefined) window.localStorage.setItem("mios.portal." + key, value);
    return window.localStorage.getItem("mios.portal." + key) || "";
  } catch (_e) {
    return value || "";
  }
}

function stored   (key        )             {
  try {
    const v = JSON.parse(store(key));
    return Array.isArray(v) ? v : null;
  } catch (_e) {
    return null;
  }
}

/** Tell a screen reader, and unless quiet show it for a moment too. */
function toast(text        , quiet = false)       {
  const t = q("[data-toast]");
  if (!t) return;
  t.textContent = text;
  t.classList.toggle("open", !quiet);
  window.setTimeout(() => t.classList.remove("open"), 2600);
}

async function getJson(url        )                                          {
  const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
  if (r.status === 401) {
    window.location.href = "/login";
    return null;
  }
  return r.ok ? ((await r.json())                           ) : null;
}

/** Replace a part of the page only when it changed, and keep the keyboard where it was. */
function paint(el                    , html        )       {
  if (!el || (el                                  ).mhHtml === html) return;
  const at = el.contains(document.activeElement) ? Array.from(el.querySelectorAll(FOCUSABLE)).indexOf(document.activeElement           ) : -1;
  el.innerHTML = html;
  (el                                  ).mhHtml = html;
  if (at >= 0) (el.querySelectorAll(FOCUSABLE)[at]                           )?.focus({ preventScroll: true });
}

function setStyle(boot      , px        )       {
  let el = document.getElementById("mh-style");
  if (!el) {
    el = document.createElement("style");
    el.id = "mh-style";
    document.head.appendChild(el);
  }
  const css = homeCss(px, boot.glass);
  if (el.textContent !== css) el.textContent = css;
}

/** Colors: the person's choice, else [theme].mode; "auto" follows the device. */
function setMode(boot      , given = "")       {
  const mode = given || (embedded ? "auto" : store("mode") || boot.mode || "dark");
  const light = mode === "light" || (mode === "auto" && window.matchMedia("(prefers-color-scheme:light)").matches);
  document.documentElement.setAttribute("data-theme", light ? "light" : "dark");
  document.querySelectorAll("[data-act=mode]").forEach((b) => b.setAttribute("aria-pressed", String(b.getAttribute("data-value") === mode)));
  q("meta[name=theme-color]")?.setAttribute("content", getComputedStyle(document.body).backgroundColor);
  document.querySelectorAll("[data-home-chat] iframe").forEach((f) => tintChat(f                     ));
  document.querySelectorAll("[data-peer-frame] iframe").forEach((f) => tellPeer(f                     ));
}

/** Another machine's page in the frame takes the colors chosen here. */
function tellPeer(f                   )       {
  if (f.src) f.contentWindow?.postMessage({ mios: "mode", mode: document.documentElement.getAttribute("data-theme") }, new URL(f.src).origin);
}

function isPhone(s           )          {
  return window.matchMedia("(max-width:" + s.view.phone_max_px + "px)").matches;
}

/** On a phone the sidebar is a drawer over the page; on a wide screen the button folds it away for good. */
function setDrawer(s           , open         )       {
  const shell = q(".mh-shell");
  const burger = q("[data-act=nav-toggle]");
  const side = q("#mh-side");
  const main = q("#mh-main");
  if (!shell || !burger || !side || !main) return;
  const phone = isPhone(s);
  const next = drawer(phone, open);
  const was = shell.getAttribute("data-nav-open") === "true";
  if (!phone) store("nav", open ? "" : "hidden");
  shell.setAttribute("data-nav-open", String(next.navOpen));
  shell.setAttribute("data-nav-hidden", String(next.navHidden));
  burger.setAttribute("aria-expanded", String(open));
  main.inert = next.pageInert;
  if (phone && open) side.querySelector             (".mh-nav a")?.focus();
  else if (phone && was) burger.focus();
}

function navShown(s           )          {
  return isPhone(s) ? q(".mh-shell")?.getAttribute("data-nav-open") === "true" : store("nav") !== "hidden";
}

/** The other machine whose page is open, or null for this one and for all machines. */
function peerOf(s           )                                       {
  if (!s.place.host || s.place.page === (s.view.nav[0] || { id: "" }).id) return null;
  const host = findHost(s.view, s.place.host);
  return host && host.self ? null : { host };
}

function paintNav(s           )       {
  const input = q("[data-act=nav-filter]")                           ;
  const text = input ? input.value : "";
  paint(q(".mh-nav"), text.trim() ? renderNavSearch(s.view, s.place, text) : renderNav(s.view, s.place));
}

function renderChrome(s           )       {
  paintNav(s);
  paint(q("[data-host-title]"), renderHostTitle(s.view, s.place));
  paint(q(".mh-hostlist"), renderHostList(s.view, s.place));
  paint(q('[data-head="' + s.place.page + '"]'), renderHead(s.view, s.place));
  const item = s.view.nav.find((n) => n.id === s.place.page);
  const host = s.place.host ? findHost(s.view, s.place.host) : undefined;
  document.title = [item ? item.label : "", host ? host.label : "", s.view.title].filter(Boolean).join(" - ");
}

function renderPage(s           )       {
  const id = s.place.page;
  const page = q('.mh-page[data-page="' + id + '"]');
  if (peerOf(s)) { showPeer(s); return; }
  const all = MACHINE_PAGES.includes(id) && !onSelf(s.view, s.place);
  page?.toggleAttribute("data-all", all);
  const slot = q('[data-slot="' + id + '"]');
  if (id === "home") paintHome(s);
  if (id === "logs") paintLogs(s);
  const fn = RENDERERS[id];
  if (!slot || !(fn || all)) return;
  const open = Array.from(slot.querySelectorAll("details[data-desktop-host]")).filter((d) => d.hasAttribute("open")).map((d) => d.getAttribute("data-desktop-host"));
  paint(slot, all ? renderMachines(s.view, id) : fn(s.view, s.samples));
  if (id === "overview") fillConfig(s);
  if (id === "models") fillSwarm(s);
  if (id === "apps") { fillServices(s); fillAppSearch(); }
  if (id === "desktops") {
    slot.querySelectorAll("details[data-desktop-host]").forEach((d) => {
      if (open.includes(d.getAttribute("data-desktop-host"))) d.setAttribute("open", "");
    });
    loadOpenDesktops(s);
  }
}

function loadOpenDesktops(s           )       {
  renderDelivery(s);
  document.querySelectorAll(".mh-page:not([hidden]) details[data-desktop-host][open]").forEach((d) => void loadDesktops(s, d.getAttribute("data-desktop-host") || ""));
}

/** Another machine: its own Portal in a frame, signed in there; or the reason it cannot be shown. */
function showPeer(s           )       {
  const peer = peerOf(s);
  const box = q("[data-peer-frame]");
  if (!peer || !box) return;
  const host = peer.host;
  const label = (s.view.nav.find((n) => n.id === s.place.page) || { label: "" }).label;
  const src = host && host.online && host.portalUp !== false && host.kind === "mios" ? frameHref(host.portal, s.place.page, window.location, s.view.suffix) : "";
  const title = q("[data-peer-title]");
  if (title) title.textContent = label;
  paint(q("[data-peer-head]"), '<span class="mh-note">' + esc(host ? host.label : s.place.host) + "</span>");
  const why = renderPeer(s.view, s.place, src);
  paint(q("[data-peer-state]"), why);
  box.hidden = Boolean(why);
  q('.mh-page[data-page="@peer"]')?.toggleAttribute("data-framed", !why);
  if (why) { loadOpenDesktops(s); return; }
  let f = box.querySelector("iframe");
  if (!f) {
    f = document.createElement("iframe");
    box.appendChild(f);
  }
  f.title = label + " on " + (host ? host.label : "");
  if (f.getAttribute("src") !== src) f.src = src;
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

function go(s           , place       , moveFocus = true)       {
  s.place = embedded ? { ...place, host: s.view.self.name } : place;
  const filter = q("[data-act=nav-filter]")                           ;
  if (filter && moveFocus) filter.value = "";
  const open = peerOf(s) ? "@peer" : place.page;
  document.querySelectorAll(".mh-page").forEach((p) => { (p               ).hidden = p.getAttribute("data-page") !== open; });
  renderChrome(s);
  renderPage(s);
  loadFeeds(s);
  document.querySelectorAll("details.mh-menu[open]").forEach((d) => d.removeAttribute("open"));
  if (isPhone(s)) setDrawer(s, false);
  if (place.page === "chat" && !peerOf(s)) openFrame("chat", s.view.chat, "Loading MiOS AI...");
  if (place.page === "settings" && !peerOf(s)) openFrame("settings", "/portal/configurator", "");
  if (moveFocus) {
    q('.mh-page[data-page="' + open + '"] h1')?.focus({ preventScroll: true });
    const main = q("#mh-main");
    if (main) main.scrollTop = 0;
  }
  if (place.item) {
    const hit = Array.from(document.querySelectorAll("[data-app]")).find((el) => el.getAttribute("data-app") === place.item);
    document.querySelectorAll(".mh-hit").forEach((el) => el.classList.remove("mh-hit"));
    hit?.classList.add("mh-hit");
    hit?.scrollIntoView({ block: "center" });
  }
  if (!embedded) store("last", routeHref(place.host, place.page));
  else if (moveFocus) window.parent.postMessage({ mios: "page", page: place.page }, "*");
}

function openFrame(name        , src        , empty        )       {
  const box = q('[data-frame="' + name + '"]');
  if (!box || box.getAttribute("data-src") === src) return;
  box.setAttribute("data-src", src);
  if (!src) {
    box.innerHTML = renderState("loading", empty);
    return;
  }
  const blocked = renderBlockedFrame(src, window.location.protocol);
  if (blocked) {
    box.innerHTML = blocked;
    return;
  }
  const f = document.createElement("iframe");
  f.title = name === "chat" ? "AI chat" : "Settings";
  f.src = src;
  f.setAttribute("allow", "clipboard-read; clipboard-write; microphone");
  box.textContent = "";
  box.appendChild(f);
}

// ---------------------------------------------------------------- home

function askForm()                                                   {
  const form = q("form[data-act=ask]")                          ;
  const input = form ? (form.querySelector("input[name=q]")                    ) : null;
  return form && input ? { mode: (form.querySelector("input[name=mode]:checked")                    ).value, input } : null;
}

function setAskMode(s           , mode        , keep = true)       {
  const radio = q('form[data-act=ask] input[name=mode][value="' + mode + '"]')                           ;
  if (radio) radio.checked = true;
  if (keep) store("ask", mode);
  paintHome(s);
}

function paintHome(s           )       {
  const f = askForm();
  if (!f) return;
  const note = renderHomeNote(s.view, f.mode);
  paint(q("[data-home-note]"), note);
  paint(q("[data-home-more]"), renderHomeMore(s.view, s.recent));
  const ai = f.mode === "ai";
  f.input.setAttribute("aria-label", ai ? "Ask MiOS AI" : "Search the web");
  f.input.placeholder = ai ? "Ask MiOS AI" : "Search the web";
  const button = q("form[data-act=ask] button[type=submit]");
  if (button) {
    button.textContent = ai ? "Ask" : "Search";
    button.hidden = Boolean(note);
  }
}

function saveRecent(s           , add         )       {
  if (add) s.recent = [add, ...s.recent.filter((r) => r.kind !== add.kind || r.q !== add.q)].slice(0, RECENT_MAX);
  // A long conversation keeps its question and drops its text, so the list always fits.
  store("recent", JSON.stringify(s.recent.map((r) => (JSON.stringify(r.turns || []).length > 60000 ? { kind: r.kind, q: r.q } : r))));
  paint(q("[data-home-more]"), renderHomeMore(s.view, s.recent));
}

async function webSearch(s           , text        )                {
  const out = q("[data-home-out]");
  const chat = q("[data-home-chat]");
  if (!out) return;
  if (chat) chat.hidden = true;
  out.hidden = false;
  paint(out, renderResults({ state: "loading", q: text, results: [] }));
  saveRecent(s, { kind: "web", q: text });
  let found                                 = null;
  try {
    found = await getJson("/portal/search?format=json&q=" + encodeURIComponent(text));
  } catch (_e) {
    found = null;
  }
  const ok = Boolean(found && Array.isArray(found.results));
  const outcome                = { state: ok ? "ok" : "error", q: text, results: ok && found ? (found.results                            ) : [] };
  paint(out, renderResults(outcome));
  toast(ok ? hitsOf(outcome).length + " results" : "The web search did not answer", true);
}

/** The chat pane is this Portal's own page, so it takes the colors of the mode in use. */
function tintChat(f                   )       {
  const root = f.contentDocument && f.contentDocument.documentElement;
  if (!root) return;
  const css = getComputedStyle(document.documentElement);
  for (const [to, from] of [["--fg", "--c-text"], ["--bg", "--c-page"], ["--accent", "--c-link"]]) root.style.setProperty(to, css.getPropertyValue(from));
  root.style.colorScheme = css.colorScheme;
}

/** A new question opens the existing chat pane (/v1) afresh; the pane keeps the conversation and reports it for the recent list. */
function askChat(text        , turns                 )       {
  const box = q("[data-home-chat]");
  const out = q("[data-home-out]");
  if (!box) return;
  if (out) out.hidden = true;
  box.hidden = false;
  const f = document.createElement("iframe");
  f.title = "MiOS AI";
  f.src = "/v1";
  f.addEventListener("load", () => {
    tintChat(f);
    f.contentWindow?.postMessage({ mios: "chat", turns, ask: text }, window.location.origin);
  }, { once: true });
  box.replaceChildren(f);
}

function submitAsk(s           )       {
  const f = askForm();
  const text = f ? f.input.value.trim() : "";
  if (!f || !text || renderHomeNote(s.view, f.mode)) return;
  if (f.mode === "web") { void webSearch(s, text); return; }
  f.input.value = "";
  saveRecent(s, { kind: "ai", q: text });
  askChat(text, []);
}

// ---------------------------------------------------------------- pages with feeds of their own

/** What a page needs beside the facts; fetched while it is open. */
function loadFeeds(s           )       {
  const id = peerOf(s) ? "" : s.place.page;
  const then = (url        , done                                             ) => void getJson(url).then(done, () => done(null));
  if (id === "overview") then("/portal/config/status", (j) => { s.config = j || { error: true }; fillConfig(s); });
  if (id === "models") then("/portal/swarm", (j) => { s.swarm = j || { error: true }; fillSwarm(s); });
  if (id === "apps" || id === "logs") then("/portal/stats", (j) => { s.stats = j || { error: true }; fillServices(s); paintLogs(s); });
  if (id === "overview" || id === "updates") {
    then("/portal/status", (j) => {
      const nodes = (j && Array.isArray(j.nodes) ? j.nodes : [])              ;
      s.spec = nodes.find((n) => n.local) || null;
      if (s.facts) setView(s, s.facts);
      if (s.place.page === id) renderPage(s);
    });
  }
}

function fillConfig(s           )       {
  const card = q('[data-fill="config"]');
  if (!card || !s.config) return;
  const j = s.config;
  const theme = String(j.theme || "unknown");
  const kvs                           = [["User", j.user], ["Version", j.version], ["Sections", j.sections], ["Override", j.override ? "present" : "none"], ["Theme", theme]];
  paint(card, "<h2>Configuration</h2>" + (j.error ? renderState("error", "The configuration status could not be read.")
    : kvs.map(([k, v]) => '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null ? "?" : v) + "</code></div>").join("")) +
    '<div class="mh-actions"><a class="mh-btn" href="' + esc(routeHref("", "settings")) + '">Edit in Settings</a></div>');
}

function fillSwarm(s           )       {
  const grid = q('[data-fill="swarm"]');
  if (!grid || !s.swarm) return;
  const agents = (Array.isArray(s.swarm.agents) ? s.swarm.agents : [])                                  ;
  paint(grid, s.swarm.error ? renderState("error", "The list of agents could not be read.") : agents.map((n) => {
    const live = Array.isArray(n.live_models) && n.live_models.length ? (n.live_models            ).join(", ") : String(n.model || "-");
    return '<div class="mh-card' + (n.reachable ? "" : " off") + '"><h3>' + dot(n.reachable ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span></h3>" +
      '<div class="mh-kv"><b>Models</b><code>' + esc(live) + "</code></div>" +
      '<div class="mh-meta"><span class="mh-badge">' + esc(n.lane || n.role || "node") + "</span><span>" + esc(n.reachable ? n.ms + " ms" : "off: it does not answer") + "</span></div></div>";
  }).join("") || renderState("empty", "No agents are registered."));
}

/** Discovered services that no page lists yet, so each service stays in one place. */
function fillServices(s           )       {
  const box = q('[data-keep="services"]');
  if (!box) return;
  const ports = new Set(tilesOf(s.view).map((t) => t.port));
  const list = (s.stats && Array.isArray(s.stats.services) ? s.stats.services : [])                                  ;
  const items = list.filter((x) => x.kind !== "terminal" && !ports.has(Number(x.port)));
  paint(box, "<h2>Other services</h2>" + (!s.stats ? renderState("loading", "Loading services...") : s.stats.error ? renderState("error", "The list of services could not be read.")
    : items.length ? '<div class="mh-grid">' + items.map((x) => '<div class="mh-card' + (x.ok ? "" : " down") + '"><h3>' + dot(x.ok ? "ok" : "bad") +
      '<span class="mh-t">' + esc(x.name) + "</span></h3>" + (x.ok ? "" : '<p class="mh-off"><b>Off.</b> ' + esc(x.state && x.state !== "running" ? "Its container is " + x.state + "." : "Nothing answers on port " + x.port + ".") + "</p>") +
      '<div class="mh-meta"><span>:' + esc(x.port) + "</span>" + (x.ok ? "<span>" + esc(x.ms) + " ms</span>" : "") + "</div>" +
      '<div class="mh-actions">' + (x.ok ? '<a class="mh-btn primary" href="' + esc(x.url) + '" target="_blank" rel="noopener">Open</a>' +
      (x.embeddable !== false && x.embed_url ? '<a class="mh-btn" href="' + esc(x.embed_url) + '" target="_blank" rel="noopener">Via Portal</a>' : "") : "") +
      '<a class="mh-btn" href="' + esc(routeHref(s.view.self.name, "logs", String(x.port))) + '">Log</a></div></div>').join("") + "</div>"
      : renderState("empty", "Every service already has its page.", "Use the search box in the sidebar to find one.")));
}

function logSources(s           )                     {
  if (!s.stats) return null;
  const list = (Array.isArray(s.stats.services) ? s.stats.services : [])                                  ;
  return list.filter((x) => x.kind !== "terminal").map((x) => ({ name: String(x.name), port: Number(x.port), container: String(x.container || ""), ok: Boolean(x.ok) }));
}

function paintLogs(s           )       {
  if (s.place.page !== "logs") return;
  paint(q("[data-log-pick]"), renderLogPicker(logSources(s), s.place.item));
  const box = q("[data-log]");
  if (!box || box.getAttribute("data-port") === s.place.item) return;
  box.setAttribute("data-port", s.place.item);
  void readLog(s.place.item);
}

async function readLog(port        )                {
  const box = q("[data-log]");
  paint(box, renderLog(port ? "loading" : "idle"));
  if (!port) return;
  const d = await getJson("/portal/service/" + encodeURIComponent(port)).catch(() => null);
  if (box && box.getAttribute("data-port") === port) paint(box, d ? renderLog("ok", d) : renderLog("error"));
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
  out.innerHTML = renderState("loading", "Searching...");
  try {
    const j = await getJson("/v1/app-search?limit=12&query=" + encodeURIComponent(query));
    if (!j) throw new Error("no answer");
    const hits = (Array.isArray(j.hits) ? j.hits : [])                                  ;
    out.innerHTML = hits.length ? hits.map((a) => '<div class="mh-card"><div class="mh-meta">' + esc(a.category || "app") + "</div><h3><span class=\"mh-t\">" + esc(a.name) + "</span></h3>" +
      (a.description ? '<div class="mh-kv">' + esc(a.description) + "</div>" : "") + (a.launch ? "<code>" + esc(a.launch) + "</code>" : "") + "</div>").join("")
      : renderState("empty", "No app is called " + query + ".");
  } catch (_e) {
    out.innerHTML = renderState("error", "The app search did not answer.");
  }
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
  const box = q(".mh-page:not([hidden]) [data-delivery]");
  if (!box) return;
  const any = Object.values(s.desktops)[0];
  const choices = any ? desktopOptions(any).delivery : ["both", "app", "browser"];
  if (!choices.includes(s.delivery)) s.delivery = choices[0];
  const label                         = { both: "App and browser", app: "Default app", browser: "Browser" };
  box.innerHTML = '<span class="mh-seg" role="group" aria-label="Open sessions in">' + choices.map((c) =>
    '<button type="button" data-act="delivery" data-value="' + esc(c) + '" class="' + (c === s.delivery ? "active" : "") + '" aria-pressed="' + (c === s.delivery) + '">' + esc(label[c] || c) + "</button>").join("") + "</span>";
}

function desktopSlot(host        )                          {
  return Array.from(document.querySelectorAll             (".mh-page:not([hidden]) [data-desktop-slot]")).find((el) => el.getAttribute("data-desktop-slot") === host);
}

function paintDesktops(s           , host        )       {
  const slot = desktopSlot(host);
  const facts = s.desktops[host];
  if (!slot || !facts) return;
  const dv = desktopOptions(facts);
  slot.innerHTML = renderIdeTiles(ideTiles(facts)) + renderDesktopOptions(filterDelivery(dv, s.delivery), dv.state, dv.detail);
}

async function loadDesktops(s           , host        )                {
  if (s.pending[host]) return;
  if (s.desktops[host]) { paintDesktops(s, host); return; }
  s.pending[host] = true;
  let j                      = null;
  try {
    j = (await getJson("/portal/home/desktops?host=" + encodeURIComponent(host)))                       ;
  } catch (_e) {
    j = null;
  }
  s.pending[host] = false;
  if (j && j.object === DESKTOPS_OBJECT) {
    s.desktops[host] = j;
    renderDelivery(s);
    paintDesktops(s, host);
    return;
  }
  const slot = desktopSlot(host);
  if (slot) slot.innerHTML = renderState("error", "The desktop sessions could not be listed.", "Close this card and open it again to try once more.");
}

function confirmed(el         )          {
  const warning = el.getAttribute("data-confirm");
  return !warning || window.confirm(warning + "\n\nContinue?");
}

function closeMenus()          {
  const open = q("details.mh-menu[open]");
  if (!open) return false;
  open.removeAttribute("open");
  open.querySelector("summary")?.focus();
  return true;
}

function wire(s           )       {
  document.addEventListener("click", (e) => {
    const t = e.target           ;
    const act = t.closest("[data-act]");
    const name = act ? act.getAttribute("data-act") : "";
    const value = (act && act.getAttribute("data-value")) || "";
    if (name === "nav-toggle") { setDrawer(s, !navShown(s)); return; }
    if (name === "nav-close") { setDrawer(s, false); return; }
    if (name === "skip") { e.preventDefault(); q("#mh-main")?.focus(); return; }
    if (name === "mode") { store("mode", value); setMode(s.boot); return; }
    if (name === "ask-mode") { setAskMode(s, value); askForm()?.input.focus(); return; }
    if (name === "recent" && act) {
      const r = s.recent[Number(act.getAttribute("data-index"))];
      if (!r) return;
      setAskMode(s, r.kind);
      if (renderHomeNote(s.view, r.kind)) return;
      if (r.kind === "web") { const f = askForm(); if (f) f.input.value = r.q; void webSearch(s, r.q); return; }
      askChat(r.turns && r.turns.length ? "" : r.q, r.turns || []);
      saveRecent(s, r);
      return;
    }
    if (name === "recent-clear") { s.recent = []; saveRecent(s); return; }
    if (name === "logout") { store("recent", ""); store("last", ""); return; }
    if (name === "pin" && act) {
      const id = act.getAttribute("data-id") || "";
      const pins = s.view.pins.includes(id) ? s.view.pins.filter((x) => x !== id) : s.view.pins.concat(id);
      store("pins", JSON.stringify(pins));
      s.view.pins = pins;
      renderChrome(s);
      renderPage(s);
      return;
    }
    if (name === "term-embed" && act) { e.preventDefault(); embedTerminal(act.getAttribute("data-src") || "", act.getAttribute("data-title") || "Terminal"); return; }
    if (name === "term-close" && act) { act.closest(".mh-frame")?.remove(); return; }
    if (name === "rdp-file" && act) { if (confirmed(act)) downloadRdp(act.getAttribute("data-file") || "", act.getAttribute("data-name") || ""); return; }
    if (name === "launch" && act) { if (!confirmed(act)) e.preventDefault(); return; }
    if (name === "delivery") {
      s.delivery = store("delivery", value || "both");
      renderDelivery(s);
      Object.keys(s.desktops).forEach((h) => paintDesktops(s, h));
      return;
    }
    if (name === "install") {
      if (s.installPrompt) s.installPrompt.prompt();
      else toast("Browser menu: Install app / Add to Home Screen");
      return;
    }
    if (t.closest(".mh-nav-link") && isPhone(s)) setDrawer(s, false);
    document.querySelectorAll("details.mh-menu[open]").forEach((d) => { if (!d.contains(t)) d.removeAttribute("open"); });
  });
  document.addEventListener("submit", (e) => {
    const form = e.target                   ;
    const act = form.getAttribute("data-act");
    const input = form.querySelector("input[name=q]")                           ;
    if (act !== "ask" && act !== "appsearch") return;
    e.preventDefault();
    if (act === "ask") submitAsk(s);
    else if (input && input.value.trim()) void appSearch(input.value.trim());
  });
  document.addEventListener("input", (e) => { if ((e.target           ).getAttribute("data-act") === "nav-filter") paintNav(s); });
  document.addEventListener("change", (e) => {
    const t = e.target                    ;
    if (t.getAttribute("name") === "mode") setAskMode(s, t.value);
    if (t.getAttribute("data-act") === "log-pick") window.location.hash = routeHref(s.place.host, "logs", t.value);
  });
  document.addEventListener("toggle", (e) => {
    const d = e.target               ;
    const host = d.getAttribute && d.getAttribute("data-desktop-host");
    if (host && (d                      ).open) void loadDesktops(s, host);
  }, true);
  // A chart tells the value under the pointer.
  document.addEventListener("pointermove", (e) => {
    const chart = (e.target           ).closest ? (e.target           ).closest(".mh-chart[data-values]") : null;
    document.querySelectorAll(".mh-chart[data-values]").forEach((c) => {
      const out = q("[data-readout]", c);
      const svg = c.querySelector("svg");
      if (!out || !svg) return;
      const values = (c.getAttribute("data-values") || "").split("|");
      const box = svg.getBoundingClientRect();
      const at = Math.round(((e.clientX - box.left) / box.width) * (values.length - 1));
      out.textContent = c === chart ? values[Math.min(values.length - 1, Math.max(0, at))] : c.getAttribute("data-now") || "";
    });
  });
  window.addEventListener("hashchange", () => {
    const place = parseRoute(window.location.hash, s.view.nav.map((n) => n.id));
    if (place) go(s, place);
  });
  window.addEventListener("message", (e) => {
    const d = e.data                                                                                   ;
    const chat = document.querySelector("[data-home-chat] iframe")                            ;
    const peer = document.querySelector("[data-peer-frame] iframe")                            ;
    if (!d || typeof d !== "object") return;
    if (chat && e.source === chat.contentWindow && e.origin === window.location.origin && d.mios === "turns" && Array.isArray(d.turns)) {
      const first = d.turns.find((t) => t.role === "user");
      if (first) saveRecent(s, { kind: "ai", q: String(first.content).slice(0, 200), turns: d.turns });
    }
    if (embedded && e.source === window.parent && (d.mode === "dark" || d.mode === "light")) setMode(s.boot, d.mode);
    if (!peer || e.source !== peer.contentWindow || !peerOf(s)) return;
    // After signing in, that machine opens its own first page: lead it back to the one asked for.
    if (d.mios === "ready") { tellPeer(peer); peer.src = peer.src; }
    else if (d.mios === "page" && d.page !== s.place.page && s.view.nav.some((n) => n.id === d.page)) window.location.hash = routeHref(s.place.host, String(d.page));
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !closeMenus() && isPhone(s) && navShown(s)) setDrawer(s, false);
    const typing = (e.target           ).matches("input,select,textarea");
    if (e.key === "/" && !typing && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      setDrawer(s, true);
      q("[data-act=nav-filter]")?.focus();
    }
    if (e.key === "Enter" && (e.target           ).getAttribute("data-act") === "nav-filter") q(".mh-nav a")?.click();
  });
  // In a frame the scheme is the outer page's, which says what it wants itself.
  if (!embedded) window.matchMedia("(prefers-color-scheme:light)").addEventListener("change", () => setMode(s.boot));
  window.addEventListener("resize", () => {
    const main = q("#mh-main");
    if (main && !isPhone(s)) main.inert = false;
  });
  window.addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    s.installPrompt = e                                     ;
  });
}

function setView(s           , f       )       {
  s.view = buildView(f, s.spec);
  s.view.pins = stored        ("pins") || s.view.pins;
}

async function tick(s           )                {
  window.clearTimeout(s.timer);
  const foot = q("[data-foot]");
  try {
    const j = await getJson("/portal/home.json");
    if (!j || j.object !== FACTS_OBJECT) throw new Error("no facts");
    const first = !s.facts;
    s.facts = j                    ;
    setView(s, s.facts);
    const sample = sampleOf(s.last, s.facts.ts, s.view.host);
    if (sample) s.samples = s.samples.concat(sample).slice(-120);
    if (!s.last || s.facts.ts > s.last.t) s.last = { t: s.facts.ts, h: s.view.host };
    setStyle(s.boot, s.view.phone_max_px);
    // The first facts say which machine is which, so the chosen one can now open.
    if (first) go(s, s.place, false);
    else { renderChrome(s); renderPage(s); loadFeeds(s); }
    if (foot) foot.textContent = "Updated " + new Date(s.facts.ts * 1000).toLocaleTimeString();
  } catch (_e) {
    if (foot) foot.innerHTML = renderState("error", "This Portal does not answer.", "What you see may be old. It tries again by itself.");
  }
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
  view.pins = stored        ("pins") || view.pins;
  const signedIn = /^https?:\/\/[^/]+\/login(\?|$)/.test(document.referrer);
  const place = startPlace(window.location.hash, window.location.pathname, store("last"), signedIn, view.nav.map((n) => n.id));
  const s            = {
    boot, view, facts: null, place, timer: 0, delivery: store("delivery") || "both", desktops: {}, pending: {},
    stats: null, config: null, swarm: null, spec: undefined, last: null, samples: [], recent: stored        ("recent") || [], installPrompt: null,
  };
  setStyle(boot, boot.phone_max_px);
  root.innerHTML = renderShell(view, place);
  if (embedded) [document.documentElement, q(".mh-shell")].forEach((el) => el?.setAttribute("data-embed", "true"));
  wire(s);
  setMode(boot);
  if (!isPhone(s)) setDrawer(s, navShown(s));
  if (window.location.pathname === "/") window.history.replaceState(null, "", routeHref(place.host, place.page, place.item));
  go(s, place, false);
  setAskMode(s, store("ask") === "ai" ? "ai" : "web", false);
  if (embedded) window.parent.postMessage({ mios: "ready" }, "*");
  // A pointer means a keyboard is at hand; on a phone the keys would cover the page.
  else if (place.page === "home" && window.matchMedia("(pointer:fine)").matches) askForm()?.input.focus();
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
