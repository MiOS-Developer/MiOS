// AI-hint: MiOS Portal desktop launch options: turns the [remote.sessions] targets `miosd remote-session resolve` returns (or, without the catalogue, `mios-rdp windows-sessions` options) into ordered open actions -- the client's default app (rdp://, moonlight://, steam://), a generated .rdp file, or a Guacamole browser stream, or a [nanokvm] device's own https pages (its AI Mode and the NanoKVM viewer) -- with the stream first, the console reconnect next and any option that disconnects someone last, behind its warning; and the host's IDE (code-server) tile.
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/libexec/mios/mios-rdp, /usr/share/mios/mios.toml [remote.sessions] [windows.remote]
// AI-functions: appLabel, rdpFilename, deliveryChoices, tailnetOnly, actionAddress, optionAddresses, desktopOptions, filterDelivery, ideTiles

import type { DesktopAction, DesktopAddress, DesktopFacts, DesktopOption, DesktopView, IdeTile, Target, WindowsOption } from "./facts.ts";

const APP_LABELS: ReadonlyArray<[string, string]> = [
  ["rdp:", "Remote Desktop app"],
  ["moonlight:", "Moonlight"],
  ["steam:", "Steam"],
  ["ssh:", "SSH app"],
  ["vnc:", "VNC app"],
];

/** The button label for an app URI, by scheme. */
export function appLabel(uri: string): string {
  const lower = String(uri || "").toLowerCase();
  for (const [scheme, label] of APP_LABELS) if (lower.startsWith(scheme)) return label;
  return "Default app";
}

/** A safe download name for a generated .rdp file. */
export function rdpFilename(host: string, id: string): string {
  const stem = (String(host || "host") + "-" + String(id || "session")).replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "");
  return (stem || "session") + ".rdp";
}

/** Only launch schemes a session can use; anything else (javascript:, data:, file:) is dropped. */
function safeUri(uri: string | null | undefined): string {
  const u = String(uri || "");
  return /^(rdp|moonlight|steam|ssh|vnc):\/\//i.test(u) || /^https:\/\//i.test(u) ? u : "";
}

/** The Portal's full-screen desktop page for one of its own Guacamole connections (portal_app.py). */
export const PORTAL_DESKTOP = /^\/portal\/desktop\?c=[A-Za-z0-9%._~-]{1,1600}$/;

