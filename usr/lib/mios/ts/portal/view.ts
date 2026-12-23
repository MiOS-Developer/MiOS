// AI-hint: Builds the MiOS Portal home view model from the /portal/home.json facts: mesh hosts (tailnet peers, [[terminal.sessions.peers]] and the global selector's nodes), web apps grouped by [ports.categories] with their resolved links, [units] states, the AI lanes [portal.home].lanes names, tmux sessions across the mesh and the desktop hosts. The usage thresholds are [theme.portal_style].warn_at_pct and bad_at_pct (limitsOf). Pure: no DOM, no fetch.
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/render.ts, /usr/share/mios/mios.toml [portal.home] [ports.categories] [tailscale.serve] [urls] [units] [terminal.sessions]
// AI-functions: titleCase, unitTone, offReason, unitRow, hostRows, pageOf, sharedServiceLabel, appGroups, laneRows, unitRows, terminalView, chatHref, noticesFor, staleStyleNotice, limitsOf, stubView, buildView

import type { AppGroup, AppTile, Facts, Glass, HostRow, LaneRow, LocalTerminal, NavItem, Notice, SpecNode, Style, TerminalNode, Tone, UnitRow, UnitState, View } from "./facts.ts";
import { appLinks, bareDns, parseUrlTemplate, portalJoinHref, portalRoot, serveHref, serviceHref, sshHref, webTerminal } from "./links.ts";
import type { LinkContext } from "./links.ts";

/** "open_webui" -> "Open Webui": the fallback when [portal.home.labels] names nothing. */
export function titleCase(key: string): string {
  return String(key || "").split(/[_\-\s]+/).filter(Boolean).map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" ");
}

export function unitTone(active: string): Tone {
  if (active === "active") return "ok";
  if (active === "failed") return "bad";
  if (active === "activating" || active === "deactivating" || active === "reloading") return "warn";
  return "muted";
}

/** Why a service is off on this machine, in words a person can act on; "" while it runs or starts. */
export function offReason(st: UnitState | undefined): string {
  if (!st) return "systemd did not answer.";
  if (["active", "activating", "reloading"].includes(st.active)) return "";
  if (st.load === "not-found") return "Not installed on this machine.";
  if (st.load === "masked" || st.file === "masked") return "Switched off on this machine (masked).";
  if (st.active === "failed") return "Stopped with an error" + (st.result && st.result !== "success" ? " (" + st.result + ")" : "") + ".";
  if (st.unmet && st.unmet.length) return "Not used on this machine: " + st.unmet.join(", ") + " is not met.";
  if (st.file === "disabled") return "Not set to start on this machine.";
  return "Stopped.";
}

export function unitRow(f: Facts, key: string): UnitRow | null {
  const unit = f.ssot.units[key];
  if (!unit || unit.includes("${")) return null;
  const st = f.probes.units[unit];
  const active = st ? st.active : "unknown";
  return { key, unit, load: st ? st.load : "unknown", active, sub: st ? st.sub : "", file: st ? st.file : "", tone: unitTone(active),
    desc: (st && st.desc) || "", reason: offReason(st) };
}

function lc(s: string): string {
  return String(s || "").toLowerCase();
}

function linkContext(f: Facts): LinkContext {
  const tn = f.probes.tailnet;
  return {
    ssot: f.ssot,
    selfDns: bareDns(tn && tn.self ? tn.self.dns_name : ""),
    suffix: bareDns(tn ? tn.suffix : ""),
    requestHost: f.request.host,
    requestScheme: f.request.scheme,
    proxyPorts: f.proxy_ports || [],
    live: f.probes.services,
  };
}

const WINDOWS_BACKENDS = ["windows-interop", "native-windows"];

/**
 * The mesh: this node, every tailnet peer that is a MiOS node ([terminal.sessions].node_os, a
 * [tailscale.services].host_tags tag) or a Windows host, every configured [[terminal.sessions.peers]] row,
 * every [nanokvm].devices KVM (kind device: no Portal, terminal or ssh, only its web pages on the Remote desktops
 * page) and every node the global selector found. This node first, then online hosts, then by name.
 */
