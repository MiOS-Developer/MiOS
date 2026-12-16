// AI-hint: The MiOS Portal Overview of every machine: each online MiOS machine's quick stats (GET /portal/home/stats on its own Portal, signed in there, CORS with credentials; this machine from its own facts), their samples over time, the aggregate figures of the mesh (machines on, CPUs, average and peak CPU, memory, disks over [theme.portal_style].warn_at_pct, failed services, containers, live desktops), one quick-view card per machine with its sign-in state, and a grid of live view-only desktop streams (a /portal/desktop?c= browser target without a warning, framed with &embed=1) or a NanoKVM's viewer link. Pure strings and maths plus its stylesheet (meshCss: every size a [theme.portal_style] token); app.ts fetches and wires.
// AI-related: /usr/lib/mios/ts/portal/app.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py (quick_stats, portal_home_stats, origin_allowed), /usr/share/mios/mios.toml [portal.home] [theme.portal_style]
// AI-functions: STATS_OBJECT, keepOf, gb, statsUrl, parseStats, answerState, selfStats, nextLive, cpuOf, streamOf, embedHref, aggregate, meshSample, renderBand, renderMachineCard, renderLiveDesktops, renderMeshOverview, renderMeshStrip, meshCss

import type { DesktopFacts, HostRow, HostStats, Style, Tone, View } from "./facts.ts";
import { routeHref } from "./links.ts";
import { PORTAL_DESKTOP } from "./desktops.ts";
import { dot, esc, fmtUptime, renderSection, renderState, sampleOf } from "./render.ts";
import type { Sample } from "./render.ts";

export const STATS_OBJECT = "mios.portal.home.stats";

/** One machine's quick stats: the host counters plus counts (portal_home.quick_stats). */
export interface MeshStats extends HostStats {
  ts?: number;
  disk_pct?: number | null;
  failed?: number | null;
  containers?: [number, number] | null;
  desktops?: number;
}

/** What the Overview knows of a machine: self (its own facts), ok, signin (no session there), error (no answer),
 *  blocked (an http Portal an https page may not ask), loading, off, or none (no figures: Windows, NanoKVM, stats off). */
export type LiveState = "self" | "ok" | "signin" | "error" | "blocked" | "loading" | "off" | "none";

export interface HostLive {
  state: LiveState;
  stats: MeshStats | null;
  samples: Sample[];
  last: { t: number; h: HostStats } | null;
}

/** The usage bar thresholds (view.ts limitsOf: [theme.portal_style].warn_at_pct, bad_at_pct). */
export type Limits = View["limits"];

export interface Totals {
  online: number;
  total: number;
  reporting: number;
  cpus: number;
  cpuAvg: number | null;
  cpuPeak: number | null;
  peakHost: string;
  memUsedGb: number;
  memTotalGb: number;
  disksWarn: number;
  failed: number;
  running: number;
  containers: number;
  desktops: number;
}

/** How many samples a history keeps: [portal.home].mesh_limits[1] (history_samples), at least the two a line needs. */
export function keepOf(n: unknown): number {
  return typeof n === "number" && Number.isInteger(n) && n >= 2 ? n : 2;
}

/** Where a machine's quick stats are read: its Portal root over https (an http one only from an http page); "" for
 *  this machine (its own facts), a machine that is off, not MiOS, or whose Portal does not answer. */