function targetActions(host: string, t: Target): DesktopAction[] {
  const out: DesktopAction[] = [];
  const app = safeUri(t.app);
  if (app) out.push({ kind: "app", label: appLabel(app), href: app, file: "", filename: "" });
  if (t.rdp_file) out.push({ kind: "rdp-file", label: ".rdp file", href: "", file: t.rdp_file, filename: rdpFilename(host, t.entry) });
  if (t.entry === "mios" && t.transport === "rdp" && t.rdp_file_mobile) {
    out.push({ kind: "rdp-file", label: "Phone portrait .rdp", href: "", file: t.rdp_file_mobile, filename: rdpFilename(host, t.entry + "-phone") });
  }
  // A local stream opens in this Portal's own full-screen desktop page (same origin, signed in for you); anything else is https.
  const raw = String(t.browser || "");
  const browser = /^https:\/\//i.test(raw) || PORTAL_DESKTOP.test(raw) ? raw : "";
  if (browser) {
    const peerDesktop = /^https:\/\/[^\s/#]+\/#\/@[A-Za-z0-9-]+\/desktops$/.test(browser);
    out.push({ kind: "browser", label: peerDesktop ? "Open on host Portal" : "Browser stream", href: browser, file: "", filename: "" });
  }
  const web = /^https:\/\/[^\s]+$/i.test(String(t.web || "")) ? safeUri(t.web) : "";
  if (web) out.push({ kind: "web", label: String(t.label || "Open"), href: web, file: "", filename: "" });
  return out;
}

function windowsActions(host: string, o: WindowsOption): DesktopAction[] {
  const out: DesktopAction[] = [];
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
export function deliveryChoices(facts: DesktopFacts): string[] {
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const opts = entries.find((e) => e.type === "options");
  const allowed = ["both", "app", "browser"];
  const got = (opts && opts.delivery ? opts.delivery : allowed).filter((d) => allowed.includes(d));
  return got.length ? got : allowed;
}

/** A host only the tailnet reaches: a MagicDNS name (*.ts.net) or a Tailscale address (100.64.0.0/10). */
export function tailnetOnly(host: string): boolean {
  const h = String(host || "").toLowerCase().replace(/\.$/, "");
  const ip = /^100\.([0-9]{1,3})\.[0-9]{1,3}\.[0-9]{1,3}$/.exec(h);
  return /\.ts\.net$/.test(h) || (!!ip && Number(ip[1]) >= 64 && Number(ip[1]) <= 127);
}

const HOST_PORT = /^(\[[0-9A-Fa-f:]+\]|[A-Za-z0-9.-]+)(?::([0-9]{1,5}))?$/;

function hostPort(kind: DesktopAction["kind"], label: string, raw: string): DesktopAddress | null {
  const m = HOST_PORT.exec(raw);
  return m ? { kind, label, value: raw, tailnet: tailnetOnly(m[1]) } : null;
}

/**
 * The address behind one action, for a person to copy or scan: a Portal page (the full-screen desktop) as an absolute
 * link on `join` (the Portal's own tailnet name, https://portal.<tailnet>/, so every device reaches the Portal the same
 * way), a browser link as is, and host:port for a native RDP, VNC or Moonlight client (from the rdp:// URI's or the .rdp
 * file's "full address"). null for anything without one (Steam, a malformed value, a Portal page with no join address).
 */
export function actionAddress(a: DesktopAction, join: string): DesktopAddress | null {
  if (a.kind === "browser" || a.kind === "web") {
    const base = /^https:\/\/[^\s/]+\/?$/i.test(join) ? join.replace(/\/$/, "") : "";
    const abs = a.href.startsWith("/") ? (base ? base + a.href : "") : a.href;
    if (!/^https:\/\/[^\s]+$/i.test(abs)) return null;
    let hostname = "";
    try { hostname = new URL(abs).hostname; } catch (_e) { return null; }
    return { kind: a.kind, label: a.href.startsWith("/") ? "Full-screen link" : a.kind === "web" ? a.label + " link" : "Browser stream link", value: abs, tailnet: tailnetOnly(hostname) };
  }
  if (a.kind === "rdp-file") {
    const m = /(?:^|\n)full address:s:([^\r\n]+)/.exec(a.file);
    return m ? hostPort(a.kind, "RDP address", m[1].trim()) : null;
  }
  const href = String(a.href || "");
  const rdp = /^rdp:\/\/(?:[^&]*&)*full%20address=s:([^&]+)/i.exec(href);
  if (rdp) {
    let raw = "";
    try { raw = decodeURIComponent(rdp[1]); } catch (_e) { return null; }
    return hostPort(a.kind, "RDP address", raw);
  }
  const plain = /^(vnc|moonlight):\/\/([^/?#]+)/i.exec(href);
  if (plain) return hostPort(a.kind, plain[1].toLowerCase() === "vnc" ? "VNC address" : "Moonlight host", plain[2]);
  return null;
}

/** Every distinct address of an option's actions, in action order. */
export function optionAddresses(actions: DesktopAction[], join: string): DesktopAddress[] {
  const out: DesktopAddress[] = [];
  for (const a of actions) {
    const got = actionAddress(a, join);
    if (got && !out.some((x) => x.value === got.value)) out.push(got);
  }
  return out;
}

/**
 * The host's desktop options. Catalogue targets keep catalogue order (entry, then transport); without any,
 * the Windows probe's options keep theirs (stream, console reconnect, other accounts). Either way an option
 * that carries a warning (it disconnects a signed-in user) is moved after every option that does not, and
 * terminal entries are left to the Terminals section.
 * `join` is the Portal's own tailnet address (portalJoinHref): it makes the full-screen link absolute in each option's
 * addresses ("" leaves that address out).
 */
export function desktopOptions(facts: DesktopFacts, join = ""): DesktopView {
  const host = facts.host;
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const transports = facts.catalogue ? facts.catalogue.transports : [];
  const entryOf = (id: string) => entries.find((e) => e.id === id);
  const transportLabel = (id: string | null) => {
    const t = transports.find((x) => x.id === id);
    return t ? t.label : String(id || "");
  };
  const options: DesktopOption[] = [];
  const graphical = facts.targets.filter((t) => {
    const e = entryOf(t.entry);
    return t.transport && (!e || e.type === "graphical");
  });
  if (graphical.length) {
    const order = (t: Target) => {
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
        note: [
          String(t.note || ""),
          t.entry === "mios" && t.transport === "rdp"
            ? "In Windows App, save and select your MiOS user account for this PC before connecting. Do not use Ask when required."
            : "",
        ].filter(Boolean).join(" "),
        warning: String(t.warning || ""),
        isDefault: n === 0,
        actions: targetActions(host, t),
        addresses: [],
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
        addresses: [],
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
    options: calm.concat(warned).filter((o) => o.actions.length > 0)
      .map((o) => ({ ...o, addresses: optionAddresses(o.actions, join) })),
  };
}

/**
 * The host's IDE rows ([remote.sessions] entries of type ide), in catalogue order: the https tailnet URL while its
 * serve route is on, the ssh port forward with the localhost URL it opens, and the phone client's command. Anything
 * else in those fields (another scheme, a command that is no port forward) is dropped, and a row left with no way
 * in is not shown. The delivery choice is for graphical sessions: it never hides the IDE.
 */
export function ideTiles(facts: DesktopFacts): IdeTile[] {
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const out: IdeTile[] = [];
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

/**
 * Keep only the actions a delivery choice admits: app = app URIs and .rdp files, browser = browser streams. A device's
 * own web page (kind web) has no app to open in, so every choice keeps it.
 */
export function filterDelivery(view: DesktopView, delivery: string): DesktopOption[] {
  const keep = (a: DesktopAction) => delivery === "both" || a.kind === "web" || (delivery === "browser" ? a.kind === "browser" : a.kind !== "browser");
  return view.options
    .map((o) => ({ ...o, actions: o.actions.filter(keep) }))
    .filter((o) => o.actions.length > 0);
}
