// AI-hint: MiOS Portal home browser entry: renders the shell at once from #mh-boot, polls GET /portal/home.json every [portal.home].refresh_s (paused while hidden), routes #/<nav id> (and /configure) to its page, opens the phone drawer, and keeps the existing Portal features -- status and goals (status.js), configuration and swarm cards, discovered services with details and logs, installed-app and web search, inline ttyd terminals, Open WebUI chat, the configurator, PWA install and logout.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/share/mios/portal/home.js
// AI-functions: bootPortalHome

import type { DesktopFacts, Facts, View } from "./facts.ts";
import { DESKTOPS_OBJECT, FACTS_OBJECT } from "./facts.ts";
import { desktopOptions, filterDelivery, ideTiles } from "./desktops.ts";
import { homeCss } from "./styles.ts";
import { dot, esc, renderApps, renderBlockedFrame, renderDesktopOptions, renderDesktops, renderHostList, renderHosts, renderIdeTiles, renderNav, renderOverview, renderShell, renderTerminals } from "./render.ts";
import { buildView, stubView } from "./view.ts";
import type { Boot } from "./view.ts";

interface HomeState {
  view: View;
  facts: Facts | null;
  active: string;
  timer: number;
  delivery: string;
  desktops: Record<string, DesktopFacts>;
  pending: Record<string, boolean>;
  stats: Record<string, unknown> | null;
  config: Record<string, unknown> | null;
  swarm: Record<string, unknown> | null;
  installPrompt: { prompt: () => void } | null;
}

const RENDERERS: Record<string, (v: View) => string> = {
  overview: renderOverview,
  apps: renderApps,
  terminals: renderTerminals,
  desktops: renderDesktops,
  hosts: renderHosts,
};

function q(sel: string, root: ParentNode = document): HTMLElement | null {
  return root.querySelector(sel) as HTMLElement | null;
}

function store(key: string, value?: string): string {
  try {
    if (value !== undefined) window.localStorage.setItem("mios.portal." + key, value);
    return window.localStorage.getItem("mios.portal." + key) || "";
  } catch (_e) {
    return "";
  }
}

function toast(text: string): void {
  const t = q("[data-toast]");
  if (!t) return;
  t.textContent = text;
  t.style.display = "block";
  window.setTimeout(() => { t.style.display = "none"; }, 1800);
}

async function getJson(url: string): Promise<Record<string, unknown> | null> {
  const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
  if (r.status === 401) {
    window.location.href = "/login";
    return null;
  }
  return r.ok ? ((await r.json()) as Record<string, unknown>) : null;
}

