// AI-hint: MiOS Portal browser entry: renders the shell at once from #mh-boot, polls GET /portal/home.json every [portal.home].refresh_s (paused while hidden) and shows the page in the address (#/page, #/@machine/page): search and chat on Home (/portal/search, the /v1 chat pane), one topic per page, another machine's own Portal in a frame. Keeps the last page, machine, pins, colors and recent questions in this browser, and the Overview of every machine (mesh.ts: each machine's quick stats from its own Portal, the mesh's figures, live view-only desktops connected only while on screen and visible), and the existing Portal features: status.js, configuration, agents, logs, app search, terminals, Open WebUI, settings, PWA install, logout.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/mesh.ts, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/links.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/share/mios/portal/home.js
// AI-functions: bootPortalHome, fetchLatestFeed

import type { DesktopFacts, Facts, HostRow, HostStats, SpecNode, View } from "./facts.ts";
import { DESKTOPS_OBJECT, FACTS_OBJECT } from "./facts.ts";
import { desktopOptions, filterDelivery, ideTiles, PORTAL_DESKTOP } from "./desktops.ts";
import { DEVICE_FRAME_ALLOW, deviceFrameHref, frameHref, openTarget, parseRoute, peerDesktopHref, routeHref, startPlace } from "./links.ts";
import type { Place } from "./links.ts";
import { homeCss, withVendorStyle } from "./styles.ts";
import { dockContext, dot, drawer, esc, findHost, hitsOf, MACHINE_PAGES, onSelf, renderAccounts, renderApps, renderBlockedFrame, renderChatOff, renderDesktopLaunch, renderDesktopOptions, renderDesktops, renderFiles, renderHead, renderHomeMore, renderHomeNote, renderHostList, renderHostTitle, renderIdeTiles, renderLog, renderLogPicker, renderMachines, renderModels, renderNav, renderNavSearch, renderNetwork, renderOverview, renderPeer, renderResults, renderServices, renderShell, renderState, renderStorage, renderTerminals, renderTracing, renderUpdates, sampleOf, tilesOf } from "./render.ts";
import type { LogSource, Recent, Sample, SearchOutcome } from "./render.ts";
import { aggregate, answerState, keepOf, meshCss, meshSample, nextLive, parseStats, renderMeshOverview, renderMeshStrip, selfStats, statsUrl, streamOf } from "./mesh.ts";
import type { HostLive } from "./mesh.ts";
import { mountSettings, serverStore } from "./setpage.ts";
import type { SettingsStore, SettingsView } from "./setpage.ts";
import { buildView, stubView } from "./view.ts";
import type { Boot } from "./view.ts";

interface HomeState {
  boot: Boot;
  view: View;
  facts: Facts | null;
  place: Place;
  timer: number;
  delivery: string;
  desktops: Record<string, DesktopFacts>;
  pending: Record<string, boolean>;
  stats: Record<string, unknown> | null;
  config: Record<string, unknown> | null;
  swarm: Record<string, unknown> | null;
  spec: SpecNode | null | undefined;
  last: { t: number; h: HostStats } | null;
  samples: Sample[];
  recent: Recent[];
  installPrompt: { prompt: () => void } | null;
  /** Every machine's quick stats and their samples (mesh.ts), the mesh's own samples, and the live desktops' switch and size. */
  mesh: Record<string, HostLive>;
  meshSamples: Sample[];
  asking: boolean;
  feedGenerations: Map<string, number>;
  /** The app a desktop icon's #/open/<app> asked for, until the first facts say where it is. */
  opening: string;
}

const RENDERERS: Record<string, (v: View, s: Sample[]) => string> = {
  overview: renderOverview, services: renderServices, storage: renderStorage, network: renderNetwork, logs: renderTracing, accounts: renderAccounts,
  updates: renderUpdates, files: renderFiles, models: renderModels, apps: renderApps, terminals: renderTerminals, desktops: (v) => renderDesktops(v),
};
const FOCUSABLE = "a[href],button,summary,select,input,[tabindex]";
const RECENT_MAX = 8;
/** Shown inside another machine's Portal: that one has the bar, the sidebar and the memory. */
const embedded = typeof window !== "undefined" && window.parent !== window;

function q(sel: string, root: ParentNode = document): HTMLElement | null {
  return root.querySelector(sel) as HTMLElement | null;
}

function store(key: string, value?: string): string {
  try {
    if (value !== undefined) window.localStorage.setItem("mios.portal." + key, value);
    return window.localStorage.getItem("mios.portal." + key) || "";
  } catch (_e) {
    return value || "";
  }
}

function stored<T>(key: string): T[] | null {
  try {
    const v = JSON.parse(store(key));
    return Array.isArray(v) ? v : null;
  } catch (_e) {
    return null;
  }
}

/** Tell a screen reader, and unless quiet show it for a moment too. */
let toastEnd = 0;

function toast(text: string, quiet = false): void {
  const t = q("[data-toast]");
  if (!t) return;
  t.textContent = text;
  t.classList.toggle("open", !quiet);
  window.clearTimeout(toastEnd);
  toastEnd = window.setTimeout(() => t.classList.remove("open"), Math.max(2600, text.length * 70));
}

async function getJson(url: string): Promise<Record<string, unknown> | null> {
  const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
  if (r.status === 401) {
    window.location.href = "/login";
    return null;
  }
  return r.ok ? ((await r.json()) as Record<string, unknown>) : null;
}

/** Replace a part of the page only when it changed, and keep the keyboard where it was. */
function paint(el: HTMLElement | null, html: string): void {
  if (!el || (el as unknown as { mhHtml?: string }).mhHtml === html) return;
  const at = el.contains(document.activeElement) ? Array.from(el.querySelectorAll(FOCUSABLE)).indexOf(document.activeElement as Element) : -1;
  el.innerHTML = html;
  (el as unknown as { mhHtml?: string }).mhHtml = html;
  if (at >= 0) (el.querySelectorAll(FOCUSABLE)[at] as HTMLElement | undefined)?.focus({ preventScroll: true });
}

function setStyle(boot: Boot, px: number): void {
  let el = document.getElementById("mh-style");
  if (!el) {
    el = document.createElement("style");
    el.id = "mh-style";
    document.head.appendChild(el);
  }
  // The glass' frost is in device pixels, as the desktop draws it (and the Portal chrome: --mios-device-px).
  document.documentElement.style.setProperty("--mh-device-px", 1 / (window.devicePixelRatio || 1) + "px");
  const css = homeCss(px, boot.glass, boot.style) + meshCss(boot.style);
  if (el.textContent !== css) el.textContent = css;
}

const WALLPAPER_PREFS = ["(prefers-reduced-motion: reduce)", "(prefers-reduced-transparency: reduce)", "(forced-colors: active)"];
const WALLPAPER_IDLE_GRACE_MS = 250;
const WALLPAPER_FIRST_DRAW_MS = 4000;
let wallpaperIdleReady = false;
let wallpaperDrawTimer = 0;
const wallpaperFailures = new Set<string>();

/** A narrow desktop window is still desktop. Only mobile browsers get a second, in-page renderer. */
function mobileWallpaperBrowser(): boolean {
  const nav = navigator as Navigator & { userAgentData?: { mobile?: boolean } };
  const hint = nav.userAgentData?.mobile;
  return typeof hint === "boolean" ? hint : /\b(?:Android|iPhone|iPad|iPod)\b/i.test(nav.userAgent);
}

function stopWallpaper(frame: HTMLIFrameElement | null, failed = false): void {
  if (!frame) return;
  if (failed) wallpaperFailures.add(frame.getAttribute("src") || "");
  window.clearTimeout(wallpaperDrawTimer);
  wallpaperDrawTimer = 0;
  frame.remove();
}

