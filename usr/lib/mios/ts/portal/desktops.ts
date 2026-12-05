// AI-hint: MiOS Portal desktop launch options: turns the [remote.sessions] targets `miosd remote-session resolve` returns (or, without the catalogue, `mios-rdp windows-sessions` options) into ordered open actions -- the client's default app (rdp://, moonlight://, steam://), a generated .rdp file, or a Guacamole browser stream -- with the stream first, the console reconnect next and any option that disconnects someone last, behind its warning; and the host's IDE (code-server) tile with the native links [portal.home.ide_open] offers the browser's platform (an editor's ssh-remote link to the host; the phone client opened with its command copied, so no link carries a secret), the browser beside them.
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/libexec/mios/mios-rdp, /usr/share/mios/mios.toml [remote.sessions] [windows.remote]
// AI-functions: appLabel, rdpFilename, fullScreenHref, tailnetOnly, actionAddress, optionAddresses, serviceAddress, deliveryChoices, desktopOptions, filterDelivery, clientPlatform, sshReach, remoteAuthority, nativeLinks, ideTiles, servedAddresses

import type { DesktopAction, DesktopAddress, DesktopFacts, DesktopOption, DesktopView, IdeOpen, IdeTile, NativeLink, Ssot, Target, WindowsOption } from "./facts.ts";
import { bareDns, joinPath, serveHref } from "./links.ts";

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

function targetActions(host: string, t: Target): DesktopAction[] {
  const out: DesktopAction[] = [];
  const app = safeUri(t.app);
  if (app) out.push({ kind: "app", label: appLabel(app), href: app, file: "", filename: "" });
  if (t.rdp_file) out.push({ kind: "rdp-file", label: ".rdp file", href: "", file: t.rdp_file, filename: rdpFilename(host, t.entry) });
  const browser = /^https:\/\//i.test(String(t.browser || "")) ? String(t.browser) : "";
  const full = fullScreenHref(browser);
  if (full) out.push({ kind: "browser", label: "Full screen", href: full, file: "", filename: "" });
  if (browser) out.push({ kind: "browser", label: "Browser stream", href: browser, file: "", filename: "" });
  return out;
}

/**
 * A Guacamole client link (<origin><url_path>/#/client/<id>) as the Portal's own full-screen page, /portal/desktop?c=<id>:
 * the same connection through this Portal's Guacamole, behind its sign-in, drawn over the whole phone screen. "" for
 * any other link.
 */
