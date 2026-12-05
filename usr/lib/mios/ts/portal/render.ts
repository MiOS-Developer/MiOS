// AI-hint: MiOS Portal HTML renderers (pure strings, every value escaped), laid out like Cockpit: top bar with the machine switcher, sidebar with search and pinned services, cards and tables, and one clear state (loading, off, empty, error) for every page. Home is web search and AI chat; every other page is a topic ([portal.home].nav) and lists the services that belong to it.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/app.ts
// AI-functions: esc, dot, fmtUptime, fmtBytes, renderState, MACHINE_PAGES, findHost, renderChatOff, tilesOf, renderHostList, drawer, renderNav, renderNavSearch, renderHead, renderShell, renderHomeNote, renderHomeMore, hitsOf, renderResults, renderChart, renderOverview, renderServices, renderStorage, renderNetwork, renderLogPicker, renderLog, renderTracing, renderAccounts, renderUpdates, renderModels, renderFiles, renderApps, renderTerminals, renderDesktops, renderDesktopOptions, renderAddresses, renderIdeTiles, renderHosts, renderMachines, renderPeer, renderSection, renderBlockedFrame

import type { AppTile, DesktopAddress, DesktopOption, HostRow, HostStats, IdeTile, Link, NativeLink, NavItem, Tone, UnitRow, View } from "./facts.ts";
import type { Place } from "./links.ts";
import { routeHref } from "./links.ts";
import { qrSvg } from "./qr.ts";

export function esc(value: unknown): string {
  return String(value == null ? "" : value).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] || c);
}

export function dot(tone: Tone): string {
  return '<span class="mh-dot ' + esc(tone) + '" aria-hidden="true"></span>';
}

function badge(text: string, tone: Tone | "" = ""): string {
  return '<span class="mh-badge ' + esc(tone) + '">' + esc(text) + "</span>";
}

export function fmtUptime(s: number | undefined): string {
  if (!s || s < 0) return "-";
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return (d ? d + "d " : "") + (h ? h + "h " : "") + m + "m";
}