function syncWallpaper(boot: Boot): void {
  const root = document.documentElement;
  let frame = q("#mh-living-wallpaper") as HTMLIFrameElement | null;
  const params = boot.wallpaper;
  if (!wallpaperIdleReady || embedded || document.hidden || !mobileWallpaperBrowser() || root.dataset.miosNativeBackdrop === "true" ||
      WALLPAPER_PREFS.some((pref) => matchMedia(pref).matches) || !params || !params.a0) {
    stopWallpaper(frame);
    return;
  }
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) if (key !== "mobileFps" && key !== "nativeSim") query.set(key, String(value));
  // Reuse the canonical ocean, at the native Linux sim resolution and bounded mobile workload.
  query.set("fps", String(Math.min(30, Number(params.fps), Number(params.mobileFps))));
  query.set("dpr", String(Math.min(1, Number(params.dpr))));
  query.set("sim", String(Math.min(0.25, Number(params.sim), Number(params.nativeSim))));
  query.set("intro", "0");
  query.set("portal", "1");
  query.set("mode", root.getAttribute("data-theme") === "light" ? "light" : "dark");
  const src = "/portal/home/wallpaper?" + query.toString();
  if (frame?.getAttribute("src") === src) return;
  stopWallpaper(frame);
  if (wallpaperFailures.has(src)) return;
  frame = document.createElement("iframe");
  frame.id = "mh-living-wallpaper";
  frame.title = "MiOS living wallpaper";
  frame.tabIndex = -1;
  frame.setAttribute("aria-hidden", "true");
  frame.sandbox.add("allow-scripts");
  frame.referrerPolicy = "no-referrer";
  frame.setAttribute("src", src);
  document.body.prepend(frame);
  const pending = frame;
  wallpaperDrawTimer = window.setTimeout(() => {
    if (pending.isConnected && !pending.hasAttribute("data-ready")) stopWallpaper(pending, true);
  }, WALLPAPER_FIRST_DRAW_MS);
}

function watchWallpaper(boot: Boot): void {
  if (embedded) return;
  window.addEventListener("message", (event) => {
    const frame = q("#mh-living-wallpaper") as HTMLIFrameElement | null;
    if (!frame || event.source !== frame.contentWindow || event.origin !== "null") return;
    if (event.data?.miosWallpaper === "ready") {
      window.clearTimeout(wallpaperDrawTimer);
      wallpaperDrawTimer = 0;
      frame.setAttribute("data-ready", "");
    }
    if (event.data?.miosWallpaper === "lost") stopWallpaper(frame, true);
  });
  const sync = () => syncWallpaper(boot);
  new MutationObserver(sync).observe(document.documentElement, { attributes: true, attributeFilter: ["data-mios-native-backdrop"] });
  document.addEventListener("visibilitychange", sync);
  // Never add an optional subframe to the initial navigation's load barrier.
  // Native WebView hosts can finish their own presentation handshake first.
  const queue = () => window.setTimeout(() => {
    const start = () => { wallpaperIdleReady = true; sync(); };
    if ("requestIdleCallback" in window) window.requestIdleCallback(start, { timeout: 500 });
    else start();
  }, WALLPAPER_IDLE_GRACE_MS);
  if (document.readyState === "complete") queue();
  else window.addEventListener("load", queue, { once: true });
  for (const pref of WALLPAPER_PREFS) matchMedia(pref).addEventListener?.("change", sync);
}

/** Colors: the person's choice, else [theme].mode; "auto" follows the device. */
function setMode(boot: Boot, given = ""): void {
  const mode = given || (embedded ? "auto" : store("mode") || boot.mode || "dark");
  const light = mode === "light" || (mode === "auto" && window.matchMedia("(prefers-color-scheme:light)").matches);
  document.documentElement.setAttribute("data-theme", light ? "light" : "dark");
  document.querySelectorAll("[data-act=mode]").forEach((b) => b.setAttribute("aria-pressed", String(b.getAttribute("data-value") === mode)));
  q("meta[name=theme-color]")?.setAttribute("content", getComputedStyle(document.documentElement).getPropertyValue("--c-page").trim());
  syncWallpaper(boot);
  document.querySelectorAll("[data-home-chat] iframe").forEach((f) => tintChat(f as HTMLIFrameElement));
  document.querySelectorAll("[data-peer-frame] iframe").forEach((f) => tellPeer(f as HTMLIFrameElement));
}

// A standalone visual viewport may omit part of an otherwise interactive
// window. Probe the document, never the dimensions of the physical screen.
function usableWindowEdge(vv: VisualViewport): boolean {
  if (window.top !== window || vv.scale !== 1 || vv.offsetTop || vv.offsetLeft ||
      !((navigator as Navigator & { standalone?: boolean }).standalone ||
        window.matchMedia("(display-mode: standalone), (display-mode: fullscreen)").matches) ||
      document.documentElement.hasAttribute("data-mios-native-dock")) return false;
  let focus = document.activeElement;
  if (focus instanceof HTMLIFrameElement) {
    const inner = focus.contentDocument;
    if (!inner) return false;
    focus = inner.activeElement;
  }
  if (focus instanceof HTMLElement && focus.isContentEditable || focus?.matches("input,textarea,select")) return false;
  const keyboard = (navigator as Navigator & { virtualKeyboard?: { boundingRect: DOMRect } }).virtualKeyboard;
  return !keyboard?.boundingRect.height && !!document.elementFromPoint(window.innerWidth / 2, window.innerHeight - 1);
}

/** Iframes get their own layout viewport. Fit the parent too when a phone keyboard
 * reduces only the top-level visual viewport. Leave pinch zoom and the regular
 * dynamic/standalone CSS sizes intact. */
function fitSessionFrames(): void {
  const vv = window.visualViewport;
  const root = document.documentElement;
  if (vv && vv.scale > 0 && vv.scale !== 1) return;
  // Safari in standalone mode can report the safe content rectangle while
  // layout and wallpaper already extend under the system bars. Reserve those
  // insets for controls only. A software keyboard still reduces every frame.
  const installed = (navigator as Navigator & { standalone?: boolean }).standalone ||
    window.matchMedia("(display-mode: standalone), (display-mode: fullscreen)").matches ||
    root.hasAttribute("data-mios-native-dock");
  const style = getComputedStyle(root);
  const safe = installed ? (parseFloat(style.getPropertyValue("--mh-screen-top")) || 0) +
    (parseFloat(style.getPropertyValue("--mh-screen-bottom")) || 0) : 0;
  const reduced = !!vv && vv.scale === 1 && vv.height > 0 && Math.abs(vv.width - window.innerWidth) <= 2 &&
    window.innerHeight - vv.height > safe + 1 && !usableWindowEdge(vv);
  root.toggleAttribute("data-window-fit", installed && !reduced && window.top === window &&
    !root.hasAttribute("data-mios-native-dock"));
  if (reduced) root.style.setProperty("--mh-viewport", Math.ceil(vv.height) + "px");
  else root.style.removeProperty("--mh-viewport");
  root.toggleAttribute("data-visual-fit", reduced);
  const active = document.activeElement;
  if (reduced && active instanceof HTMLIFrameElement && active.closest(".mh-frame")) {
    active.scrollIntoView({ block: "nearest" });
  }
}

/** Another machine's page in the frame takes the colors chosen here. */
function tellPeer(f: HTMLIFrameElement): void {
  if (f.src) f.contentWindow?.postMessage({ mios: "mode", mode: document.documentElement.getAttribute("data-theme") }, new URL(f.src).origin);
}

