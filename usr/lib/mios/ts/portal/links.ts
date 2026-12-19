// AI-hint: MiOS Portal link resolution: a web app or host surface opens through its tailscale serve route on the node's MagicDNS name when that route is on, else [portal].public_host, else the host:port the client reached the Portal by, else localhost; also each mesh host's Portal root, web terminal and ssh:// link, and the Portal's own page addresses (#/page, #/@machine/page).
// AI-related: /usr/lib/mios/ts/portal/facts.ts, /usr/lib/mios/ts/portal/view.ts, /usr/share/mios/mios.toml [tailscale.serve] [tailscale.services] [ports] [urls] [portal]
// AI-functions: bareDns, isLoopback, hostPart, joinPath, serveHref, parseUrlTemplate, appLinks, portalRoot, webTerminal, sshHref, routeHref, parseRoute, startPlace, deviceFrameHref, frameHref, portalJoinHref

import type { Link, Route, Ssot } from "./facts.ts";

/** What the Portal knows about where it is answering from. */
export interface LinkContext {
  ssot: Ssot;
  selfDns: string;
  suffix: string;
  requestHost: string;
  requestScheme: string;
  proxyPorts: number[];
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
 * The named Tailscale Service carrying a route, as svc:<label> at <label>.<tailnet>: the first https route of a
 * service under a path answers on the bare name, a later one on its upstream's port (mios-tailscale-sync).
 */
function serviceHref(ssot: Ssot, routeId: string, suffix: string, appPath: string): string {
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
 * localhost. Alternates: the tailnet-wide named service (first of all for a [portal.home].shared_links app), then
 * agent-pipe's same-origin proxy.
 */
export function appLinks(ctx: LinkContext, app: { portKey: string; routeId: string; scheme: string; path: string }): Link[] {
  const { ssot } = ctx;
  const port = ssot.ports[app.portKey];
  const out: Link[] = [];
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
  // [portal.home].shared_links: one address for every device, whichever machine the tailnet sends it to.
  const shared = (ssot.home.shared_links || []).includes(app.portKey);
  if (svc && shared) out.unshift({ href: svc, via: "service" });
  else if (svc) out.push({ href: svc, via: "service" });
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

export function frameHref(portal: string, page: string, here: { protocol: string; hostname: string }, suffix: string): string {
  const tail = "." + bareDns(suffix).toLowerCase();
  const m = /^https:\/\/([A-Za-z0-9.-]+)(?::[0-9]+)?\/$/.exec(portal);
  if (!m || tail === "." || here.protocol !== "https:" || !here.hostname.toLowerCase().endsWith(tail) || !m[1].toLowerCase().endsWith(tail)) return "";
  return portal + routeHref("", page);
}

/**
 * The address every device joins the Portal by, for the join QR code and the copyable links: the Portal's Tailscale
 * Service name https://portal.<tailnet>/ when [tailscale.services] and its portal name are on and the tailnet is known
 * (one name for all devices, whichever machine serves it now); else this page's own https origin; else "".
 */
export function portalJoinHref(ssot: Ssot, suffix: string, here: { protocol: string; host: string }): string {
  const tail = bareDns(suffix).toLowerCase();
  const svc = ssot.services;
  if (svc && svc.enabled && svc.items["portal"] && svc.items["portal"].enabled && /^[a-z0-9.-]+$/.test(tail)) return "https://portal." + tail + "/";
  return here.protocol === "https:" && /^[A-Za-z0-9.-]+(?::[0-9]+)?$/.test(here.host) ? "https://" + here.host + "/" : "";
}