function activeFromLocation(view: View): string {
  const ids = view.nav.map((n) => n.id);
  const id = window.location.hash.replace(/^#\/?/, "");
  if (ids.includes(id)) return id;
  if (window.location.pathname === "/configure" && ids.includes("settings")) return "settings";
  return ids[0] || "";
}

function setStyle(px: number): void {
  let el = document.getElementById("mh-style");
  if (!el) {
    el = document.createElement("style");
    el.id = "mh-style";
    document.head.appendChild(el);
  }
  const css = homeCss(px);
  if (el.textContent !== css) el.textContent = css;
}

function setDrawer(open: boolean): void {
  const shell = q(".mh-shell");
  if (!shell) return;
  shell.setAttribute("data-nav-open", open ? "true" : "false");
  const b = q("[data-act=nav-toggle]");
  if (b) b.setAttribute("aria-expanded", open ? "true" : "false");
}

function renderChrome(s: HomeState): void {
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

function renderPage(s: HomeState, id: string): void {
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
function mountStatus(): void {
  const sec = q('[data-keep="status"]');
  const grid = q("[data-status-grid]");
  const api = (window as unknown as { MiosStatus?: { mount: (ui: Record<string, unknown>) => void } }).MiosStatus;
  if (!sec || !grid || !api) return;
  api.mount({
    grid, note: q("[data-status-note]"), ver: null,
    reveal: () => { sec.hidden = false; },
    cls: { card: "mh-card", up: "", down: "down", row: "mh-status-row", name: "mh-t", dot: "mh-dot", kv: "mh-kv", meta: "mh-meta" },
  });
}

function show(s: HomeState, id: string): void {
  s.active = id;
  document.querySelectorAll(".mh-page").forEach((p) => {
    (p as HTMLElement).hidden = p.getAttribute("data-page") !== id;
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

function openFrame(name: string, src: string, empty: string): void {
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

function fillConfig(s: HomeState): void {
  const card = q('[data-fill="config"]');
  if (!card) return;
  const j = s.config;
  if (!j || j.error) {
    card.innerHTML = "<h3>" + dot("muted") + '<span class="mh-t">Configuration</span></h3><p class="mh-empty">config status unavailable</p>';
    return;
  }
  const theme = String(j.theme || "unknown");
  const kvs: Array<[string, unknown]> = [["User", j.user], ["Version", j.version], ["Sections", j.sections], ["Override", j.override ? "present" : "none"], ["Theme", theme]];
  card.innerHTML = "<h3>" + dot(theme === "PASS" ? "ok" : theme === "FAIL" ? "bad" : "muted") + '<span class="mh-t">Configuration</span></h3>' +
    kvs.map(([k, v]) => '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null ? "?" : v) + "</code></div>").join("") +
    '<div class="mh-actions"><a class="mh-btn" href="#/settings">Edit in Settings</a></div>';
}

function fillSwarm(s: HomeState): void {
  const grid = q('[data-fill="swarm"]');
  if (!grid) return;
  const agents = (s.swarm && Array.isArray(s.swarm.agents) ? s.swarm.agents : []) as Array<Record<string, unknown>>;
  if (!agents.length) {
    grid.innerHTML = '<p class="mh-empty">' + (s.swarm ? "No agents are registered." : "loading") + "</p>";
    return;
  }
  grid.innerHTML = agents.map((n) => {
    const live = Array.isArray(n.live_models) && n.live_models.length ? (n.live_models as string[]).join(", ") : String(n.model || "-");
    return '<div class="mh-card' + (n.reachable ? "" : " off") + '"><h3>' + dot(n.reachable ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span></h3>" +
      '<div class="mh-kv"><b>Models</b><code>' + esc(live) + "</code></div>" +
      '<div class="mh-meta"><span class="mh-badge">' + esc(n.lane || n.role || "node") + "</span><span>" + esc(n.reachable ? n.ms + " ms" : "down") + "</span></div></div>";
  }).join("");
}

function fillServices(s: HomeState): void {
  const box = q('[data-keep="services"]');
  if (!box) return;
  const list = (s.stats && Array.isArray(s.stats.services) ? s.stats.services : []) as Array<Record<string, unknown>>;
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

function fillAppSearch(): void {
  const box = q('[data-keep="appsearch"]');
  if (!box || box.childElementCount) return;
  box.innerHTML = "<h2>Installed apps</h2>" +
    '<form class="mh-form" data-act="appsearch"><input name="q" type="search" placeholder="Search installed apps (browser, htop, steam)" aria-label="Search installed apps"><button class="mh-btn" type="submit">Search</button></form>' +
    '<div class="mh-grid" data-appsearch-results style="margin-top:12px"></div>';
}

async function appSearch(query: string): Promise<void> {
  const out = q("[data-appsearch-results]");
  if (!out) return;
  out.innerHTML = '<p class="mh-empty">searching</p>';
  try {
    const j = await getJson("/v1/app-search?limit=12&query=" + encodeURIComponent(query));
    const hits = (j && Array.isArray(j.hits) ? j.hits : []) as Array<Record<string, unknown>>;
    out.innerHTML = hits.length ? hits.map((a) => '<div class="mh-card"><div class="mh-meta">' + esc(a.category || "app") + "</div><h3><span class=\"mh-t\">" + esc(a.name) + "</span></h3>" +
      (a.description ? '<div class="mh-kv">' + esc(a.description) + "</div>" : "") + (a.launch ? "<code>" + esc(a.launch) + "</code>" : "") + "</div>").join("")
      : '<p class="mh-empty">no matches</p>';
  } catch (_e) {
    out.innerHTML = '<p class="mh-empty">app search unavailable</p>';
  }
}

async function serviceDetail(port: string): Promise<void> {
  const modal = q("[data-modal]");
  const sheet = q("[data-sheet]");
  if (!modal || !sheet) return;
  const d = await getJson("/portal/service/" + encodeURIComponent(port));
  if (!d) return;
  const kv = (k: string, v: unknown) => (v ? '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v) + "</code></div>" : "");
  sheet.innerHTML = '<div class="mh-page-head"><h1>' + esc(d.name) + "</h1>" + dot(d.ok ? "ok" : "bad") + '<span class="mh-spacer"></span><button class="mh-btn" type="button" data-act="modal-close">Close</button></div>' +
    kv("URL", d.url) + kv("Internal", d.internal) + kv("Container", d.container) + kv("State", d.state) + kv("Image", d.image) +
    (d.logs ? "<pre>" + esc(d.logs) + "</pre>" : '<p class="mh-empty">no container logs</p>');
  modal.classList.add("open");
}

function embedTerminal(src: string, title: string): void {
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

function downloadRdp(text: string, name: string): void {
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

function renderDelivery(s: HomeState): void {
  const box = q("[data-delivery]");
  if (!box) return;
  const any = Object.values(s.desktops)[0];
  const choices = any ? desktopOptions(any).delivery : ["both", "app", "browser"];
  if (!choices.includes(s.delivery)) s.delivery = choices[0];
  const label: Record<string, string> = { both: "App and browser", app: "Default app", browser: "Browser" };
  box.innerHTML = '<span class="mh-seg" role="group" aria-label="Open sessions in">' + choices.map((c) =>
    '<button type="button" data-act="delivery" data-value="' + esc(c) + '" class="' + (c === s.delivery ? "active" : "") + '" aria-pressed="' + (c === s.delivery) + '">' + esc(label[c] || c) + "</button>").join("") + "</span>";
}

function paintDesktops(s: HomeState, host: string): void {
  const slot = Array.from(document.querySelectorAll("[data-desktop-slot]")).find((el) => el.getAttribute("data-desktop-slot") === host) as HTMLElement | undefined;
  const facts = s.desktops[host];
  if (!slot || !facts) return;
  const dv = desktopOptions(facts);
  slot.innerHTML = renderIdeTiles(ideTiles(facts)) + renderDesktopOptions(filterDelivery(dv, s.delivery), dv.state, dv.detail);
}

async function loadDesktops(s: HomeState, host: string): Promise<void> {
  if (s.pending[host]) return;
  if (s.desktops[host]) { paintDesktops(s, host); return; }
  s.pending[host] = true;
  try {
    const j = (await getJson("/portal/home/desktops?host=" + encodeURIComponent(host))) as DesktopFacts | null;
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

function confirmed(el: Element): boolean {
  const warning = el.getAttribute("data-confirm");
  return !warning || window.confirm(warning + "\n\nContinue?");
}

function wire(s: HomeState): void {
  document.addEventListener("click", (e) => {
    const t = e.target as Element;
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
    const form = e.target as HTMLFormElement;
    const act = form.getAttribute("data-act");
    const input = form.querySelector("input[name=q]") as HTMLInputElement | null;
    const value = input ? input.value.trim() : "";
    if (act !== "websearch" && act !== "appsearch") return;
    e.preventDefault();
    if (!value) return;
    if (act === "websearch") window.open("/portal/search?q=" + encodeURIComponent(value), "_blank", "noopener");
    else void appSearch(value);
  });
  document.addEventListener("input", (e) => {
    const t = e.target as HTMLInputElement;
    if (t.getAttribute("data-act") !== "nav-filter") return;
    const needle = t.value.trim().toLowerCase();
    document.querySelectorAll(".mh-nav li").forEach((li) => {
      (li as HTMLElement).hidden = Boolean(needle) && !(li.textContent || "").toLowerCase().includes(needle);
    });
  });
  document.addEventListener("toggle", (e) => {
    const d = e.target as HTMLElement;
    const host = d.getAttribute && d.getAttribute("data-desktop-host");
    if (host && (d as HTMLDetailsElement).open) void loadDesktops(s, host);
  }, true);
  window.addEventListener("hashchange", () => show(s, activeFromLocation(s.view)));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") { setDrawer(false); q("[data-modal]")?.classList.remove("open"); }
  });
  window.addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    s.installPrompt = e as unknown as { prompt: () => void };
  });
}

async function tick(s: HomeState): Promise<void> {
  window.clearTimeout(s.timer);
  try {
    const j = await getJson("/portal/home.json");
    if (j && j.object === FACTS_OBJECT) {
      s.facts = j as unknown as Facts;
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
export function bootPortalHome(): void {
  const root = document.getElementById("mh-root");
  const bootEl = document.getElementById("mh-boot");
  if (!root || !bootEl) return;
  let boot: Boot;
  try {
    boot = JSON.parse(bootEl.textContent || "{}") as Boot;
  } catch (_e) {
    return;
  }
  const view = stubView(boot);
  const s: HomeState = {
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
