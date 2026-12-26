// AI-hint: MiOS Portal link resolution: a web app or host surface opens through its tailscale serve route on the node's MagicDNS name when that route is on, else [portal].public_host, else the host:port the client reached the Portal by, else localhost; also each mesh host's Portal root, web terminal and ssh:// link, and the Portal's own page addresses (#/page, #/@machine/page).
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/view.ts, /usr/share/mios/mios.toml [tailscale.serve] [tailscale.services] [ports] [urls] [portal]
// AI-functions: bareDns, isLoopback, hostPart, joinPath, serveHref, serviceHref, parseUrlTemplate, appLinks, portalRoot, webTerminal, sshHref, routeHref, openTarget, parseRoute, startPlace, deviceFrameHref, deviceFrameAllow, nanokvmVideoMode, nanokvmStreamPath, nanokvmCaptureMode, frameHref, peerDesktopHref, portalJoinHref

import type { Link, Probe, Route, Ssot } from "./facts.ts";

/** What the Portal knows about where it is answering from. */
export interface LinkContext {
  ssot: Ssot;
  selfDns: string;
  suffix: string;
  requestHost: string;
  requestScheme: string;
  proxyPorts: number[];
  /** probes.services: which shared addresses answered just now; absent from a Portal server that predates the probe. */
  live?: Record<string, Probe>;
}

/** A MagicDNS name without its trailing root dot; "" for anything that is not a plain DNS name. */
export function bareDns(name: string): string {
  const s = String(name || "").trim().replace(/\.$/, "");
  return /^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$/.test(s) ? s : "";
}

export function isLoopback(host: string): boolean {
  const h = String(host || "").toLowerCase().replace(/^\[|\]$/g, "");
  return h === "" || h === "localhost" || h.endsWith(".localhost") || h === "::1" || /^127\./.test(h) || h === "0.0.0.0";
}