function isPhone(s: HomeState): boolean {
  return window.matchMedia("(max-width:" + s.view.phone_max_px + "px)").matches;
}

/** On a phone the sidebar is a drawer over the page; on a wide screen the button folds it away for good. */
function setDrawer(s: HomeState, open: boolean): void {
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
  const dock = q(".mh-portal-dock");
  if (dock) dock.inert = next.pageInert;
  if (phone && open) side.querySelector<HTMLElement>(".mh-nav a")?.focus();
  else if (phone && was) burger.focus();
}

function navShown(s: HomeState): boolean {
  return isPhone(s) ? q(".mh-shell")?.getAttribute("data-nav-open") === "true" : store("nav") !== "hidden";
}

/** Native adapters already provide a dock. Relocate the same Menu control; the marker affects presentation only. */
function syncDockPresentation(): void {
  const menu = q("[data-act=nav-toggle]");
  const dock = q(".mh-portal-dock");
  const topSlot = q("[data-native-menu]");
  if (!menu || !dock || !topSlot) return;
  const target = document.documentElement.dataset.miosNativeDock === "true" ? topSlot : dock;
  if (menu.parentElement === target) return;
  const focused = document.activeElement === menu;
  target.prepend(menu);
  if (focused) menu.focus();
}

/** The other machine whose page is open, or null for this one and for all machines. */
function peerOf(s: HomeState): { host: HostRow | undefined } | null {
  if (!s.place.host || s.place.page === (s.view.nav[0] || { id: "" }).id) return null;
  const host = findHost(s.view, s.place.host);
  return host && host.self ? null : { host };
}

function paintNav(s: HomeState): void {
  const input = q("[data-act=nav-filter]") as HTMLInputElement | null;
  const text = input ? input.value : "";
  paint(q(".mh-nav"), text.trim() ? renderNavSearch(s.view, s.place, text) : renderNav(s.view, s.place));
}

function renderChrome(s: HomeState): void {
  paintNav(s);
  paint(q("[data-host-title]"), renderHostTitle(s.view, s.place));
  paint(q(".mh-hostlist"), renderHostList(s.view, s.place));
  paint(q('[data-head="' + s.place.page + '"]'), renderHead(s.view, s.place));
  const context = dockContext(s.place.page);
  const home = q("[data-dock-home]");
  if (home) {
    home.hidden = !context.showHome;
    home.setAttribute("href", routeHref(s.place.host, s.view.nav[0]?.id || "home"));
  }
  const search = q("[data-act=dock-find]");
  if (search) {
    search.setAttribute("aria-label", context.search);
    search.title = context.search;
  }
  const item = s.view.nav.find((n) => n.id === s.place.page);
  const host = s.place.host ? findHost(s.view, s.place.host) : undefined;
  document.title = [item ? item.label : "", host ? host.label : "", s.view.title].filter(Boolean).join(" - ");
}

function renderPage(s: HomeState): void {
  const id = s.place.page;
  const page = q('.mh-page[data-page="' + id + '"]');
  if (peerOf(s)) { showPeer(s); return; }
  const all = MACHINE_PAGES.includes(id) && !onSelf(s.view, s.place);
  page?.toggleAttribute("data-all", all);
  const slot = q('[data-slot="' + id + '"]');
  if (id === "home") paintHome(s);
  if (id === "logs") paintLogs(s);
  // An open chat stays: one missed answer must not take the conversation away.
  if (id === "chat" && !q('[data-frame="chat"] iframe')) openFrame("chat", s.view.chat, "Loading MiOS AI...", renderChatOff(s.view));
  const fn = RENDERERS[id];
  if (!slot || !(fn || all)) return;
  const open = new Set(Array.from(slot.querySelectorAll("details[open]"), (d) => d.getAttribute("data-desktop-host") ?? d.getAttribute("data-destination")));
  const desktopExpanded = new Set(Array.from(slot.querySelectorAll("details[data-desktop-other][open]"),
    (d) => d.closest("[data-desktop-slot]")?.getAttribute("data-desktop-slot")));
  const focusedDestination = document.activeElement?.closest<HTMLElement>("summary")?.parentElement?.dataset.destination;
  paint(slot, id === "overview" ? overviewHtml(s, all) : all ? renderMachines(s.view, id) : id === "desktops" ? renderDesktops(s.view, s.place.host) : fn(s.view, s.samples));
  if (id === "overview") {
    fillConfig(s);
    slot.querySelectorAll<HTMLDetailsElement>("details[data-destination]").forEach((d) => {
      if (open.has(d.dataset.destination ?? "")) {
        d.open = true;
        if (d.dataset.destination) paintDesktops(s, d.dataset.destination);
      }
      if (focusedDestination && focusedDestination === d.dataset.destination) d.querySelector("summary")?.focus();
    });
  }
  if (id === "models") fillSwarm(s);
  if (id === "apps") { fillServices(s); fillAppSearch(); }
  if (id === "desktops") {
    slot.querySelectorAll<HTMLElement>("[data-desktop-host] [data-desktop-slot]").forEach((d) => {
      if (desktopExpanded.has(d.getAttribute("data-desktop-slot"))) d.dataset.desktopExpanded = "1";
    });
    loadOpenDesktops(s);
  }
}

// ---------------------------------------------------------------- Overview: every machine, live desktops

function streamsOf(s: HomeState): Record<string, string> {
  return Object.fromEntries(s.view.hosts.map((h) => [h.name, streamOf(s.desktops[h.name])]));
}

/** All machines: the figures, the destination cards; one machine: the mesh strip over its page. */
function overviewHtml(s: HomeState, all: boolean): string {
  if (all) return renderMeshOverview(s.view, s.mesh, streamsOf(s), s.meshSamples, s.view.limits);
  return (embedded ? "" : renderMeshStrip(s.view, s.mesh, streamsOf(s), s.meshSamples, s.view.limits)) + renderOverview(s.view, s.samples);
}

/** Ask every other online MiOS machine's Portal for its quick stats, in parallel, each within [portal.home].probe_timeout_s. */
async function fetchMesh(s: HomeState): Promise<void> {
  if (!s.facts || s.asking || embedded || s.place.page !== "overview" || peerOf(s)) return;
  s.asking = true;
  const home = s.facts.ssot.home;
  const wait = Math.max(1, home.probe_timeout_s || s.view.refresh_s) * 1000;
  const now = Date.now() / 1000;
  const keep = keepOf(home.history_samples);
  const ask = async (h: HostRow): Promise<void> => {
    const prev = s.mesh[h.name];
    if (h.self) return;
    if (!h.online) { s.mesh[h.name] = nextLive(prev, "off", null, now); return; }
    if (h.kind !== "mios" || !home.mesh_stats) { s.mesh[h.name] = nextLive(prev, "none", null, now); return; }
    const url = statsUrl(h, window.location.protocol);
    if (!url) { s.mesh[h.name] = nextLive(prev, h.portalUp === false ? "error" : "blocked", null, now); return; }
    if (!prev) s.mesh[h.name] = nextLive(prev, "loading", null, now);
    const stop = new AbortController();
    const timer = window.setTimeout(() => stop.abort(), wait);
    try {
      const r = await fetch(url, { credentials: "include", cache: "no-store", mode: "cors", signal: stop.signal });
      const stats = r.ok ? parseStats(await r.json()) : null;
      s.mesh[h.name] = nextLive(s.mesh[h.name], answerState(r.status, stats), stats, now, keep);
    } catch (_e) {
      s.mesh[h.name] = nextLive(s.mesh[h.name], "error", null, now);
    } finally {
      window.clearTimeout(timer);
    }
  };
  const desks = s.view.hosts.filter((h) => h.online && h.kind !== "device" && !s.desktops[h.name]).map((h) => fetchDesktops(s, h.name));
  try {
    await Promise.all([...s.view.hosts.map(ask), ...desks]);
  } finally {
    s.asking = false;
  }
  const sample = meshSample(aggregate(s.view.hosts, s.mesh, streamsOf(s), s.view.limits), Date.now() / 1000);
  if (sample) s.meshSamples = s.meshSamples.concat(sample).slice(-keep);
  if (s.place.page === "overview" && !peerOf(s)) renderPage(s);
}