export function hostRows(f: Facts): HostRow[] {
  const { ssot } = f;
  const tn = f.probes.tailnet;
  const rows = new Map<string, HostRow>();
  const keyOf = (name: string, dns: string) => lc(name) || lc(bareDns(dns).split(".")[0]);
  const find = (name: string) => {
    const k = lc(name);
    for (const r of rows.values()) if (lc(r.name) === k || lc(r.dns.split(".")[0]) === k || lc(r.label) === k) return r;
    return undefined;
  };
  const add = (r: HostRow) => {
    const prev = find(r.name);
    if (prev) {
      prev.online = prev.online || r.online;
      prev.configured = prev.configured || r.configured;
      if (!prev.dns && r.dns) prev.dns = r.dns;
      if (!prev.address && r.address) prev.address = r.address;
      if (r.configured && r.label) prev.label = r.label;
      if (r.kind === "windows" || r.kind === "device") prev.kind = r.kind;
      return;
    }
    rows.set(keyOf(r.name, r.dns) || String(rows.size), r);
  };
  const blank = (name: string): HostRow => ({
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
  const devices = ((ssot.nanokvm && ssot.nanokvm.devices) || []).map(lc);
  const isDevice = (name: string, dns: string) => devices.includes(lc(name)) || devices.includes(lc(bareDns(dns).split(".")[0]));
  for (const p of tn ? tn.peers : []) {
    if (isDevice(p.name, p.dns_name)) {
      const r = blank(p.name);
      r.dns = bareDns(p.dns_name);
      r.address = p.address;
      r.os = p.os;
      r.kind = "device";
      r.tags = p.tags || [];
      r.online = p.online;
      // its "Portal" is the tailnet-served KVM page: shown full-bleed in the frame, like a MiOS machine's Portal
      const vp = ssot.nanokvm && ssot.nanokvm.viewer_port;
      // MagicDNS is required: the KVM CSP allows framing from *.<tailnet> and refuses a bare tailnet IP.
      if (vp && r.dns) r.portal = "https://" + r.dns + ":" + vp + "/";
      add(r);
      continue;
    }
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
  for (const d of (ssot.nanokvm && ssot.nanokvm.devices) || []) {
    const r = blank(d);
    r.kind = "device";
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
    if (r.kind !== "mios") continue;
    r.portal = portalRoot(ssot, r.dns, r.address, r.self);
    r.terminal = webTerminal(ssot, r.dns, r.portal, r.self);
    r.ssh = sshHref(ssot, r.dns, r.address || (r.self ? f.request.host : ""), f.user);
    const probe = (f.probes.portals || {})[r.dns || r.address];
    r.portalUp = !r.self && probe ? probe.ok : null;
  }
  return out.sort((a, b) => Number(b.self) - Number(a.self) || Number(b.online) - Number(a.online) || lc(a.label).localeCompare(lc(b.label)));
}

interface AppSeed {
  portKey: string;
  routeId: string;
  urlKey: string;
  scheme: string;
  path: string;
}

/** The page that lists a web app: the one [portal.home].nav names it on, else Apps. */
export function pageOf(nav: NavItem[], portKey: string): string {
  const owner = nav.find((n) => (n.services || []).includes(portKey));
  return owner ? owner.id : "apps";
}

/** [tailscale.services] name that carries this route, preferring a [k3s] catalog placement when one exists. */
export function sharedServiceLabel(ssot: Facts["ssot"], routeId: string): string {
  if (!routeId) return "";
  const items = ssot.services.items || {};
  const catalog = ssot.cluster;
  const placed = new Set<string>();
  if (catalog) {
    for (const w of Object.values(catalog.workloads || {})) if (w.tailscale_service) placed.add(w.tailscale_service);
    for (const name of Object.keys(catalog.per_blade || {})) placed.add(name);
  }
  const names = Object.keys(items).filter((label) => (items[label].routes || []).includes(routeId));
  return names.find((label) => placed.has(label)) || names[0] || "";
}

/** Why a web app is off: its unit's reason, its container's state, or that nothing answers. */
function appOff(f: Facts, port: number, ok: boolean | null, unit: UnitRow | null): string {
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
export function appGroups(f: Facts): AppGroup[] {
  const { ssot } = f;
  const hide = ssot.home.hide_apps;
  const seeds = new Map<string, AppSeed>();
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
      // A route named after the app but fed by a guarded listener of its own ([ports].open_webui_tailnet) is still the app's.
      const own = ssot.serve.routes[t.portKey];
      seeds.set(t.portKey, { portKey: t.portKey, routeId: own && own.proto === "https" ? t.portKey : "", urlKey, scheme: t.scheme, path: t.path });
    }
  }
  const ctx = linkContext(f);
  const categoryOf = (key: string) => {
    for (const [name, cat] of Object.entries(ssot.port_categories)) if ((cat.members || []).includes(key)) return name;
    return "other";
  };
  const tiles: AppTile[] = [];
  for (const s of seeds.values()) {
    const path = ssot.home.app_paths[s.portKey] || s.path || "/";
    const links = appLinks(ctx, { portKey: s.portKey, routeId: s.routeId, scheme: s.scheme, path });
    if (!links.length) continue;
    const probe = f.probes.apps[s.portKey];
    const unit = unitRow(f, s.portKey) || (s.routeId ? unitRow(f, s.routeId) : null) || (s.urlKey ? unitRow(f, s.urlKey) : null);
    const labels = ssot.home.labels;
    const shared = links[0] && links[0].via === "service"
      ? (sharedServiceLabel(ssot, s.routeId) || (/^https:\/\/([a-z0-9-]+)\./.exec(links[0].href) || [])[1] || "")
      : "";
    const sharedProbe = shared && f.probes.services ? f.probes.services[shared] : undefined;
    const live = sharedProbe || probe;
    tiles.push({
      id: s.portKey,
      label: labels[s.portKey] || labels[s.routeId] || labels[s.urlKey] || titleCase(s.routeId || s.urlKey || s.portKey),
      category: categoryOf(s.portKey),
      port: ssot.ports[s.portKey],
      primary: links[0],
      alternates: links.slice(1),
      requireAuth: Boolean(s.routeId && ssot.serve.routes[s.routeId] && ssot.serve.routes[s.routeId].require_auth),
      tone: live ? (live.ok ? "ok" : "bad") : "muted",
      ms: live ? live.ms : null,
      unit,
      page: pageOf(ssot.home.nav, s.portKey),
      off: appOff(f, ssot.ports[s.portKey], live ? live.ok : null, sharedProbe && sharedProbe.ok ? null : unit),
    });
  }
  const order = Object.keys(ssot.port_categories).concat(["other"]);
  const groups: AppGroup[] = [];
  for (const name of order) {
    const mine = tiles.filter((t) => t.category === name).sort((a, b) => lc(a.label).localeCompare(lc(b.label)));
    if (!mine.length) continue;
    const cat = ssot.port_categories[name];
    groups.push({ category: name, label: ssot.home.category_labels[name] || titleCase(name), doc: cat ? cat.doc : "", tiles: mine });
  }
  return groups;
}

/** The AI lanes [portal.home].lanes names ([ports] keys), probed on their OpenAI /v1. */
export function laneRows(f: Facts): LaneRow[] {
  const { ssot } = f;
  return ssot.home.lanes.filter((k) => typeof ssot.ports[k] === "number").map((key) => {
    const probe = f.probes.lanes[key];
    const unit = unitRow(f, key);
    let tone: Tone = "muted";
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
export function unitRows(f: Facts): UnitRow[] {
  return Object.keys(f.ssot.units).map((k) => unitRow(f, k)).filter((r): r is UnitRow => r !== null);
}

/** tmux-os sessions on every node the global selector reached, with each node's web terminal and ssh link. */
export function terminalView(f: Facts, hosts: HostRow[]): View["terminals"] {
  const snap = f.probes.sessions;
  const byName = (name: string) => hosts.find((h) => lc(h.name) === lc(name) || lc(h.dns.split(".")[0]) === lc(name) || lc(h.label) === lc(name));
  const nodes: TerminalNode[] = (snap.nodes || []).map((n) => {
    const h = n.local ? hosts.find((x) => x.self) : byName(n.name);
    return {
      name: n.name,
      online: n.online,
      local: n.local,
      error: n.error || "",
      note: n.note || "",
      sessions: n.sessions || [],
      web: h ? h.terminal : "",
      ssh: h ? h.ssh : "",
      portal: h ? h.portal : "",
    };
  });
  const local: LocalTerminal[] = [];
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
export function chatHref(groups: AppGroup[]): string {
  const owui = groups.flatMap((g) => g.tiles).find((t) => t.id === "open_webui");
  return owui ? owui.primary.href : "/v1";
}

/** What a person should know about this machine, worst first. */
export function noticesFor(f: Facts, lanes: LaneRow[], spec: SpecNode | null | undefined, limits: View["limits"] = NO_LIMITS): Notice[] {
  const out: Notice[] = [];
  const p = f.probes;
  const failed = p.failed_units || [];
  if (failed.length) {
    out.push({ tone: "bad", page: "services", text: (failed.length === 1 ? "A service has" : failed.length + " services have") +
      " stopped with an error: " + failed.slice(0, 3).join(", ") + (failed.length > 3 ? " and more" : "") + "." });
  }
  for (const v of p.volumes || []) {
    if (v.used_pct == null || v.used_pct < limits.warn) continue;
    out.push({ tone: v.used_pct >= limits.bad ? "bad" : "warn", page: "storage", text: "Storage " + v.mount + " is " + v.used_pct + "% full." });
  }
  if ((p.host.mem_used_pct || 0) >= limits.bad) out.push({ tone: "warn", page: "overview", text: "Memory is " + p.host.mem_used_pct + "% used." });
  if (!p.tailnet) out.push({ tone: "warn", page: "network", text: "Tailscale does not answer, so other machines are not listed." });
  if (lanes.length && lanes.every((l) => l.tone !== "ok")) out.push({ tone: "warn", page: "models", text: "No AI model answers on this machine." });
  if (spec && spec.staged_image) out.push({ tone: "warn", page: "updates", text: "An update is ready. It starts with the next restart." });
  return out.sort((a, b) => Number(b.tone === "bad") - Number(a.tone === "bad"));
}

/** The Overview notice for an installed mios.toml older than this Portal (boot style_stale: agent-pipe
 *  portal_glass.style_health): the file and the [theme.portal_style] keys it lacks, filled from the build's values. */
export function staleStyleNotice(stale: Boot["style_stale"]): Notice[] {
  const missing = stale && Array.isArray(stale.missing) ? stale.missing.filter((k) => typeof k === "string") : [];
  if (!stale || !missing.length) return [];
  return [{ tone: "warn", page: "overview", text: String(stale.file || "mios.toml") + " is older than this Portal: [theme.portal_style] lacks " +
    missing.slice(0, 4).join(", ") + (missing.length > 4 ? " and " + (missing.length - 4) + " more" : "") + ". The Portal uses its built-in values; update the file." }];
}

/** Without [theme.portal_style].warn_at_pct and bad_at_pct no usage bar warns. */
const NO_LIMITS = { warn: Infinity, bad: Infinity };

/** The usage bar thresholds of [theme.portal_style]. */
export function limitsOf(style: Style | undefined): View["limits"] {
  const n = (k: string) => {
    const v = style && style[k];
    return typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= 100 ? v : Infinity;
  };
  return { warn: n("warn_at_pct"), bad: n("bad_at_pct") };
}

/** What the shell page carries before the first facts arrive (agent-pipe embeds it as #mh-boot). */
export interface Boot {
  wallpaper?: Record<string, string | number>;
  title: string;
  user: string;
  host: string;
  nav: NavItem[];
  phone_max_px: number;
  refresh_s: number;
  mode?: string;
  glass?: Glass;
  style?: Style;
  /** The installed vendor mios.toml lacks [theme.portal_style] keys the Portal was built with (portal_glass.style_health). */
  style_stale?: { file: string; missing: string[] };
  pins?: string[];
}

/** The empty view the shell renders at once from #mh-boot, so the navigation answers before any probe. */
export function stubView(boot: Boot): View {
  const self: HostRow = {
    name: boot.host, label: boot.host, dns: "", address: "", os: "", kind: "mios", tags: [], online: true,
    self: true, configured: false, portal: "/", terminal: "", ssh: "", portalUp: null,
  };
  return {
    title: boot.title || "MiOS", user: boot.user, self, hosts: [self], nav: boot.nav || [],
    refresh_s: boot.refresh_s, phone_max_px: boot.phone_max_px, host: {}, lanes: [], groups: [], units: [],
    pins: boot.pins || [], volumes: null, network: null, containers: null, accounts: null, failed: null, notices: staleStyleNotice(boot.style_stale), published: [],
    spec: undefined, ready: false, suffix: "", join: "",
    terminals: { state: "loading", detail: "", age_s: null, nodes: [], local: [] },
    desktops: { remote_sessions: true, systems: [], nested: [], hosts: [] }, chat: "", limits: limitsOf(boot.style),
  };
}

/** `here` is the page's own address (window.location): the join address falls back to it when no Portal service name is on. */
export function buildView(f: Facts, spec?: SpecNode | null, here: { protocol: string; host: string } = { protocol: "", host: "" }, style?: Style, stale?: Boot["style_stale"]): View {
  const limits = limitsOf(style);
  const hosts = hostRows(f);
  const self = hosts.find((h) => h.self) || hosts[0];
  const groups = appGroups(f);
  const home = f.ssot.home;
  const lanes = laneRows(f);
  const suffix = f.probes.tailnet ? f.probes.tailnet.suffix : "";
  const published = Object.entries(f.ssot.serve.routes)
    .map(([id, r]) => {
      const own = serveHref(f.ssot, id, self.dns, "/");
      return { label: home.labels[id] || (!r.front_door && home.labels[r.upstream]) || titleCase(id), href: own && (serviceHref(f.ssot, id, suffix, "/", f.probes.services) || own) };
    })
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
    notices: noticesFor(f, lanes, spec, limits).concat(staleStyleNotice(stale)),
    published,
    spec,
    ready: true,
    suffix: bareDns(suffix),
    join: portalJoinHref(f.ssot, suffix, here, f.probes.services),
    terminals: terminalView(f, hosts),
    desktops: {
      remote_sessions: f.ssot.remote_sessions,
      systems: f.probes.sessions.systems || [],
      nested: f.probes.sessions.nested || [],
      hosts,
    },
    chat: chatHref(groups),
    limits,
  };
}
