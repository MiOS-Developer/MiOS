// AI-hint: MiOS Portal home HTML renderers (pure strings, every value escaped): the Cockpit-style shell -- host switcher, navigation with the active item marked, top bar with host and user -- and the Overview, Apps & Services, Terminals, Desktops and Hosts sections, plus one host's desktop launch options and its IDE (code-server) tile.
// AI-related: /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/app.ts
// AI-functions: esc, dot, fmtUptime, renderHostList, renderNav, renderShell, renderOverview, renderApps, renderTerminals, renderDesktops, renderDesktopOptions, renderIdeTiles, renderHosts, renderSection, renderBlockedFrame

import type { AppTile, DesktopOption, HostRow, IdeTile, Link, Tone, UnitRow, View } from "./facts.ts";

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

/** An outbound link: same-origin paths stay in the tab, anything else opens a new one. */
function anchor(href: string, label: string, cls = "", extra = ""): string {
  if (!href) return "";
  const external = !href.startsWith("/") || href.startsWith("//");
  return '<a class="' + esc(cls) + '" href="' + esc(href) + '"' + (external ? ' target="_blank" rel="noopener"' : "") + extra + ">" + esc(label) + "</a>";
}

const VIA_LABEL: Record<string, string> = {
  serve: "tailnet HTTPS", public: "public host", "host-port": "host:port", localhost: "localhost",
  proxy: "via Portal", service: "mesh service",
};

function kv(k: string, v: unknown): string {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null || v === "" ? "-" : v) + "</code></div>";
}

function navCount(view: View, id: string): string {
  let n = -1;
  if (id === "apps") n = view.groups.reduce((a, g) => a + g.tiles.length, 0);
  else if (id === "terminals") n = view.terminals.nodes.reduce((a, x) => a + x.sessions.length, 0);
  else if (id === "hosts") n = view.hosts.length;
  return n >= 0 ? '<span class="mh-nav-count">' + n + "</span>" : "";
}

/** The host switcher's list: every host with a Portal of its own, this one marked. */
export function renderHostList(view: View): string {
  return view.hosts.filter((h) => h.portal).map((h) => {
    const sub = h.self ? "this host" : h.online ? h.os || "online" : "offline";
    const inner = dot(h.online ? "ok" : "muted") + "<span>" + esc(h.label) + "</span><small>" + esc(sub) + "</small>";
    return h.self
      ? '<li><span class="mh-host-item mh-here" aria-current="true">' + inner + "</span></li>"
      : '<li><a href="' + esc(h.portal) + '">' + inner + "</a></li>";
  }).join("");
}

/** The navigation items in [portal.home].nav order; the active one is highlighted and aria-current. */
export function renderNav(view: View, active: string): string {
  return view.nav.map((n) => {
    const on = n.id === active;
    return '<li><a class="mh-nav-link' + (on ? " active" : "") + '" href="#/' + esc(n.id) + '" data-nav="' + esc(n.id) + '"' +
      (on ? ' aria-current="page"' : "") + ">" + esc(n.label) + navCount(view, n.id) + "</a></li>";
  }).join("");
}