/** This machine's own figures, from each new facts. */
function selfLive(s: HomeState): void {
  const me = s.view.hosts.find((h) => h.self);
  if (me && s.facts) s.mesh[me.name] = nextLive(s.mesh[me.name], "self", selfStats(s.view), s.facts.ts, keepOf(s.facts.ssot.home.history_samples));
}

function loadOpenDesktops(s: HomeState): void {
  const cards = Array.from(document.querySelectorAll(".mh-page:not([hidden]) [data-desktop-host] [data-desktop-slot]"));
  void (async () => {
    for (const slot of cards) {
      if (!slot.isConnected) return;
      await loadDesktops(s, slot.getAttribute("data-desktop-slot") || "");
    }
  })();
}

/** Whether the selected page may frame a peer. Remote desktop launches are never peer dashboards. */
export function peerUsesFrame(host: HostRow, page: string): boolean {
  return host.online && !(host.kind === "mios" && page === "desktops");
}

/** Another machine: its own Portal in a frame, signed in there; or the reason it cannot be shown. */
function showPeer(s: HomeState): void {
  const peer = peerOf(s);
  const box = q("[data-peer-frame]");
  if (!peer || !box) return;
  const host = peer.host;
  const label = (s.view.nav.find((n) => n.id === s.place.page) || { label: "" }).label;
  // A remote desktop launch is not a peer dashboard: the chosen machine's authorized
  // viewer must navigate the top-level page, never live inside another Portal frame.
  const src = !host || !peerUsesFrame(host, s.place.page) ? ""
    : host.kind === "device" ? deviceFrameHref(host.portal, window.location, s.view.suffix)
    : host.portalUp !== false && host.kind === "mios" ? frameHref(host.portal, s.place.page, window.location, s.view.suffix) : "";
  const title = q("[data-peer-title]");
  if (title) title.textContent = label;
  paint(q("[data-peer-head]"), '<span class="mh-note">' + esc(host ? host.label : s.place.host) + "</span>");
  const why = renderPeer(s.view, s.place, src);
  paint(q("[data-peer-state]"), why);
  box.hidden = Boolean(why);
  q('.mh-page[data-page="@peer"]')?.toggleAttribute("data-framed", !why);
  if (why) {
    if (s.place.page === "desktops" && host?.kind === "mios") box.querySelector("iframe")?.remove();
    loadOpenDesktops(s);
    return;
  }
  let f = box.querySelector("iframe");
  if (!f) {
    f = document.createElement("iframe");
    box.appendChild(f);
  }
  f.title = label + " on " + (host ? host.label : "");
  if (host && host.kind === "device") {
    f.setAttribute("allow", DEVICE_FRAME_ALLOW);
    f.setAttribute("allowfullscreen", "");
  }
  if (f.getAttribute("src") !== src) f.src = src;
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

function go(s: HomeState, place: Place, moveFocus = true): void {
  s.place = embedded ? { ...place, host: s.view.self.name } : place;
  const filter = q("[data-act=nav-filter]") as HTMLInputElement | null;
  if (filter && moveFocus) filter.value = "";
  const open = peerOf(s) ? "@peer" : place.page;
  document.querySelectorAll(".mh-page").forEach((p) => { (p as HTMLElement).hidden = p.getAttribute("data-page") !== open; });
  renderChrome(s);
  renderPage(s);
  loadFeeds(s);
  document.querySelectorAll("details.mh-menu[open]").forEach((d) => d.removeAttribute("open"));
  if (isPhone(s)) setDrawer(s, false);
  if (place.page === "settings" && !peerOf(s)) openSettings(s);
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

let settings: { store: SettingsStore; view: SettingsView } | null = null;

function openSettings(s: HomeState): void {
  const box = q("[data-settings]");
  if (!box) return;
  if (!settings) {
    const store = serverStore("");
    settings = { store, view: mountSettings(box, store, toast) };
  }
  settings.store.base = routeHref(s.place.host, "settings");
  settings.view.show(s.place.item);
}

function openFrame(name: string, src: string, empty: string, off = ""): void {
  const box = q('[data-frame="' + name + '"]');
  if (!box || box.getAttribute("data-src") === src + off) return;
  box.setAttribute("data-src", src + off);
  if (!src) {
    box.innerHTML = renderState("loading", empty);
    return;
  }
  const blocked = off || renderBlockedFrame(src, window.location.protocol);
  if (blocked) {
    box.innerHTML = blocked;
    return;
  }
  const f = document.createElement("iframe");
  f.title = "AI chat";
  f.src = src;
  f.setAttribute("allow", "clipboard-read; clipboard-write; microphone");
  box.textContent = "";
  box.appendChild(f);
}

// ---------------------------------------------------------------- home

function askForm(): { mode: string; input: HTMLInputElement } | null {
  const form = q("form[data-act=ask]") as HTMLFormElement | null;
  const input = form ? (form.querySelector("input[name=q]") as HTMLInputElement) : null;
  return form && input ? { mode: form.dataset.mode === "ai" ? "ai" : "web", input } : null;
}

function setAskMode(s: HomeState, mode: string, keep = true): void {
  const form = q("form[data-act=ask]") as HTMLFormElement | null;
  if (form) form.dataset.mode = mode === "ai" ? "ai" : "web";
  if (keep) store("ask", mode);
  paintHome(s);
}

function paintHome(s: HomeState): void {
  const f = askForm();
  if (!f) return;
  const note = renderHomeNote(s.view, f.mode);
  paint(q("[data-home-note]"), note);
  paint(q("[data-home-more]"), renderHomeMore(s.view, s.recent));
  const ai = f.mode === "ai";
  f.input.placeholder = ai ? "Ask MiOS AI" : "Search the web";
}

function saveRecent(s: HomeState, add?: Recent): void {
  if (add) s.recent = [add, ...s.recent.filter((r) => r.kind !== add.kind || r.q !== add.q)].slice(0, RECENT_MAX);
  // A long conversation keeps its question and drops its text, so the list always fits.
  store("recent", JSON.stringify(s.recent.map((r) => (JSON.stringify(r.turns || []).length > 60000 ? { kind: r.kind, q: r.q } : r))));
  paint(q("[data-home-more]"), renderHomeMore(s.view, s.recent));
}

async function webSearch(s: HomeState, text: string): Promise<void> {
  const out = q("[data-home-out]");
  const chat = q("[data-home-chat]");
  if (!out) return;
  if (chat) chat.hidden = true;
  out.hidden = false;
  paint(out, renderResults({ state: "loading", q: text, results: [] }));
  saveRecent(s, { kind: "web", q: text });
  let found: Record<string, unknown> | null = null;
  try {
    found = await getJson("/portal/search?format=json&q=" + encodeURIComponent(text));
  } catch (_e) {
    found = null;
  }
  const ok = Boolean(found && Array.isArray(found.results));
  const outcome: SearchOutcome = { state: ok ? "ok" : "error", q: text, results: ok && found ? (found.results as SearchOutcome["results"]) : [] };
  paint(out, renderResults(outcome));
  toast(ok ? hitsOf(outcome).length + " results" : "The web search did not answer", true);
}

/** The chat pane is this Portal's own page, so it takes the colors of the mode in use. */
function tintChat(f: HTMLIFrameElement): void {
  const root = f.contentDocument && f.contentDocument.documentElement;
  if (!root) return;
  const css = getComputedStyle(document.documentElement);
  for (const [to, from] of [["--fg", "--c-text"], ["--bg", "--c-page"], ["--accent", "--c-link"]]) root.style.setProperty(to, css.getPropertyValue(from));
  root.style.colorScheme = css.colorScheme;
}

/** A new question opens the existing chat pane (/v1) afresh; the pane keeps the conversation and reports it for the recent list. */
function askChat(text: string, turns: Recent["turns"]): void {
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

function submitAsk(s: HomeState): void {
  const f = askForm();
  const text = f ? f.input.value.trim() : "";
  if (!f || !text || renderHomeNote(s.view, f.mode)) return;
  if (f.mode === "web") { void webSearch(s, text); return; }
  f.input.value = "";
  saveRecent(s, { kind: "ai", q: text });
  askChat(text, []);
}

// ---------------------------------------------------------------- pages with feeds of their own

/** Apply a page feed response only if no newer request for that feed has started. */
export async function fetchLatestFeed(
  generations: Map<string, number>,
  url: string,
  read: typeof getJson,
  apply: (value: Record<string, unknown> | null) => void,
): Promise<void> {
  const generation = (generations.get(url) ?? 0) + 1;
  generations.set(url, generation);
  const value = await read(url).catch(() => null);
  if (generations.get(url) === generation) apply(value);
}

/** What a page needs beside the facts; fetched while it is open. */
function loadFeeds(s: HomeState): void {
  const id = peerOf(s) ? "" : s.place.page;
  const then = (url: string, done: (j: Record<string, unknown> | null) => void) =>
    void fetchLatestFeed(s.feedGenerations, url, getJson, done);
  if (id === "overview") void fetchMesh(s);
  if (id === "overview") then("/portal/config/status", (j) => { s.config = j || { error: true }; fillConfig(s); });
  if (id === "models") then("/portal/swarm", (j) => { s.swarm = j || { error: true }; fillSwarm(s); });
  if (id === "apps" || id === "logs") then("/portal/stats", (j) => { s.stats = j || { error: true }; fillServices(s); paintLogs(s); });
  if (id === "overview" || id === "updates") {
    then("/portal/status", (j) => {
      const nodes = (j && Array.isArray(j.nodes) ? j.nodes : []) as SpecNode[];
      s.spec = nodes.find((n) => n.local) || null;
      if (s.facts) setView(s, s.facts);
      if (s.place.page === id) renderPage(s);
    });
  }
}

function fillConfig(s: HomeState): void {
  const card = q('[data-fill="config"]');
  if (!card || !s.config) return;
  const j = s.config;
  const theme = String(j.theme || "unknown");
  const kvs: Array<[string, unknown]> = [["User", j.user], ["Version", j.version], ["Sections", j.sections], ["Override", j.override ? "present" : "none"], ["Theme", theme]];
  paint(card, "<h2>Configuration</h2>" + (j.error ? renderState("error", "The configuration status could not be read.")
    : kvs.map(([k, v]) => '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null ? "?" : v) + "</code></div>").join("")) +
    '<div class="mh-actions"><a class="mh-btn" href="' + esc(routeHref("", "settings")) + '">Edit in Settings</a></div>');
}

function fillSwarm(s: HomeState): void {
  const grid = q('[data-fill="swarm"]');
  if (!grid || !s.swarm) return;
  const agents = (Array.isArray(s.swarm.agents) ? s.swarm.agents : []) as Array<Record<string, unknown>>;
  paint(grid, s.swarm.error ? renderState("error", "The list of agents could not be read.") : agents.map((n) => {
    const live = Array.isArray(n.live_models) && n.live_models.length ? (n.live_models as string[]).join(", ") : String(n.model || "-");
    return '<div class="mh-card' + (n.reachable ? "" : " off") + '"><h3>' + dot(n.reachable ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span></h3>" +
      '<div class="mh-kv"><b>Models</b><code>' + esc(live) + "</code></div>" +
      '<div class="mh-meta"><span class="mh-badge">' + esc(n.lane || n.role || "node") + "</span><span>" + esc(n.reachable ? n.ms + " ms" : "off: it does not answer") + "</span></div></div>";
  }).join("") || renderState("empty", "No agents are registered."));
}

/** Discovered services that no page lists yet, so each service stays in one place. */
function fillServices(s: HomeState): void {
  const box = q('[data-keep="services"]');
  if (!box) return;
  const ports = new Set(tilesOf(s.view).map((t) => t.port));
  const list = (s.stats && Array.isArray(s.stats.services) ? s.stats.services : []) as Array<Record<string, unknown>>;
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

function logSources(s: HomeState): LogSource[] | null {
  if (!s.stats) return null;
  const list = (Array.isArray(s.stats.services) ? s.stats.services : []) as Array<Record<string, unknown>>;
  return list.filter((x) => x.kind !== "terminal").map((x) => ({ name: String(x.name), port: Number(x.port), container: String(x.container || ""), ok: Boolean(x.ok) }));
}

function paintLogs(s: HomeState): void {
  if (s.place.page !== "logs") return;
  paint(q("[data-log-pick]"), renderLogPicker(logSources(s), s.place.item));
  const box = q("[data-log]");
  if (!box || box.getAttribute("data-port") === s.place.item) return;
  box.setAttribute("data-port", s.place.item);
  void readLog(s.place.item);
}

async function readLog(port: string): Promise<void> {
  const box = q("[data-log]");
  paint(box, renderLog(port ? "loading" : "idle"));
  if (!port) return;
  const d = await getJson("/portal/service/" + encodeURIComponent(port)).catch(() => null);
  if (box && box.getAttribute("data-port") === port) paint(box, d ? renderLog("ok", d) : renderLog("error"));
}

function fillAppSearch(): void {
  const box = q('[data-keep="appsearch"]');
  if (!box || box.childElementCount) return;
  box.innerHTML = "<h2>Installed apps</h2>" +
    '<form class="mh-form" data-act="appsearch"><input name="q" type="search" placeholder="Search installed apps (browser, htop, steam)" aria-label="Search installed apps"><button class="mh-btn" type="submit">Search</button></form>' +
    '<div class="mh-grid" data-appsearch-results style="margin-top:var(--mh-sp-6)"></div>';
}

async function appSearch(query: string): Promise<void> {
  const out = q("[data-appsearch-results]");
  if (!out) return;
  out.innerHTML = renderState("loading", "Searching...");
  try {
    const j = await getJson("/v1/app-search?limit=12&query=" + encodeURIComponent(query));
    if (!j) throw new Error("no answer");
    const hits = (Array.isArray(j.hits) ? j.hits : []) as Array<Record<string, unknown>>;
    out.innerHTML = hits.length ? hits.map((a) => '<div class="mh-card"><div class="mh-meta">' + esc(a.category || "app") + "</div><h3><span class=\"mh-t\">" + esc(a.name) + "</span></h3>" +
      (a.description ? '<div class="mh-kv">' + esc(a.description) + "</div>" : "") + (a.launch ? "<code>" + esc(a.launch) + "</code>" : "") + "</div>").join("")
      : renderState("empty", "No app is called " + query + ".");
  } catch (_e) {
    out.innerHTML = renderState("error", "The app search did not answer.");
  }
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
  const box = q(".mh-page:not([hidden]) [data-delivery]");
  if (!box) return;
  const any = Object.values(s.desktops)[0];
  const choices = any ? desktopOptions(any).delivery : ["both", "app", "browser"];
  if (!choices.includes(s.delivery)) s.delivery = choices[0];
  const label: Record<string, string> = { both: "App and browser", app: "Default app", browser: "Browser" };
  box.innerHTML = '<span class="mh-seg" role="group" aria-label="Open sessions in">' + choices.map((c) =>
    '<button type="button" data-act="delivery" data-value="' + esc(c) + '" class="' + (c === s.delivery ? "active" : "") + '" aria-pressed="' + (c === s.delivery) + '">' + esc(label[c] || c) + "</button>").join("") + "</span>";
}

function desktopSlot(host: string): HTMLElement | undefined {
  return Array.from(document.querySelectorAll<HTMLElement>(".mh-page:not([hidden]) [data-desktop-slot]")).find((el) => el.getAttribute("data-desktop-slot") === host);
}

function paintDesktops(s: HomeState, host: string): void {
  const slot = desktopSlot(host);
  const facts = s.desktops[host];
  if (!slot || !facts) return;
  const dv = desktopOptions(facts, s.view.join);
  // Overview's expanded diagnostics keep their existing layout. Remote desktops is a dedicated launch surface.
  const launch = !!slot.closest("[data-desktop-host]");
  if (launch && facts.host.toLowerCase() !== host.toLowerCase()) {
    slot.innerHTML = renderState("error", "Desktop inventory does not match this machine.");
    return;
  }
  const expanded = slot.dataset.desktopExpanded === "1" || !!slot.querySelector("details[data-desktop-other][open]");
  delete slot.dataset.desktopExpanded;
  slot.innerHTML = launch ? renderDesktopLaunch(dv.options, dv.state, dv.detail, ideTiles(facts)) :
    renderIdeTiles(ideTiles(facts)) + renderDesktopOptions(filterDelivery(dv, s.delivery), dv.state, dv.detail);
  if (expanded) slot.querySelector("details[data-desktop-other]")?.setAttribute("open", "");
}

/** Puts text on the clipboard; false where the browser refuses. */
function copyText(text: string): boolean {
  try {
    if (navigator.clipboard && window.isSecureContext) { void navigator.clipboard.writeText(text).catch(() => toast("Copy refused: select the text instead")); return true; }
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    const done = document.execCommand("copy");
    area.remove();
    return done;
  } catch (_e) {
    return false;
  }
}

/** One host's desktop facts into s.desktops; false when they could not be read. */
async function fetchDesktops(s: HomeState, host: string): Promise<boolean> {
  if (s.desktops[host]) return true;
  if (s.pending[host]) return false;
  s.pending[host] = true;
  let j: DesktopFacts | null = null;
  try {
    j = (await getJson("/portal/home/desktops?host=" + encodeURIComponent(host))) as DesktopFacts | null;
  } catch (_e) {
    j = null;
  }
  s.pending[host] = false;
  if (j && j.object === DESKTOPS_OBJECT) s.desktops[host] = j;
  return Boolean(s.desktops[host]);
}

async function loadDesktops(s: HomeState, host: string): Promise<void> {
  if (s.pending[host]) return;
  if (await fetchDesktops(s, host)) {
    paintDesktops(s, host);
    return;
  }
  const slot = desktopSlot(host);
  if (slot) slot.innerHTML = renderState("error", "The desktop sessions could not be listed.", "Return to this page to try once more.");
}

/** Same-origin installed PWA navigation: never use a new browsing context or cross-origin parent. */
export function desktopNavigation(win: Window, href: string): boolean {
  if (!PORTAL_DESKTOP.test(href)) return false;
  try {
    const top = win.top;
    if (!top || top.location.origin !== win.location.origin) return false;
    top.location.assign(href);
    return true;
  } catch (_e) { return false; }
}

/** How long another machine's desktop may take before the bar offers its own Portal, and how often it is asked again. */
const DESK_WAIT_MS = 15000;
const DESK_RETRIES = 2;
let closeDesk: ((back: boolean) => void) | null = null;

/**
 * Another machine's desktop over this whole page, in its own frame: this page's address, window and installed app stay.
 * That machine signs the person in and decides who may show it. Until its page answers, a bar on top closes the layer
 * again (a sign-in shows below it) and, after a while, offers the machine's own Portal.
 */
function openPeerDesktop(src: string, link: string): void {
  if (closeDesk) return;
  const origin = new URL(src).origin;
  const name = new URL(src).hostname.split(".")[0];
  const opener = document.activeElement as HTMLElement | null;
  const shell = q(".mh-shell");
  const layer = document.createElement("div");
  layer.className = "mh-over";
  layer.setAttribute("role", "dialog");
  layer.setAttribute("aria-label", name + " desktop");
  layer.innerHTML = '<div class="mh-over-bar"><p role="status">Opening ' + esc(name) + '…</p><button type="button" class="mh-btn">Close</button></div>' +
    '<iframe title="' + esc(name) + ' desktop" allow="clipboard-read; clipboard-write; fullscreen; keyboard-map; microphone; autoplay" allowfullscreen></iframe>';
  const frame = layer.querySelector("iframe") as HTMLIFrameElement;
  const close = layer.querySelector("button") as HTMLButtonElement;
  // A page zoomed by a pinch or a focused field would show only part of the desktop and push its toolbar off the screen.
  // Only this top page's viewport counts on a phone: hold it at 1 while the layer is open, which also undoes a zoom.
  const viewport = q("meta[name=viewport]");
  const normal = viewport?.getAttribute("content") || "";
  viewport?.setAttribute("content", normal + ", maximum-scale=1");
  let asked = 0;
  const wait = window.setTimeout(() => {
    const p = layer.querySelector("p");
    if (p) p.innerHTML = "If " + esc(name) + ' shows no sign-in or desktop here, <a href="' + esc(link) + '" target="_top" rel="noopener">open its own Portal</a>.';
  }, DESK_WAIT_MS);
  // The on-screen keyboard shrinks only the top page's visible part; the frame follows it.
  const fit = (): void => {
    const vv = window.visualViewport;
    const pad = getComputedStyle(layer);
    // An installed iPhone app may leave the notch and Home bar areas out of the visible part: that is no keyboard.
    const areas = parseFloat(pad.paddingTop) + parseFloat(pad.paddingBottom);
    layer.removeAttribute("style");
    if (vv && vv.scale === 1 && vv.height > 0 && Math.abs(vv.width - window.innerWidth) <= 2 &&
        vv.height < layer.offsetHeight - areas - 1 && !usableWindowEdge(vv)) {
      layer.style.top = vv.offsetTop + "px";
      layer.style.height = vv.height + "px";
    }
    if (!layer.hasAttribute("data-ready")) return;
    frame.contentWindow?.postMessage({ mios: "insets", top: parseFloat(pad.paddingTop), right: parseFloat(pad.paddingRight),
      bottom: layer.style.height ? 0 : parseFloat(pad.paddingBottom), left: parseFloat(pad.paddingLeft) }, origin);
  };
  const heard = (e: MessageEvent): void => {
    if (e.source !== frame.contentWindow || e.origin !== origin) return;
    const what = (e.data as { mios?: string } | null)?.mios;
    if (what === "desktop-ready") { window.clearTimeout(wait); layer.setAttribute("data-ready", ""); fit(); frame.focus(); }
    else if (what === "desktop-close") closeDesk?.(true);
    // Its Portal's first page: the person has just signed in there, so ask for the desktop again.
    else if (what === "ready" && asked < DESK_RETRIES) { asked += 1; frame.src = src; }
  };
  const gone = (): void => closeDesk?.(false);
  const key = (e: KeyboardEvent): void => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); closeDesk?.(true); } };
  closeDesk = (back) => {
    closeDesk = null;
    window.clearTimeout(wait);
    window.removeEventListener("message", heard);
    window.removeEventListener("popstate", gone);
    window.removeEventListener("resize", fit);
    window.visualViewport?.removeEventListener("resize", fit);
    window.visualViewport?.removeEventListener("scroll", fit);
    layer.remove();
    viewport?.setAttribute("content", normal);
    if (shell) shell.inert = false;
    if (back && (window.history.state as { miosDesk?: boolean } | null)?.miosDesk) window.history.back();
    opener?.focus();
  };
  close.addEventListener("click", () => closeDesk?.(true));
  layer.addEventListener("keydown", key);
  window.addEventListener("message", heard);
  window.addEventListener("resize", fit);
  window.visualViewport?.addEventListener("resize", fit);
  window.visualViewport?.addEventListener("scroll", fit);
  // The phone's back gesture closes the desktop, not the Portal.
  window.history.pushState({ miosDesk: true }, "");
  window.addEventListener("popstate", gone);
  if (shell) shell.inert = true;
  frame.src = src;
  document.body.append(layer);
  fit();
  close.focus();
}

function confirmed(el: Element): boolean {
  const warning = el.getAttribute("data-confirm");
  return !warning || window.confirm(warning + "\n\nContinue?");
}

function closeMenus(): boolean {
  const open = q("details.mh-menu[open]");
  if (!open) return false;
  open.removeAttribute("open");
  open.querySelector("summary")?.focus();
  return true;
}

// Opt-in, local geometry only. No URL, account data, remote content or telemetry.
function checkDisplay(): void {
  if (embedded || document.querySelector(".mh-display-check")) return;
  closeMenus();
  const probe = document.createElement("div");
  probe.className = "mh-display-check";
  const report = document.createElement("pre");
  const done = document.createElement("button");
  const panel = document.createElement("section");
  done.type = "button";
  done.textContent = "Done";
  done.className = "mh-btn";
  panel.setAttribute("aria-label", "Display check");
  panel.append(report, done);
  const shellMarker = document.createElement("div");
  const fixedMarker = document.createElement("div");
  shellMarker.className = "mh-edge-shell";
  fixedMarker.className = "mh-edge-fixed";
  probe.append(shellMarker, fixedMarker, panel);
  document.body.appendChild(probe);
  const root = document.documentElement;
  const viewport = window.visualViewport;
  const px = (n: number): number => Math.round(n * 10) / 10;
  const pair = (w: number, h: number): string => px(w) + " × " + px(h);
  const box = (rect: DOMRect): string => pair(rect.width, rect.height) + " at " + px(rect.x) + ", " + px(rect.y);
  const geometry = (): void => {
    const win = probe.getBoundingClientRect();
    const shell = document.querySelector(".mh-shell")?.getBoundingClientRect();
    if (!shell) return;
    const inset = getComputedStyle(probe);
    const mode = (navigator as Navigator & { standalone?: boolean }).standalone ||
      matchMedia("(display-mode: standalone)").matches ? "installed" :
      matchMedia("(display-mode: fullscreen)").matches ? "fullscreen" : "tab";
    const hit = (x: number, y: number): string => {
      const item = document.elementFromPoint(x, y - 1);
      return !item ? "outside" : item.closest(".mh-shell") ? "Home" : "page";
    };
    shellMarker.style.top = px(shell.bottom - win.top) + "px";
    report.textContent = [
      "Display check · " + mode + " · " + (win.width > win.height ? "landscape" : "portrait"),
      "Home 2 · root " + (document.getElementById("mios-installed-window") ? "2" : "prior"),
      "Screen " + pair(screen.width, screen.height) + " · DPR " + px(devicePixelRatio),
      "Window " + pair(innerWidth, innerHeight) + " · client " + pair(root.clientWidth, root.clientHeight),
      "Visual " + (viewport ? pair(viewport.width, viewport.height) + " at " + px(viewport.offsetLeft) + ", " +
        px(viewport.offsetTop) + " · zoom " + px(viewport.scale) : "unavailable"),
      "Root " + box(root.getBoundingClientRect()), "Body " + box(document.body.getBoundingClientRect()),
      "Home " + box(shell), "Fixed " + box(win),
      "Safe top " + inset.paddingTop + " · bottom " + inset.paddingBottom,
      "Bottom hit · Home " + hit(win.width / 4, shell.bottom) + " · fixed " + hit(win.width * 3 / 4, win.bottom),
      "Left line = Home edge · right line = fixed edge"
    ].join("\n");
  };
  let pending = 0;
  // Rotation and keyboard transitions can suspend animation frames in WebKit.
  const queue = (): void => {
    if (!pending) pending = window.setTimeout(() => { pending = 0; geometry(); }, 80);
  };
  const observer = typeof ResizeObserver === "function" ? new ResizeObserver(queue) : null;
  observer?.observe(probe);
  const shell = document.querySelector(".mh-shell");
  if (shell) observer?.observe(shell);
  const finish = (): void => {
    if (pending) window.clearTimeout(pending);
    observer?.disconnect();
    window.removeEventListener("resize", queue);
    viewport?.removeEventListener("resize", queue);
    viewport?.removeEventListener("scroll", queue);
    document.removeEventListener("keydown", escape, true);
    window.removeEventListener("pagehide", finish);
    window.removeEventListener("hashchange", finish);
    probe.remove();
    document.querySelector<HTMLElement>(".mh-user summary")?.focus({preventScroll:true});
  };
  const escape = (e: KeyboardEvent): void => {
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); finish(); }
  };
  window.addEventListener("resize", queue);
  viewport?.addEventListener("resize", queue);
  viewport?.addEventListener("scroll", queue);
  document.addEventListener("keydown", escape, true);
  window.addEventListener("pagehide", finish);
  window.addEventListener("hashchange", finish);
  done.addEventListener("click", finish);
  geometry();
  done.focus({preventScroll:true});
}

function wire(s: HomeState): void {
  document.addEventListener("click", (e) => {
    const t = e.target as Element;
    const act = t.closest("[data-act]");
    const name = act ? act.getAttribute("data-act") : "";
    const value = (act && act.getAttribute("data-value")) || "";
    if (name === "dock-find") {
      if (s.place.page === "home") askForm()?.input.focus();
      else {
        setDrawer(s, true);
        q("[data-act=nav-filter]")?.focus();
      }
      return;
    }
    if (name === "display-check") { checkDisplay(); return; }
    if (name === "nav-toggle") { setDrawer(s, !navShown(s)); return; }
    if (name === "copy") { toast(copyText(value) ? "Copied" : "Copy refused: select the text instead", true); return; }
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
    if (name === "desktop-launch" && act) {
      if (desktopNavigation(window, act.getAttribute("href") || "")) e.preventDefault();
      else act.setAttribute("target", "_top");   // framed by another machine's page: leave its frame, which may not show a desktop
      return;
    }
    if (name === "desktop-over" && act) {
      const link = act.getAttribute("href") || "";
      const src = embedded ? "" : peerDesktopHref(link, window.location, s.view.suffix);
      if (src && !e.ctrlKey && !e.metaKey && !e.shiftKey) { e.preventDefault(); openPeerDesktop(src, link); }
      return;
    }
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
    document.querySelectorAll("details.mh-menu[open]").forEach((d) => { if (!d.contains(t) || t.closest(".mh-host-item")) d.removeAttribute("open"); });
  });
  // A click inside a frame reaches this page only as a lost focus.
  window.addEventListener("blur", () => document.querySelectorAll("details.mh-menu[open]").forEach((d) => d.removeAttribute("open")));
  document.addEventListener("submit", (e) => {
    const form = e.target as HTMLFormElement;
    const act = form.getAttribute("data-act");
    const input = form.querySelector("input[name=q]") as HTMLInputElement | null;
    if (act !== "ask" && act !== "appsearch") return;
    e.preventDefault();
    if (act === "ask") {
      const mode = (e as SubmitEvent).submitter?.getAttribute("value");
      if (mode === "web" || mode === "ai") setAskMode(s, mode);
      submitAsk(s);
    }
    else if (input && input.value.trim()) void appSearch(input.value.trim());
  });
  document.addEventListener("input", (e) => {
    const t = e.target as HTMLInputElement;
    if (t.getAttribute("data-act") === "nav-filter") paintNav(s);

  });
  document.addEventListener("change", (e) => {
    const t = e.target as HTMLInputElement;
    if (t.getAttribute("data-act") === "log-pick") window.location.hash = routeHref(s.place.host, "logs", t.value);
  });
  document.addEventListener("toggle", (e) => {
    const d = e.target as HTMLElement;
    if (!(d instanceof HTMLDetailsElement) || !d.open) return;
    const host = d.dataset.desktopHost ?? d.dataset.destination;
    if (!host || !d.querySelector("[data-desktop-slot]")) return;
    if (s.desktops[host]) paintDesktops(s, host);
    else void loadDesktops(s, host);
  }, true);
  // A chart tells the value under the pointer.
  document.addEventListener("pointermove", (e) => {
    const chart = (e.target as Element).closest ? (e.target as Element).closest(".mh-chart[data-values]") : null;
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
    const d = e.data as { mios?: string; page?: string; mode?: string; turns?: Recent["turns"] } | null;
    const chat = document.querySelector("[data-home-chat] iframe") as HTMLIFrameElement | null;
    const peer = document.querySelector("[data-peer-frame] iframe") as HTMLIFrameElement | null;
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
    if (e.key === "Escape" && !closeMenus()) {
      const destination = (e.target as Element).closest<HTMLDetailsElement>("details[data-destination][open]");
      if (destination) {
        e.preventDefault();
        destination.open = false;
        destination.querySelector("summary")?.focus();
      } else if (isPhone(s) && navShown(s)) setDrawer(s, false);
    }
    const typing = (e.target as Element).matches("input,select,textarea");
    if (e.key === "/" && !typing && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      setDrawer(s, true);
      q("[data-act=nav-filter]")?.focus();
    }
    if (e.key === "Enter" && (e.target as Element).getAttribute("data-act") === "nav-filter") q(".mh-nav a")?.click();
  });
  // In a frame the scheme is the outer page's, which says what it wants itself.
  if (!embedded) window.matchMedia("(prefers-color-scheme:light)").addEventListener("change", () => setMode(s.boot));
  window.visualViewport?.addEventListener("resize", fitSessionFrames);
  window.addEventListener("pageshow", fitSessionFrames);
  window.addEventListener("focus", fitSessionFrames);
  document.addEventListener("focusout", () => requestAnimationFrame(fitSessionFrames));
  fitSessionFrames();
  window.addEventListener("resize", () => {
    fitSessionFrames();
    const main = q("#mh-main");
    if (main && !isPhone(s)) main.inert = false;
  });
  window.addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    s.installPrompt = e as unknown as { prompt: () => void };
  });
}