/** A host for a URL authority: IPv6 literals are bracketed; anything with URL syntax in it is refused. */
export function hostPart(host: string): string {
  const h = String(host || "").trim();
  if (!h || /[\s/@?#\\]/.test(h)) return "";
  if (h.includes(":") && !h.startsWith("[")) return "[" + h + "]";
  return h;
}

/** A route mount path joined with an app path: "/" + "/guacamole/" is "/guacamole/", "/share/" + "/" is "/share/". */
export function joinPath(base: string, path: string): string {
  const b = String(base || "/").replace(/\/+$/, "");
  const p = String(path || "/");
  return b + (p.startsWith("/") ? p : "/" + p);
}

function portSuffix(scheme: string, port: number): string {
  return (scheme === "https" && port === 443) || (scheme === "http" && port === 80) ? "" : ":" + port;
}

/**
 * The tailnet URL of a serve route on `dns`: a front_door route listens on [ports].tailnet_https under its
 * path; any other https route listens at its upstream's port number. "" when serve or the route is off.
 */
export function serveHref(ssot: Ssot, routeId: string, dns: string, appPath: string): string {
  const route: Route | undefined = ssot.serve.routes[routeId];
  const name = bareDns(dns);
  if (!ssot.serve.enabled || !route || !route.enabled || route.proto !== "https" || !name) return "";
  const port = route.front_door ? ssot.ports["tailnet_https"] : ssot.ports[route.upstream];
  if (typeof port !== "number") return "";
  return "https://" + name + portSuffix("https", port) + joinPath(route.path || "/", appPath);
}

/** A [urls] value "scheme://localhost:${MIOS_PORTS_<KEY>}/path" -> its scheme, [ports] key and path. */
export function parseUrlTemplate(value: string): { scheme: string; portKey: string; path: string } | null {
  const m = /^(https?):\/\/(?:localhost|127\.0\.0\.1):\$\{MIOS_PORTS_([A-Z0-9_]+)\}(\/[^\s]*)?$/.exec(String(value || ""));
  if (!m) return null;
  return { scheme: m[1], portKey: m[2].toLowerCase(), path: m[3] || "/" };
}

/**
 * Whether a shared name can be opened. Any machine of the mesh may serve it, so whether it answered decides, and this
 * machine's own [tailscale.services] switch (does *this* machine offer it) only where nothing asked.
 */
function serviceUp(ssot: Ssot, label: string, live?: Record<string, Probe>): boolean {
  if (live && live[label]) return live[label].ok;
  return ssot.services.enabled && ssot.services.items[label].enabled;
}

/**
 * The shared address of a route, whichever machine serves it: the named Tailscale Service carrying it, svc:<label> at
 * <label>.<tailnet>. The first https route of a service under a path answers on the bare name, a later one on its
 * upstream's port (mios-tailscale-sync). "" when no name carries the route or none answers.
 */
export function serviceHref(ssot: Ssot, routeId: string, suffix: string, appPath: string, live?: Record<string, Probe>): string {
  const sfx = bareDns(suffix);
  if (!sfx) return "";
  const route = ssot.serve.routes[routeId];
  if (!route || route.proto !== "https") return "";
  for (const [label, item] of Object.entries(ssot.services.items)) {
    if (item.routes.includes(routeId) && bareDns(label + "." + sfx) && serviceUp(ssot, label, live)) {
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
 * The host this machine's own ports are on. A Portal opened at a shared name (https://portal.<tailnet>/) was sent here
 * by the tailnet: that name has none of this machine's ports, so its MagicDNS name stands for it.
 */
function ownHost(ctx: LinkContext): string {
  const host = bareDns(ctx.requestHost).toLowerCase();
  const tail = "." + bareDns(ctx.suffix).toLowerCase();
  const label = tail !== "." && host.endsWith(tail) ? host.slice(0, -tail.length) : "";
  return label && label in ctx.ssot.services.items && ctx.selfDns ? ctx.selfDns : ctx.requestHost;
}

/**
 * The shared address of an app without a name of its own: the shared Portal serves it behind its login, at the same
 * address for everyone. "" for an app some name carries (Open WebUI and the IDE cannot start under the proxy), for one
 * the Portal does not proxy, and while the Portal's own name does not answer.
 */
function portalProxyHref(ctx: LinkContext, routeId: string, port: number, path: string): string {
  const items = ctx.ssot.services.items;
  const named = Object.values(items).some((s) => s.routes.includes(routeId));
  if (named || !ctx.proxyPorts.includes(port) || !items["portal"]) return "";
  const portal = serviceHref(ctx.ssot, "portal", ctx.suffix, "/", ctx.live);
  return portal && portal + "portal/proxy/" + port + path;
}

/**
 * Every link of one app, best first. The primary is its shared address (serviceHref): one address for every device and
 * person, whichever machine serves it, else its page at the shared Portal (portalProxyHref). An app without one that answers opens on this machine alone, and says so: the serve
 * route on this node's MagicDNS name, else [portal].public_host:port, else the host the client reached the Portal by with
 * the app's port, else localhost. Last, agent-pipe's same-origin proxy.
 */
export function appLinks(ctx: LinkContext, app: { portKey: string; routeId: string; scheme: string; path: string }): Link[] {
  const { ssot } = ctx;
  const port = ssot.ports[app.portKey];
  const out: Link[] = [];
  const shared = app.routeId ? serviceHref(ssot, app.routeId, ctx.suffix, app.path, ctx.live) : "";
  if (shared) out.push({ href: shared, via: "service" });
  else if (typeof port === "number") {
    const behind = portalProxyHref(ctx, app.routeId, port, app.path);
    if (behind) out.push({ href: behind, via: "service" });
  }
  const serve = app.routeId ? serveHref(ssot, app.routeId, ctx.selfDns, app.path) : "";
  if (serve) out.push({ href: serve, via: "serve" });
  if (typeof port === "number") {
    const pub = hostPart(ssot.public_host);
    const here = ownHost(ctx);
    const req = hostPart(here);
    if (pub) out.push({ href: "https://" + pub + ":" + port + app.path, via: "public" });
    else if (req && !isLoopback(here)) out.push({ href: app.scheme + "://" + req + ":" + port + app.path, via: "host-port" });
    else out.push({ href: app.scheme + "://localhost:" + port + app.path, via: "localhost" });
  }
  if (typeof port === "number" && ctx.proxyPorts.includes(port)) {
    out.push({ href: "/portal/proxy/" + port + app.path, via: "proxy" });
    // The desktop gateway opens first in the Portal's own full-screen desktop page (a phone gets the desktop, not
    // Guacamole's page); every address above stays a fallback for other browsers.
    if (app.portKey === "guacamole_web") out.unshift({ href: "/portal/desktop", via: "desktop" });
  }
  return out;
}

/**
 * A mesh host's own Portal root. Every MiOS host resolves the same vendor SSOT, so a peer's Portal answers
 * where this node's does: its MagicDNS root while the portal route is a front door, else agent-pipe's port.
 */
export function portalRoot(ssot: Ssot, dns: string, address: string, self: boolean): string {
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
export function webTerminal(ssot: Ssot, dns: string, portal: string, self: boolean): string {
  const port = ssot.ports["ttyd_bash"];
  if (typeof port !== "number") return "";
  if (self) return "/portal/terminal/" + port;
  const serve = serveHref(ssot, "ttyd_bash", dns, "/");
  if (serve) return serve;
  return portal ? portal.replace(/\/$/, "") + "/portal/terminal/" + port : "";
}

/** ssh://user@host:[ports].ssh -- preserve the signed-in MiOS account in the SSH app. */
export function sshHref(ssot: Ssot, dns: string, address: string, user: string): string {
  const host = hostPart(bareDns(dns) || address);
  const port = ssot.ports["ssh"];
  if (!host || isLoopback(host) || typeof port !== "number" || !Number.isInteger(port) || port < 1 || port > 65535) return "";
  if (!/^[A-Za-z_][A-Za-z0-9_.-]{0,63}$/.test(user)) return "";
  return "ssh://" + encodeURIComponent(user) + "@" + host + ":" + port;
}

/** "#/open/code_server": the app a desktop icon opens, by its [ports] key; "" for any other address. */
export function openTarget(hash: string): string {
  const m = /^#\/open\/([a-z0-9_]{1,64})$/.exec(String(hash || ""));
  return m ? m[1] : "";
}

/** Where the Portal stands: a machine ("" = all machines), a page, and one service on it. */
export interface Place {
  host: string;
  page: string;
  item: string;
}

/** "#/storage", "#/@mios-b550/storage", "#/files/forge_http". */
export function routeHref(host: string, page: string, item = ""): string {
  return "#/" + [host ? "@" + encodeURIComponent(host) : "", encodeURIComponent(page), encodeURIComponent(item)].filter(Boolean).join("/");
}

/** A page address back to its parts; null for no address, an unknown page or a broken escape. */
export function parseRoute(hash: string, pages: string[]): Place | null {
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
export function startPlace(hash: string, pathname: string, saved: string, signedIn: boolean, pages: string[]): Place {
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
/** A [nanokvm] device's served page for the frame: only an https page of the tailnet this Portal is opened on, as is. */
export function deviceFrameHref(viewer: string, here: { protocol: string; hostname: string }, suffix: string): string {
  const tail = "." + bareDns(suffix).toLowerCase();
  const m = /^https:\/\/([A-Za-z0-9.-]+)(?::[0-9]+)?\/$/.exec(viewer);
  if (!m || tail === "." || here.protocol !== "https:" || !here.hostname.toLowerCase().endsWith(tail) || !m[1].toLowerCase().endsWith(tail)) return "";
  return viewer;
}

/** iframe allow= list the NanoKVM player needs: autoplay for H.264/direct, and the capture stream. */
export const DEVICE_FRAME_ALLOW = "autoplay; fullscreen; encrypted-media; picture-in-picture";

/** NanoKVM video modes the viewer exposes. Native H.264 is named direct or h264; MJPEG is the fallback. */
export const NANOKVM_VIDEO_MODES = ["direct", "h264", "mjpeg", "webrtc"] as const;

export function nanokvmVideoMode(mode: string): string {
  const want = String(mode || "").toLowerCase();
  return (NANOKVM_VIDEO_MODES as readonly string[]).includes(want) ? want : "direct";
}

/** Stream path on the KVM origin, as the NanoKVM desktop player names them. */
export function nanokvmStreamPath(mode: string): string {
  const m = nanokvmVideoMode(mode);
  if (m === "mjpeg") return "/api/stream/mjpeg";
  if (m === "webrtc") return "/api/stream/h264/webrtc";
  return "/api/stream/h264/direct";
}

/** True when a Hyprland mode is one the NanoKVM capture chip can lock. */
export function nanokvmCaptureMode(mode: string, allowed: string[] | undefined): boolean {
  const want = String(mode || "").replace(/Hz$/i, "").replace(/@(\d+(?:\.\d+)?)$/, (_, n) => "@" + String(Math.round(Number(n))));
  const list = allowed && allowed.length ? allowed : ["1920x1080@60", "2560x1440@60"];
  return list.some((m) => {
    if (want === m) return true;
    const [res, hz] = m.split("@");
    const [wantRes, wantHz] = want.split("@");
    return wantRes === res && Number.isFinite(Number(wantHz)) && Math.abs(Number(wantHz) - Number(hz)) < 1;
  });
}

export function frameHref(portal: string, page: string, here: { protocol: string; hostname: string }, suffix: string): string {
  const tail = "." + bareDns(suffix).toLowerCase();
  const m = /^https:\/\/([A-Za-z0-9.-]+)(?::[0-9]+)?\/$/.exec(portal);
  if (!m || tail === "." || here.protocol !== "https:" || !here.hostname.toLowerCase().endsWith(tail) || !m[1].toLowerCase().endsWith(tail)) return "";
  return portal + routeHref("", page);
}

/**
 * Another machine's own desktop, to show on top of this page: its Portal's /portal/desktop?own=1. From the link its row
 * carries (https://<machine>.<tailnet>/#/@<machine>/desktops); "" unless both pages are https on the same tailnet.
 */
export function peerDesktopHref(link: string, here: { protocol: string; hostname: string }, suffix: string): string {
  const m = /^(https:\/\/[A-Za-z0-9.-]+\/)#\/@[A-Za-z0-9-]+\/desktops$/.exec(link);
  return m && frameHref(m[1], "desktops", here, suffix) ? m[1] + "portal/desktop?own=1" : "";
}

/**
 * The address every device joins the Portal by, for the join QR code and the copyable links: the Portal's Tailscale
 * Service name https://portal.<tailnet>/ when [tailscale.services] and its portal name are on and the tailnet is known
 * (one name for all devices, whichever machine serves it now); else this page's own https origin; else "".
 */
export function portalJoinHref(ssot: Ssot, suffix: string, here: { protocol: string; host: string }, live?: Record<string, Probe>): string {
  const tail = bareDns(suffix).toLowerCase();
  const svc = ssot.services;
  if (svc && svc.items["portal"] && serviceUp(ssot, "portal", live) && /^[a-z0-9.-]+$/.test(tail)) return "https://portal." + tail + "/";
  return here.protocol === "https:" && /^[A-Za-z0-9.-]+(?::[0-9]+)?$/.test(here.host) ? "https://" + here.host + "/" : "";
}