/** The shell: top bar (menu button, brand, host and page, web search, user menu), the left navigation with the host switcher, and one page container per nav item. */
export function renderShell(view: View, active: string): string {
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
export function renderBlockedFrame(src: string, pageProtocol: string): string {
  if (pageProtocol !== "https:" || !src.startsWith("http:")) return "";
  return '<p class="mh-empty" style="padding:14px">This page opens in its own tab. ' +
    '<a class="mh-btn primary" href="' + esc(src) + '" target="_blank" rel="noopener">Open</a></p>';
}

/** Containers a refresh never re-renders: the status view, live embeds and frames keep their state. */
function persistent(id: string): string {
  if (id === "overview") return '<section class="mh-section" data-keep="status" hidden><h2>Status and goals <span class="mh-badge" data-status-note></span></h2><div class="mh-grid" data-status-grid></div></section>';
  if (id === "apps") return '<div class="mh-section" data-keep="services"></div><div class="mh-section" data-keep="appsearch"></div>';
  if (id === "terminals") return '<div class="mh-dock" data-dock="terminals"></div>';
  if (id === "chat" || id === "settings") return '<div class="mh-frame" data-frame="' + id + '"></div>';
  return "";
}

export function renderSection(title: string, body: string, doc = ""): string {
  return '<section class="mh-section"><h2>' + esc(title) + "</h2>" + (doc ? '<p class="mh-doc">' + esc(doc) + "</p>" : "") + body + "</section>";
}

function unitBadge(u: UnitRow | null): string {
  if (!u) return "";
  return badge(u.unit + " " + (u.active === "unknown" ? "?" : u.active + (u.sub && u.sub !== u.active ? "/" + u.sub : "")), u.tone);
}

export function renderOverview(view: View): string {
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

function linkLabel(l: Link): string {
  return VIA_LABEL[l.via] || l.via;
}

function tile(t: AppTile): string {
  const extra = t.alternates.map((l) => anchor(l.href, linkLabel(l))).join("");
  return '<div class="mh-card' + (t.tone === "bad" ? " down" : "") + '" data-app="' + esc(t.id) + '"><h3>' + dot(t.tone) + '<span class="mh-t">' + esc(t.label) + "</span></h3>" +
    '<div class="mh-meta"><span>:' + esc(t.port) + "</span>" + badge(linkLabel(t.primary)) + (t.requireAuth ? badge("login") : "") +
    (t.ms != null ? "<span>" + esc(t.ms) + " ms</span>" : "") + unitBadge(t.unit) + "</div>" +
    '<div class="mh-actions">' + anchor(t.primary.href, "Open", "mh-btn primary") + "</div>" +
    (extra ? '<div class="mh-links">' + extra + "</div>" : "") + "</div>";
}

export function renderApps(view: View): string {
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

function snapshotBanner(view: View): string {
  const t = view.terminals;
  if (t.state === "ok") return "";
  const why: Record<string, string> = {
    absent: "No session inventory is published for this account yet: mios-portal-sessions.timer (a user unit) publishes it.",
    stale: "The session inventory is stale; mios-portal-sessions.timer last published it " + (t.age_s == null ? "a while" : Math.round(t.age_s) + " s") + " ago.",
  };
  return '<div class="mh-banner">' + esc(why[t.state] || "Session inventory " + t.state + ": " + t.detail) + "</div>";
}

export function renderTerminals(view: View): string {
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

export function renderDesktops(view: View): string {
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
export function renderDesktopOptions(options: DesktopOption[], state: string, detail: string): string {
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
export function renderIdeTiles(tiles: IdeTile[]): string {
  return tiles.map((t) => '<div class="mh-option-group">' + esc(t.label) + "</div>" +
    '<div class="mh-option" data-ide="' + esc(t.id) + '"><div class="mh-option-head">' + dot(t.href ? "ok" : "warn") + "<b>" +
    esc(t.href ? "On the tailnet" : "Through an ssh tunnel") + "</b></div>" +
    (t.client ? kv(t.clientLabel || "Phone", t.client) : "") + (t.tunnel ? kv("ssh tunnel", t.tunnel) : "") +
    (t.note ? '<div class="mh-kv">' + esc(t.note) + "</div>" : "") +
    '<div class="mh-actions">' + anchor(t.href, "Open IDE", "mh-btn primary") + anchor(t.local, "Open the tunnel end", "mh-btn" + (t.href ? "" : " primary")) +
    "</div></div>").join("");
}

function hostCard(h: HostRow): string {
  return '<div class="mh-card' + (h.online ? "" : " off") + '"><h3>' + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" +
    (h.self ? badge("this host", "ok") : "") + badge(h.kind === "windows" ? "Windows" : "MiOS") + "</h3>" +
    kv("MagicDNS", h.dns) + kv("Address", h.address) + kv("OS", h.os) + (h.tags.length ? kv("Tags", h.tags.join(" ")) : "") +
    '<div class="mh-actions">' + (h.self ? "" : anchor(h.portal, "Portal", "mh-btn primary")) + anchor(h.terminal, "Terminal", "mh-btn") + anchor(h.ssh, "SSH", "mh-btn") + "</div></div>";
}

export function renderHosts(view: View): string {
  const mios = view.hosts.filter((h) => h.kind === "mios");
  const win = view.hosts.filter((h) => h.kind === "windows");
  return renderSection("MiOS Blades and nodes", mios.length ? '<div class="mh-grid">' + mios.map(hostCard).join("") + "</div>" : '<p class="mh-empty">No MiOS hosts.</p>',
    "Every host serves its own Portal at its MagicDNS root.") +
    (win.length ? renderSection("Windows hosts", '<div class="mh-grid">' + win.map(hostCard).join("") + "</div>") : "");
}