export function fmtBytes(n: number): string {
  const units = ["B", "kB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
  return (n < 10 && i ? n.toFixed(1) : Math.round(n)) + " " + units[i];
}

/** An outbound link: same-origin paths and pages stay in the tab, anything else opens a new one. */
function anchor(href: string, label: string, cls = "", extra = ""): string {
  if (!href) return "";
  const external = !/^(\/(?!\/)|#)/.test(href);
  return '<a class="' + esc(cls) + '" href="' + esc(href) + '"' + (external ? ' target="_blank" rel="noopener"' : "") + extra + ">" + esc(label) + "</a>";
}

/** The one way a page says it has nothing to show, and why. */
export function renderState(kind: "loading" | "empty" | "off" | "error", title: string, text = "", actions = ""): string {
  return '<div class="mh-state ' + kind + '" data-state="' + kind + '"' + (kind === "error" ? ' role="alert"' : "") + '><h3>' + esc(title) + "</h3>" +
    (text ? "<p>" + esc(text) + "</p>" : "") + (actions ? '<div class="mh-actions">' + actions + "</div>" : "") + "</div>";
}

const VIA_LABEL: Record<string, string> = {
  serve: "tailnet HTTPS", public: "public host", "host-port": "host:port", localhost: "localhost",
  proxy: "via Portal", service: "mesh service",
};

function kv(k: string, v: unknown): string {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null || v === "" ? "-" : v) + "</code></div>";
}

/** The rows of a list from a probe: null means it did not answer, which is not the same as none. */
function table<T>(view: View, rows: T[] | null, what: string, empty: string, heads: string[], row: (r: T) => string[]): string {
  if (!rows) {
    return view.ready ? renderState("error", "The list of " + what + " could not be read.", "This machine did not answer in time. The page tries again by itself.")
      : renderState("loading", "Loading " + what + "...");
  }
  if (!rows.length) return renderState("empty", empty);
  return '<div class="mh-wrap"><table class="mh-table"><thead><tr>' + heads.map((h) => '<th scope="col">' + esc(h) + "</th>").join("") + "</tr></thead><tbody>" +
    rows.map((r) => "<tr>" + row(r).map((c, i) => '<td data-label="' + esc(heads[i]) + '">' + c + "</td>").join("") + "</tr>").join("") + "</tbody></table></div>";
}

/** The pages that show one machine; the others show the whole mesh. */
export const MACHINE_PAGES = ["overview", "services", "storage", "network", "logs", "accounts", "updates"];

export function findHost(view: View, name: string): HostRow | undefined {
  const k = name.toLowerCase();
  return view.hosts.find((h) => [h.name, h.label, h.dns.split(".")[0]].some((x) => x.toLowerCase() === k));
}

export function tilesOf(view: View, page = ""): AppTile[] {
  return view.groups.flatMap((g) => g.tiles).filter((t) => !page || t.page === page);
}

// ---------------------------------------------------------------- shell

/** The machine switcher's list: all machines, then every machine, the chosen one marked. */
export function renderHostList(view: View, place: Place): string {
  const row = (host: string, on: boolean, tone: Tone, label: string, sub: string) =>
    '<li><a class="mh-host-item" href="' + esc(routeHref(host, place.page)) + '"' + (on ? ' aria-current="true"' : "") + ">" + dot(tone) +
    "<span>" + esc(label) + "</span><small>" + esc(sub) + "</small></a></li>";
  const up = view.hosts.filter((h) => h.online).length;
  const chosen = place.host ? findHost(view, place.host) : undefined;
  return row("", !place.host, up ? "ok" : "muted", "All machines", up + " of " + view.hosts.length + " on") +
    view.hosts.map((h) => row(h.name, h === chosen, h.online ? (h.portalUp === false ? "warn" : "ok") : "muted", h.label,
      h.self ? "this machine" : !h.online ? "off" : h.kind === "windows" ? "Windows" : h.portalUp === false ? "Portal off" : "on")).join("");
}

/** What the menu button does: on a phone the sidebar is a drawer over the page, which then takes no input; else it folds away. */
export function drawer(phone: boolean, open: boolean): { navOpen: boolean; navHidden: boolean; pageInert: boolean } {
  return { navOpen: phone && open, navHidden: !phone && !open, pageInert: phone && open };
}

function navLink(href: string, label: string, on = false, extra = "", cls = ""): string {
  return '<li><a class="mh-nav-link' + cls + (on ? " active" : "") + '" href="' + esc(href) + '"' + extra + (on ? ' aria-current="page"' : "") + ">" + label + "</a></li>";
}

function navGroup(title: string, items: string): string {
  return items ? '<section class="mh-nav-group">' + (title ? "<h2>" + esc(title) + "</h2>" : "") + "<ul>" + items + "</ul></section>" : "";
}

/** A pinned service opens itself while it is up, else the page that says why it is off. */
function pinLink(t: AppTile): string {
  return t.off ? routeHref("", t.page, t.id) : t.primary.href;
}

/** The sidebar: pinned services, then the pages of [portal.home].nav under their groups, the open one marked. */
export function renderNav(view: View, place: Place): string {
  const pins = view.pins.map((id) => tilesOf(view).find((t) => t.id === id)).filter((t): t is AppTile => Boolean(t));
  const groups: string[] = [];
  for (const n of view.nav) if (!groups.includes(n.group || "")) groups.push(n.group || "");
  const section = (g: string) => navGroup(g, view.nav.filter((n) => (n.group || "") === g).map((n) =>
    navLink(routeHref(place.host, n.id), esc(n.label), n.id === place.page, ' data-nav="' + esc(n.id) + '"')).join(""));
  const pinned = navGroup("Pinned", pins.map((t) => navLink(pinLink(t), dot(t.off ? "bad" : t.tone) + esc(t.label), false,
    t.off ? "" : ' target="_blank" rel="noopener"', " mh-pinned")).join(""));
  return groups.map((g, i) => section(g) + (i ? "" : pinned)).join("");
}

/** What the sidebar search finds: pages, services (each on its own page) and machines. */
export function renderNavSearch(view: View, place: Place, query: string): string {
  const q = query.trim().toLowerCase();
  const has = (...words: string[]) => words.join(" ").toLowerCase().includes(q);
  const label = (id: string) => (view.nav.find((n) => n.id === id) || { label: "" }).label;
  const out = navGroup("Pages", view.nav.filter((n) => has(n.label, n.id)).map((n) => navLink(routeHref(place.host, n.id), esc(n.label), n.id === place.page)).join("")) +
    navGroup("Services", tilesOf(view).filter((t) => has(t.label, t.id)).map((t) =>
      navLink(routeHref("", t.page, t.id), dot(t.off ? "bad" : t.tone) + esc(t.label) + "<small>" + esc(label(t.page)) + "</small>")).join("")) +
    navGroup("Machines", view.hosts.filter((h) => has(h.label, h.name, h.dns)).map((h) => navLink(routeHref(h.name, "overview"), dot(h.online ? "ok" : "muted") + esc(h.label))).join(""));
  return out || '<p class="mh-empty" data-state="empty">Nothing is called &ldquo;' + esc(query.trim()) + "&rdquo;.</p>";
}

function pinButton(view: View, t: AppTile | undefined): string {
  const on = Boolean(t && view.pins.includes(t.id));
  return t ? '<button class="mh-pin" type="button" data-act="pin" data-id="' + esc(t.id) + '" aria-pressed="' + on + '" aria-label="Pin ' + esc(t.label) + '">' + (on ? "Pinned" : "Pin") + "</button>" : "";
}

/** The page's machine and its way into Cockpit, which goes deeper; for AI chat, the chat itself. */
export function renderHead(view: View, place: Place): string {
  const n: NavItem | undefined = view.nav.find((x) => x.id === place.page);
  if (n && n.id === "chat") {
    return tilesOf(view, "chat").map((t) => '<span class="mh-note">' + esc(t.label + (t.off ? " is off: " + t.off : "")) + '</span><span class="mh-spacer"></span>' + pinButton(view, t) + (t.off ? "" : anchor(t.primary.href, "Open in a new tab", "mh-btn"))).join("");
  }
  if (!n || !MACHINE_PAGES.concat("terminals", "files").includes(n.id)) return "";
  const self = onSelf(view, place) || !MACHINE_PAGES.includes(n.id);
  const cockpit = tilesOf(view).find((t) => t.id === "cockpit");
  let more = "";
  if (self && n.cockpit && cockpit) {
    more = cockpit.off ? '<small class="mh-note">Cockpit is off: ' + esc(cockpit.off) + "</small>"
      : anchor(cockpit.primary.href.replace(/\/$/, "") + n.cockpit, "Open in Cockpit", "mh-btn");
  }
  return '<span class="mh-note">' + esc(self ? view.self.label : "All machines") + '</span><span class="mh-spacer"></span>' + more;
}

/** Is this page about this machine? "All machines" of a lone machine is that machine. */
export function onSelf(view: View, place: Place): boolean {
  const h = place.host ? findHost(view, place.host) : undefined;
  return h ? h.self : !place.host && view.ready && view.hosts.length === 1;
}

function hostTitle(view: View, place: Place): { name: string; sub: string; tone: Tone } {
  const up = view.hosts.filter((x) => x.online).length;
  if (!place.host) return { name: "All machines", sub: view.ready ? up + " of " + view.hosts.length + " on" : "loading", tone: up ? "ok" : "muted" };
  const h = findHost(view, place.host);
  return { name: h ? h.label : place.host, sub: h ? (h.online ? h.dns || h.address || "this machine" : "off") : "unknown", tone: h && h.online ? "ok" : "muted" };
}

/** The switcher button: which machine the pages show. */
export function renderHostTitle(view: View, place: Place): string {
  const t = hostTitle(view, place);
  return dot(t.tone) + '<span class="mh-hostname"><b>' + esc(t.name) + "</b><small>" + esc(t.sub) + '</small></span><span class="mh-caret" aria-hidden="true">&#9662;</span>';
}

/** The shell: top bar (menu button, machine switcher, session menu), the sidebar and one container per page. */
export function renderShell(view: View, place: Place): string {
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
    '<a href="/portal/devices">Devices</a>' +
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
export function renderBlockedFrame(src: string, pageProtocol: string): string {
  if (pageProtocol !== "https:" || !src.startsWith("http:")) return "";
  return renderState("empty", "This page opens in its own tab.", "It has no secure address on this machine, so the Portal cannot show it here.",
    '<a class="mh-btn primary" href="' + esc(src) + '" target="_blank" rel="noopener">Open</a>');
}

/** Containers a refresh never re-renders: typed text, live embeds and frames keep their state. */
function persistent(id: string): string {
  if (id === "home") return HOME;
  if (id === "overview") return '<section class="mh-section" data-keep="status" data-self hidden><h2>Status and goals <span class="mh-badge" data-status-note></span></h2><div class="mh-grid" data-status-grid></div></section>';
  if (id === "logs") return '<div data-self><div data-log-pick></div><div data-log></div></div>';
  if (id === "apps") return '<div class="mh-section" data-keep="services"></div><div class="mh-section" data-keep="appsearch"></div>';
  if (id === "terminals") return '<div class="mh-dock" data-dock="terminals"></div>';
  if (id === "settings") return "<div data-settings></div>";
  if (id === "chat") return '<div class="mh-frame tall" data-frame="chat"></div>';
  return "";
}

export function renderSection(title: string, body: string, doc = ""): string {
  return '<section class="mh-section"><h2>' + esc(title) + "</h2>" + (doc ? '<p class="mh-doc">' + esc(doc) + "</p>" : "") + body + "</section>";
}

// ---------------------------------------------------------------- home: web search and AI chat

const HOME = '<div class="mh-home"><h1 tabindex="-1">Search the web or ask MiOS AI</h1>' +
  '<form class="mh-ask" data-act="ask" role="search"><div class="mh-seg" role="radiogroup" aria-label="Search the web or ask MiOS AI">' +
  '<label><input type="radio" name="mode" value="web" checked><span>Web search</span></label><label><input type="radio" name="mode" value="ai"><span>MiOS AI</span></label></div>' +
  '<div class="mh-ask-row"><input name="q" type="text" enterkeyhint="search" autocomplete="off" aria-label="Search the web"><button class="mh-btn primary" type="submit">Search</button></div></form>' +
  '<div data-home-note role="status"></div><div data-home-out hidden></div><div class="mh-frame" data-home-chat hidden></div><div data-home-more></div></div>';

/** Why the AI chat page has no chat to show; "" while its service answers. */
export function renderChatOff(view: View): string {
  const off = tilesOf(view, "chat").find((t) => t.off);
  return off ? renderState("off", off.label + " is off.", off.off, anchor(routeHref("", "home"), "Ask MiOS AI on Home", "mh-btn primary") + anchor(routeHref(view.self.name, "services"), "Services", "mh-btn")) : "";
}

/** Why the chosen way to ask is off, with the other one in reach; "" while it works. */
export function renderHomeNote(view: View, mode: string): string {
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

export interface Recent {
  kind: "web" | "ai";
  q: string;
  turns?: { role: string; content: string }[];
}

/** Under the input: pinned services, then what was asked before. */
export function renderHomeMore(view: View, recent: Recent[]): string {
  const pins = view.pins.map((id) => tilesOf(view).find((t) => t.id === id)).filter((t): t is AppTile => Boolean(t));
  return (pins.length ? renderSection("Pinned", '<div class="mh-chips">' + pins.map((t) => anchor(pinLink(t), t.label + (t.off ? " (off)" : ""), "mh-chip" + (t.off ? " off" : ""))).join("") + "</div>") : "") +
    '<section class="mh-section"><h2>Recent</h2>' + (recent.length ? '<ul class="mh-recent">' + recent.map((r, i) =>
      '<li><button type="button" data-act="recent" data-index="' + i + '"><small>' + (r.kind === "ai" ? "Chat" : "Search") + "</small><span>" + esc(r.q) + "</span></button></li>").join("") + "</ul>" +
      '<div class="mh-actions"><button class="mh-btn" type="button" data-act="recent-clear">Clear</button>' + anchor(routeHref("", "chat"), "All chats", "mh-btn") + "</div>"
      : '<p class="mh-empty" data-state="empty">Your searches and chats in this browser will be listed here.</p>') + "</section>";
}

export interface SearchOutcome {
  state: "loading" | "ok" | "error";
  q: string;
  results: { title: string; url: string; content: string }[];
}

/** The results a person can open: http(s) addresses only. */
export function hitsOf(o: SearchOutcome): SearchOutcome["results"] {
  return o.results.filter((r) => /^https?:\/\//i.test(String(r.url || ""))).slice(0, 10);
}

export function renderResults(o: SearchOutcome): string {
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

function linkLabel(l: Link): string {
  return VIA_LABEL[l.via] || l.via;
}

function tile(view: View, t: AppTile): string {
  const extra = t.alternates.map((l) => anchor(l.href, linkLabel(l))).join("");
  return '<div class="mh-card' + (t.off ? " down" : "") + '" data-app="' + esc(t.id) + '"><h3>' + dot(t.off ? "bad" : t.tone) + '<span class="mh-t">' + esc(t.label) + "</span>" + pinButton(view, t) + "</h3>" +
    (t.off ? '<p class="mh-off"><b>Off.</b> ' + esc(t.off) + "</p>" : "") +
    '<div class="mh-meta"><span>:' + esc(t.port) + "</span>" + badge(linkLabel(t.primary)) + (t.requireAuth ? badge("login") : "") +
    (t.ms != null && !t.off ? "<span>" + esc(t.ms) + " ms</span>" : "") + "</div>" +
    '<div class="mh-actions">' + anchor(t.primary.href, t.off ? "Try it anyway" : "Open", t.off ? "mh-btn" : "mh-btn primary") + "</div>" +
    (extra && !t.off ? '<div class="mh-links">' + extra + "</div>" : "") + "</div>";
}

/** The services that live on this page. */
function placed(view: View, page: string, title: string): string {
  const mine = tilesOf(view, page);
  return mine.length ? renderSection(title, '<div class="mh-grid">' + mine.map((t) => tile(view, t)).join("") + "</div>") : "";
}

export function renderApps(view: View): string {
  if (!view.ready) return renderState("loading", "Loading apps...");
  return view.groups.map((g) => ({ ...g, tiles: g.tiles.filter((t) => t.page === "apps") })).filter((g) => g.tiles.length)
    .map((g) => renderSection(g.label, '<div class="mh-grid">' + g.tiles.map((t) => tile(view, t)).join("") + "</div>", g.doc)).join("");
}

export function renderFiles(view: View): string {
  if (!view.ready) return renderState("loading", "Loading files and repositories...");
  return placed(view, "files", "Files, code and repositories") || renderState("empty", "No file or code service is set up on this machine.");
}

// ---------------------------------------------------------------- one machine

export interface Sample {
  t: number;
  cpu: number;
  mem: number;
  net: number;
  disk: number;
}

/** Counters between two facts as one sample: CPU %, memory %, and bytes per second; null without a usable pair. */
export function sampleOf(prev: { t: number; h: HostStats } | null, t: number, h: HostStats): Sample | null {
  const dt = prev ? t - prev.t : 0;
  const a = prev ? prev.h : {};
  if (dt <= 0 || !a.cpu_ticks || !h.cpu_ticks || h.cpu_ticks[1] <= a.cpu_ticks[1]) return null;
  const rate = (x?: [number, number], y?: [number, number]) => (x && y ? Math.max(0, y[0] + y[1] - x[0] - x[1]) / dt : 0);
  const cpu = (100 * (h.cpu_ticks[0] - a.cpu_ticks[0])) / (h.cpu_ticks[1] - a.cpu_ticks[1]);
  return { t, cpu: Math.round(Math.min(100, Math.max(0, cpu))), mem: h.mem_used_pct || 0,
    net: rate(a.net_bytes, h.net_bytes), disk: rate(a.disk_bytes, h.disk_bytes) };
}

/** One measure over time: a line from zero, its value now in words, and each value for the pointer. */
export function renderChart(title: string, samples: Sample[], key: "cpu" | "mem" | "net" | "disk"): string {
  const pct = key === "cpu" || key === "mem";
  const fmt = (n: number) => (pct ? n + "%" : fmtBytes(n) + "/s");
  const head = (now: string) => '<div class="mh-chart-head"><b>' + esc(title) + "</b><span data-readout>" + esc(now) + "</span></div>";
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

function meter(label: string, pct: number | null | undefined, text: string): string {
  if (pct == null) return '<div class="mh-meter"><b>' + esc(label) + "</b><span>" + esc(text) + "</span></div>";
  const tone = pct >= 95 ? " bad" : pct >= 90 ? " warn" : "";
  return '<div class="mh-meter' + tone + '"><b>' + esc(label) + "</b><span>" + esc(text) + '</span><progress max="100" value="' + esc(pct) + '" aria-label="' + esc(label) + '">' + esc(pct) + "%</progress></div>";
}

export function renderOverview(view: View, samples: Sample[] = []): string {
  if (!view.ready) return renderState("loading", "Loading this machine...");
  const h = view.host;
  const health = view.notices.length
    ? '<ul class="mh-notices">' + view.notices.map((n) => "<li>" + dot(n.tone) + "<span>" + esc(n.text) + "</span>" + (n.page === "overview" ? "" : anchor(routeHref(view.self.name, n.page), "Show")) + "</li>").join("") + "</ul>"
    : '<p class="mh-ok">' + dot("ok") + "This machine is running well.</p>";
  const card = (title: string, body: string, wide = "") => '<section class="mh-card' + wide + '"><h2>' + esc(title) + "</h2>" + body + "</section>";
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
export function renderServices(view: View): string {
  const rest = (view.failed || []).filter((u) => !view.units.some((r) => r.unit === u));
  const rank = (u: UnitRow) => ["bad", "warn", "ok", "muted"].indexOf(u.tone);
  const units = view.units.slice().sort((a, b) => rank(a) - rank(b));
  const state = (tone: Tone, text: string) => dot(tone) + " " + badge(text, tone);
  return (rest.length ? renderSection("Stopped with an error", '<ul class="mh-notices">' + rest.map((u) => "<li>" + dot("bad") + "<code>" + esc(u) + "</code></li>").join("") + "</ul>") : "") +
    renderSection("Services", table(view, view.ready ? units : null, "services", "No service is listed in the MiOS configuration.", ["Service", "State", "Details"], (u) =>
      ["<b>" + esc(u.key.replace(/_/g, " ")) + "</b><br><code>" + esc(u.unit) + "</code>", state(u.tone, u.reason && u.tone !== "bad" ? "off" : u.active === "failed" ? "failed" : u.active), esc(u.reason || u.desc)])) +
    renderSection("Containers", table(view, view.containers, "containers", "No containers run on this machine.", ["Container", "State", "Image", "Ports"], (c) =>
      ["<b>" + esc(c.name) + "</b>", state(c.state === "running" ? "ok" : "muted", c.state === "running" ? "running" : "off (" + (c.state || "unknown") + ")"), "<code>" + esc(c.image) + "</code>", esc(c.ports.join(", ") || "-")])) +
    placed(view, "services", "Tools");
}

export function renderStorage(view: View): string {
  return renderSection("File systems", table(view, view.volumes, "file systems", "No file system is listed.", ["Mounted at", "Used", "Size", "Device"], (v) =>
    ["<b>" + esc(v.mount) + "</b>", v.used_pct == null ? (v.network ? "network storage" : "-") : meter("", v.used_pct, v.used_pct + "%"), v.size_gb == null ? "-" : esc(v.size_gb) + " GB",
      "<code>" + esc(v.source) + "</code> " + badge(v.type)])) + placed(view, "storage", "Shared storage");
}

export function renderNetwork(view: View): string {
  return renderSection("Interfaces", table(view, view.network, "network interfaces", "No network interface is listed.", ["Interface", "State", "Addresses", "Received", "Sent"], (n) =>
    ["<b>" + esc(n.name) + "</b>", dot(n.state === "up" ? "ok" : "muted") + " " + esc(n.state) + (n.speed_mbps ? ", " + esc(n.speed_mbps) + " Mb/s" : ""),
      n.addresses.map((a) => "<code>" + esc(a) + "</code>").join("<br>") || "-", esc(fmtBytes(n.rx)), esc(fmtBytes(n.tx))])) +
    renderSection("Published on the tailnet", view.published.length ? '<ul class="mh-notices">' + view.published.map((p) => "<li>" + dot("ok") + "<span>" + esc(p.label) + "</span>" + anchor(p.href, p.href.replace("https://", "")) + "</li>").join("") + "</ul>"
      : view.ready ? renderState("empty", "This machine publishes no page on the tailnet.") : renderState("loading", "Loading..."), "Addresses other machines can open.") + placed(view, "network", "Network services");
}

export interface LogSource {
  name: string;
  port: number;
  container: string;
  ok: boolean;
}

/** The services whose log can be read; null while they load. */
export function renderLogPicker(list: LogSource[] | null, port: string): string {
  if (!list) return renderState("loading", "Loading the list of services...");
  if (!list.length) return renderState("empty", "No service on this machine keeps a log the Portal can read.");
  return '<label class="mh-form">Service <select data-act="log-pick"><option value="">Choose a service</option>' + list.map((s) =>
    '<option value="' + esc(s.port) + '"' + (String(s.port) === port ? " selected" : "") + ">" + esc(s.name + (s.ok ? "" : " (off)")) + "</option>").join("") + "</select></label>";
}

export function renderLog(state: "idle" | "loading" | "error" | "ok", d: Record<string, unknown> = {}): string {
  if (state === "idle") return renderState("empty", "Choose a service to read its latest log lines.");
  if (state === "loading") return renderState("loading", "Reading the log...");
  if (state === "error") return renderState("error", "The log could not be read.", "Choose the service again to try once more.");
  const about = kv("Address", d.url) + kv("Container", d.container) + kv("State", d.state) + kv("Image", d.image);
  return '<section class="mh-card full"><h2>' + dot(d.ok ? "ok" : "bad") + " " + esc(d.name) + "</h2>" + about +
    (d.logs ? '<pre tabindex="0" aria-label="Log">' + esc(d.logs) + "</pre>" : renderState("empty", "This service keeps no container log.", d.container ? "" : "It is not a container. Its log is in the system journal, which Cockpit shows.")) + "</section>";
}

export function renderTracing(view: View): string {
  return placed(view, "logs", "Tracing");
}

export function renderAccounts(view: View): string {
  return renderSection("Accounts", table(view, view.accounts, "accounts", "No account is listed.", ["Account", "Name", "May administer", "Use"], (a) =>
    ["<b>" + esc(a.name) + "</b>" + (a.name === view.user ? " " + badge("you", "ok") : ""), esc(a.full || "-"), a.admin ? "Yes" : "No", esc(a.role)]), "Who can sign in to this machine.") +
    placed(view, "accounts", "Sign-in");
}

export function renderUpdates(view: View): string {
  const s = view.spec;
  if (s === undefined) return renderState("loading", "Loading the installed version...");
  if (s === null) return renderState("error", "The installed version could not be read.", "The page tries again by itself.");
  const card = (title: string, body: string) => '<section class="mh-card"><h2>' + esc(title) + "</h2>" + body + "</section>";
  const next = s.staged_image ? "<p>" + dot("warn") + " An update is ready. It starts with the next restart.</p>" + kv("Image", s.staged_image)
    : s.bootc_state === "booted" ? '<p class="mh-ok">' + dot("ok") + "No update is waiting.</p>"
    : renderState("empty", "This machine does not update as an image.", "Its state is: " + s.bootc_state + ".");
  return '<div class="mh-grid wide">' + card("Updates", next) +
    card("Installed now", kv("MiOS", s.mios_version) + kv("System", s.os_version) + kv("Image", s.booted_image || s.image_ref) + kv("Digest", s.booted_digest) + kv("Source", (s.git_branch ? s.git_branch + " " : "") + (s.git_head || "").slice(0, 12))) +
    card("Version to go back to", s.rollback_image ? kv("Image", s.rollback_image) : renderState("empty", "There is no earlier version on this machine.")) + "</div>" + placed(view, "updates", "Tools");
}

export function renderModels(view: View): string {
  return renderSection("AI models on this machine", table(view, view.ready ? view.lanes : null, "AI models", "No AI lane is set up in the MiOS configuration.", ["Lane", "State", "Models", "Answers in"], (l) =>
    ["<b>" + esc(l.label) + "</b>", dot(l.tone) + " " + badge(l.tone === "ok" ? "on" : "off", l.tone) + (l.tone !== "ok" ? " " + esc((l.unit && l.unit.reason) || "Nothing answers on port " + l.port + ".") : ""),
      "<code>" + esc(l.models.slice(0, 4).join(", ") || "-") + "</code>", l.ms == null || l.tone !== "ok" ? "-" : esc(l.ms) + " ms"])) +
    renderSection("Agents and nodes", '<div class="mh-grid" data-fill="swarm">' + renderState("loading", "Loading agents...") + "</div>") + placed(view, "models", "Dashboards");
}

// ---------------------------------------------------------------- terminals and desktops

function snapshotBanner(view: View): string {
  const t = view.terminals;
  if (t.state === "ok" || t.state === "loading") return "";
  const why: Record<string, string> = {
    absent: "No session inventory is published for this account yet: mios-portal-sessions.timer (a user unit) publishes it.",
    stale: "The session inventory is stale; mios-portal-sessions.timer last published it " + (t.age_s == null ? "a while" : Math.round(t.age_s) + " s") + " ago.",
  };
  return '<div class="mh-banner">' + esc(why[t.state] || "Session inventory " + t.state + ": " + t.detail) + "</div>";
}

export function renderTerminals(view: View): string {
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

function desktopHost(h: HostRow, open: boolean): string {
  return '<details class="mh-card mh-hostcard' + (h.online ? "" : " off") + '" data-desktop-host="' + esc(h.name) + '"' + (open ? " open" : "") + ">" +
    "<summary><h3>" + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" + badge(h.kind === "windows" ? "Windows" : h.self ? "this machine" : "MiOS") + "</h3>" +
    '<div class="mh-meta"><span>' + esc(h.dns || h.address || "") + "</span></div></summary>" +
    '<div data-desktop-slot="' + esc(h.name) + '"><p class="mh-empty" data-state="loading">' + (open ? "Loading sessions..." : "Open to list its sessions.") + "</p></div></details>";
}

export function renderDesktops(view: View): string {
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
    renderSection("Sessions on this machine", sys) +
    (d.served.length ? renderSection("Served on this machine", renderAddresses(d.served),
      "Each opens in a browser behind the Portal's sign-in, with the same username and password.") : "") +
    (d.portal ? renderSection("The Portal as an app", renderInstall(d.portal, d.install),
      "Install it once on each phone, tablet or computer: it opens full screen, and Remote desktops > Full screen opens a desktop in it.") : "") +
    placed(view, "desktops", "Desktop gateway");
}

/** One host's desktop options; an option with a warning asks before it opens. */
export function renderDesktopOptions(options: DesktopOption[], state: string, detail: string): string {
  if (!options.length) return '<p class="mh-empty">' + esc(state === "ok" ? "No graphical session is offered on this host." : detail || state) + "</p>";
  let group = "";
  return options.map((o) => {
    const head = o.group !== group ? '<div class="mh-option-group">' + esc((group = o.group)) + "</div>" : "";
    const confirm = o.warning ? ' data-confirm="' + esc(o.warning) + '"' : "";
    const acts = o.actions.map((a) => a.kind === "rdp-file"
      ? '<button class="mh-btn" type="button" data-act="rdp-file" data-file="' + esc(a.file) + '" data-name="' + esc(a.filename) + '"' + confirm + ">" + esc(a.label) + "</button>"
      : anchor(a.href, a.label, "mh-btn" + (o.isDefault && a.kind === "app" ? " primary" : "") + (o.warning ? " danger" : ""),
        ' data-act="launch"' + confirm + (a.href.startsWith("/") ? ' target="_top"' : ""))).join("");
    return head + '<div class="mh-option"><div class="mh-option-head">' + dot(o.warning ? "warn" : "ok") + "<b>" + esc(o.label) + "</b>" + (o.isDefault ? badge("default", "ok") : "") + "</div>" +
      (o.note ? '<div class="mh-kv">' + esc(o.note) + "</div>" : "") + (o.warning ? '<div class="mh-warning">' + esc(o.warning) + "</div>" : "") +
      '<div class="mh-actions">' + acts + "</div>" + renderAddresses(o.addresses) + "</div>";
  }).join("");
}

/** An option's addresses, each with a Copy button and its QR code for a phone, for another device or a native client; tailnet-only ones say so. */
export function renderAddresses(addresses: DesktopAddress[]): string {
  if (!addresses.length) return "";
  return '<ul class="mh-addrs" aria-label="Addresses">' + addresses.map((x) => {
    const qr = qrSvg(x.value, "QR code of " + x.label);
    return "<li><b>" + esc(x.label) + "</b><code>" + esc(x.value) + "</code>" + (x.tailnet ? badge("tailnet only") : "") +
      '<button class="mh-btn mh-copy" type="button" data-act="copy" data-value="' + esc(x.value) + '" aria-label="Copy ' + esc(x.label) + '">Copy</button>' +
      (qr ? '<details class="mh-qrbox"><summary>QR code</summary>' + qr + "</details>" : "") + "</li>";
  }).join("") + "</ul>";
}

/** The Portal as an app: its address with Copy and QR code, and how each platform installs it. */
export function renderInstall(portal: string, steps: { platform: string; steps: string }[]): string {
  if (!portal) return "";
  return renderAddresses([{ kind: "browser", label: "Portal", value: portal, tailnet: true }]) +
    (steps.length ? '<dl class="mh-steps">' + steps.map((s) => "<dt>" + esc(s.platform) + "</dt><dd>" + esc(s.steps) + "</dd>").join("") + "</dl>" : "");
}

/** A value to read off and its copy button. */
function copyKv(k: string, v: string): string {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v) + '</code><button class="mh-btn mh-copy" type="button" data-act="copy" data-value="' +
    esc(v) + '" aria-label="Copy ' + esc(k) + '">Copy</button></div>';
}

/** A native link: the app opens with the IDE; a copy link copies the phone client's command and opens the app to paste it. */
function nativeButton(n: NativeLink, primary: boolean): string {
  const cls = "mh-btn" + (primary ? " primary" : "");
  if (n.href) return '<a class="' + cls + '" href="' + esc(n.href) + '" data-act="launch">Open in ' + esc(n.label) + (n.target ? " (" + esc(n.target) + ")" : "") + "</a>";
  return '<button class="' + cls + '" type="button" data-act="ide-app" data-value="' + esc(n.copy) + '" data-open="' + esc(n.open) + '">Open in ' + esc(n.label) + "</button>";
}

/** What a copy link's button does, said beside it. */
function nativeNote(n: NativeLink): string {
  return n.copy ? '<p class="mh-kv">' + esc(n.label) + " opens with the command copied: paste it there.</p>" : "";
}

/** Where the native links sign in, once per target: "Signs in as" alone with one target, else with the target's label. */
function signsIn(native: NativeLink[], fallback: string): string {
  const seen = new Map<string, string>();
  for (const n of native) if ((n.ssh || fallback) && !n.copy && !seen.has(n.target)) seen.set(n.target, n.ssh || fallback);
  return Array.from(seen, ([target, ssh]) => kv(target ? "Signs in as (" + target + ")" : "Signs in as", ssh)).join("");
}

/**
 * One host's IDE tiles: the native links of this platform first (the editor's ssh-remote link, the phone client's), the IDE in
 * the browser beside them ("Open in browser instead"), and the phone client's command and the ssh tunnel to copy.
 */
export function renderIdeTiles(tiles: IdeTile[]): string {
  return tiles.map((t) => {
    const web = t.href || t.local;
    const native = t.native || [];
    const browser = native.length ? anchor(web, "Open in browser instead", "mh-btn")
      : anchor(t.href, "Open IDE", "mh-btn primary") + anchor(t.local, "Open the tunnel end", "mh-btn" + (t.href ? "" : " primary"));
    return '<div class="mh-option-group">' + esc(t.label) + "</div>" +
      '<div class="mh-option" data-ide="' + esc(t.id) + '"><div class="mh-option-head">' + dot(t.href ? "ok" : "warn") + "<b>" +
      esc(t.href ? "On the tailnet" : "Through an ssh tunnel") + "</b></div>" +
      '<div class="mh-actions">' + native.map((n, i) => nativeButton(n, i === 0)).join("") + browser + "</div>" +
      native.map(nativeNote).join("") +
      signsIn(native, t.ssh) +
      (t.client ? copyKv(t.clientLabel || "Phone", t.client) : "") + (t.tunnel ? copyKv("ssh tunnel", t.tunnel) : "") +
      (t.note ? '<div class="mh-kv">' + esc(t.note) + "</div>" : "") + "</div>";
  }).join("");
}

function hostCard(h: HostRow): string {
  return '<div class="mh-card' + (h.online ? "" : " off") + '"><h3>' + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" +
    (h.self ? badge("this machine", "ok") : "") + "</h3>" +
    (h.online ? "" : '<p class="mh-off"><b>Off.</b> It is switched off or out of reach.</p>') +
    (h.portalUp === false ? '<p class="mh-off"><b>Portal off.</b> Its Portal does not answer.</p>' : "") +
    kv("Address", h.dns || h.address) + kv("System", h.os) +
    '<div class="mh-actions">' + anchor(routeHref(h.name, h.kind === "windows" ? "desktops" : "overview"), "Show", "mh-btn primary", ' aria-label="Show ' + esc(h.label) + '"') +
    (h.online ? anchor(h.terminal, "Terminal", "mh-btn") + anchor(h.ssh, "SSH", "mh-btn") : "") + "</div></div>";
}

export function renderHosts(view: View): string {
  if (!view.ready) return renderState("loading", "Loading machines...");
  const mios = view.hosts.filter((h) => h.kind === "mios");
  const win = view.hosts.filter((h) => h.kind === "windows");
  return renderSection("Blades and nodes", mios.length ? '<div class="mh-grid">' + mios.map(hostCard).join("") + "</div>" : renderState("empty", "No MiOS machine is listed.")) +
    (win.length ? renderSection("Windows machines", '<div class="mh-grid">' + win.map(hostCard).join("") + "</div>") : "");
}

/** A machine page while all machines are chosen: the machines themselves, or the choice of one. */
export function renderMachines(view: View, page: string): string {
  if (page === "overview" || !view.ready) return renderHosts(view);
  const label = (view.nav.find((n) => n.id === page) || { label: page }).label;
  return renderState("empty", "Choose a machine", label + " shows one machine at a time.",
    view.hosts.filter((h) => h.kind === "mios" && h.online).map((h) => anchor(routeHref(h.name, page), h.label, "mh-btn")).join(""));
}

/** Another machine's page: why it cannot be shown and the ways left, or "" when that machine's own Portal shows it here. */
export function renderPeer(view: View, place: Place, frame: string): string {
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