export function statsUrl(h: HostRow, pageProtocol: string): string {
  if (h.self || h.kind !== "mios" || !h.online || h.portalUp === false) return "";
  const root = String(h.portal || "");
  const ok = /^https:\/\/[^\s/?#]+\/?$/i.test(root) || (pageProtocol === "http:" && /^http:\/\/[^\s/?#]+\/?$/i.test(root));
  return ok ? root.replace(/\/$/, "") + "/portal/home/stats" : "";
}

/** Another machine's answer, kept only where it has the expected shape: numbers in range, short texts, pairs. */
export function parseStats(j: unknown): MeshStats | null {
  if (!j || typeof j !== "object" || (j as { object?: unknown }).object !== STATS_OBJECT) return null;
  const o = j as Record<string, unknown>;
  const num = (v: unknown, hi: number) => (typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= hi ? v : undefined);
  const text = (v: unknown) => (typeof v === "string" ? v.slice(0, 200) : undefined);
  const pair = (v: unknown): [number, number] | undefined =>
    Array.isArray(v) && v.length === 2 && v.every((x) => num(x, Number.MAX_SAFE_INTEGER) !== undefined) ? [v[0] as number, v[1] as number] : undefined;
  const out: MeshStats = {
    ts: num(o.ts, Number.MAX_SAFE_INTEGER), host: text(o.host), os: text(o.os), kernel: text(o.kernel),
    uptime_s: num(o.uptime_s, Number.MAX_SAFE_INTEGER), cpu: num(o.cpu, 65536), mem_used_pct: num(o.mem_used_pct, 100),
    mem_total_gb: num(o.mem_total_gb, 1 << 24), swap_used_pct: num(o.swap_used_pct, 100), disk_pct: num(o.disk_pct, 100) ?? null,
    failed: num(o.failed, 1 << 16) ?? null, desktops: num(o.desktops, 1 << 16),
    cpu_ticks: pair(o.cpu_ticks), net_bytes: pair(o.net_bytes), disk_bytes: pair(o.disk_bytes),
    containers: pair(o.containers) ?? null,
    load: Array.isArray(o.load) ? o.load.slice(0, 3).filter((x) => typeof x === "string" && /^\d{1,6}(\.\d{1,4})?$/.test(x)) as string[] : undefined,
  };
  return out;
}

/** What one answer of another machine's Portal says: 401 is "sign in there", a checked answer is ok, else no figures. */
export function answerState(status: number, stats: MeshStats | null): LiveState {
  return status === 401 ? "signin" : status >= 200 && status < 300 && stats ? "ok" : "error";
}

/** This machine's stats from its own facts. */
export function selfStats(view: View): MeshStats {
  const root = (view.volumes || []).find((v) => v.mount === "/");
  return {
    ...view.host,
    disk_pct: root ? root.used_pct : null,
    failed: view.failed ? view.failed.length : null,
    containers: view.containers ? [view.containers.filter((c) => c.state === "running").length, view.containers.length] : null,
    desktops: view.desktops.systems.filter((x) => x.ready).length,
  };
}

/** A machine's next state: an answer adds a sample (two readings make one), keeping the last `keep` (keepOf);
 *  anything else keeps the samples it had. */
export function nextLive(prev: HostLive | undefined, state: LiveState, stats: MeshStats | null, t: number, keep?: number): HostLive {
  const base: HostLive = prev || { state, stats: null, samples: [], last: null };
  if (!stats || (state !== "ok" && state !== "self")) return { ...base, state, stats: state === "loading" ? base.stats : null };
  const at = typeof stats.ts === "number" ? stats.ts : t;
  const s = sampleOf(base.last, at, stats);
  return {
    state, stats,
    samples: s ? base.samples.concat(s).slice(-keepOf(keep)) : base.samples,
    last: !base.last || at > base.last.t ? { t: at, h: stats } : base.last,
  };
}

/** A machine's CPU use now: its latest sample, null until two readings. */
export function cpuOf(live: HostLive | undefined): number | null {
  return live && live.samples.length ? live.samples[live.samples.length - 1].cpu : null;
}

/** The one view-only stream a machine offers: its first /portal/desktop?c= browser target that carries no warning
 *  (an option with a warning disconnects someone, so it is never opened by itself); "" when none. */
export function streamOf(facts: DesktopFacts | undefined): string {
  for (const t of (facts && facts.targets) || []) {
    const b = String(t.browser || "");
    if (PORTAL_DESKTOP.test(b) && !t.warning) return b;
  }
  return "";
}

export function embedHref(browser: string): string {
  return PORTAL_DESKTOP.test(browser) ? browser + "&embed=1" : "";
}

/** The mesh in figures. Machines that are off, and those without figures, count as machines only. */
export function aggregate(hosts: HostRow[], live: Record<string, HostLive>, streams: Record<string, string>, limits: Limits): Totals {
  const t: Totals = { online: 0, total: hosts.length, reporting: 0, cpus: 0, cpuAvg: null, cpuPeak: null, peakHost: "", memUsedGb: 0, memTotalGb: 0,
    disksWarn: 0, failed: 0, running: 0, containers: 0, desktops: 0 };
  const cpus: number[] = [];
  for (const h of hosts) {
    if (!h.online) continue;
    t.online++;
    if (streams[h.name] || (h.kind === "device" && h.portal)) t.desktops++;
    const l = live[h.name];
    const s = l && (l.state === "ok" || l.state === "self") ? l.stats : null;
    if (!s) continue;
    t.reporting++;
    t.cpus += s.cpu || 0;
    const c = cpuOf(l);
    if (c != null) {
      cpus.push(c);
      if (t.cpuPeak == null || c > t.cpuPeak) { t.cpuPeak = c; t.peakHost = h.label; }
    }
    if (s.mem_total_gb != null && s.mem_used_pct != null) {
      t.memTotalGb += s.mem_total_gb;
      t.memUsedGb += (s.mem_total_gb * s.mem_used_pct) / 100;
    }
    if (s.disk_pct != null && s.disk_pct >= limits.warn) t.disksWarn++;
    t.failed += s.failed || 0;
    if (s.containers) { t.running += s.containers[0]; t.containers += s.containers[1]; }
  }
  if (cpus.length) t.cpuAvg = Math.round(cpus.reduce((a, b) => a + b, 0) / cpus.length);
  t.memUsedGb = Math.round(t.memUsedGb * 10) / 10;
  t.memTotalGb = Math.round(t.memTotalGb * 10) / 10;
  return t;
}

/** The mesh's figures as one sample for its history lines. */
export function meshSample(t: Totals, at: number): Sample | null {
  if (t.cpuAvg == null && !t.memTotalGb) return null;
  return { t: at, cpu: t.cpuAvg || 0, mem: t.memTotalGb ? Math.round((100 * t.memUsedGb) / t.memTotalGb) : 0, net: 0, disk: 0 };
}

function meshLink(href: string, label: string, cls = "mh-btn", extra = ""): string {
  if (!href) return "";
  const external = !/^(\/(?!\/)|#)/.test(href);
  return '<a class="' + esc(cls) + '" href="' + esc(href) + '"' + (external ? ' target="_blank" rel="noopener"' : "") + extra + ">" + esc(label) + "</a>";
}

function meshBadge(text: string, tone: Tone | "" = ""): string {
  return '<span class="mh-badge ' + esc(tone) + '">' + esc(text) + "</span>";
}

/** A <meter> that turns warn and bad at the SSOT thresholds (low = warn, high = bad, best at zero). */
function meshMeter(label: string, value: number, max: number, limits: Limits): string {
  const pct = max ? (100 * value) / max : 0;
  const scale = max / 100;
  const tone = pct >= limits.bad ? "bad" : pct >= limits.warn ? "warn" : "ok";
  const lim = (x: number) => (Number.isFinite(x) ? ' low="' + esc(x * scale) + '"' : "");
  const high = Number.isFinite(limits.bad) ? ' high="' + esc(limits.bad * scale) + '"' : "";
  return '<meter class="' + tone + '" min="0" max="' + esc(max) + '" value="' + esc(value) + '"' + lim(limits.warn) + high + ' optimum="0" aria-label="' + esc(label) + '"></meter>';
}

/** A small history line of one measure (0..100). */
function spark(samples: Sample[], key: "cpu" | "mem", label: string): string {
  if (samples.length < 2) return "";
  const t0 = samples[0].t, span = samples[samples.length - 1].t - t0 || 1;
  const pts = samples.map((s) => (((s.t - t0) / span) * 100).toFixed(1) + "," + (30 - (Math.min(100, s[key]) / 100) * 28).toFixed(1));
  return '<svg class="mh-spark" viewBox="0 0 100 30" preserveAspectRatio="none" role="img" aria-label="' + esc(label) + '">' +
    '<path class="a" d="M0,30L' + pts.join("L") + 'L100,30Z"></path><path class="l" d="M' + pts.join("L") + '"></path></svg>';
}

/** A size with its unit, never split over two lines (a no-break space). */
export function gb(n: number): string {
  return n + "\u00a0GB";
}

function stat(label: string, fig: string, sub: string, extra = ""): string {
  return '<div class="mh-card mh-stat"><b>' + esc(label) + '</b><span class="mh-fig">' + esc(fig) + (sub ? "<small> " + esc(sub) + "</small>" : "") + "</span>" + extra + "</div>";
}

/** The mesh's figures: machines on, CPUs, CPU use with its peak, memory, full disks, failed services, containers, desktops. */
export function renderBand(t: Totals, samples: Sample[], limits: Limits, compact = false): string {
  const cpu = t.cpuAvg == null ? stat("CPU use", "-", t.reporting ? "measuring" : "no figures")
    : stat("CPU use", t.cpuAvg + "%", "average, peak " + t.cpuPeak + "% on " + t.peakHost, meshMeter("CPU use", t.cpuAvg, 100, limits) + spark(samples, "cpu", "CPU use of all machines over time"));
  const mem = t.memTotalGb ? stat("Memory", gb(t.memUsedGb), "of " + gb(t.memTotalGb), meshMeter("Memory", t.memUsedGb, t.memTotalGb, limits) + spark(samples, "mem", "Memory use of all machines over time"))
    : stat("Memory", "-", "no figures");
  return '<section class="mh-band' + (compact ? " compact" : "") + '" aria-label="All machines in figures">' +
    stat("Machines on", String(t.online), "of " + t.total, '<meter class="ok" min="0" max="' + esc(t.total || 1) + '" value="' + esc(t.online) + '" aria-label="Machines on"></meter>') +
    stat("Processors", String(t.cpus), t.reporting === 1 ? "on 1 machine" : "on " + t.reporting + " machines") + cpu + mem +
    stat("Full disks", String(t.disksWarn), t.disksWarn === 1 ? "file system" : "file systems") +
    stat("Failed services", String(t.failed), "") +
    stat("Containers", String(t.running), "of " + t.containers + " running") +
    stat("Desktops", String(t.desktops), "to watch") + "</section>";
}

/** One machine at a glance: state, figures (or why there are none), and the ways in. */
export function renderMachineCard(h: HostRow, live: HostLive | undefined, _stream: string, limits: Limits): string {
  const st: LiveState = !h.online ? "off" : h.kind !== "mios" ? "none" : live ? live.state : "loading";
  const s = live && (st === "ok" || st === "self") ? live.stats : null;
  const tone: Tone = !h.online ? "muted" : st === "signin" || st === "error" ? "warn" : (s && s.failed) ? "bad" : "ok";
  const kind = h.kind === "windows" ? "Windows" : h.kind === "device" ? "NanoKVM" : "MiOS";
  const cpu = cpuOf(live);
  const fig = (label: string, v: number | null | undefined, text: string) =>
    '<div class="mh-mfig"><b>' + esc(label) + "</b><span>" + esc(text) + "</span>" + (v == null ? "" : meshMeter(label, v, 100, limits)) + "</div>";
  let body = "";
  if (s) {
    body = '<div class="mh-figs">' + fig("CPU", cpu, cpu == null ? "measuring" : cpu + "%") +
      fig("Memory", s.mem_used_pct, s.mem_used_pct == null ? "-" : s.mem_used_pct + "%") + fig("Disk", s.disk_pct, s.disk_pct == null ? "-" : s.disk_pct + "%") + "</div>" +
      (live ? spark(live.samples, "cpu", "CPU use of " + h.label + " over time") : "") +
      '<div class="mh-meta"><span>Load ' + esc(s.load && s.load.length ? s.load.join(" ") : "-") + "</span><span>Up " + esc(fmtUptime(s.uptime_s)) + "</span>" +
      (s.failed ? meshBadge(s.failed + (s.failed === 1 ? " failed service" : " failed services"), "bad") : meshBadge("services ok", "ok")) + "</div>";
  } else if (st === "off") body = '<p class="mh-off"><b>Off.</b> It is switched off or out of reach.</p>';
  else if (st === "signin") body = '<p class="mh-off">Metrics unavailable for this sign-in.</p>';
  else if (st === "error") body = '<p class="mh-off"><b>No figures.</b> Its Portal does not answer.</p>';
  else if (st === "blocked") body = '<p class="mh-note">Its figures are on its own Portal: it has no secure address.</p>';
  else if (st === "loading") body = '<p class="mh-empty" data-state="loading">Asking ' + esc(h.label) + "...</p>";
  else body = '<p class="mh-note">' + esc(h.kind === "windows" ? "A Windows machine: its desktops are on Remote desktops." : h.kind === "device" ? "A NanoKVM: its screen is on its viewer." : "Its figures are on its own Portal.") + "</p>";
  const desk = h.kind === "device" ? meshLink(h.portal, "Viewer") : "";
  const sessions = h.online && h.kind !== "device"
    ? '<div data-desktop-slot="' + esc(h.name) + '" aria-label="Desktop sessions"></div>' : "";
  return '<details class="mh-card mh-mcard' + (h.online ? "" : " off") + '" data-host="' + esc(h.name) +
    '" data-destination="' + esc(h.name) + '" data-live-state="' + st + '"><summary>' + dot(tone) +
    '<span class="mh-t">' + esc(h.label) + "</span>" + meshBadge(h.self ? "this machine" : kind, h.self ? "ok" : "") + "</summary>" +
    '<div class="mh-meta"><span>' + esc(h.dns || h.address || "") + "</span>" + (s && s.os ? "<span>" + esc(s.os) + "</span>" : "") + "</div>" + body +
    '<div class="mh-actions">' + meshLink(routeHref(h.name, h.kind === "mios" ? "overview" : "desktops"), "Show", "mh-btn primary", ' aria-label="Show ' + esc(h.label) + '"') +
    (h.online && h.kind === "mios" ? meshLink(h.terminal, "Terminal") + meshLink(h.ssh, "SSH") : "") + (h.online ? desk : "") + "</div>" + sessions + "</details>";
}

/** The live desktops: one view-only frame per machine with a stream (connected by app.ts only while on screen), a
 *  NanoKVM's viewer link, the switch and the tile size. The frames carry data-src: app.ts sets src. */
export function renderLiveDesktops(hosts: HostRow[], streams: Record<string, string>, on: boolean, size: number, bounds: [number, number], pending: boolean): string {
  const tiles = hosts.filter((h) => h.online && (streams[h.name] || (h.kind === "device" && h.portal))).map((h) => {
    const s = streams[h.name];
    const view = s
      ? (on ? '<iframe data-src="' + esc(embedHref(s)) + '" title="' + esc("Desktop of " + h.label + ", view only") + '" loading="lazy" tabindex="-1"></iframe>' : '<p class="mh-empty">Paused.</p>') +
        '<a class="mh-desk-open" href="' + esc(s) + '" aria-label="' + esc("Open the desktop of " + h.label) + '"></a>'
      : '<p class="mh-note">A NanoKVM opens on its own viewer.</p>';
    return '<figure class="mh-card mh-desk" data-desk="' + esc(h.name) + '"><div class="mh-desk-view">' + view + "</div><figcaption>" + dot("ok") +
      '<span class="mh-t">' + esc(h.label) + "</span>" + meshLink(s || h.portal, s ? "Open" : "Viewer") + "</figcaption></figure>";
  });
  const head = '<div class="mh-live-head"><label class="mh-toggle"><input type="checkbox" role="switch" data-act="live-toggle"' + (on ? " checked" : "") + "> Show live</label>" +
    '<label class="mh-toggle">Size <input type="range" data-act="live-size" min="' + esc(bounds[0]) + '" max="' + esc(bounds[1]) + '" value="' + esc(size) + '" aria-label="Desktop size"></label></div>';
  const body = tiles.length ? '<div class="mh-desks">' + tiles.join("") + "</div>"
    : pending ? renderState("loading", "Looking for desktops...") : renderState("empty", "No machine offers a desktop to watch.", "A desktop stream that would disconnect someone is never opened here.");
  return renderSection("Live desktops", head + body, "View only: tap one to open it.");
}

/** Overview with all machines: the figures, every machine's card, and (persistent, see app.ts) the live desktops. */
export function renderMeshOverview(view: View, live: Record<string, HostLive>, streams: Record<string, string>, samples: Sample[], limits: Limits): string {
  if (!view.ready) return renderState("loading", "Loading machines...");
  const t = aggregate(view.hosts, live, streams, limits);
  return '<div class="mh-mesh">' + renderBand(t, samples, limits) +
    renderSection("Machines", '<div class="mh-machines">' + view.hosts.map((h) => renderMachineCard(h, live[h.name], streams[h.name] || "", limits)).join("") + "</div>") + "</div>";
}

/** One machine's Overview opens with the mesh in a line of figures and a way to all machines. */
export function renderMeshStrip(view: View, live: Record<string, HostLive>, streams: Record<string, string>, samples: Sample[], limits: Limits): string {
  if (!view.ready || view.hosts.length < 2) return "";
  return '<div class="mh-mesh strip">' + renderBand(aggregate(view.hosts, live, streams, limits), samples, limits, true) +
    '<div class="mh-actions">' + meshLink(routeHref("", "overview"), "All machines") + "</div></div>";
}

function px(style: Style | undefined, key: string): number | undefined {
  const v = style && style[key];
  return typeof v === "number" && Number.isFinite(v) && v > 0 && v <= 4096 ? v : undefined;
}

/** The Overview's sheet: every size a [theme.portal_style] token; the cards are .mh-card, so they are the glass. */
export function meshCss(style: Style | undefined): string {
  const narrow = px(style, "narrow_at_px");
  const bar = "appearance:none;-webkit-appearance:none;display:block;width:100%;height:var(--mh-meter);border:0;border-radius:var(--mh-meter);background:var(--mh-hover);overflow:hidden";
  return `.mh-mesh{display:grid;gap:var(--mh-gap);container:mesh/inline-size}
.mh-mesh.strip{margin-bottom:var(--mh-gap)}
.mh-band{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fit,minmax(min(100%,var(--mh-stat-min)),1fr))}
.mh-band .mh-stat{display:grid;gap:var(--mh-sp-3);align-content:start;padding:var(--mh-sp-6) var(--mh-sp-7)}
.mh-band.compact .mh-stat{padding:var(--mh-sp-4) var(--mh-sp-6)}
.mh-band.compact .mh-spark{display:none}
.mh-stat b,.mh-mfig b{font-weight:400;color:var(--mh-dim);font-size:var(--mh-fs-sm)}
.mh-fig{font-size:var(--mh-fs-2xl);font-weight:600;line-height:var(--mh-line-height-tight);font-variant-numeric:tabular-nums;overflow-wrap:break-word}
.mh-band.compact .mh-fig{font-size:var(--mh-fs-xl)}
.mh-fig small{font-size:var(--mh-fs-sm);font-weight:400;color:var(--mh-dim)}
.mh-mesh meter{${bar}}
.mh-mesh meter::-webkit-meter-bar{${bar}}
.mh-mesh meter::-webkit-meter-optimum-value{background:var(--c-ok);border-radius:var(--mh-meter)}
.mh-mesh meter::-webkit-meter-suboptimum-value{background:var(--c-warn);border-radius:var(--mh-meter)}
.mh-mesh meter::-webkit-meter-even-less-good-value{background:var(--c-bad);border-radius:var(--mh-meter)}
.mh-mesh meter::-moz-meter-bar{background:var(--c-ok);border-radius:var(--mh-meter)}
.mh-mesh meter.warn::-moz-meter-bar{background:var(--c-warn)}
.mh-mesh meter.bad::-moz-meter-bar{background:var(--c-bad)}
.mh-spark{display:block;width:100%;height:var(--mh-spark)}
.mh-spark .l{fill:none;stroke:var(--c-link);stroke-width:var(--mh-focus);vector-effect:non-scaling-stroke}
.mh-spark .a{fill:color-mix(in srgb,var(--c-link) var(--mh-area-mix),transparent);stroke:none}
.mh-machines{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fit,minmax(min(100%,var(--mh-card-min)),1fr));align-items:stretch}
.mh-mcard{display:grid;gap:var(--mh-sp-5);align-content:start}
.mh-mcard summary{margin:0;cursor:pointer}
.mh-mcard summary:focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-sp-3)}
.mh-figs{display:grid;gap:var(--mh-sp-6);grid-template-columns:repeat(3,minmax(0,1fr))}
.mh-mfig{display:grid;gap:var(--mh-sp-2);font-size:var(--mh-fs-md);font-variant-numeric:tabular-nums;min-width:0}
.mh-mcard .mh-actions{margin-top:auto}
.mh-live-head{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-6) var(--mh-sp-10);margin:0 0 var(--mh-sp-7)}
.mh-toggle{display:inline-flex;align-items:center;gap:var(--mh-sp-4);font-size:var(--mh-fs-md);min-height:var(--mh-touch)}
.mh-toggle input{accent-color:var(--accent)}
.mh-toggle input[type=range]{width:clamp(var(--mh-input-min),100%,var(--mh-input-max))}
.mh-desks{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fit,minmax(min(100%,var(--mh-desk-tile)),1fr))}
.mh-desk{margin:0;padding:var(--mh-sp-4);display:grid;gap:var(--mh-sp-4);min-width:0}
.mh-desk-view{position:relative;aspect-ratio:var(--mh-desk-aspect);border-radius:var(--mh-rad-in);overflow:hidden;background:var(--c-page);display:grid;place-items:center}
.mh-desk-view iframe{position:absolute;inset:0;width:100%;height:100%;border:0;pointer-events:none}
.mh-desk-open{position:absolute;inset:0}
.mh-desk-open:focus-visible{outline:var(--mh-focus) solid var(--accent);outline-offset:calc(0px - var(--mh-focus))}
.mh-desk figcaption{display:flex;align-items:center;gap:var(--mh-sp-4);font-size:var(--mh-fs-md);min-width:0}
.mh-desk figcaption .mh-t{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
${narrow === undefined ? "" : `@container card (max-width:${narrow}px){.mh-figs{grid-template-columns:minmax(0,1fr)}}\n`}`;
}