function setView(s: HomeState, f: Facts): void {
  s.view = buildView(f, s.spec, window.location, s.boot.style, s.boot.style_stale);
  s.view.pins = stored<string>("pins") || s.view.pins;
}

async function tick(s: HomeState): Promise<void> {
  window.clearTimeout(s.timer);
  const foot = q("[data-foot]");
  try {
    const j = await getJson("/portal/home.json");
    if (!j || j.object !== FACTS_OBJECT) throw new Error("no facts");
    const first = !s.facts;
    s.facts = j as unknown as Facts;
    setView(s, s.facts);
    const sample = sampleOf(s.last, s.facts.ts, s.view.host);
    if (sample) s.samples = s.samples.concat(sample).slice(-keepOf(s.facts.ssot.home.history_samples));
    if (!s.last || s.facts.ts > s.last.t) s.last = { t: s.facts.ts, h: s.view.host };
    selfLive(s);
    setStyle(s.boot, s.view.phone_max_px);
    // A desktop icon's #/open/<app>: the first facts say where that app is now.
    const wanted = first ? s.opening : "";
    s.opening = "";
    const tile = wanted ? tilesOf(s.view).find((t) => t.id === wanted) : undefined;
    if (tile && !tile.off) { window.location.replace(tile.primary.href); return; }
    if (tile) { s.place = { host: "", page: tile.page, item: tile.id }; window.location.hash = routeHref("", tile.page, tile.id); }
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
  // A host whose installed mios.toml predates its Portal sends fewer tokens: the build's vendor table fills the rest.
  boot.style = withVendorStyle(boot.style);
  const view = stubView(boot);
  view.pins = stored<string>("pins") || view.pins;
  const signedIn = /^https?:\/\/[^/]+\/login(\?|$)/.test(document.referrer);
  const place = startPlace(window.location.hash, window.location.pathname, store("last"), signedIn, view.nav.map((n) => n.id));
  const s: HomeState = {
    boot, view, facts: null, place, timer: 0, delivery: store("delivery") || "both", desktops: {}, pending: {},
    stats: null, config: null, swarm: null, spec: undefined, last: null, samples: [], recent: stored<Recent>("recent") || [], installPrompt: null,
    mesh: {}, meshSamples: [], asking: false, feedGenerations: new Map(), opening: openTarget(window.location.hash),
  };
  setStyle(boot, boot.phone_max_px);
  root.innerHTML = renderShell(view, place);
  if (embedded) [document.documentElement, q(".mh-shell")].forEach((el) => el?.setAttribute("data-embed", "true"));
  syncDockPresentation();
  new MutationObserver(syncDockPresentation).observe(document.documentElement, { attributes: true, attributeFilter: ["data-mios-native-dock"] });
  wire(s);
  watchWallpaper(boot);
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
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      fitSessionFrames();
      void tick(s);
      if ("serviceWorker" in navigator) void navigator.serviceWorker.getRegistration("/").then((r) => r?.update()).catch(() => undefined);
    }
  });
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js", { updateViaCache: "none" }).catch(() => undefined);
  watchConnection(s);
  // "auto" follows the device as it switches between light and dark (sunset, a control centre toggle).
  window.matchMedia("(prefers-color-scheme:light)").addEventListener?.("change", () => { if ((store("mode") || boot.mode) === "auto") setMode(boot); });
  void tick(s);
}

/** Offline: a banner says the page is the last one loaded and live figures wait; back online it goes and the page
 *  refreshes its facts at once. */
function watchConnection(s: HomeState): void {
  const banner = document.createElement("div");
  banner.className = "mh-offline";
  banner.setAttribute("role", "status");
  banner.textContent = "Offline. This is the last page loaded; live figures return with the connection.";
  const show = () => {
    banner.hidden = navigator.onLine !== false;
    document.documentElement.toggleAttribute("data-offline", !banner.hidden);
  };
  show();
  document.body.appendChild(banner);
  window.addEventListener("offline", show);
  window.addEventListener("online", () => { show(); void tick(s); });
}

if (typeof document !== "undefined") bootPortalHome();