export function fullScreenHref(browser: string): string {
  const m = /^https:\/\/[^\s#]+\/#\/client\/([A-Za-z0-9%._~-]{1,512})$/.exec(String(browser || ""));
  return m ? "/portal/desktop?c=" + m[1] : "";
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
 * The address behind one action, for a person to copy: the full-screen page as an absolute link on `origin` (the
 * Portal's own address), the browser stream's link, and host:port for a native RDP, VNC or Moonlight client (from
 * the rdp:// URI's or the .rdp file's "full address"). null for anything without one (Steam, a malformed value).
 */
export function actionAddress(a: DesktopAction, origin: string): DesktopAddress | null {
  if (a.kind === "browser") {
    const abs = a.href.startsWith("/") ? (/^https:\/\/[^\s/]+$/i.test(origin) ? origin + a.href : "") : a.href;
    if (!/^https:\/\/[^\s]+$/i.test(abs)) return null;
    // A value URL cannot parse ("https://[x") is no address: never let one malformed target break the whole list.
    let hostname = "";
    try { hostname = new URL(abs).hostname; } catch (_e) { return null; }
    return { kind: a.kind, label: a.href.startsWith("/") ? "Full-screen link" : "Browser stream link", value: abs, tailnet: tailnetOnly(hostname) };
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
export function optionAddresses(actions: DesktopAction[], origin: string): DesktopAddress[] {
  const out: DesktopAddress[] = [];
  for (const a of actions) {
    const got = actionAddress(a, origin);
    if (got && !out.some((x) => x.value === got.value)) out.push(got);
  }
  return out;
}

/** A target's Tailscale Service name (rdp-gnome.<tailnet>:8340) as an address of its RDP app; null for anything else. */
export function serviceAddress(t: Target): DesktopAddress | null {
  const raw = String(t.service || "");
  const got = t.transport === "rdp" ? hostPort("app", "RDP service name", raw) : null;
  return got && /\.[A-Za-z0-9-]+\.ts\.net:[0-9]{1,5}$/.test(raw) ? got : null;
}

/**
 * The web apps this machine serves ([portal.home].served: Open WebUI, code-server, Guacamole, Cockpit), each at its
 * address: the Tailscale Service carrying it (https://<service>.<tailnet>), else its route on this machine's name,
 * else through this Portal's proxy (/portal/proxy/<port><path>), behind the Portal's sign-in. `portal` is the
 * Portal's own address; an app with none of these is left out.
 */
export function servedAddresses(ssot: Ssot, selfDns: string, suffix: string, portal: string): DesktopAddress[] {
  const out: DesktopAddress[] = [];
  const tail = bareDns(suffix);
  for (const item of ssot.home.served || []) {
    const svc = ssot.services.items[item.service];
    const routeId = svc && svc.routes.length ? svc.routes[0] : "";
    const route = ssot.serve.routes[routeId];
    if (!route) continue;
    const path = ssot.home.app_paths[route.upstream] || "/";
    let value = "";
    if (ssot.services.enabled && svc.enabled && tail && route.proto === "https") {
      const port = route.front_door ? ssot.ports["tailnet_https"] : ssot.ports[route.upstream];
      if (typeof port === "number") value = "https://" + item.service + "." + tail + (port === 443 ? "" : ":" + port) + joinPath(route.path || "/", path);
    }
    if (!value) value = serveHref(ssot, routeId, selfDns, path);
    const port = ssot.ports[route.upstream];
    if (!value && portal && typeof port === "number") value = portal.replace(/\/+$/, "") + "/portal/proxy/" + port + path;
    if (value && !out.some((x) => x.value === value)) out.push({ kind: "browser", label: item.label, value, tailnet: true });
  }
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

/**
 * The host's desktop options. Catalogue targets keep catalogue order (entry, then transport); without any,
 * the Windows probe's options keep theirs (stream, console reconnect, other accounts). Either way an option
 * that carries a warning (it disconnects a signed-in user) is moved after every option that does not, and
 * terminal entries are left to the Terminals section. `origin` is the Portal's own https origin: it makes the
 * full-screen link absolute in the option's addresses ("" leaves that address out).
 */
export function desktopOptions(facts: DesktopFacts, origin = ""): DesktopView {
  const host = facts.host;
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const transports = facts.catalogue ? facts.catalogue.transports : [];
  const entryOf = (id: string) => entries.find((e) => e.id === id);
  const transportLabel = (id: string | null) => {
    const t = transports.find((x) => x.id === id);
    return t ? t.label : String(id || "");
  };
  const options: DesktopOption[] = [];
  const services: Record<string, DesktopAddress> = {};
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
      const svc = serviceAddress(t);
      if (svc) services[t.entry + ":" + t.transport] = svc;
      options.push({
        id: t.entry + ":" + t.transport,
        label: transportLabel(t.transport),
        group: (e && e.label) || t.label || t.entry,
        transport: String(t.transport),
        note: String(t.note || ""),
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
      .map((o) => ({ ...o, addresses: optionAddresses(o.actions, origin).concat(services[o.id] ? [services[o.id]] : []) })),
  };
}

/**
 * The device's platform, a key of [portal.home.ide_open].platforms: from the browser's client hint (platform) when it
 * gives one, else its user agent. An iPad asks for the desktop site and calls itself a Mac, but has a touch screen.
 */
export function clientPlatform(userAgent: string, hint = "", touchPoints = 0): string {
  const ua = String(userAgent || "");
  const h = String(hint || "").toLowerCase();
  if (/iPhone|iPad|iPod/.test(ua) || (/Macintosh/.test(ua) && touchPoints > 1)) return "ios";
  if (h === "android" || /Android/.test(ua)) return "android";
  if (h === "chrome os" || h === "chromium os" || /CrOS/.test(ua)) return "other";
  if (h === "windows" || /Windows/.test(ua)) return "windows";
  if (h === "macos" || /Macintosh|Mac OS X/.test(ua)) return "macos";
  if (h === "linux" || /Linux|X11/.test(ua)) return "linux";
  return "other";
}

/** The user, host and ssh port of an IDE target's port forward (`ssh -L a:b:c -p <port> [user@]<host>`), or null. */
export function sshReach(tunnel: string): { user: string; host: string; port: number } | null {
  const m = /^ssh -L [0-9]{1,5}:[^\s]+:[0-9]{1,5} -p ([0-9]{1,5}) (?:([A-Za-z0-9._-]+)@)?([A-Za-z0-9.-]+|\[[0-9A-Fa-f:.]+\])$/.exec(String(tunnel || ""));
  if (!m) return null;
  const port = Number(m[1]);
  return port > 0 && port < 65536 ? { user: m[2] || "", host: m[3].replace(/^\[|\]$/g, ""), port } : null;
}

/**
 * The ssh-remote host part of an editor's remote link: the JSON {"hostName","user","port"} as lower-case hex of its UTF-8,
 * the form the editor writes itself, so the user and the port survive the link and nothing in it needs escaping.
 */
export function remoteAuthority(reach: { user: string; host: string; port: number }): string {
  const json = JSON.stringify(reach.user ? { hostName: reach.host, user: reach.user, port: reach.port } : { hostName: reach.host, port: reach.port });
  return Array.from(new TextEncoder().encode(json), (b) => b.toString(16).padStart(2, "0")).join("");
}

/** An app link from a template that is no web or script scheme; "" otherwise. */
function appLink(href: string): string {
  const m = /^([a-z][a-z0-9+.-]*):\/\/[^\s<>"'`]+$/.exec(href);
  return m && !["javascript", "data", "file", "vbscript", "blob", "http", "https"].includes(m[1]) ? href : "";
}

/** user@host:port of an ssh reach, the host in brackets when it is an IPv6 address. */
function reachText(reach: { user: string; host: string; port: number }): string {
  return (reach.user ? reach.user + "@" : "") + (reach.host.includes(":") ? "[" + reach.host + "]" : reach.host) + ":" + reach.port;
}

/**
 * The native links [portal.home.ide_open] offers this platform for one IDE target, in its order, once for each of its
 * targets (the machine, the IDE container): each template filled with {authority} (the user and host of the target's ssh
 * tunnel, with the target's own ssh port when it has one), {path} (the workspace at that target) and {command} (the phone
 * client's command, URL-encoded). A link with neither {authority} nor {path} is offered once. Any other placeholder drops
 * the link, so none carries a secret. A link whose values are missing is left out; a copy link copies the phone client's
 * command and opens the app.
 */
export function nativeLinks(open: IdeOpen | undefined, platform: string, tunnel: string, client: string): NativeLink[] {
  if (!open || !Array.isArray(open.links)) return [];
  const reach = sshReach(tunnel);
  const given = Array.isArray(open.targets) ? open.targets : [{ id: "host", label: "", port: 0, path: open.path }];
  const targets = given.filter((t) => t && Number.isInteger(t.port) && t.port >= 0 && t.port < 65536);
  const out: NativeLink[] = [];
  // The first target's links first, so the main button opens the machine as it did before there were targets; a link
  // that names no target (the phone client's) once, in the first pass.
  for (const [n, target] of (targets.length ? targets : [null]).entries()) {
    for (const id of (open.platforms && open.platforms[platform]) || []) {
      const link = open.links.find((l) => l.id === id);
      const t = link ? String(link.template || "") : "";
      if (!link || !appLink(t.replace(/\{(authority|path|command)\}/g, "x")) || /[{}]/.test(t.replace(/\{(authority|path|command)\}/g, ""))) continue;
      if ((t.includes("{command}") || link.copy) && !client) continue;
      const perTarget = t.includes("{authority}") || t.includes("{path}");
      if (perTarget ? !target : n > 0) continue;
      const at = perTarget && target && reach ? { ...reach, port: target.port || reach.port } : null;
      if (t.includes("{authority}") && !at) continue;
      const raw = perTarget && target ? String(target.path || "") : "";
      const path = /^\/[^?#\u0000-\u001f]*$/.test(raw) ? encodeURI(raw) : "";
      const filled = appLink(t
        .replace(/\{authority\}/g, () => (at ? remoteAuthority(at) : ""))
        .replace(/\{path\}/g, () => path)
        .replace(/\{command\}/g, () => encodeURIComponent(client)));
      if (!filled) continue;
      const copy = link.copy === true;
      out.push({ id, label: link.label, href: copy ? "" : filled, copy: copy ? client : "", open: copy ? filled : "",
        target: perTarget && target && targets.length > 1 ? String(target.label || "") : "", ssh: at && !copy ? reachText(at) : "" });
    }
  }
  return out;
}

/**
 * The host's IDE rows ([remote.sessions] entries of type ide), in catalogue order: the https tailnet URL while its
 * serve route is on, the ssh port forward with the localhost URL it opens, and the phone client's command. Anything
 * else in those fields (another scheme, a command that is no port forward) is dropped, and a row left with no way
 * in is not shown. The delivery choice is for graphical sessions: it never hides the IDE. open and platform add the
 * native links (nativeLinks).
 */
export function ideTiles(facts: DesktopFacts, open?: IdeOpen, platform = "other"): IdeTile[] {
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
    const reach = sshReach(tunnel);
    const shown = href || (tunnel && local) ? client : "";
    out.push({
      id: t.entry + ":" + t.transport,
      label: e.label || t.label || t.entry,
      href,
      tunnel: tunnel && local ? tunnel : "",
      local: tunnel && local ? local : "",
      client: shown,
      clientLabel: String(t.client_label || ""),
      note: String(t.note || ""),
      ssh: reach ? reachText(reach) : "",
      native: nativeLinks(open, platform, tunnel, shown),
    });
  }
  return out;
}

/** Keep only the actions a delivery choice admits: app = app URIs and .rdp files, browser = browser streams. */
export function filterDelivery(view: DesktopView, delivery: string): DesktopOption[] {
  const keep = (a: { kind: DesktopAction["kind"] }) => delivery === "both" || (delivery === "browser" ? a.kind === "browser" : a.kind !== "browser");
  return view.options
    .map((o) => ({ ...o, actions: o.actions.filter(keep), addresses: o.addresses.filter(keep) }))
    .filter((o) => o.actions.length > 0);
}
