/* AI-hint: GENERATED -- the MiOS Portal home browser bundle, built from usr/lib/mios/ts/portal/{facts.ts,qr.ts,links.ts,desktops.ts,view.ts,styles.ts,render.ts,toml.ts,settings.ts,setpage.ts,app.ts} by usr/lib/mios/ts/portal/bundle.ts (types stripped, modules in one IIFE). Do not edit: regenerate with `node usr/lib/mios/ts/portal/bundle.ts`; check_portal_home_bundle diffs it. */
(function () {
"use strict";
// ---- facts.ts
const FACTS_OBJECT = "mios.portal.home.facts";
const DESKTOPS_OBJECT = "mios.portal.home.desktops";

// ---- qr.ts
const QR_MAX_VERSION = 10;
const QR_ECC_PER_BLOCK = [0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
const QR_BLOCKS = [0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5];
const QR_FORMAT_ECC_M = 0;

function qrRawModules(ver        )         {
  let n = (16 * ver + 128) * ver + 64;
  if (ver >= 2) {
    const align = Math.floor(ver / 7) + 2;
    n -= (25 * align - 10) * align - 55;
    if (ver >= 7) n -= 36;
  }
  return n;
}

function qrDataCodewords(ver        )         {
  return Math.floor(qrRawModules(ver) / 8) - QR_ECC_PER_BLOCK[ver] * QR_BLOCKS[ver];
}

function gfMul(x        , y        )         {
  let z = 0;
  for (let i = 7; i >= 0; i--) {
    z = (z << 1) ^ ((z >>> 7) * 0x11d);
    z ^= ((y >>> i) & 1) * x;
  }
  return z & 0xff;
}

function rsDivisor(degree        )           {
  const out = new Array        (degree).fill(0);
  out[degree - 1] = 1;
  let root = 1;
  for (let i = 0; i < degree; i++) {
    for (let j = 0; j < out.length; j++) {
      out[j] = gfMul(out[j], root);
      if (j + 1 < out.length) out[j] ^= out[j + 1];
    }
    root = gfMul(root, 0x02);
  }
  return out;
}

function rsRemainder(data          , divisor          )           {
  const out = new Array        (divisor.length).fill(0);
  for (const b of data) {
    const factor = b ^ (out.shift()          );
    out.push(0);
    divisor.forEach((d, i) => { out[i] ^= gfMul(d, factor); });
  }
  return out;
}

function qrAlignment(ver        , size        )           {
  if (ver === 1) return [];
  const n = Math.floor(ver / 7) + 2;
  const step = Math.ceil((ver * 4 + 4) / (n * 2 - 2)) * 2;
  const out = [6];
  for (let pos = size - 7; out.length < n; pos -= step) out.splice(1, 0, pos);
  return out;
}

function qrPenalty(m             )         {
  const size = m.length;
  let score = 0;
  const line = (get                                   ) => {
    for (let i = 0; i < size; i++) {
      let run = 1;
      for (let j = 1; j <= size; j++) {
        if (j < size && get(i, j) === get(i, j - 1)) run++;
        else { if (run >= 5) score += 3 + run - 5; run = 1; }
      }
      for (let j = 0; j + 10 < size + 4; j++) {
        const at = (k        ) => k >= 0 && k < size && get(i, k);
        const core = at(j) && !at(j + 1) && at(j + 2) && at(j + 3) && at(j + 4) && !at(j + 5) && at(j + 6);
        if (core && ((!at(j - 1) && !at(j - 2) && !at(j - 3) && !at(j - 4)) || (!at(j + 7) && !at(j + 8) && !at(j + 9) && !at(j + 10)))) score += 40;
      }
    }
  };
  line((i, j) => m[i][j]);
  line((i, j) => m[j][i]);
  for (let y = 0; y + 1 < size; y++)
    for (let x = 0; x + 1 < size; x++)
      if (m[y][x] === m[y][x + 1] && m[y][x] === m[y + 1][x] && m[y][x] === m[y + 1][x + 1]) score += 3;
  const dark = m.reduce((n, row) => n + row.filter(Boolean).length, 0);
  score += Math.floor(Math.abs(dark * 20 - size * size * 10) / (size * size)) * 10;
  return score;
}

function qrMatrix(text        , mask = -1)                     {
  const bytes = Array.from(new TextEncoder().encode(String(text)));
  let ver = 1;
  for (; ver <= QR_MAX_VERSION; ver++) if (4 + (ver < 10 ? 8 : 16) + bytes.length * 8 <= qrDataCodewords(ver) * 8) break;
  if (ver > QR_MAX_VERSION) return null;
  const cap = qrDataCodewords(ver) * 8;
  const bits           = [];
  const put = (v        , n        ) => { for (let i = n - 1; i >= 0; i--) bits.push((v >>> i) & 1); };
  put(4, 4);
  put(bytes.length, ver < 10 ? 8 : 16);
  bytes.forEach((b) => put(b, 8));
  put(0, Math.min(4, cap - bits.length));
  put(0, (8 - (bits.length % 8)) % 8);
  const data           = [];
  for (let i = 0; i < bits.length; i += 8) data.push(bits.slice(i, i + 8).reduce((a, b) => (a << 1) | b, 0));
  for (let pad = 0xec; data.length < cap / 8; pad ^= 0xec ^ 0x11) data.push(pad);

  const blocks = QR_BLOCKS[ver], eccLen = QR_ECC_PER_BLOCK[ver], raw = Math.floor(qrRawModules(ver) / 8);
  const shortBlocks = blocks - (raw % blocks), shortLen = Math.floor(raw / blocks), divisor = rsDivisor(eccLen);
  const parts             = [];
  for (let i = 0, k = 0; i < blocks; i++) {
    const dat = data.slice(k, k + shortLen - eccLen + (i < shortBlocks ? 0 : 1));
    k += dat.length;
    const ecc = rsRemainder(dat, divisor);
    if (i < shortBlocks) dat.push(0);
    parts.push(dat.concat(ecc));
  }
  const words           = [];
  for (let i = 0; i < parts[0].length; i++)
    parts.forEach((p, j) => { if (i !== shortLen - eccLen || j >= shortBlocks) words.push(p[i]); });

  const size = ver * 4 + 17;
  const mod = Array.from({ length: size }, () => new Array         (size).fill(false));
  const fn = Array.from({ length: size }, () => new Array         (size).fill(false));
  const set = (x        , y        , dark         ) => { mod[y][x] = dark; fn[y][x] = true; };
  for (let i = 0; i < size; i++) { set(6, i, i % 2 === 0); set(i, 6, i % 2 === 0); }
  for (const [cx, cy] of [[3, 3], [size - 4, 3], [3, size - 4]])
    for (let dy = -4; dy <= 4; dy++)
      for (let dx = -4; dx <= 4; dx++) {
        const x = cx + dx, y = cy + dy, d = Math.max(Math.abs(dx), Math.abs(dy));
        if (x >= 0 && x < size && y >= 0 && y < size) set(x, y, d !== 2 && d !== 4);
      }
  const align = qrAlignment(ver, size), last = align.length - 1;
  align.forEach((ax, i) => align.forEach((ay, j) => {
    if ((i === 0 && j === 0) || (i === 0 && j === last) || (i === last && j === 0)) return;
    for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++) set(ax + dx, ay + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
  }));
  const format = (m        ) => {
    const d = (QR_FORMAT_ECC_M << 3) | m;
    let rem = d;
    for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
    const b = ((d << 10) | rem) ^ 0x5412, bit = (i        ) => ((b >>> i) & 1) !== 0;
    for (let i = 0; i <= 5; i++) set(8, i, bit(i));
    set(8, 7, bit(6)); set(8, 8, bit(7)); set(7, 8, bit(8));
    for (let i = 9; i < 15; i++) set(14 - i, 8, bit(i));
    for (let i = 0; i < 8; i++) set(size - 1 - i, 8, bit(i));
    for (let i = 8; i < 15; i++) set(8, size - 15 + i, bit(i));
    set(8, size - 8, true);
  };
  format(0);
  if (ver >= 7) {
    let rem = ver;
    for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const b = (ver << 12) | rem;
    for (let i = 0; i < 18; i++) {
      const dark = ((b >>> i) & 1) !== 0, a = size - 11 + (i % 3), c = Math.floor(i / 3);
      set(a, c, dark); set(c, a, dark);
    }
  }
  let i = 0;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let v = 0; v < size; v++)
      for (let j = 0; j < 2; j++) {
        const x = right - j, y = ((right + 1) & 2) === 0 ? size - 1 - v : v;
        if (!fn[y][x] && i < words.length * 8) { mod[y][x] = ((words[i >>> 3] >>> (7 - (i & 7))) & 1) !== 0; i++; }
      }
  }
  const masked = (m        ) => {
    const test = [
      (x        , y        ) => (x + y) % 2 === 0, (_x        , y        ) => y % 2 === 0, (x        ) => x % 3 === 0,
      (x        , y        ) => (x + y) % 3 === 0, (x        , y        ) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0,
      (x        , y        ) => ((x * y) % 2) + ((x * y) % 3) === 0, (x        , y        ) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
      (x        , y        ) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
    ][m];
    format(m);
    return mod.map((row, y) => row.map((dark, x) => (fn[y][x] ? dark : dark !== test(x, y))));
  };
  if (mask >= 0 && mask <= 7) return masked(mask);
  let best                     = null, bestScore = Infinity;
  for (let m = 0; m < 8; m++) {
    const got = masked(m), score = qrPenalty(got);
    if (score < bestScore) { best = got; bestScore = score; }
  }
  return best;
}

function qrSvg(text        , label        )         {
  const m = qrMatrix(text);
  if (!m) return "";
  const n = m.length + 8;
  let d = "";
  m.forEach((row, y) => row.forEach((dark, x) => { if (dark) d += "M" + (x + 4) + " " + (y + 4) + "h1v1h-1z"; }));
  const t = String(label).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] || c);
  return '<svg class="mh-qr" viewBox="0 0 ' + n + " " + n + '" role="img" aria-label="' + t + '" shape-rendering="crispEdges">' +
    '<rect width="' + n + '" height="' + n + '" fill="#fff"/><path fill="#000" d="' + d + '"/></svg>';
}

// ---- links.ts
function bareDns(name        )         {
  const s = String(name || "").trim().replace(/\.$/, "");
  return /^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$/.test(s) ? s : "";
}

function isLoopback(host        )          {
  const h = String(host || "").toLowerCase().replace(/^\[|\]$/g, "");
  return h === "" || h === "localhost" || h.endsWith(".localhost") || h === "::1" || /^127\./.test(h) || h === "0.0.0.0";
}

function hostPart(host        )         {
  const h = String(host || "").trim();
  if (!h || /[\s/@?#\\]/.test(h)) return "";
  if (h.includes(":") && !h.startsWith("[")) return "[" + h + "]";
  return h;
}

function joinPath(base        , path        )         {
  const b = String(base || "/").replace(/\/+$/, "");
  const p = String(path || "/");
  return b + (p.startsWith("/") ? p : "/" + p);
}

function portSuffix(scheme        , port        )         {
  return (scheme === "https" && port === 443) || (scheme === "http" && port === 80) ? "" : ":" + port;
}

function serveHref(ssot      , routeId        , dns        , appPath        )         {
  const route                    = ssot.serve.routes[routeId];
  const name = bareDns(dns);
  if (!ssot.serve.enabled || !route || !route.enabled || route.proto !== "https" || !name) return "";
  const port = route.front_door ? ssot.ports["tailnet_https"] : ssot.ports[route.upstream];
  if (typeof port !== "number") return "";
  return "https://" + name + portSuffix("https", port) + joinPath(route.path || "/", appPath);
}

function parseUrlTemplate(value        )                                                           {
  const m = /^(https?):\/\/(?:localhost|127\.0\.0\.1):\$\{MIOS_PORTS_([A-Z0-9_]+)\}(\/[^\s]*)?$/.exec(String(value || ""));
  if (!m) return null;
  return { scheme: m[1], portKey: m[2].toLowerCase(), path: m[3] || "/" };
}

function serviceHref(ssot      , routeId        , suffix        , appPath        )         {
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

function appLinks(ctx             , app                                                                    )         {
  const { ssot } = ctx;
  const port = ssot.ports[app.portKey];
  const out         = [];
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
  if (svc) out.push({ href: svc, via: "service" });
  if (typeof port === "number" && ctx.proxyPorts.includes(port)) {
    out.push({ href: "/portal/proxy/" + port + app.path, via: "proxy" });
  }
  return out;
}

function portalRoot(ssot      , dns        , address        , self         )         {
  if (self) return "/";
  const front = serveHref(ssot, "portal", dns, "/");
  if (front) return front;
  const host = hostPart(bareDns(dns) || address);
  const port = ssot.ports["agent_pipe"];
  return host && typeof port === "number" ? "http://" + host + ":" + port + "/" : "";
}

function webTerminal(ssot      , dns        , portal        , self         )         {
  const port = ssot.ports["ttyd_bash"];
  if (typeof port !== "number") return "";
  if (self) return "/portal/terminal/" + port;
  const serve = serveHref(ssot, "ttyd_bash", dns, "/");
  if (serve) return serve;
  return portal ? portal.replace(/\/$/, "") + "/portal/terminal/" + port : "";
}

function sshHref(ssot      , dns        , address        )         {
  const host = hostPart(bareDns(dns) || address);
  const port = ssot.ports["ssh"];
  if (!host || isLoopback(host) || typeof port !== "number") return "";
  return "ssh://" + host + ":" + port;
}

function routeHref(host        , page        , item = "")         {
  return "#/" + [host ? "@" + encodeURIComponent(host) : "", encodeURIComponent(page), encodeURIComponent(item)].filter(Boolean).join("/");
}

function parseRoute(hash        , pages          )               {
  const parts = String(hash || "").replace(/^#\/?/, "").split("/").filter(Boolean);
  try {
    const host = parts.length && parts[0].startsWith("@") ? decodeURIComponent(String(parts.shift()).slice(1)) : "";
    const page = decodeURIComponent(parts[0] || "");
    return pages.includes(page) ? { host, page, item: decodeURIComponent(parts[1] || "") } : null;
  } catch (_e) {
    return null;
  }
}

function startPlace(hash        , pathname        , saved        , signedIn         , pages          )        {
  const linked = parseRoute(hash, pages);
  if (linked) return linked;
  const last = parseRoute(saved, pages) || { host: "", page: pages[0] || "", item: "" };
  if (pathname === "/configure" && pages.includes("settings")) return { host: "", page: "settings", item: "" };
  return signedIn ? { host: last.host, page: pages[0] || "", item: "" } : last;
}

function frameHref(portal        , page        , here                                        , suffix        )         {
  const tail = "." + bareDns(suffix).toLowerCase();
  const m = /^https:\/\/([A-Za-z0-9.-]+)(?::[0-9]+)?\/$/.exec(portal);
  if (!m || tail === "." || here.protocol !== "https:" || !here.hostname.toLowerCase().endsWith(tail) || !m[1].toLowerCase().endsWith(tail)) return "";
  return portal + routeHref("", page);
}

// ---- desktops.ts
const APP_LABELS                                  = [
  ["rdp:", "Remote Desktop app"],
  ["moonlight:", "Moonlight"],
  ["steam:", "Steam"],
  ["ssh:", "SSH app"],
  ["vnc:", "VNC app"],
];

function appLabel(uri        )         {
  const lower = String(uri || "").toLowerCase();
  for (const [scheme, label] of APP_LABELS) if (lower.startsWith(scheme)) return label;
  return "Default app";
}

function rdpFilename(host        , id        )         {
  const stem = (String(host || "host") + "-" + String(id || "session")).replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "");
  return (stem || "session") + ".rdp";
}

function safeUri(uri                           )         {
  const u = String(uri || "");
  return /^(rdp|moonlight|steam|ssh|vnc):\/\//i.test(u) || /^https:\/\//i.test(u) ? u : "";
}

function targetActions(host        , t        )                  {
  const out                  = [];
  const app = safeUri(t.app);
  if (app) out.push({ kind: "app", label: appLabel(app), href: app, file: "", filename: "" });
  if (t.rdp_file) out.push({ kind: "rdp-file", label: ".rdp file", href: "", file: t.rdp_file, filename: rdpFilename(host, t.entry) });
  const browser = /^https:\/\//i.test(String(t.browser || "")) ? String(t.browser) : "";
  const full = fullScreenHref(browser);
  if (full) out.push({ kind: "browser", label: "Full screen", href: full, file: "", filename: "" });
  if (browser) out.push({ kind: "browser", label: "Browser stream", href: browser, file: "", filename: "" });
  return out;
}

function fullScreenHref(browser        )         {
  const m = /^https:\/\/[^\s#]+\/#\/client\/([A-Za-z0-9%._~-]{1,512})$/.exec(String(browser || ""));
  return m ? "/portal/desktop?c=" + m[1] : "";
}

function tailnetOnly(host        )          {
  const h = String(host || "").toLowerCase().replace(/\.$/, "");
  const ip = /^100\.([0-9]{1,3})\.[0-9]{1,3}\.[0-9]{1,3}$/.exec(h);
  return /\.ts\.net$/.test(h) || (!!ip && Number(ip[1]) >= 64 && Number(ip[1]) <= 127);
}

const HOST_PORT = /^(\[[0-9A-Fa-f:]+\]|[A-Za-z0-9.-]+)(?::([0-9]{1,5}))?$/;

function hostPort(kind                       , label        , raw        )                        {
  const m = HOST_PORT.exec(raw);
  return m ? { kind, label, value: raw, tailnet: tailnetOnly(m[1]) } : null;
}

function actionAddress(a               , origin        )                        {
  if (a.kind === "browser") {
    const abs = a.href.startsWith("/") ? (/^https:\/\/[^\s/]+$/i.test(origin) ? origin + a.href : "") : a.href;
    if (!/^https:\/\/[^\s]+$/i.test(abs)) return null;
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

function optionAddresses(actions                 , origin        )                   {
  const out                   = [];
  for (const a of actions) {
    const got = actionAddress(a, origin);
    if (got && !out.some((x) => x.value === got.value)) out.push(got);
  }
  return out;
}

function serviceAddress(t        )                        {
  const raw = String(t.service || "");
  const got = t.transport === "rdp" ? hostPort("app", "RDP service name", raw) : null;
  return got && /\.[A-Za-z0-9-]+\.ts\.net:[0-9]{1,5}$/.test(raw) ? got : null;
}

function servedAddresses(ssot      , selfDns        , suffix        , portal        )                   {
  const out                   = [];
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

function windowsActions(host        , o               )                  {
  const out                  = [];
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

function deliveryChoices(facts              )           {
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const opts = entries.find((e) => e.type === "options");
  const allowed = ["both", "app", "browser"];
  const got = (opts && opts.delivery ? opts.delivery : allowed).filter((d) => allowed.includes(d));
  return got.length ? got : allowed;
}

function desktopOptions(facts              , origin = "")              {
  const host = facts.host;
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const transports = facts.catalogue ? facts.catalogue.transports : [];
  const entryOf = (id        ) => entries.find((e) => e.id === id);
  const transportLabel = (id               ) => {
    const t = transports.find((x) => x.id === id);
    return t ? t.label : String(id || "");
  };
  const options                  = [];
  const services                                 = {};
  const graphical = facts.targets.filter((t) => {
    const e = entryOf(t.entry);
    return t.transport && (!e || e.type === "graphical");
  });
  if (graphical.length) {
    const order = (t        ) => {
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

function clientPlatform(userAgent        , hint = "", touchPoints = 0)         {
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

function sshReach(tunnel        )                                                      {
  const m = /^ssh -L [0-9]{1,5}:[^\s]+:[0-9]{1,5} -p ([0-9]{1,5}) (?:([A-Za-z0-9._-]+)@)?([A-Za-z0-9.-]+|\[[0-9A-Fa-f:.]+\])$/.exec(String(tunnel || ""));
  if (!m) return null;
  const port = Number(m[1]);
  return port > 0 && port < 65536 ? { user: m[2] || "", host: m[3].replace(/^\[|\]$/g, ""), port } : null;
}

function remoteAuthority(reach                                              )         {
  const json = JSON.stringify(reach.user ? { hostName: reach.host, user: reach.user, port: reach.port } : { hostName: reach.host, port: reach.port });
  return Array.from(new TextEncoder().encode(json), (b) => b.toString(16).padStart(2, "0")).join("");
}

function appLink(href        )         {
  const m = /^([a-z][a-z0-9+.-]*):\/\/[^\s<>"'`]+$/.exec(href);
  return m && !["javascript", "data", "file", "vbscript", "blob", "http", "https"].includes(m[1]) ? href : "";
}

function reachText(reach                                              )         {
  return (reach.user ? reach.user + "@" : "") + (reach.host.includes(":") ? "[" + reach.host + "]" : reach.host) + ":" + reach.port;
}

function nativeLinks(open                     , platform        , tunnel        , client        )               {
  if (!open || !Array.isArray(open.links)) return [];
  const reach = sshReach(tunnel);
  const given = Array.isArray(open.targets) ? open.targets : [{ id: "host", label: "", port: 0, path: open.path }];
  const targets = given.filter((t) => t && Number.isInteger(t.port) && t.port >= 0 && t.port < 65536);
  const out               = [];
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

function ideTiles(facts              , open          , platform = "other")            {
  const entries = facts.catalogue ? facts.catalogue.entries : [];
  const out            = [];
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

function filterDelivery(view             , delivery        )                  {
  const keep = (a                                 ) => delivery === "both" || (delivery === "browser" ? a.kind === "browser" : a.kind !== "browser");
  return view.options
    .map((o) => ({ ...o, actions: o.actions.filter(keep), addresses: o.addresses.filter(keep) }))
    .filter((o) => o.actions.length > 0);
}

// ---- view.ts
function titleCase(key        )         {
  return String(key || "").split(/[_\-\s]+/).filter(Boolean).map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join(" ");
}

function unitTone(active        )       {
  if (active === "active") return "ok";
  if (active === "failed") return "bad";
  if (active === "activating" || active === "deactivating" || active === "reloading") return "warn";
  return "muted";
}

function offReason(st                       )         {
  if (!st) return "systemd did not answer.";
  if (["active", "activating", "reloading"].includes(st.active)) return "";
  if (st.load === "not-found") return "Not installed on this machine.";
  if (st.load === "masked" || st.file === "masked") return "Switched off on this machine (masked).";
  if (st.active === "failed") return "Stopped with an error" + (st.result && st.result !== "success" ? " (" + st.result + ")" : "") + ".";
  if (st.unmet && st.unmet.length) return "Not used on this machine: " + st.unmet.join(", ") + " is not met.";
  if (st.file === "disabled") return "Not set to start on this machine.";
  return "Stopped.";
}

function unitRow(f       , key        )                 {
  const unit = f.ssot.units[key];
  if (!unit || unit.includes("${")) return null;
  const st = f.probes.units[unit];
  const active = st ? st.active : "unknown";
  return { key, unit, load: st ? st.load : "unknown", active, sub: st ? st.sub : "", file: st ? st.file : "", tone: unitTone(active),
    desc: (st && st.desc) || "", reason: offReason(st) };
}

function lc(s        )         {
  return String(s || "").toLowerCase();
}

function linkContext(f       )              {
  const tn = f.probes.tailnet;
  return {
    ssot: f.ssot,
    selfDns: bareDns(tn && tn.self ? tn.self.dns_name : ""),
    suffix: bareDns(tn ? tn.suffix : ""),
    requestHost: f.request.host,
    requestScheme: f.request.scheme,
    proxyPorts: f.proxy_ports || [],
  };
}

const WINDOWS_BACKENDS = ["windows-interop", "native-windows"];

function hostRows(f       )            {
  const { ssot } = f;
  const tn = f.probes.tailnet;
  const rows = new Map                 ();
  const keyOf = (name        , dns        ) => lc(name) || lc(bareDns(dns).split(".")[0]);
  const find = (name        ) => {
    const k = lc(name);
    for (const r of rows.values()) if (lc(r.name) === k || lc(r.dns.split(".")[0]) === k || lc(r.label) === k) return r;
    return undefined;
  };
  const add = (r         ) => {
    const prev = find(r.name);
    if (prev) {
      prev.online = prev.online || r.online;
      prev.configured = prev.configured || r.configured;
      if (!prev.dns && r.dns) prev.dns = r.dns;
      if (!prev.address && r.address) prev.address = r.address;
      if (r.configured && r.label) prev.label = r.label;
      if (r.kind === "windows") prev.kind = "windows";
      return;
    }
    rows.set(keyOf(r.name, r.dns) || String(rows.size), r);
  };
  const blank = (name        )          => ({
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
  for (const p of tn ? tn.peers : []) {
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
  for (const n of f.probes.sessions.nodes || []) {
    if (n.local) continue;
    const r = blank(n.name);
    r.address = n.address;
    r.online = n.online;
    add(r);
  }
  const out = Array.from(rows.values()).filter((r) => r.self || r.online || ssot.home.hosts_show_offline);
  for (const r of out) {
    if (r.kind === "windows") continue;
    r.portal = portalRoot(ssot, r.dns, r.address, r.self);
    r.terminal = webTerminal(ssot, r.dns, r.portal, r.self);
    r.ssh = sshHref(ssot, r.dns, r.address || (r.self ? f.request.host : ""));
    const probe = (f.probes.portals || {})[r.dns || r.address];
    r.portalUp = !r.self && probe ? probe.ok : null;
  }
  return out.sort((a, b) => Number(b.self) - Number(a.self) || Number(b.online) - Number(a.online) || lc(a.label).localeCompare(lc(b.label)));
}

function pageOf(nav           , portKey        )         {
  const owner = nav.find((n) => (n.services || []).includes(portKey));
  return owner ? owner.id : "apps";
}

function appOff(f       , port        , ok                , unit                )         {
  if (ok !== false) return "";
  if (unit && unit.reason) return unit.reason;
  const box = (f.probes.containers || []).find((c) => c.ports.includes(port) && c.state !== "running");
  if (box) return "Its container " + box.name + " is " + box.state + ".";
  return unit ? "It is running but does not answer yet." : "Nothing answers on port " + port + ".";
}

function appGroups(f       )             {
  const { ssot } = f;
  const hide = ssot.home.hide_apps;
  const seeds = new Map                 ();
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
      seeds.set(t.portKey, { portKey: t.portKey, routeId: "", urlKey, scheme: t.scheme, path: t.path });
    }
  }
  const ctx = linkContext(f);
  const categoryOf = (key        ) => {
    for (const [name, cat] of Object.entries(ssot.port_categories)) if ((cat.members || []).includes(key)) return name;
    return "other";
  };
  const tiles            = [];
  for (const s of seeds.values()) {
    const path = ssot.home.app_paths[s.portKey] || s.path || "/";
    const links = appLinks(ctx, { portKey: s.portKey, routeId: s.routeId, scheme: s.scheme, path });
    if (!links.length) continue;
    const probe = f.probes.apps[s.portKey];
    const unit = unitRow(f, s.portKey) || (s.routeId ? unitRow(f, s.routeId) : null) || (s.urlKey ? unitRow(f, s.urlKey) : null);
    const labels = ssot.home.labels;
    tiles.push({
      id: s.portKey,
      label: labels[s.portKey] || labels[s.routeId] || labels[s.urlKey] || titleCase(s.routeId || s.urlKey || s.portKey),
      category: categoryOf(s.portKey),
      port: ssot.ports[s.portKey],
      primary: links[0],
      alternates: links.slice(1),
      requireAuth: Boolean(s.routeId && ssot.serve.routes[s.routeId] && ssot.serve.routes[s.routeId].require_auth),
      tone: probe ? (probe.ok ? "ok" : "bad") : "muted",
      ms: probe ? probe.ms : null,
      unit,
      page: pageOf(ssot.home.nav, s.portKey),
      off: appOff(f, ssot.ports[s.portKey], probe ? probe.ok : null, unit),
    });
  }
  const order = Object.keys(ssot.port_categories).concat(["other"]);
  const groups             = [];
  for (const name of order) {
    const mine = tiles.filter((t) => t.category === name).sort((a, b) => lc(a.label).localeCompare(lc(b.label)));
    if (!mine.length) continue;
    const cat = ssot.port_categories[name];
    groups.push({ category: name, label: ssot.home.category_labels[name] || titleCase(name), doc: cat ? cat.doc : "", tiles: mine });
  }
  return groups;
}

function laneRows(f       )            {
  const { ssot } = f;
  return ssot.home.lanes.filter((k) => typeof ssot.ports[k] === "number").map((key) => {
    const probe = f.probes.lanes[key];
    const unit = unitRow(f, key);
    let tone       = "muted";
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

function unitRows(f       )            {
  return Object.keys(f.ssot.units).map((k) => unitRow(f, k)).filter((r)               => r !== null);
}

function terminalView(f       , hosts           )                    {
  const snap = f.probes.sessions;
  const byName = (name        ) => hosts.find((h) => lc(h.name) === lc(name) || lc(h.dns.split(".")[0]) === lc(name) || lc(h.label) === lc(name));
  const nodes                 = (snap.nodes || []).map((n) => {
    const h = n.local ? hosts.find((x) => x.self) : byName(n.name);
    return {
      name: n.name,
      online: n.online,
      local: n.local,
      error: n.error || "",
      sessions: n.sessions || [],
      web: h ? h.terminal : "",
      ssh: h ? h.ssh : "",
      portal: h ? h.portal : "",
    };
  });
  const local                  = [];
  for (const key of ["ttyd_bash", "ttyd_powershell"]) {
    const port = f.ssot.ports[key];
    if (typeof port !== "number") continue;
    const unit = unitRow(f, key);
    local.push({ key, label: f.ssot.home.labels[key] || titleCase(key), port, embed: "/portal/terminal/" + port,
      tone: unit ? unit.tone : "muted", off: unit && unit.active !== "unknown" ? unit.reason : "" });
  }
  return { state: snap.state, detail: snap.detail, age_s: snap.age_s, nodes, local };
}

function chatHref(groups            )         {
  const owui = groups.flatMap((g) => g.tiles).find((t) => t.id === "open_webui");
  return owui ? owui.primary.href : "/v1";
}

const CREDENTIAL_SURFACES                         = {
  code_server: "The IDE (code-server)", guacamole: "Guacamole (browser desktops)", portal: "The Portal", owui: "Open WebUI",
  forge: "Forge", shadow: "The Linux login", ttyd: "The web terminal",
};

function noticesFor(f       , lanes           , spec                             )           {
  const out           = [];
  const p = f.probes;
  const failed = p.failed_units || [];
  if (failed.length) {
    out.push({ tone: "bad", page: "services", text: (failed.length === 1 ? "A service has" : failed.length + " services have") +
      " stopped with an error: " + failed.slice(0, 3).join(", ") + (failed.length > 3 ? " and more" : "") + "." });
  }
  for (const v of p.volumes || []) {
    if (v.used_pct == null || v.used_pct < 90) continue;
    out.push({ tone: v.used_pct >= 95 ? "bad" : "warn", page: "storage", text: "Storage " + v.mount + " is " + v.used_pct + "% full." });
  }
  if ((p.host.mem_used_pct || 0) >= 95) out.push({ tone: "warn", page: "overview", text: "Memory is " + p.host.mem_used_pct + "% used." });
  if (!p.tailnet) out.push({ tone: "warn", page: "network", text: "Tailscale does not answer, so other machines are not listed." });
  if (lanes.length && lanes.every((l) => l.tone !== "ok")) out.push({ tone: "warn", page: "models", text: "No AI model answers on this machine." });
  if (spec && spec.staged_image) out.push({ tone: "warn", page: "updates", text: "An update is ready. It starts with the next restart." });
  for (const [surface, w] of Object.entries(f.credentials_pending || {})) {
    const name = CREDENTIAL_SURFACES[surface];
    if (!name) continue;
    const since = w.since ? new Date(w.since * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "";
    out.push({ tone: "warn", page: "desktops", text: name + " still takes the old password" + (since ? " (changed at " + since + ")" : "") + ": " +
      (w.why === "connected" ? "it takes the new one as soon as nobody is connected to it. Close its open tabs to finish." : "it takes the new one at its next restart.") });
  }
  return out.sort((a, b) => Number(b.tone === "bad") - Number(a.tone === "bad"));
}

function stubView(boot      )       {
  const self          = {
    name: boot.host, label: boot.host, dns: "", address: "", os: "", kind: "mios", tags: [], online: true,
    self: true, configured: false, portal: "/", terminal: "", ssh: "", portalUp: null,
  };
  return {
    title: boot.title || "MiOS", user: boot.user, self, hosts: [self], nav: boot.nav || [],
    refresh_s: boot.refresh_s, phone_max_px: boot.phone_max_px, host: {}, lanes: [], groups: [], units: [],
    pins: boot.pins || [], volumes: null, network: null, containers: null, accounts: null, failed: null, notices: [], published: [],
    spec: undefined, ready: false, suffix: "",
    terminals: { state: "loading", detail: "", age_s: null, nodes: [], local: [] },
    desktops: { remote_sessions: true, systems: [], nested: [], hosts: [], portal: "", install: [], served: [] }, chat: "",
  };
}

function buildView(f       , spec                  )       {
  const hosts = hostRows(f);
  const self = hosts.find((h) => h.self) || hosts[0];
  const groups = appGroups(f);
  const home = f.ssot.home;
  const lanes = laneRows(f);
  const published = Object.entries(f.ssot.serve.routes)
    .map(([id, r]) => ({ label: home.labels[id] || (!r.front_door && home.labels[r.upstream]) || titleCase(id), href: serveHref(f.ssot, id, self.dns, "/") }))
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
    notices: noticesFor(f, lanes, spec),
    published,
    spec,
    ready: true,
    suffix: bareDns(f.probes.tailnet ? f.probes.tailnet.suffix : ""),
    terminals: terminalView(f, hosts),
    desktops: {
      remote_sessions: f.ssot.remote_sessions,
      systems: f.probes.sessions.systems || [],
      nested: f.probes.sessions.nested || [],
      hosts,
      portal: serveHref(f.ssot, "portal", self.dns, "/"),
      install: (f.app && f.app.steps) || [],
      served: servedAddresses(f.ssot, self.dns, f.probes.tailnet ? f.probes.tailnet.suffix : "", serveHref(f.ssot, "portal", self.dns, "/")),
    },
    chat: chatHref(groups),
  };
}

// ---- styles.ts
function bounded(n                    , low        , high        , fallback        )         {
  return typeof n === "number" && Number.isFinite(n) && n >= low && n <= high ? Math.round(n) : fallback;
}

function homeCss(phoneMaxPx        , glass        )         {
  const phone = bounded(phoneMaxPx, 320, 2000, 760);
  const rad = bounded(glass && glass.radius, 0, 40, 20), inset = bounded(glass && glass.inset, 0, 24, 6);
  const fill = bounded(glass && glass.fill, 0, 100, 22), line = bounded(glass && glass.outline, 0, 100, 14);
  return `
:root{color-scheme:dark;--mh-side-w:16rem;--mh-top-h:3.5rem;--mh-rad:${rad}px;--mh-inset:${inset}px;--mh-gap:16px;
--c-page:var(--bg);--c-text:var(--fg);--c-tint:var(--panel);--c-link:color-mix(in srgb,var(--accent) 62%,var(--fg));
--c-ok:var(--ok2,var(--ok));--c-bad:color-mix(in srgb,var(--bad) 50%,var(--fg));--c-warn:color-mix(in srgb,var(--warn) 74%,var(--fg));
--c-glow:color-mix(in srgb,var(--accent) 13%,transparent);--c-shade:color-mix(in srgb,var(--bg) 60%,transparent)}
:root[data-theme=light]{color-scheme:light;--c-page:var(--fg);--c-text:var(--bg);--c-tint:var(--c-page);--c-link:var(--panel);
--c-ok:color-mix(in srgb,var(--ok) 82%,var(--bg));--c-bad:color-mix(in srgb,var(--bad) 78%,var(--bg));--c-warn:color-mix(in srgb,var(--warn) 58%,var(--bg));
--c-glow:color-mix(in srgb,var(--info) 14%,transparent);--c-shade:color-mix(in srgb,var(--bg) 16%,transparent)}
@supports (color:oklch(from currentColor l c h)){:root[data-theme=light]{--c-page:oklch(from var(--fg) .94 calc(c*.6) h);--c-tint:oklch(from var(--fg) .995 calc(c*.2) h)}}
:root{--mh-glass:color-mix(in srgb,var(--c-tint) ${fill + 12}%,transparent);--mh-solid:color-mix(in srgb,var(--c-tint) 34%,var(--c-page));
--mh-hover:color-mix(in srgb,var(--c-text) 9%,transparent);--mh-line:color-mix(in srgb,var(--c-text) ${line}%,transparent);
--mh-dim:color-mix(in srgb,var(--c-text) 74%,var(--c-page));--mh-shadow:var(--c-shade);
--mh-sans:-apple-system,"Segoe UI",system-ui,Roboto,sans-serif;--mh-mono:ui-monospace,"Cascadia Code",Consolas,monospace}
*{box-sizing:border-box}
html,body{height:100%}
*{scrollbar-width:thin;scrollbar-color:color-mix(in srgb,var(--c-text) 30%,transparent) transparent}
::placeholder{color:var(--mh-dim);opacity:1}
body{margin:0;background:radial-gradient(60rem 30rem at 12% -8%,var(--c-glow),transparent 65%),radial-gradient(54rem 34rem at 100% 0%,color-mix(in srgb,var(--panel) 30%,transparent),transparent 62%),var(--c-page);
color:var(--c-text);font:15px/1.5 var(--mh-sans);-webkit-text-size-adjust:100%}
:root[data-embed] body{background:none}
h1,h2,h3,p{margin:0}
a{color:var(--c-link);text-decoration:none}
a:hover{text-decoration:underline}
:focus-visible{outline:2px solid var(--c-link);outline-offset:2px}
h1:focus,main:focus{outline:none}
[hidden]{display:none!important}
code,pre{font-family:var(--mh-mono);font-size:12.5px;overflow-wrap:anywhere}
.mh-shell{display:grid;grid-template-columns:var(--mh-side-w) minmax(0,1fr);grid-template-rows:auto minmax(0,1fr);
grid-template-areas:"top top" "side main";height:100vh;height:100dvh}
.mh-shell[data-nav-hidden="true"],.mh-shell[data-embed="true"]{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-shell[data-nav-hidden="true"] .mh-side,.mh-shell[data-embed="true"] :is(.mh-top,.mh-side,.mh-scrim,.mh-page-head){display:none}
.mh-shell[data-embed="true"]{grid-template-rows:0 minmax(0,1fr)}
.mh-skip{position:fixed;left:12px;top:-60px;z-index:99;padding:10px 14px;background:var(--c-page);border-radius:8px}
.mh-skip:focus{top:8px}
.mh-top{grid-area:top;display:flex;align-items:center;gap:8px;min-height:var(--mh-top-h);padding:env(safe-area-inset-top) 12px 0 8px;
border-bottom:1px solid var(--mh-line);background:var(--mh-glass);min-width:0;position:relative;z-index:60}
.mh-brand{font-weight:700;font-size:18px;color:var(--c-text);white-space:nowrap;padding-right:8px}
.mh-brand b{color:var(--accent)}
.mh-spacer{flex:1}
.mh-burger{display:inline-flex;align-items:center;justify-content:center;min-width:44px;min-height:44px;background:transparent;border:0;border-radius:999px;color:var(--c-text);font-size:20px;cursor:pointer}
.mh-burger:hover,.mh-menu>summary:hover,.mh-menu[open]>summary{background:var(--mh-hover)}
.mh-menu{position:relative;min-width:0}
.mh-menu>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:8px;min-height:44px;padding:0 12px;border-radius:999px}
.mh-menu>summary::-webkit-details-marker,.mh-hostcard>summary::-webkit-details-marker{display:none}
.mh-drop{position:absolute;right:0;top:calc(100% + 6px);min-width:15rem;max-height:75dvh;overflow:auto;z-index:70;background:var(--mh-solid);
border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:calc(var(--mh-inset) + 2px);box-shadow:0 14px 36px var(--mh-shadow)}
.mh-hostswitch .mh-drop{left:0;right:auto;width:21rem;max-width:calc(100vw - 24px)}
.mh-drop h2{font-size:12.5px;font-weight:600;color:var(--mh-dim);padding:6px 10px}
.mh-drop>a,.mh-drop>button{display:flex;width:100%;align-items:center;min-height:42px;padding:0 12px;border-radius:calc(var(--mh-rad) - var(--mh-inset));color:var(--c-text);background:transparent;border:0;font:inherit;cursor:pointer}
.mh-drop>a:hover,.mh-drop>button:hover{background:var(--mh-hover);text-decoration:none}
.mh-drop .mh-seg{margin:2px 4px 8px}
.mh-hostname{display:flex;flex-direction:column;min-width:0;line-height:1.2}
.mh-hostname :is(b,small){white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-hostname small,.mh-hostlist small,.mh-caret,.mh-nav-link small{color:var(--mh-dim);font-size:12px}
.mh-hostlist,.mh-nav ul,.mh-sessions,.mh-notices,.mh-recent,.mh-results{list-style:none;margin:0;padding:0}
.mh-host-item{display:flex;align-items:center;gap:10px;min-height:44px;padding:0 12px;border-radius:calc(var(--mh-rad) - var(--mh-inset));color:var(--c-text)}
.mh-host-item:hover{background:var(--mh-hover);text-decoration:none}
.mh-host-item[aria-current]{background:var(--mh-hover);font-weight:600}
.mh-host-item small{margin-left:auto;font-weight:400}
.mh-side{grid-area:side;display:flex;flex-direction:column;min-height:0;overflow-y:auto;border-right:1px solid var(--mh-line);background:var(--mh-glass);padding-bottom:env(safe-area-inset-bottom)}
.mh-filter{padding:14px 12px 6px;position:sticky;top:0}
.mh-filter input,.mh-form input,.mh-form select{width:100%;min-height:40px;background:var(--c-page);color:var(--c-text);border:1px solid var(--mh-line);border-radius:999px;padding:0 16px;font:inherit;font-size:14px}
.mh-nav{padding:4px 8px 16px}
.mh-nav-group{margin-top:10px}
.mh-nav-group h2{font-size:12.5px;font-weight:600;color:var(--mh-dim);padding:6px 12px 4px}
.mh-nav-link{display:flex;align-items:center;gap:10px;min-height:36px;padding:0 12px;color:var(--c-text);border-radius:999px}
.mh-nav-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-nav-link.active{background:color-mix(in srgb,var(--accent) 26%,transparent);font-weight:600}
.mh-nav-link small{margin-left:auto}
.mh-scrim{display:none}
.mh-main{grid-area:main;min-width:0;min-height:0;overflow:auto;-webkit-overflow-scrolling:touch;padding:24px 28px 36px}
.mh-page[data-all] [data-self]{display:none}
.mh-page-head{display:flex;align-items:center;gap:6px 14px;flex-wrap:wrap;margin:0 0 18px}
.mh-page-head h1{font-size:26px;font-weight:600;line-height:1.2}
.mh-head{display:contents}
.mh-note{color:var(--mh-dim);font-size:14px}
.mh-section{margin:0 0 26px}
.mh-section>h2{font-size:17px;font-weight:600;margin:0 0 10px}
.mh-doc{margin:-6px 0 12px;color:var(--mh-dim);font-size:13.5px;max-width:75ch}
.mh-grid{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(min(100%,300px),1fr));align-items:start}
.mh-grid.wide{grid-template-columns:repeat(auto-fit,minmax(min(100%,400px),1fr));align-items:stretch}
.mh-grid+.mh-section,.mh-actions+.mh-grid{margin-top:26px}
.mh-actions+:is(.mh-grid,.mh-hostcard){margin-top:14px;align-items:start}
.mh-card{background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:16px 18px;min-width:0}
.mh-card.full{grid-column:1/-1}
.mh-card>h2{font-size:17px;font-weight:600;margin:0 0 12px}
.mh-card.down{border-color:color-mix(in srgb,var(--c-bad) 45%,var(--mh-line))}
.mh-card.off :is(h3,.mh-kv,.mh-meta){opacity:.75}
.mh-card.mh-hit{outline:2px solid var(--accent);outline-offset:2px}
.mh-card h3,.mh-status-row{margin:0 0 6px;font-size:15.5px;font-weight:600;display:flex;align-items:center;gap:8px;min-width:0}
.mh-t{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-pin{margin-left:auto;min-height:30px;padding:0 10px;border:0;border-radius:999px;background:transparent;color:var(--mh-dim);font:inherit;font-size:12.5px;font-weight:400;cursor:pointer}
.mh-pin:hover,.mh-pin[aria-pressed=true]{background:var(--mh-hover);color:var(--c-text)}
.mh-off{font-size:14px;margin:4px 0;color:var(--mh-dim)}
.mh-off b,.mh-warning{color:var(--c-bad)}
.mh-warning{font-size:13px;margin-top:6px}
.mh-kv{display:flex;gap:10px;font-size:14px;margin:5px 0;min-width:0}
.mh-kv b{font-weight:400;color:var(--mh-dim);min-width:7rem;flex:none}
.mh-kv code{font-family:inherit;font-size:inherit}
.mh-kv .mh-copy{flex:none;min-height:28px;padding:0 12px;font-size:12.5px;margin-left:auto;align-self:start}
.mh-option .mh-kv code{min-width:0;overflow-wrap:anywhere}
.mh-meta{display:flex;flex-wrap:wrap;align-items:center;gap:6px 12px;font-size:12.5px;color:var(--mh-dim);margin-top:6px}
.mh-badge{display:inline-block;max-width:100%;overflow:hidden;text-overflow:ellipsis;vertical-align:middle;font-size:12px;font-weight:400;padding:1px 9px;border-radius:999px;border:1px solid var(--mh-line);color:var(--mh-dim);white-space:nowrap}
.mh-badge.ok{color:var(--c-ok)}
.mh-badge.bad{color:var(--c-bad)}
.mh-badge.warn{color:var(--c-warn)}
.mh-dot{display:inline-block;width:9px;height:9px;border-radius:50%;flex:0 0 auto;background:var(--mut)}
.mh-dot.ok{background:var(--c-ok)}
.mh-dot.bad{background:var(--c-bad)}
.mh-dot.warn{background:var(--c-warn)}
.mh-dot.muted{background:transparent;border:2px solid var(--mh-dim)}
.mh-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:12px}
.mh-btn{display:inline-flex;align-items:center;justify-content:center;min-height:38px;padding:0 16px;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:14px;cursor:pointer;white-space:nowrap}
.mh-btn:hover{border-color:var(--c-link);text-decoration:none}
.mh-btn.primary{background:color-mix(in srgb,var(--accent) 84%,var(--fg));border-color:transparent;color:var(--bg);font-weight:600}
.mh-btn.primary:hover{background:color-mix(in srgb,var(--accent) 70%,var(--fg))}
.mh-btn.danger{border-color:var(--c-bad)}
.mh-links{display:flex;flex-wrap:wrap;gap:4px 14px;font-size:12.5px;margin-top:10px}
.mh-state{border:1px dashed var(--mh-line);border-radius:var(--mh-rad);padding:18px 20px;font-size:14px;color:var(--mh-dim)}
.mh-state h3{font-size:15.5px;font-weight:600;color:var(--c-text)}
.mh-state p{margin-top:4px}
.mh-state:is(.off,.error){border-style:solid;border-color:color-mix(in srgb,var(--c-bad) 45%,var(--mh-line))}
.mh-card .mh-state,.mh-foot .mh-state{padding:0;border:0}
.mh-frame>.mh-state{border:0}
.mh-wrap{position:relative;overflow-x:auto;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
.mh-table{width:100%;border-collapse:collapse;font-size:14px}
.mh-table th{text-align:left;font-weight:600;color:var(--mh-dim);font-size:13px;padding:10px 16px}
.mh-table td{padding:10px 16px;border-top:1px solid var(--mh-line);vertical-align:middle;font-variant-numeric:tabular-nums}
.mh-notices li,.mh-sessions li{display:flex;align-items:center;gap:10px;padding:8px 0;border-top:1px solid var(--mh-line);font-size:14px;min-width:0}
.mh-notices li:first-child{border-top:0}
.mh-notices li span:not(.mh-dot){flex:1}
.mh-ok{display:flex;align-items:center;gap:10px}
.mh-meter{display:grid;grid-template-columns:1fr auto;gap:4px 10px;font-size:14px;margin:0 0 10px}
.mh-meter b{font-weight:400;color:var(--mh-dim)}
.mh-meter b:empty{display:none}
.mh-meter progress{grid-column:1/-1;width:100%;min-width:7rem;height:8px;appearance:none;border:0;border-radius:4px;overflow:hidden;background:var(--mh-hover)}
.mh-meter progress::-webkit-progress-bar{background:var(--mh-hover)}
.mh-meter progress::-webkit-progress-value{background:var(--c-ok);border-radius:4px}
.mh-meter progress::-moz-progress-bar{background:var(--c-ok);border-radius:4px}
.mh-meter.warn progress::-webkit-progress-value{background:var(--c-warn)}
.mh-meter.warn progress::-moz-progress-bar{background:var(--c-warn)}
.mh-meter.bad progress::-webkit-progress-value{background:var(--c-bad)}
.mh-meter.bad progress::-moz-progress-bar{background:var(--c-bad)}
.mh-charts{display:grid;gap:18px 28px;grid-template-columns:repeat(auto-fit,minmax(min(100%,220px),1fr))}
.mh-chart-head{display:flex;justify-content:space-between;gap:10px;font-size:14px;margin-bottom:4px;font-variant-numeric:tabular-nums}
.mh-chart-head b{font-weight:400;color:var(--mh-dim)}
.mh-chart svg{display:block;width:100%;height:76px;border-bottom:1px solid var(--mh-line)}
.mh-line{fill:none;stroke:var(--c-link);stroke-width:2;vector-effect:non-scaling-stroke;stroke-linejoin:round}
.mh-area{fill:var(--c-link);opacity:.14}
.mh-banner{border:1px solid var(--mh-line);background:var(--mh-glass);border-radius:var(--mh-rad);padding:12px 16px;margin:0 0 16px;font-size:14px}
.mh-option{border-top:1px solid var(--mh-line);padding:10px 0}
.mh-option-head{display:flex;align-items:center;gap:8px}
.mh-option-group{font-size:13px;font-weight:600;color:var(--mh-dim);margin:12px 0 4px}
.mh-addrs{list-style:none;margin:10px 0 0;padding:0;display:grid;gap:6px;font-size:13px}
.mh-addrs li{display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px;min-width:0}
.mh-addrs b{font-weight:400;color:var(--mh-dim);min-width:7rem;flex:none}
.mh-addrs code{overflow-wrap:anywhere;min-width:0;flex:1 1 12rem;user-select:all;-webkit-user-select:all}
.mh-addrs .mh-copy{min-height:30px;padding:0 12px;font-size:13px}
.mh-qrbox{flex-basis:100%}.mh-qrbox summary{cursor:pointer;color:var(--mh-dim)}
.mh-qr{display:block;width:min(240px,70vw);height:auto;margin:6px 0;border-radius:6px}
.mh-steps{display:grid;grid-template-columns:minmax(6rem,max-content) 1fr;gap:6px 12px;margin:12px 0 0;font-size:13px}
.mh-steps dt{color:var(--mh-dim)}.mh-steps dd{margin:0;min-width:0}
.mh-seg{display:inline-flex;border:1px solid var(--mh-line);border-radius:999px;padding:3px;background:var(--mh-glass)}
.mh-seg :is(button,span){display:flex;align-items:center;min-height:34px;padding:0 16px;border:0;border-radius:999px;background:transparent;color:var(--c-text);font:inherit;font-size:14px;cursor:pointer}
.mh-seg :is([aria-pressed=true],input:checked+span){background:var(--c-text);color:var(--c-page)}
.mh-seg input{position:absolute;opacity:0;pointer-events:none}
.mh-seg input:focus-visible+span{outline:2px solid var(--c-link);outline-offset:2px}
.mh-hostcard>summary{cursor:pointer;list-style:none}
.mh-hostcard>summary h3::after{content:"\\25BE";margin-left:auto;color:var(--mh-dim)}
.mh-hostcard[open]>summary h3::after{content:"\\25B4"}
.mh-frame{border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden;background:var(--mh-glass)}
.mh-frame iframe{display:block;width:100%;height:min(52dvh,520px);border:0}
.mh-frame.tall iframe{height:calc(100dvh - var(--mh-top-h) - 130px);min-height:420px}
.mh-page[data-framed] [data-peer-frame]{border:0;border-radius:0;background:none;margin:0 -28px -36px}
.mh-page[data-framed] iframe{height:calc(100dvh - var(--mh-top-h) - 78px)}
.mh-dock{display:grid;gap:var(--mh-gap)}
.mh-dock-bar{display:flex;align-items:center;gap:10px;padding:8px 14px;font-size:13.5px;border-bottom:1px solid var(--mh-line)}
.mh-card pre{white-space:pre-wrap;max-height:55dvh;overflow:auto;background:var(--c-page);padding:12px 14px;border-radius:calc(var(--mh-rad) - var(--mh-inset));margin:12px 0 0}
.mh-form{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin:0 0 16px}
.mh-form :is(input,select){flex:1;min-width:12rem;max-width:34rem}
.mh-empty{color:var(--mh-dim);font-size:14px}
.mh-home{max-width:46rem;margin:0 auto;padding-top:9vh;display:grid;grid-template-columns:minmax(0,1fr);gap:18px}
.mh-home h1{font-size:30px;font-weight:600;line-height:1.2;text-align:center;text-wrap:balance}
.mh-ask{display:grid;grid-template-columns:minmax(0,1fr);gap:14px;justify-items:center}
.mh-ask-row{display:flex;gap:8px;width:100%;padding:8px;border:1px solid var(--mh-line);border-radius:999px;background:var(--mh-solid);box-shadow:0 12px 34px var(--mh-shadow)}
.mh-ask-row:focus-within{border-color:var(--c-link)}
.mh-ask-row input{flex:1;min-width:0;min-height:48px;padding:0 18px;border:0;background:transparent;color:var(--c-text);font:inherit;font-size:18px;outline:none}
.mh-ask-row .mh-btn{min-height:48px;padding:0 24px;font-size:16px}
.mh-chips{display:flex;flex-wrap:wrap;gap:8px}
.mh-chip{display:inline-flex;align-items:center;min-height:40px;padding:0 16px;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-glass);color:var(--c-text);font-size:14px}
.mh-chip.off{color:var(--mh-dim)}
.mh-recent button{display:flex;align-items:center;gap:12px;width:100%;min-height:44px;padding:0 12px;border:0;border-radius:12px;background:transparent;color:var(--c-text);font:inherit;text-align:left;cursor:pointer}
.mh-recent button:hover{background:var(--mh-hover)}
.mh-recent small{color:var(--mh-dim);min-width:3.4rem}
.mh-recent span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-results li{padding:12px 0;border-top:1px solid var(--mh-line)}
.mh-results a{font-size:16.5px}
.mh-results small{display:block;color:var(--mh-dim)}
.mh-results p{font-size:14px;margin-top:2px}
.mh-toast{position:fixed;left:50%;bottom:calc(18px + env(safe-area-inset-bottom));transform:translateX(-50%);z-index:90;opacity:0;pointer-events:none;
background:var(--mh-solid);border:1px solid var(--mh-line);border-radius:999px;padding:9px 18px;font-size:14px}
.mh-toast.open{opacity:1}
.mh-main:has([data-framed]:not([hidden])) .mh-foot{display:none}
.mh-foot{color:var(--mh-dim);font-size:12.5px;margin-top:24px}
.mh-file{flex:1;padding-left:10px}
.mh-settings{container-type:inline-size}
.mh-set-grid{display:grid;grid-template-columns:minmax(0,1fr);gap:0 28px;align-items:start}
.mh-set-top input,.mh-control :is(input:not([type=checkbox],[type=color]),select,textarea),.mh-others textarea,.mh-part input:not([type=checkbox]){width:100%;min-height:40px;background:var(--c-page);color:var(--c-text);border:1px solid var(--mh-line);border-radius:calc(var(--mh-rad) - var(--mh-inset));padding:8px 14px;font:inherit;font-size:14px}
.mh-set-top input{border-radius:999px;padding:0 16px}
.mh-set-body:focus{outline:none}
.mh-control textarea{resize:vertical;line-height:1.45}
.mh-control .mh-code{font-family:var(--mh-mono);font-size:12.5px}
.mh-set-nav{margin:12px 0 16px;min-width:0}
.mh-set-nav>ul{display:none;list-style:none;margin:0;padding:0}
.mh-set-nav .mh-drop{left:0;right:0}
.mh-set-nav .mh-drop ul{list-style:none;margin:0;padding:0}
.mh-set-nav summary{justify-content:space-between;border:1px solid var(--mh-line);font-weight:600;background:var(--mh-glass)}
.mh-set-body{container-type:inline-size;min-width:0;display:grid;grid-template-columns:minmax(0,1fr);gap:var(--mh-gap)}
.mh-set-title{font-size:21px;font-weight:600}
.mh-set-title:focus{outline:none}
.mh-set-title+.mh-doc{margin:-10px 0 0}
.mh-set-h{font-size:17px;font-weight:600;margin:10px 0 -4px}
.mh-setcard{padding-bottom:6px}
.mh-setcard>h2{display:flex;align-items:center;gap:12px}
.mh-setcard>h2 .mh-link{margin-left:auto;font-weight:400}
.mh-crumbs{display:flex;flex-wrap:wrap;gap:4px 0;font-size:14px}
.mh-crumbs a{padding:4px 0}
.mh-crumbs a:not(:last-child)::after{content:"\\203A";color:var(--mh-dim);padding:0 8px}
.mh-field{display:grid;grid-template-columns:minmax(0,1fr);gap:8px 24px;padding:14px 0;border-top:1px solid var(--mh-line)}
.mh-setcard>.mh-field:first-child,.mh-setcard>h2+.mh-field,.mh-setcard>.mh-doc+.mh-field{border-top:0;padding-top:4px}
.mh-about label{font-weight:600;font-size:14.5px;overflow-wrap:anywhere}
.mh-about small{display:block;color:var(--mh-dim);font-size:12.5px}
.mh-about p{color:var(--mh-dim);font-size:13.5px;max-width:68ch;overflow-wrap:anywhere}
.mh-more{font-size:13px;color:var(--mh-dim);max-width:68ch;overflow-wrap:anywhere}
.mh-more>summary{cursor:pointer;width:max-content;min-height:24px}
.mh-control{min-width:0}
.mh-set-state{display:flex;flex-wrap:wrap;align-items:center;gap:4px 12px;font-size:13px}
.mh-set-state>*{margin-top:6px}
.mh-link{border:0;background:none;color:var(--c-link);font:inherit;font-size:13px;min-height:28px;padding:0;cursor:pointer}
.mh-link:hover{text-decoration:underline}
.mh-switch{appearance:none;flex:none;width:46px;height:26px;margin:4px 0;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-hover);cursor:pointer;position:relative;vertical-align:middle}
.mh-switch::before{content:"";position:absolute;top:3px;left:3px;width:18px;height:18px;border-radius:50%;background:var(--mh-dim)}
.mh-switch:checked{background:var(--c-link)}
.mh-switch:checked::before{left:23px;background:var(--c-page)}
.mh-color{display:flex;align-items:center;gap:12px}
.mh-color input{width:56px;height:36px;padding:3px;border:1px solid var(--mh-line);border-radius:10px;background:transparent;cursor:pointer}
.mh-palettes{display:flex;flex-wrap:wrap;gap:8px;margin:0 0 12px}
.mh-palettes button{display:flex;align-items:center;gap:10px;min-height:44px;padding:0 14px;border:1px solid var(--mh-line);border-radius:999px;background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:14px;cursor:pointer}
.mh-palettes button[aria-pressed=true]{border-color:var(--c-link);font-weight:600}
.mh-swatches{display:flex}
.mh-swatches i{width:14px;height:14px;border-radius:50%;margin-right:-4px;border:1px solid var(--mh-line)}
.mh-apps fieldset{border:0;margin:0 0 10px;padding:0;display:grid;gap:0 18px;grid-template-columns:repeat(auto-fill,minmax(min(100%,17rem),1fr))}
.mh-apps legend{font-size:13px;font-weight:600;color:var(--mh-dim);padding:6px 0}
.mh-tick{display:flex;gap:10px;align-items:flex-start;padding:7px 0;font-size:14px;cursor:pointer}
.mh-tick input{flex:none;width:18px;height:18px;margin-top:2px;accent-color:var(--c-link)}
.mh-tick small{display:block;color:var(--mh-dim)}
.mh-others,.mh-part{display:grid;gap:6px;font-size:14px}
.mh-row{border:1px solid var(--mh-line);border-radius:calc(var(--mh-rad) - var(--mh-inset));padding:0 14px;margin-bottom:8px}
.mh-row>summary{min-height:42px;display:flex;align-items:center;cursor:pointer;font-size:14px;font-weight:600}
.mh-row[open]{padding-bottom:14px}
.mh-part{margin-bottom:10px}
@media (pointer:coarse){.mh-set-top input,.mh-control :is(input:not([type=checkbox],[type=color]),select,textarea),.mh-others textarea,.mh-part input:not([type=checkbox]){font-size:16px;min-height:44px}
.mh-more>summary,.mh-crumbs a{padding:8px 0}
.mh-link{min-height:40px}
.mh-tick{padding:10px 0}}
.mh-set-links{list-style:none;margin:0;padding:0;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden}
.mh-set-links li+li{border-top:1px solid var(--mh-line)}
.mh-set-link{display:flex;align-items:center;gap:14px;min-height:54px;padding:8px 18px;color:var(--c-text)}
.mh-set-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-set-link>span:first-child{flex:1;min-width:0}
.mh-set-link b{font-weight:600;font-size:14.5px}
.mh-set-link small{display:block;color:var(--mh-dim);font-size:13px;overflow-wrap:anywhere}
.mh-set-link .mh-count{white-space:nowrap}
.mh-profile{display:flex;flex-wrap:wrap;align-items:center;gap:16px 20px}
.mh-profile>div:nth-child(2){flex:1 1 14rem;min-width:0}
.mh-profile h2{font-size:21px;font-weight:600;overflow-wrap:anywhere}
.mh-profile p{color:var(--mh-dim);font-size:14px}
.mh-avatar{display:grid;place-items:center;width:56px;height:56px;border-radius:calc(var(--mh-rad) - var(--mh-inset));background:color-mix(in srgb,var(--accent) 84%,var(--fg));color:var(--bg);font-size:26px;font-weight:700}
.mh-essentials{display:flex;flex-wrap:wrap;align-items:center;gap:12px 20px;font-size:14px}
:is(.mh-essentials,.mh-guide) progress{display:block;width:100%;min-width:11rem;height:8px;margin-top:6px;appearance:none;border:0;border-radius:4px;overflow:hidden;background:var(--mh-hover)}
:is(.mh-essentials,.mh-guide) progress::-webkit-progress-bar{background:var(--mh-hover)}
:is(.mh-essentials,.mh-guide) progress::-webkit-progress-value{background:var(--c-ok)}
:is(.mh-essentials,.mh-guide) progress::-moz-progress-bar{background:var(--c-ok)}
.mh-set-foot{position:sticky;bottom:-36px;z-index:20;margin-top:16px;min-width:0}
.mh-savebar,.mh-problems{display:flex;flex-wrap:wrap;align-items:center;gap:8px 10px;padding:10px 12px 10px 18px;background:var(--mh-solid);border:1px solid var(--mh-line);border-radius:var(--mh-rad);box-shadow:0 8px 30px var(--mh-shadow);font-size:14px}
.mh-savebar{flex-wrap:nowrap;padding-bottom:calc(10px + env(safe-area-inset-bottom))}
.mh-savebar a{flex:1;min-width:0}
.mh-problems{display:block;margin-bottom:8px;border-color:var(--c-bad);max-height:40vh;overflow:auto}
.mh-problems ul{margin:4px 0 0;padding-left:20px}
@container (min-width:560px){.mh-field:not(.wide){grid-template-columns:minmax(0,1fr) minmax(0,21rem);align-items:start}}
@container (min-width:840px){.mh-set-grid{grid-template-columns:14rem minmax(0,62rem)}
.mh-set-top{grid-column:2;margin-bottom:16px}
.mh-set-nav{grid-row:1/span 3;grid-column:1;margin:0;position:sticky;top:0}
.mh-set-nav>ul{display:block}
.mh-set-nav>details{display:none}
.mh-set-body,.mh-set-foot{grid-column:2}}
@supports (backdrop-filter:blur(1px)){.mh-top,.mh-side{backdrop-filter:blur(18px)}}
@media (prefers-reduced-motion:no-preference){.mh-toast{transition:opacity .2s}.mh-side{transition:transform .2s ease}}
@media (max-width:${phone}px){
.mh-shell{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-top{padding-left:4px;padding-right:6px;gap:2px}
.mh-burger{display:inline-flex}
.mh-brand{display:none}
.mh-hostswitch{flex:1}
.mh-top>.mh-spacer{display:none}
.mh-user>summary{max-width:8rem}
.mh-side{position:fixed;top:0;bottom:0;left:0;z-index:80;width:min(86vw,20rem);padding-top:env(safe-area-inset-top);
transform:translateX(-100%);visibility:hidden;background:var(--mh-solid);box-shadow:0 0 40px var(--mh-shadow)}
.mh-shell[data-nav-open="true"] .mh-side{transform:none;visibility:visible}
.mh-shell[data-nav-open="true"] .mh-scrim{display:block;position:fixed;inset:0;z-index:75;background:color-mix(in srgb,var(--bg) 62%,transparent)}
.mh-main{padding:16px 14px calc(24px + env(safe-area-inset-bottom))}
.mh-grid{grid-template-columns:minmax(0,1fr)}
.mh-nav-link,.mh-btn,.mh-drop>a,.mh-drop>button,.mh-pin,.mh-seg :is(button,span){min-height:44px}
.mh-page-head h1{font-size:23px}
.mh-set-foot{bottom:calc(-24px - env(safe-area-inset-bottom))}
.mh-home{padding-top:2vh;gap:14px}
.mh-home h1{font-size:23px}
.mh-ask-row .mh-btn{padding:0 18px}
.mh-table thead{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
.mh-table :is(tr,td){display:block}
.mh-table tr{padding:10px 14px;border-top:1px solid var(--mh-line)}
.mh-table td{padding:3px 0;border:0}
.mh-table td:empty{display:none}
.mh-table td+td:not(:empty){display:flex;flex-wrap:wrap;align-items:center;gap:0 10px}
.mh-table td+td::before{content:attr(data-label);color:var(--mh-dim);min-width:6rem}
.mh-page[data-framed] [data-peer-frame]{margin:0 -14px -24px}
}
`;
}

// ---- render.ts
function esc(value         )         {
  return String(value == null ? "" : value).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] || c);
}

function dot(tone      )         {
  return '<span class="mh-dot ' + esc(tone) + '" aria-hidden="true"></span>';
}

function badge(text        , tone            = "")         {
  return '<span class="mh-badge ' + esc(tone) + '">' + esc(text) + "</span>";
}

function fmtUptime(s                    )         {
  if (!s || s < 0) return "-";
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return (d ? d + "d " : "") + (h ? h + "h " : "") + m + "m";
}

function fmtBytes(n        )         {
  const units = ["B", "kB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
  return (n < 10 && i ? n.toFixed(1) : Math.round(n)) + " " + units[i];
}

function anchor(href        , label        , cls = "", extra = "")         {
  if (!href) return "";
  const external = !/^(\/(?!\/)|#)/.test(href);
  return '<a class="' + esc(cls) + '" href="' + esc(href) + '"' + (external ? ' target="_blank" rel="noopener"' : "") + extra + ">" + esc(label) + "</a>";
}

function renderState(kind                                       , title        , text = "", actions = "")         {
  return '<div class="mh-state ' + kind + '" data-state="' + kind + '"' + (kind === "error" ? ' role="alert"' : "") + '><h3>' + esc(title) + "</h3>" +
    (text ? "<p>" + esc(text) + "</p>" : "") + (actions ? '<div class="mh-actions">' + actions + "</div>" : "") + "</div>";
}

const VIA_LABEL                         = {
  serve: "tailnet HTTPS", public: "public host", "host-port": "host:port", localhost: "localhost",
  proxy: "via Portal", service: "mesh service",
};

function kv(k        , v         )         {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null || v === "" ? "-" : v) + "</code></div>";
}

function table   (view      , rows            , what        , empty        , heads          , row                    )         {
  if (!rows) {
    return view.ready ? renderState("error", "The list of " + what + " could not be read.", "This machine did not answer in time. The page tries again by itself.")
      : renderState("loading", "Loading " + what + "...");
  }
  if (!rows.length) return renderState("empty", empty);
  return '<div class="mh-wrap"><table class="mh-table"><thead><tr>' + heads.map((h) => '<th scope="col">' + esc(h) + "</th>").join("") + "</tr></thead><tbody>" +
    rows.map((r) => "<tr>" + row(r).map((c, i) => '<td data-label="' + esc(heads[i]) + '">' + c + "</td>").join("") + "</tr>").join("") + "</tbody></table></div>";
}

const MACHINE_PAGES = ["overview", "services", "storage", "network", "logs", "accounts", "updates"];

function findHost(view      , name        )                      {
  const k = name.toLowerCase();
  return view.hosts.find((h) => [h.name, h.label, h.dns.split(".")[0]].some((x) => x.toLowerCase() === k));
}

function tilesOf(view      , page = "")            {
  return view.groups.flatMap((g) => g.tiles).filter((t) => !page || t.page === page);
}

function renderHostList(view      , place       )         {
  const row = (host        , on         , tone      , label        , sub        ) =>
    '<li><a class="mh-host-item" href="' + esc(routeHref(host, place.page)) + '"' + (on ? ' aria-current="true"' : "") + ">" + dot(tone) +
    "<span>" + esc(label) + "</span><small>" + esc(sub) + "</small></a></li>";
  const up = view.hosts.filter((h) => h.online).length;
  const chosen = place.host ? findHost(view, place.host) : undefined;
  return row("", !place.host, up ? "ok" : "muted", "All machines", up + " of " + view.hosts.length + " on") +
    view.hosts.map((h) => row(h.name, h === chosen, h.online ? (h.portalUp === false ? "warn" : "ok") : "muted", h.label,
      h.self ? "this machine" : !h.online ? "off" : h.kind === "windows" ? "Windows" : h.portalUp === false ? "Portal off" : "on")).join("");
}

function drawer(phone         , open         )                                                               {
  return { navOpen: phone && open, navHidden: !phone && !open, pageInert: phone && open };
}

function navLink(href        , label        , on = false, extra = "", cls = "")         {
  return '<li><a class="mh-nav-link' + cls + (on ? " active" : "") + '" href="' + esc(href) + '"' + extra + (on ? ' aria-current="page"' : "") + ">" + label + "</a></li>";
}

function navGroup(title        , items        )         {
  return items ? '<section class="mh-nav-group">' + (title ? "<h2>" + esc(title) + "</h2>" : "") + "<ul>" + items + "</ul></section>" : "";
}

function pinLink(t         )         {
  return t.off ? routeHref("", t.page, t.id) : t.primary.href;
}

function renderNav(view      , place       )         {
  const pins = view.pins.map((id) => tilesOf(view).find((t) => t.id === id)).filter((t)               => Boolean(t));
  const groups           = [];
  for (const n of view.nav) if (!groups.includes(n.group || "")) groups.push(n.group || "");
  const section = (g        ) => navGroup(g, view.nav.filter((n) => (n.group || "") === g).map((n) =>
    navLink(routeHref(place.host, n.id), esc(n.label), n.id === place.page, ' data-nav="' + esc(n.id) + '"')).join(""));
  const pinned = navGroup("Pinned", pins.map((t) => navLink(pinLink(t), dot(t.off ? "bad" : t.tone) + esc(t.label), false,
    t.off ? "" : ' target="_blank" rel="noopener"', " mh-pinned")).join(""));
  return groups.map((g, i) => section(g) + (i ? "" : pinned)).join("");
}

function renderNavSearch(view      , place       , query        )         {
  const q = query.trim().toLowerCase();
  const has = (...words          ) => words.join(" ").toLowerCase().includes(q);
  const label = (id        ) => (view.nav.find((n) => n.id === id) || { label: "" }).label;
  const out = navGroup("Pages", view.nav.filter((n) => has(n.label, n.id)).map((n) => navLink(routeHref(place.host, n.id), esc(n.label), n.id === place.page)).join("")) +
    navGroup("Services", tilesOf(view).filter((t) => has(t.label, t.id)).map((t) =>
      navLink(routeHref("", t.page, t.id), dot(t.off ? "bad" : t.tone) + esc(t.label) + "<small>" + esc(label(t.page)) + "</small>")).join("")) +
    navGroup("Machines", view.hosts.filter((h) => has(h.label, h.name, h.dns)).map((h) => navLink(routeHref(h.name, "overview"), dot(h.online ? "ok" : "muted") + esc(h.label))).join(""));
  return out || '<p class="mh-empty" data-state="empty">Nothing is called &ldquo;' + esc(query.trim()) + "&rdquo;.</p>";
}

function pinButton(view      , t                     )         {
  const on = Boolean(t && view.pins.includes(t.id));
  return t ? '<button class="mh-pin" type="button" data-act="pin" data-id="' + esc(t.id) + '" aria-pressed="' + on + '" aria-label="Pin ' + esc(t.label) + '">' + (on ? "Pinned" : "Pin") + "</button>" : "";
}

function renderHead(view      , place       )         {
  const n                      = view.nav.find((x) => x.id === place.page);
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

function onSelf(view      , place       )          {
  const h = place.host ? findHost(view, place.host) : undefined;
  return h ? h.self : !place.host && view.ready && view.hosts.length === 1;
}

function hostTitle(view      , place       )                                            {
  const up = view.hosts.filter((x) => x.online).length;
  if (!place.host) return { name: "All machines", sub: view.ready ? up + " of " + view.hosts.length + " on" : "loading", tone: up ? "ok" : "muted" };
  const h = findHost(view, place.host);
  return { name: h ? h.label : place.host, sub: h ? (h.online ? h.dns || h.address || "this machine" : "off") : "unknown", tone: h && h.online ? "ok" : "muted" };
}

function renderHostTitle(view      , place       )         {
  const t = hostTitle(view, place);
  return dot(t.tone) + '<span class="mh-hostname"><b>' + esc(t.name) + "</b><small>" + esc(t.sub) + '</small></span><span class="mh-caret" aria-hidden="true">&#9662;</span>';
}

function renderShell(view      , place       )         {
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

function renderBlockedFrame(src        , pageProtocol        )         {
  if (pageProtocol !== "https:" || !src.startsWith("http:")) return "";
  return renderState("empty", "This page opens in its own tab.", "It has no secure address on this machine, so the Portal cannot show it here.",
    '<a class="mh-btn primary" href="' + esc(src) + '" target="_blank" rel="noopener">Open</a>');
}

function persistent(id        )         {
  if (id === "home") return HOME;
  if (id === "overview") return '<section class="mh-section" data-keep="status" data-self hidden><h2>Status and goals <span class="mh-badge" data-status-note></span></h2><div class="mh-grid" data-status-grid></div></section>';
  if (id === "logs") return '<div data-self><div data-log-pick></div><div data-log></div></div>';
  if (id === "apps") return '<div class="mh-section" data-keep="services"></div><div class="mh-section" data-keep="appsearch"></div>';
  if (id === "terminals") return '<div class="mh-dock" data-dock="terminals"></div>';
  if (id === "settings") return "<div data-settings></div>";
  if (id === "chat") return '<div class="mh-frame tall" data-frame="chat"></div>';
  return "";
}

function renderSection(title        , body        , doc = "")         {
  return '<section class="mh-section"><h2>' + esc(title) + "</h2>" + (doc ? '<p class="mh-doc">' + esc(doc) + "</p>" : "") + body + "</section>";
}

const HOME = '<div class="mh-home"><h1 tabindex="-1">Search the web or ask MiOS AI</h1>' +
  '<form class="mh-ask" data-act="ask" role="search"><div class="mh-seg" role="radiogroup" aria-label="Search the web or ask MiOS AI">' +
  '<label><input type="radio" name="mode" value="web" checked><span>Web search</span></label><label><input type="radio" name="mode" value="ai"><span>MiOS AI</span></label></div>' +
  '<div class="mh-ask-row"><input name="q" type="text" enterkeyhint="search" autocomplete="off" aria-label="Search the web"><button class="mh-btn primary" type="submit">Search</button></div></form>' +
  '<div data-home-note role="status"></div><div data-home-out hidden></div><div class="mh-frame" data-home-chat hidden></div><div data-home-more></div></div>';

function renderChatOff(view      )         {
  const off = tilesOf(view, "chat").find((t) => t.off);
  return off ? renderState("off", off.label + " is off.", off.off, anchor(routeHref("", "home"), "Ask MiOS AI on Home", "mh-btn primary") + anchor(routeHref(view.self.name, "services"), "Services", "mh-btn")) : "";
}

function renderHomeNote(view      , mode        )         {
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

function renderHomeMore(view      , recent          )         {
  const pins = view.pins.map((id) => tilesOf(view).find((t) => t.id === id)).filter((t)               => Boolean(t));
  return (pins.length ? renderSection("Pinned", '<div class="mh-chips">' + pins.map((t) => anchor(pinLink(t), t.label + (t.off ? " (off)" : ""), "mh-chip" + (t.off ? " off" : ""))).join("") + "</div>") : "") +
    '<section class="mh-section"><h2>Recent</h2>' + (recent.length ? '<ul class="mh-recent">' + recent.map((r, i) =>
      '<li><button type="button" data-act="recent" data-index="' + i + '"><small>' + (r.kind === "ai" ? "Chat" : "Search") + "</small><span>" + esc(r.q) + "</span></button></li>").join("") + "</ul>" +
      '<div class="mh-actions"><button class="mh-btn" type="button" data-act="recent-clear">Clear</button>' + anchor(routeHref("", "chat"), "All chats", "mh-btn") + "</div>"
      : '<p class="mh-empty" data-state="empty">Your searches and chats in this browser will be listed here.</p>') + "</section>";
}

function hitsOf(o               )                           {
  return o.results.filter((r) => /^https?:\/\//i.test(String(r.url || ""))).slice(0, 10);
}

function renderResults(o               )         {
  const all = "/portal/search?q=" + encodeURIComponent(o.q);
  if (o.state === "loading") return renderState("loading", "Searching the web...");
  if (o.state === "error") return renderState("error", "The web search did not answer.", "Try again in a moment.", anchor(routeHref("", "services"), "Services", "mh-btn"));
  const hits = hitsOf(o);
  if (!hits.length) return renderState("empty", "Nothing was found for “" + o.q + "”.", "Try other words.");
  return '<section class="mh-section"><h2>Results for ' + esc(o.q) + '</h2><ol class="mh-results">' + hits.map((r) =>
    "<li>" + anchor(r.url, r.title || r.url) + "<small>" + esc(String(r.url).replace(/^https?:\/\//i, "").split(/[/?#]/)[0]) + "</small>" + (r.content ? "<p>" + esc(r.content) + "</p>" : "") + "</li>").join("") +
    '</ol><div class="mh-actions"><a class="mh-btn" href="' + esc(all) + '" target="_blank" rel="noopener">All results</a></div></section>';
}

function linkLabel(l      )         {
  return VIA_LABEL[l.via] || l.via;
}

function tile(view      , t         )         {
  const extra = t.alternates.map((l) => anchor(l.href, linkLabel(l))).join("");
  return '<div class="mh-card' + (t.off ? " down" : "") + '" data-app="' + esc(t.id) + '"><h3>' + dot(t.off ? "bad" : t.tone) + '<span class="mh-t">' + esc(t.label) + "</span>" + pinButton(view, t) + "</h3>" +
    (t.off ? '<p class="mh-off"><b>Off.</b> ' + esc(t.off) + "</p>" : "") +
    '<div class="mh-meta"><span>:' + esc(t.port) + "</span>" + badge(linkLabel(t.primary)) + (t.requireAuth ? badge("login") : "") +
    (t.ms != null && !t.off ? "<span>" + esc(t.ms) + " ms</span>" : "") + "</div>" +
    '<div class="mh-actions">' + anchor(t.primary.href, t.off ? "Try it anyway" : "Open", t.off ? "mh-btn" : "mh-btn primary") + "</div>" +
    (extra && !t.off ? '<div class="mh-links">' + extra + "</div>" : "") + "</div>";
}

function placed(view      , page        , title        )         {
  const mine = tilesOf(view, page);
  return mine.length ? renderSection(title, '<div class="mh-grid">' + mine.map((t) => tile(view, t)).join("") + "</div>") : "";
}

function renderApps(view      )         {
  if (!view.ready) return renderState("loading", "Loading apps...");
  return view.groups.map((g) => ({ ...g, tiles: g.tiles.filter((t) => t.page === "apps") })).filter((g) => g.tiles.length)
    .map((g) => renderSection(g.label, '<div class="mh-grid">' + g.tiles.map((t) => tile(view, t)).join("") + "</div>", g.doc)).join("");
}

function renderFiles(view      )         {
  if (!view.ready) return renderState("loading", "Loading files and repositories...");
  return placed(view, "files", "Files, code and repositories") || renderState("empty", "No file or code service is set up on this machine.");
}

function sampleOf(prev                                    , t        , h           )                {
  const dt = prev ? t - prev.t : 0;
  const a = prev ? prev.h : {};
  if (dt <= 0 || !a.cpu_ticks || !h.cpu_ticks || h.cpu_ticks[1] <= a.cpu_ticks[1]) return null;
  const rate = (x                   , y                   ) => (x && y ? Math.max(0, y[0] + y[1] - x[0] - x[1]) / dt : 0);
  const cpu = (100 * (h.cpu_ticks[0] - a.cpu_ticks[0])) / (h.cpu_ticks[1] - a.cpu_ticks[1]);
  return { t, cpu: Math.round(Math.min(100, Math.max(0, cpu))), mem: h.mem_used_pct || 0,
    net: rate(a.net_bytes, h.net_bytes), disk: rate(a.disk_bytes, h.disk_bytes) };
}

function renderChart(title        , samples          , key                                )         {
  const pct = key === "cpu" || key === "mem";
  const fmt = (n        ) => (pct ? n + "%" : fmtBytes(n) + "/s");
  const head = (now        ) => '<div class="mh-chart-head"><b>' + esc(title) + "</b><span data-readout>" + esc(now) + "</span></div>";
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

function meter(label        , pct                           , text        )         {
  if (pct == null) return '<div class="mh-meter"><b>' + esc(label) + "</b><span>" + esc(text) + "</span></div>";
  const tone = pct >= 95 ? " bad" : pct >= 90 ? " warn" : "";
  return '<div class="mh-meter' + tone + '"><b>' + esc(label) + "</b><span>" + esc(text) + '</span><progress max="100" value="' + esc(pct) + '" aria-label="' + esc(label) + '">' + esc(pct) + "%</progress></div>";
}

function renderOverview(view      , samples           = [])         {
  if (!view.ready) return renderState("loading", "Loading this machine...");
  const h = view.host;
  const health = view.notices.length
    ? '<ul class="mh-notices">' + view.notices.map((n) => "<li>" + dot(n.tone) + "<span>" + esc(n.text) + "</span>" + (n.page === "overview" ? "" : anchor(routeHref(view.self.name, n.page), "Show")) + "</li>").join("") + "</ul>"
    : '<p class="mh-ok">' + dot("ok") + "This machine is running well.</p>";
  const card = (title        , body        , wide = "") => '<section class="mh-card' + wide + '"><h2>' + esc(title) + "</h2>" + body + "</section>";
  return '<div class="mh-grid wide">' + card("Health", health) +
    card("Usage", meter("Memory", h.mem_used_pct, h.mem_used_pct != null ? h.mem_used_pct + "% of " + (h.mem_total_gb != null ? h.mem_total_gb + " GB" : "?") : "not known") +
      (h.swap_used_pct ? meter("Swap", h.swap_used_pct, h.swap_used_pct + "%") : "") + meter("Load", null, h.load ? h.load.join(" ") + (h.cpu ? " on " + h.cpu + " CPUs" : "") : "not known")) +
    card("System information", kv("Name", view.self.label) + kv("Address", view.self.dns || view.self.address) + kv("Model", h.model) + kv("Processor", h.cpu_model) +
      kv("System", h.os) + kv("Kernel", h.kernel) + kv("Running for", fmtUptime(h.uptime_s))) +
    '<section class="mh-card" data-fill="config"><h2>Configuration</h2>' + renderState("loading", "Loading...") + "</section>" +
    card("Graphs", '<div class="mh-charts">' + renderChart("Processor", samples, "cpu") + renderChart("Memory", samples, "mem") +
      renderChart("Network", samples, "net") + renderChart("Disk", samples, "disk") + "</div>", " full") + "</div>" + placed(view, "overview", "Administration");
}

function renderServices(view      )         {
  const rest = (view.failed || []).filter((u) => !view.units.some((r) => r.unit === u));
  const rank = (u         ) => ["bad", "warn", "ok", "muted"].indexOf(u.tone);
  const units = view.units.slice().sort((a, b) => rank(a) - rank(b));
  const state = (tone      , text        ) => dot(tone) + " " + badge(text, tone);
  return (rest.length ? renderSection("Stopped with an error", '<ul class="mh-notices">' + rest.map((u) => "<li>" + dot("bad") + "<code>" + esc(u) + "</code></li>").join("") + "</ul>") : "") +
    renderSection("Services", table(view, view.ready ? units : null, "services", "No service is listed in the MiOS configuration.", ["Service", "State", "Details"], (u) =>
      ["<b>" + esc(u.key.replace(/_/g, " ")) + "</b><br><code>" + esc(u.unit) + "</code>", state(u.tone, u.reason && u.tone !== "bad" ? "off" : u.active === "failed" ? "failed" : u.active), esc(u.reason || u.desc)])) +
    renderSection("Containers", table(view, view.containers, "containers", "No containers run on this machine.", ["Container", "State", "Image", "Ports"], (c) =>
      ["<b>" + esc(c.name) + "</b>", state(c.state === "running" ? "ok" : "muted", c.state === "running" ? "running" : "off (" + (c.state || "unknown") + ")"), "<code>" + esc(c.image) + "</code>", esc(c.ports.join(", ") || "-")])) +
    placed(view, "services", "Tools");
}

function renderStorage(view      )         {
  return renderSection("File systems", table(view, view.volumes, "file systems", "No file system is listed.", ["Mounted at", "Used", "Size", "Device"], (v) =>
    ["<b>" + esc(v.mount) + "</b>", v.used_pct == null ? (v.network ? "network storage" : "-") : meter("", v.used_pct, v.used_pct + "%"), v.size_gb == null ? "-" : esc(v.size_gb) + " GB",
      "<code>" + esc(v.source) + "</code> " + badge(v.type)])) + placed(view, "storage", "Shared storage");
}

function renderNetwork(view      )         {
  return renderSection("Interfaces", table(view, view.network, "network interfaces", "No network interface is listed.", ["Interface", "State", "Addresses", "Received", "Sent"], (n) =>
    ["<b>" + esc(n.name) + "</b>", dot(n.state === "up" ? "ok" : "muted") + " " + esc(n.state) + (n.speed_mbps ? ", " + esc(n.speed_mbps) + " Mb/s" : ""),
      n.addresses.map((a) => "<code>" + esc(a) + "</code>").join("<br>") || "-", esc(fmtBytes(n.rx)), esc(fmtBytes(n.tx))])) +
    renderSection("Published on the tailnet", view.published.length ? '<ul class="mh-notices">' + view.published.map((p) => "<li>" + dot("ok") + "<span>" + esc(p.label) + "</span>" + anchor(p.href, p.href.replace("https://", "")) + "</li>").join("") + "</ul>"
      : view.ready ? renderState("empty", "This machine publishes no page on the tailnet.") : renderState("loading", "Loading..."), "Addresses other machines can open.") + placed(view, "network", "Network services");
}

function renderLogPicker(list                    , port        )         {
  if (!list) return renderState("loading", "Loading the list of services...");
  if (!list.length) return renderState("empty", "No service on this machine keeps a log the Portal can read.");
  return '<label class="mh-form">Service <select data-act="log-pick"><option value="">Choose a service</option>' + list.map((s) =>
    '<option value="' + esc(s.port) + '"' + (String(s.port) === port ? " selected" : "") + ">" + esc(s.name + (s.ok ? "" : " (off)")) + "</option>").join("") + "</select></label>";
}

function renderLog(state                                     , d                          = {})         {
  if (state === "idle") return renderState("empty", "Choose a service to read its latest log lines.");
  if (state === "loading") return renderState("loading", "Reading the log...");
  if (state === "error") return renderState("error", "The log could not be read.", "Choose the service again to try once more.");
  const about = kv("Address", d.url) + kv("Container", d.container) + kv("State", d.state) + kv("Image", d.image);
  return '<section class="mh-card full"><h2>' + dot(d.ok ? "ok" : "bad") + " " + esc(d.name) + "</h2>" + about +
    (d.logs ? '<pre tabindex="0" aria-label="Log">' + esc(d.logs) + "</pre>" : renderState("empty", "This service keeps no container log.", d.container ? "" : "It is not a container. Its log is in the system journal, which Cockpit shows.")) + "</section>";
}

function renderTracing(view      )         {
  return placed(view, "logs", "Tracing");
}

function renderAccounts(view      )         {
  return renderSection("Accounts", table(view, view.accounts, "accounts", "No account is listed.", ["Account", "Name", "May administer", "Use"], (a) =>
    ["<b>" + esc(a.name) + "</b>" + (a.name === view.user ? " " + badge("you", "ok") : ""), esc(a.full || "-"), a.admin ? "Yes" : "No", esc(a.role)]), "Who can sign in to this machine.") +
    placed(view, "accounts", "Sign-in");
}

function renderUpdates(view      )         {
  const s = view.spec;
  if (s === undefined) return renderState("loading", "Loading the installed version...");
  if (s === null) return renderState("error", "The installed version could not be read.", "The page tries again by itself.");
  const card = (title        , body        ) => '<section class="mh-card"><h2>' + esc(title) + "</h2>" + body + "</section>";
  const next = s.staged_image ? "<p>" + dot("warn") + " An update is ready. It starts with the next restart.</p>" + kv("Image", s.staged_image)
    : s.bootc_state === "booted" ? '<p class="mh-ok">' + dot("ok") + "No update is waiting.</p>"
    : renderState("empty", "This machine does not update as an image.", "Its state is: " + s.bootc_state + ".");
  return '<div class="mh-grid wide">' + card("Updates", next) +
    card("Installed now", kv("MiOS", s.mios_version) + kv("System", s.os_version) + kv("Image", s.booted_image || s.image_ref) + kv("Digest", s.booted_digest) + kv("Source", (s.git_branch ? s.git_branch + " " : "") + (s.git_head || "").slice(0, 12))) +
    card("Version to go back to", s.rollback_image ? kv("Image", s.rollback_image) : renderState("empty", "There is no earlier version on this machine.")) + "</div>" + placed(view, "updates", "Tools");
}

function renderModels(view      )         {
  return renderSection("AI models on this machine", table(view, view.ready ? view.lanes : null, "AI models", "No AI lane is set up in the MiOS configuration.", ["Lane", "State", "Models", "Answers in"], (l) =>
    ["<b>" + esc(l.label) + "</b>", dot(l.tone) + " " + badge(l.tone === "ok" ? "on" : "off", l.tone) + (l.tone !== "ok" ? " " + esc((l.unit && l.unit.reason) || "Nothing answers on port " + l.port + ".") : ""),
      "<code>" + esc(l.models.slice(0, 4).join(", ") || "-") + "</code>", l.ms == null || l.tone !== "ok" ? "-" : esc(l.ms) + " ms"])) +
    renderSection("Agents and nodes", '<div class="mh-grid" data-fill="swarm">' + renderState("loading", "Loading agents...") + "</div>") + placed(view, "models", "Dashboards");
}

function snapshotBanner(view      )         {
  const t = view.terminals;
  if (t.state === "ok" || t.state === "loading") return "";
  const why                         = {
    absent: "No session inventory is published for this account yet: mios-portal-sessions.timer (a user unit) publishes it.",
    stale: "The session inventory is stale; mios-portal-sessions.timer last published it " + (t.age_s == null ? "a while" : Math.round(t.age_s) + " s") + " ago.",
  };
  return '<div class="mh-banner">' + esc(why[t.state] || "Session inventory " + t.state + ": " + t.detail) + "</div>";
}

function renderTerminals(view      )         {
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

function desktopHost(h         , open         )         {
  return '<details class="mh-card mh-hostcard' + (h.online ? "" : " off") + '" data-desktop-host="' + esc(h.name) + '"' + (open ? " open" : "") + ">" +
    "<summary><h3>" + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" + badge(h.kind === "windows" ? "Windows" : h.self ? "this machine" : "MiOS") + "</h3>" +
    '<div class="mh-meta"><span>' + esc(h.dns || h.address || "") + "</span></div></summary>" +
    '<div data-desktop-slot="' + esc(h.name) + '"><p class="mh-empty" data-state="loading">' + (open ? "Loading sessions..." : "Open to list its sessions.") + "</p></div></details>";
}

function renderDesktops(view      )         {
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

function renderDesktopOptions(options                 , state        , detail        )         {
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

function renderAddresses(addresses                  )         {
  if (!addresses.length) return "";
  return '<ul class="mh-addrs" aria-label="Addresses">' + addresses.map((x) => {
    const qr = qrSvg(x.value, "QR code of " + x.label);
    return "<li><b>" + esc(x.label) + "</b><code>" + esc(x.value) + "</code>" + (x.tailnet ? badge("tailnet only") : "") +
      '<button class="mh-btn mh-copy" type="button" data-act="copy" data-value="' + esc(x.value) + '" aria-label="Copy ' + esc(x.label) + '">Copy</button>' +
      (qr ? '<details class="mh-qrbox"><summary>QR code</summary>' + qr + "</details>" : "") + "</li>";
  }).join("") + "</ul>";
}

function renderInstall(portal        , steps                                       )         {
  if (!portal) return "";
  return renderAddresses([{ kind: "browser", label: "Portal", value: portal, tailnet: true }]) +
    (steps.length ? '<dl class="mh-steps">' + steps.map((s) => "<dt>" + esc(s.platform) + "</dt><dd>" + esc(s.steps) + "</dd>").join("") + "</dl>" : "");
}

function copyKv(k        , v        )         {
  return '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v) + '</code><button class="mh-btn mh-copy" type="button" data-act="copy" data-value="' +
    esc(v) + '" aria-label="Copy ' + esc(k) + '">Copy</button></div>';
}

function nativeButton(n            , primary         )         {
  const cls = "mh-btn" + (primary ? " primary" : "");
  if (n.href) return '<a class="' + cls + '" href="' + esc(n.href) + '" data-act="launch">Open in ' + esc(n.label) + (n.target ? " (" + esc(n.target) + ")" : "") + "</a>";
  return '<button class="' + cls + '" type="button" data-act="ide-app" data-value="' + esc(n.copy) + '" data-open="' + esc(n.open) + '">Open in ' + esc(n.label) + "</button>";
}

function nativeNote(n            )         {
  return n.copy ? '<p class="mh-kv">' + esc(n.label) + " opens with the command copied: paste it there.</p>" : "";
}

function signsIn(native              , fallback        )         {
  const seen = new Map                ();
  for (const n of native) if ((n.ssh || fallback) && !n.copy && !seen.has(n.target)) seen.set(n.target, n.ssh || fallback);
  return Array.from(seen, ([target, ssh]) => kv(target ? "Signs in as (" + target + ")" : "Signs in as", ssh)).join("");
}

function renderIdeTiles(tiles           )         {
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

function hostCard(h         )         {
  return '<div class="mh-card' + (h.online ? "" : " off") + '"><h3>' + dot(h.online ? "ok" : "muted") + '<span class="mh-t">' + esc(h.label) + "</span>" +
    (h.self ? badge("this machine", "ok") : "") + "</h3>" +
    (h.online ? "" : '<p class="mh-off"><b>Off.</b> It is switched off or out of reach.</p>') +
    (h.portalUp === false ? '<p class="mh-off"><b>Portal off.</b> Its Portal does not answer.</p>' : "") +
    kv("Address", h.dns || h.address) + kv("System", h.os) +
    '<div class="mh-actions">' + anchor(routeHref(h.name, h.kind === "windows" ? "desktops" : "overview"), "Show", "mh-btn primary", ' aria-label="Show ' + esc(h.label) + '"') +
    (h.online ? anchor(h.terminal, "Terminal", "mh-btn") + anchor(h.ssh, "SSH", "mh-btn") : "") + "</div></div>";
}

function renderHosts(view      )         {
  if (!view.ready) return renderState("loading", "Loading machines...");
  const mios = view.hosts.filter((h) => h.kind === "mios");
  const win = view.hosts.filter((h) => h.kind === "windows");
  return renderSection("Blades and nodes", mios.length ? '<div class="mh-grid">' + mios.map(hostCard).join("") + "</div>" : renderState("empty", "No MiOS machine is listed.")) +
    (win.length ? renderSection("Windows machines", '<div class="mh-grid">' + win.map(hostCard).join("") + "</div>") : "");
}

function renderMachines(view      , page        )         {
  if (page === "overview" || !view.ready) return renderHosts(view);
  const label = (view.nav.find((n) => n.id === page) || { label: page }).label;
  return renderState("empty", "Choose a machine", label + " shows one machine at a time.",
    view.hosts.filter((h) => h.kind === "mios" && h.online).map((h) => anchor(routeHref(h.name, page), h.label, "mh-btn")).join(""));
}

function renderPeer(view      , place       , frame        )         {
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

// ---- toml.ts
class TomlNum {
  raw        ;
  constructor(raw        ) {
    this.raw = raw;
  }
}

function newTable()            {
  return Object.create(null)             ;
}

function isTable(v                       )                 {
  return typeof v === "object" && v !== null && !Array.isArray(v) && !(v instanceof TomlNum);
}

function pathId(path          )         {
  return path.map((p) => (/^[A-Za-z0-9_-]+$/.test(p) ? p : JSON.stringify(p))).join(".");
}

const TOML_ESC                         = { b: "\b", t: "\t", n: "\n", f: "\f", r: "\r", e: "\x1b", '"': '"', "\\": "\\" };

function parseToml(text        )          {
  let i = text.charCodeAt(0) === 0xfeff ? 1 : 0;
  const root = newTable();
  const doc          = { text, root, spans: new Map(), heads: [{ path: [], row: false, from: 0, body: i, to: text.length }], notes: new Map(), dotted: new Map() };
  const inline = new Set           ();
  const fail = (what        )        => {
    throw new Error("Line " + (text.slice(0, i).split("\n").length) + ": " + what);
  };
  const blank = ()       => {
    while (text[i] === " " || text[i] === "\t") i++;
  };
  const gap = ()       => {
    for (;;) {
      while (i < text.length && " \t\r\n".includes(text[i])) i++;
      if (text[i] !== "#") return;
      while (i < text.length && text[i] !== "\n") i++;
    }
  };
  const escape = ()         => {
    const c = text[++i];
    i++;
    if (c === "u" || c === "U" || c === "x") {
      const n = c === "u" ? 4 : c === "U" ? 8 : 2;
      const hex = text.slice(i, i + n);
      if (!/^[0-9A-Fa-f]+$/.test(hex) || hex.length !== n) fail("a broken \\" + c + " sequence");
      i += n;
      return String.fromCodePoint(parseInt(hex, 16));
    }
    return TOML_ESC[c] ?? fail("an unknown \\ sequence");
  };
  const str = ()         => {
    const q = text[i];
    const multi = text.startsWith(q + q + q, i);
    i += multi ? 3 : 1;
    if (multi && text[i] === "\r") i++;
    if (multi && text[i] === "\n") i++;
    let out = "";
    for (;;) {
      if (i >= text.length) fail("a text without its closing quote");
      if (multi ? text.startsWith(q + q + q, i) : text[i] === q) {
        i += multi ? 3 : 1;
        while (multi && text[i] === q) { out += q; i++; }
        return out;
      }
      if (text[i] === "\n" && !multi) fail("a text without its closing quote");
      if (q === '"' && text[i] === "\\") {
        const cont = multi ? /^\\[ \t]*\r?\n\s*/.exec(text.slice(i, i + 400)) : null;
        if (cont) i += cont[0].length;
        else out += escape();
        continue;
      }
      let j = i + 1;
      while (j < text.length && text[j] !== q && text[j] !== "\\" && text[j] !== "\n") j++;
      out += text.slice(i, j);
      i = j;
    }
  };
  const keys = ()           => {
    const out           = [];
    for (;;) {
      blank();
      if (text[i] === '"' || text[i] === "'") out.push(str());
      else {
        const from = i;
        while (i < text.length && /[A-Za-z0-9_-]/.test(text[i])) i++;
        if (i === from) fail("a name is missing");
        out.push(text.slice(from, i));
      }
      blank();
      if (text[i] !== ".") return out;
      i++;
    }
  };
  const value = ()            => {
    const c = text[i];
    if (c === '"' || c === "'") return str();
    if (c === "[") {
      i++;
      const out              = [];
      for (;;) {
        gap();
        if (text[i] === "]") { i++; return out; }
        out.push(value());
        gap();
        if (text[i] === ",") i++;
        else if (text[i] !== "]") fail("a list without its closing ]");
      }
    }
    if (c === "{") {
      i++;
      const out = newTable();
      for (;;) {
        gap();
        if (text[i] === "}") { i++; inline.add(out); return out; }
        const path = keys();
        if (text[i++] !== "=") fail("= is missing");
        blank();
        put(out, path, value());
        gap();
        if (text[i] === ",") i++;
        else if (text[i] !== "}") fail("a { } without its closing }");
      }
    }
    const from = i;
    while (i < text.length && !",]}#\r\n".includes(text[i])) i++;
    const raw = text.slice(from, i).trimEnd();
    i = from + raw.length;
    if (raw === "true" || raw === "false") return raw === "true";
    if (!/^([+-]?(\d|inf$|nan$)|0x|0o|0b)/.test(raw)) fail("“" + raw.slice(0, 40) + "” is no value");
    return new TomlNum(raw);
  };
  const put = (table           , path          , v           )       => {
    let at = table;
    for (const k of path.slice(0, -1)) at = step(at, k);
    const last = path[path.length - 1];
    if (last in at) fail("“" + path.join(".") + "” is there twice");
    at[last] = v;
  };
  const step = (at           , k        )            => {
    if (!(k in at)) at[k] = newTable();
    let next = at[k];
    if (Array.isArray(next)) next = next[next.length - 1];
    if (!isTable(next) || inline.has(next)) return fail("“" + k + "” is already a value");
    return next;
  };
  let table = root;
  let above           = [];
  while (i < text.length) {
    const from = i;
    blank();
    const c = text[i];
    const eol = text.indexOf("\n", i) < 0 ? text.length : text.indexOf("\n", i);
    if (c === "#") {
      above.push(text.slice(i + 1, eol).trim());
      i = eol + 1;
      continue;
    }
    if (i >= eol || c === "\r") {
      above = [];
      i = eol + 1;
      continue;
    }
    const open = doc.heads[doc.heads.length - 1];
    let path          ;
    if (c === "[") {
      const row = text[i + 1] === "[";
      i += row ? 2 : 1;
      path = keys();
      if (!text.startsWith(row ? "]]" : "]", i)) fail("a [table] without its closing ]");
      i += row ? 2 : 1;
      let at = root;
      for (const k of path.slice(0, -1)) at = step(at, k);
      const last = path[path.length - 1];
      if (row) {
        if (!(last in at)) at[last] = [];
        const list = at[last];
        if (!Array.isArray(list)) return fail("“" + last + "” is already a value");
        table = newTable();
        list.push(table);
      } else table = step(at, last);
      open.to = from;
      doc.heads.push({ path, row, from, body: eol + 1, to: text.length });
    } else {
      const key = keys();
      if (text[i++] !== "=") fail("= is missing");
      blank();
      const start = i;
      put(table, key, value());
      path = open.path.concat(key);
      const head = doc.heads.length - 1;
      const stop = text.indexOf("\n", i) < 0 ? text.length : text.indexOf("\n", i) + 1;
      doc.spans.set(pathId(path), { start, end: i, from, to: stop, head });
      key.slice(0, -1).forEach((_k, n) => doc.dotted.set(pathId(open.path.concat(key.slice(0, n + 1))), head));
    }
    blank();
    const end = text.indexOf("\n", i) < 0 ? text.length : text.indexOf("\n", i);
    const rest = text.slice(i, end).trim();
    if (rest && rest[0] !== "#") fail("“" + rest.slice(0, 40) + "” does not belong there");
    const note = above.concat(rest ? [rest.slice(1).trim()] : []).filter((l) => !/^[-=─\s]*$/.test(l)).join(" ");
    if (note && !doc.notes.has(pathId(path))) doc.notes.set(pathId(path), note);
    above = [];
    i = end + 1;
  }
  return doc;
}

function emitKey(path          )         {
  return pathId(path);
}

function emitValue(v           )         {
  if (typeof v === "string") return JSON.stringify(v).replace(/\x7f/g, "\\u007f");
  if (typeof v === "boolean") return String(v);
  if (v instanceof TomlNum) return v.raw;
  if (Array.isArray(v)) return "[" + v.map(emitValue).join(", ") + "]";
  const items = Object.keys(v).map((k) => emitKey([k]) + " = " + emitValue(v[k]));
  return items.length ? "{ " + items.join(", ") + " }" : "{}";
}

function valueAt(root           , path          )                        {
  let at                        = root;
  for (const k of path) at = isTable(at) && k in at ? at[k] : undefined;
  return at;
}

function copyValue(v           )            {
  if (Array.isArray(v)) return v.map(copyValue);
  return isTable(v) ? Object.assign(newTable(), Object.fromEntries(Object.keys(v).map((k) => [k, copyValue(v[k])]))) : v;
}

function sameValue(a                       , b                       )          {
  return a === b || (a !== undefined && b !== undefined && emitValue(a) === emitValue(b));
}

function equalValue(a                       , b                       )          {
  if (a instanceof TomlNum && b instanceof TomlNum) return a.raw === b.raw || Number(a.raw.replace(/_/g, "")) === Number(b.raw.replace(/_/g, ""));
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((x, n) => equalValue(x, b[n]));
  if (isTable(a) && isTable(b)) return Object.keys(a).length === Object.keys(b).length && Object.keys(a).every((k) => k in b && equalValue(a[k], b[k]));
  return a === b;
}

function editToml(text        , edits            )         {
  const doc = parseToml(text);
  const cuts                                               = [];
  const fresh = new Map                                             ();
  const rewritten = new Map                  ();
  const under = (path          , top          ) => top.every((k, n) => path[n] === k);
  const cutTables = (path          ) => doc.heads.forEach((h) => { if (h.path.length >= path.length && path.length && under(h.path, path)) cuts.push({ from: h.from, to: h.to, text: "" }); });
  const add = (path          , v           )       => {
    if (isTable(v) && Object.keys(v).length) {
      for (const k of Object.keys(v)) add(path.concat(k), v[k]);
      return;
    }
    const parent = path.slice(0, -1);
    const line = (key          ) => emitKey(key) + " = " + emitValue(v) + "\n";
    const dotted = doc.dotted.get(pathId(parent));
    const at = dotted === undefined ? doc.heads.findIndex((h) => !h.row && h.path.length === parent.length && under(h.path, parent)) : dotted;
    if (at >= 0) {
      const h = doc.heads[at];
      const lead = h.body > text.length || (h.body === text.length && text && !text.endsWith("\n")) ? "\n" : "";
      cuts.push({ from: Math.min(h.body, text.length), to: Math.min(h.body, text.length), text: lead + line(path.slice(h.path.length)) });
      return;
    }
    const id = pathId(parent);
    const t = fresh.get(id) || { path: parent, lines: [] };
    t.lines.push(line(path.slice(-1)));
    fresh.set(id, t);
  };
  for (const e of edits) {
    let top = e.path.length - 1;
    while (top > 0 && !doc.spans.has(pathId(e.path.slice(0, top)))) top--;
    if (top > 0) {
      const holder = e.path.slice(0, top);
      const tree = rewritten.get(pathId(holder))?.value || copyValue(valueAt(doc.root, holder)             );
      let at = tree             ;
      for (const k of e.path.slice(top, -1)) at = (isTable(at[k]) ? at[k] : (at[k] = newTable()))             ;
      const last = e.path[e.path.length - 1];
      if (e.value === undefined) delete at[last];
      else at[last] = e.value;
      rewritten.set(pathId(holder), { path: holder, value: tree });
      continue;
    }
    const span = doc.spans.get(pathId(e.path));
    if (span && e.value !== undefined) cuts.push({ from: span.start, to: span.end, text: emitValue(e.value) });
    else if (span) cuts.push({ from: span.from, to: span.to, text: "" });
    else {
      cutTables(e.path);
      const rows = Array.isArray(e.value) && e.value.length && e.value.every(isTable);
      if (rows && doc.heads.some((h) => h.path.length >= e.path.length && e.path.length && under(h.path, e.path))) {
        fresh.set("[[" + pathId(e.path), { path: e.path, lines: (e.value               ).map((r) => "[[" + emitKey(e.path) + "]]\n" + Object.keys(r).map((k) => emitKey([k]) + " = " + emitValue(r[k]) + "\n").join("")) });
      } else if (e.value !== undefined) add(e.path, e.value);
    }
  }
  for (const e of rewritten.values()) {
    const span = doc.spans.get(pathId(e.path));
    if (span) cuts.push({ from: span.start, to: span.end, text: emitValue(e.value             ) });
  }
  let out = "";
  let at = 0;
  for (const c of cuts.map((x, n) => ({ ...x, n })).sort((a, b) => a.from - b.from || a.to - b.to || a.n - b.n)) {
    if (c.from < at) continue; // inside a table that is already taken out
    out += text.slice(at, c.from) + c.text;
    at = c.to;
  }
  out += text.slice(at);
  for (const [id, t] of fresh) {
    if (out && !out.endsWith("\n")) out += "\n";
    out += id.startsWith("[[") ? "\n" + t.lines.join("\n") : (t.path.length ? "\n[" + emitKey(t.path) + "]\n" : "") + t.lines.join("");
  }
  return out;
}

// ---- settings.ts
const REDACTED_VALUE = "<redacted>";

function splitPath(id        )           {
  const out           = [];
  for (const m of id.matchAll(/"((?:[^"\\]|\\.)*)"|([^."]+)/g)) out.push(m[2] !== undefined ? m[2] : String(JSON.parse('"' + m[1] + '"')));
  return out;
}

function words(v                       )         {
  return typeof v === "string" ? v : "";
}

function texts(v                       )           {
  return Array.isArray(v) ? v.filter((x)              => typeof x === "string") : [];
}

function tables(v                       )              {
  return Array.isArray(v) ? v.filter(isTable) : [];
}

function numeric(v                       )                     {
  return v instanceof TomlNum ? Number(v.raw) : undefined;
}

function wordsOf(root           )                {
  const t = valueAt(root, ["settings_page"]);
  const s = isTable(t) ? t : newTable();
  const fields = new Map                      ();
  for (const f of tables(s.fields)) {
    const key = words(f.key);
    fields.set(pathId(splitPath(key)), { key, label: words(f.label), text: words(f.text), options: texts(f.options), other: f.other === true, from: words(f.from),
      min: numeric(f.min), max: numeric(f.max), decimal: f.decimal === true, names: words(f.names), more: texts(f.more), one_of: texts(f.one_of), type: words(f.type)                        , keep: texts(f.keep),
      each: Array.isArray(f.each) ? f.each.map((r)                   => { const [a, b] = (r               ).map((x) => numeric(x)          ); return [a, b]; }) : undefined, add: words(f.add), example: words(f.example), entry: isTable(f.entry) ? f.entry : undefined });
  }
  return {
    groups: tables(s.groups).map((g) => ({ id: words(g.id), label: words(g.label), text: words(g.text), applies: words(g.applies), tables: texts(g.tables) })),
    cards: tables(s.cards).map((c) => ({ group: words(c.group), label: words(c.label), text: words(c.text), keys: texts(c.keys) })),
    essentials: texts(s.essentials), fields,
    palettes: tables(s.palettes).map((p) => ({ label: words(p.label), colors: isTable(p.colors) ? p.colors : newTable() })),
    apps: tables(s.apps).map((a) => ({ id: words(a.id), label: words(a.label), text: words(a.text), group: words(a.group) })),
    fixed: texts(s.fixed),
    rules: tables(s.rules).map((r) => ({ key: words(r.key), times: numeric(r.times) || 1, than: words(r.than), most: r.most === true, zero: r.zero === true })),
  };
}

function makeModel(text        , shipped                , own                  )                {
  const doc = parseToml(text);
  const secret = (k        )           => texts(valueAt(doc.root, ["security", "secret_keys", k]) || (shipped ? valueAt(shipped.root, ["security", "secret_keys", k]) : undefined));
  let w = wordsOf(doc.root);
  if (!w.groups.length && shipped) w = wordsOf(shipped.root);
  return { doc, words: w, notes: shipped ? shipped.notes : doc.notes, order: shipped ? shipped.root : doc.root, own, edits: new Map(), secretKeys: secret("keys").map((k) => k.toLowerCase()),
    secretPaths: secret("paths"), kept: texts(valueAt(doc.root, ["security", "operator_tier", "values"])) };
}

const SHORT_NAMES = "ai api cpu gpu npu id ids ip url urls ui os ssh rdp vnc dns mcp vm vms usb tls http https hdr fps ram osk wsl wsl2 k3s tpm nfs lan vpn dpi pin sql json toml html css mios vllm ttl".split(" ");
const UNITS_OF                         = { s: "seconds", ms: "ms", px: "pixels", pct: "%", mb: "MB", gb: "GB", mib: "MiB", gib: "GiB", hz: "Hz", min: "minutes", days: "days", hours: "hours", bytes: "bytes" };

function humanName(key        )         {
  const parts = key.split(/[_\s-]+/).filter(Boolean);
  const unit = parts.length > 1 ? UNITS_OF[parts[parts.length - 1]] : undefined;
  if (unit) parts.pop();
  const text = parts.map((p) => (p === "mios" ? "MiOS" : SHORT_NAMES.includes(p.toLowerCase()) ? p.toUpperCase() : p)).join(" ");
  return (text.charAt(0).toUpperCase() + text.slice(1) || key) + (unit ? " (" + unit + ")" : "");
}

function noteFor(m               , id        )         {
  const note = (m.notes.get(id) || "").replace(/^\[[^\]]*\]\s*(?:--|-|:)?\s*/, "").replace(/^AI-[a-z]+:\s*/, "").replace(/\s+/g, " ").trim();
  return note.length > 420 ? note.slice(0, note.lastIndexOf(" ", 420)) + " ..." : note;
}

function isSecret(m               , path          , v                       )          {
  if (v === REDACTED_VALUE || m.secretPaths.includes(path.filter((p) => !/^\d+$/.test(p)).join("."))) return true;
  const leaf = path[path.length - 1].toLowerCase();
  return m.secretKeys.some((k) => k === leaf || k === "mios_" + leaf);
}

function wordsAt(m               , path          )                           {
  return m.words.fields.get(pathId(path)) || (path.length > 2 ? m.words.fields.get(pathId(path.slice(0, -2).concat("*", path[path.length - 1]))) : undefined);
}

function labelOf(m               , path          )         {
  const named = m.words.fields.get(pathId(path.slice(0, -1)))?.add; // an entry a person named is called just that
  return wordsAt(m, path)?.label || (named ? path[path.length - 1] : humanName(path[path.length - 1] || ""));
}

function shownValue(m               , path          )                        {
  const e = m.edits.get(pathId(path));
  return e ? e.value : valueAt(m.doc.root, path);
}

function fieldOf(m               , path          )               {
  const id = pathId(path);
  const w               = wordsAt(m, path) || { key: id };
  const v = shownValue(m, path);
  const was = valueAt(m.doc.root, path);
  const like = v === undefined ? was : v;
  let options = w.options || [];
  if (w.from) {
    const t = valueAt(m.doc.root, splitPath(w.from));
    options = isTable(t) ? Object.keys(t) : options;
  }
  let kind                       = "text";
  if (isSecret(m, path, was) && !Array.isArray(like)) kind = "secret";
  else if (typeof like === "boolean" || w.type === "switch") kind = "switch";
  else if (like instanceof TomlNum) kind = /^[+-]?[\d_]+$/.test(like.raw) ? (w.decimal ? "number" : "whole") : /^[+-]?[\d._]+(?:[eE][+-]?\d+)?$/.test(like.raw) ? "number" : "raw";
  else if (id === "desktop.flatpaks" && m.words.apps.length) kind = "apps";
  else if (Array.isArray(like)) kind = (like.length ? like.every(isTable) : Boolean(w.entry)) || w.type === "rows" ? "rows" : like.every((x) => typeof x === "string" && !x.includes("\n")) || like.every((x) => x instanceof TomlNum) ? "list" : "raw";
  else if (w.type) kind = w.type;
  else if (isTable(like)) kind = "raw";
  else if (options.length && !w.other) kind = "choice";
  else if (/^#[0-9a-f]{6}$/i.test(words(like))) kind = "color";
  else if (words(like).length > 70 || words(like).includes("\n") || id === "user.bio") kind = "long";
  if (kind === "choice" && typeof v === "string" && !options.includes(v)) options = options.concat(v);
  return { id, path, label: labelOf(m, path), text: w.text || "", note: noteFor(m, id), kind, value: v, options, words: w };
}

function readControl(f              , raw                  , was                       )                        {
  if (typeof raw === "boolean") return raw;
  const text = raw.trim();
  if (text === "" && f.words.type) return undefined;
  if (f.kind === "secret") {
    if (text === REDACTED_VALUE) throw new Error("Type the new password itself.");
    return raw === "" ? was : raw;
  }
  if (f.kind === "whole" || f.kind === "number") {
    const n = text.replace(/^([+-]?)0+(?=\d)/, "$1");
    if (!/^[+-]?\d+(\.\d+)?([eE][+-]?\d+)?$/.test(n) || (f.kind === "whole" && /\D/.test(n.slice(1)))) throw new Error(f.kind === "whole" ? "This needs a whole number." : "This needs a number.");
    return new TomlNum(f.kind === "number" && !f.words.decimal && !/[.eE]/.test(n) ? n + ".0" : n);
  }
  if (f.kind === "raw") {
    try {
      return parseToml("v = " + text).root.v;
    } catch (_e) {
      throw new Error("This is not written the way the settings file needs it.");
    }
  }
  if (f.kind === "list" || f.kind === "apps") {
    const list = Array.isArray(was) ? was : [];
    const nums = list.length > 0 && list.every((x) => x instanceof TomlNum);
    let lines = raw.replace(/\r/g, "").split(f.kind === "apps" ? /[,\n]/ : "\n");
    if (!list.some((x) => typeof x === "string" && (x === "" || x !== x.trim()))) lines = lines.map((l) => l.trim()).filter(Boolean);
    else while (lines.length && !lines[lines.length - 1] && list[list.length - 1] !== "") lines.pop();
    return lines.map((l) => {
      const item = f.kind === "apps" ? l.replace(/^https?:\/\/(?:dl\.)?flathub\.org\/apps\/(?:details\/)?/i, "").split("/")[0] : l;
      if (f.kind === "apps" && !/^([a-z0-9-]+:)?[A-Za-z][\w-]*(\.[\w-]+){2,}$/.test(item)) throw new Error("“" + item + "” is no name of a program, such as org.gnome.Maps.");
      if (nums && !/^[+-]?\d+(\.\d+)?$/.test(item)) throw new Error("“" + item + "” is not a number.");
      return nums ? new TomlNum(item) : item;
    });
  }
  if (f.kind === "color") return text.toLowerCase() === words(was).toLowerCase() ? was : text.toUpperCase();
  return f.kind === "long" ? raw.replace(/\r\n/g, "\n") : words(was) !== words(was).trim() ? raw : text; // some texts end with a space on purpose
}

function checkValue(f              , v                       )         {
  const n = numeric(v);
  if (n !== undefined && f.words.min !== undefined && n < f.words.min) return "The smallest value is " + f.words.min + ".";
  if (n !== undefined && f.words.max !== undefined && n > f.words.max) return "The largest value is " + f.words.max + ".";
  if (f.words.each && Array.isArray(v)) {
    const want = f.words.each;
    if (v.length !== want.length || v.some((x, i) => { const n = numeric(x); return n === undefined || n < want[i][0] || n > want[i][1]; })) {
      return "This needs " + want.length + " numbers: " + want.map(([a, b]) => "from " + a + " to " + b).join(", then ") + ".";
    }
  }
  if (Array.isArray(v) && emitValue(v).includes(JSON.stringify(REDACTED_VALUE))) return "This list holds passwords that are not shown. Type each of them again to change the list.";
  return "";
}

function amount(v                       )                     {
  const t = Array.isArray(v) ? v[v.length - 1] : v;
  const m = typeof t === "string" ? /^(\d+)\s*(s|sec|min|h)?$/.exec(t.trim()) : null;
  return m ? Number(m[1]) * (m[2] === "min" ? 60 : m[2] === "h" ? 3600 : 1) : numeric(t);
}

function checkRules(m               )           {
  const entries = Array.from(m.words.fields.values()).filter((w) => w.one_of?.length).flatMap((w) => {
    const top = splitPath(w.key);
    return childrenOf(m, top).filter((k) => isSection(m, top.concat(k)) && Array.from(m.edits.keys()).some((id) => id.startsWith(pathId(top.concat(k)) + ".")) && (w.one_of            ).filter((p) => words(shownValue(m, top.concat(k, p))).trim()).length !== 1)
      .map((k) => "“" + k + "” needs exactly one of these: " + (w.one_of            ).map((p) => labelOf(m, top.concat(k, p))).join(", ") + ".");
  });
  return entries.concat(m.words.rules.filter((r) => m.edits.has(pathId(splitPath(r.key))) || m.edits.has(pathId(splitPath(r.than)))).flatMap((r) => {
    const a = amount(shownValue(m, splitPath(r.key))), b = amount(shownValue(m, splitPath(r.than)));
    if (a === undefined || b === undefined || a * r.times < b || (r.most && a * r.times === b) || (r.zero && b === 0)) return [];
    return ["“" + labelOf(m, splitPath(r.key)) + "”" + (r.times === 1 ? "" : ", " + r.times + " times over,") + (r.most ? " must not be more than “" : " must be less than “") + labelOf(m, splitPath(r.than)) + "”."];
  }));
}

function countFields(v                       )         {
  return isTable(v) ? Object.keys(v).reduce((n, k) => n + countFields(v[k]), 0) : 1;
}

const REST_GROUP                = { id: "more", label: "Technical settings", text: "How MiOS is built and checked. Change these only when you know what they do.", applies: "", tables: [] };

const groupsOf = new WeakMap                          ();

function allGroups(m               )                  {
  let all = groupsOf.get(m.doc);
  if (!all) {
    const named = new Set(m.words.groups.flatMap((g) => g.tables));
    const shows = (t        ) => isTable(m.doc.root[t]) && childrenOf(m, [t]).length > 0;
    const rest = Object.keys(m.doc.root).filter((t) => !named.has(t) && shows(t)).sort();
    all = m.words.groups.filter((g, n) => !n || g.tables.some(shows)).concat(rest.length ? { ...REST_GROUP, tables: rest } : []);
    groupsOf.set(m.doc, all);
  }
  return all;
}

function groupOf(m               , path          )                            {
  return allGroups(m).find((g) => g.tables.includes(path[0]));
}

function ownValue(m               , id        )          {
  return Boolean(m.own && m.own.has(id));
}

function settingsHref(base        , item        )         {
  return base + (item ? "/" + encodeURIComponent(item) : "");
}

function aboutText(f              )         {
  const more = (f.words.min !== undefined && f.words.max !== undefined ? " From " + f.words.min + " to " + f.words.max + "." : "") + (f.kind === "list" ? " One per line." : "");
  return (f.text + (f.text && more && !/[.!?]$/.test(f.text) ? "." : "") + more).trim();
}

function control(m               , f              , at        )         {
  const a = ' id="' + at + '" data-set="' + esc(f.id) + '"' + (aboutText(f) ? ' aria-describedby="' + at + '-t"' : "");
  const v = f.value;
  if (v === undefined && isTable(valueAt(m.doc.root, f.path))) return '<p class="mh-empty">Removed.</p>';
  if (f.kind === "switch") return '<input class="mh-switch" type="checkbox" role="switch"' + a + (v === true ? " checked" : "") + ">";
  if (f.kind === "choice") return "<select" + a + ">" + f.options.map((o) => '<option value="' + esc(o) + '"' + (o === v ? " selected" : "") + ">" + esc(humanName(o)) + "</option>").join("") + "</select>";
  if (f.kind === "secret") {
    const set = words(v) !== "";
    const typed = m.edits.has(f.id) ? words(v) : "";
    return '<input type="password" autocomplete="new-password"' + a + ' value="' + esc(typed) + '" placeholder="' + (set && !typed ? "Hidden. Type here to change it." : "Not set") + '">';
  }
  if (f.kind === "whole" || f.kind === "number") {
    return '<input type="text" inputmode="' + ((f.words.min ?? (v instanceof TomlNum ? Number(v.raw) : 0)) < 0 ? "text" : f.kind === "whole" ? "numeric" : "decimal") + '"' + a + ' value="' + esc(v instanceof TomlNum ? v.raw : "") + '">';
  }
  if (f.kind === "color") return '<span class="mh-color"><input type="color"' + a + ' value="' + esc(words(v).toLowerCase()) + '"><code>' + esc(words(v)) + "</code></span>";
  if (f.kind === "list") {
    const rows = Array.isArray(v) ? v.map((x) => (x instanceof TomlNum ? x.raw : String(x))) : [];
    return '<textarea rows="' + Math.min(8, Math.max(2, rows.length + 1)) + '"' + a + ">\n" + esc(rows.join("\n")) + "</textarea>";
  }
  if (f.kind === "apps") return appsControl(m, f, a);
  if (f.kind === "rows") return rowsControl(m, f);
  if (f.kind === "raw") return '<textarea rows="3" spellcheck="false" class="mh-code"' + a + ">\n" + esc(v === undefined ? "" : emitValue(v)) + "</textarea>";
  if (f.kind === "long") return '<textarea rows="4"' + a + ">\n" + esc(words(v)) + "</textarea>";
  const list = f.options.length ? ' list="' + at + '-l"' : "";
  return '<input type="text" autocomplete="off"' + a + list + ' value="' + esc(words(v)) + '">' + (list ? '<datalist id="' + at + '-l">' + f.options.map((o) => '<option value="' + esc(o) + '">').join("") + "</datalist>" : "");
}

function appsControl(m               , f              , a        )         {
  const have = texts(f.value);
  const ids = m.words.apps.map((x) => x.id);
  const groups = Array.from(new Set(m.words.apps.map((x) => x.group)));
  return '<div class="mh-apps">' + groups.map((g) => "<fieldset><legend>" + esc(g) + "</legend>" + m.words.apps.filter((x) => x.group === g).map((x) =>
    '<label class="mh-tick"><input type="checkbox" data-app-of="' + esc(f.id) + '" value="' + esc(x.id) + '"' + (have.includes(x.id) ? " checked" : "") + "><span><b>" + esc(x.label) + "</b> <small>" + esc(x.text) + "</small></span></label>").join("") + "</fieldset>").join("") +
    '<label class="mh-others">Other programs, one Flathub name or address per line<textarea rows="3"' + a + ">\n" + esc(have.filter((x) => !ids.includes(x)).join("\n")) + "</textarea></label></div>";
}

function partLike(f              , row                       , part        )                        {
  return row && row[part] !== undefined ? row[part] : tables(f.value).map((r) => r[part]).find((v) => v !== undefined) ?? (f.words.entry || {})[part];
}

function isNames(v                       )          {
  return Array.isArray(v) && v.every((x) => typeof x === "string" && x.trim() === x && x !== "" && !/[,\n]/.test(x));
}

function rowsControl(m               , f              )         {
  const rows = tables(f.value);
  const keys = Array.from(new Set(rows.flatMap((r) => Object.keys(r)).concat(Object.keys(f.words.entry || {}), f.words.more || [])));
  return '<div class="mh-rows">' + rows.map((r, n) => {
    const kept = (f.words.keep || []).includes(words(r.id));
    const title = words(r.label) || words(r.name) || words(r.id) || words(r.title) || "Entry " + (n + 1);
    return '<details class="mh-row"><summary>' + esc(title) + "</summary>" + keys.map((k) => {
      const like = partLike(f, r, k);
      const text = r[k] === undefined ? "" : typeof r[k] === "string" ? words(r[k]) : isNames(r[k]) ? texts(r[k]).join(", ") : emitValue(r[k]);
      const secret = isSecret(m, f.path.concat(k), r[k]);
      const at = ' data-row-of="' + esc(f.id) + '" data-row="' + n + '" data-part="' + esc(k) + '"';
      return '<label class="mh-part">' + esc(humanName(k)) + (typeof like === "boolean" ? '<input class="mh-switch" type="checkbox" role="switch"' + at + (r[k] === true ? " checked" : "") + ">"
        : '<input type="' + (secret ? "password" : "text") + '" autocomplete="' + (secret ? "new-password" : "off") + '"' + at + ' value="' + esc(secret && text === REDACTED_VALUE ? "" : text) + '"' +
          (secret && text ? ' placeholder="Type it again"' : Array.isArray(like) && isNames(like) ? ' placeholder="Separated by commas"' : "") + (kept && ["id", "action"].includes(k) ? " readonly" : "") + ">") + "</label>";
    }).join("") + (kept ? "" : '<button class="mh-btn" type="button" data-act="row-remove" data-id="' + esc(f.id) + '" data-index="' + n + '">Remove this entry</button>') + "</details>";
  }).join("") + '<button class="mh-btn" type="button" data-act="row-add" data-id="' + esc(f.id) + '">Add an entry</button></div>';
}

function renderFieldState(m               , f              , problem = "")         {
  const edited = m.edits.has(f.id);
  const own = ownValue(m, f.id);
  return (problem ? '<span class="mh-warning" role="alert">' + esc(problem) + "</span>" : "") +
    (edited ? '<span class="mh-badge warn">Not saved</span>' : "") + (edited || problem ? '<button class="mh-link" type="button" data-act="set-undo" data-id="' + esc(f.id) + '">Undo</button>' : own ? '<span class="mh-badge">Changed by you</span>' : "") +
    (own && !edited && !m.kept.includes(f.path.join(".")) ? '<button class="mh-link" type="button" data-act="set-default" data-id="' + esc(f.id) + '">Back to default</button>' : "");
}

function details(note        )         {
  return note ? '<details class="mh-more"><summary>Details</summary><p>' + esc(note) + "</p></details>" : "";
}

let fieldCount = 0;

function renderField(m               , path          , crumb = "")         {
  const f = fieldOf(m, path);
  const at = "mh-set-" + ++fieldCount;
  const wide = ["long", "list", "apps", "rows", "raw"].includes(f.kind);
  const about = aboutText(f);
  return '<div class="mh-field' + (wide ? " wide" : "") + '" data-field="' + esc(f.id) + '"><div class="mh-about"><label for="' + at + '">' + esc(f.label) + "</label>" +
    (crumb ? "<small>" + esc(crumb) + "</small>" : "") + (about ? '<p id="' + at + '-t">' + esc(about) + "</p>" : "") + details(f.note) + "</div>" +
    '<div class="mh-control">' + control(m, f, at) + '<div class="mh-set-state" data-field-state>' + renderFieldState(m, f) + "</div></div></div>";
}

function crumbOf(m               , path          )         {
  return path.slice(0, -1).map((_p, n) => labelOf(m, path.slice(0, n + 1))).join(" › ");
}

function isFixed(m               , path          )          {
  return path.some((_p, n) => m.words.fixed.includes(pathId(path.slice(0, n + 1))));
}

function childrenOf(m               , path          )           {
  const t = path.length ? valueAt(m.doc.root, path) : m.doc.root;
  const have = isTable(t) ? Object.keys(t) : [];
  for (const [id, w] of m.words.fields) {
    const p = splitPath(id);
    if (w.type && p.length === path.length + 1 && path.every((x, n) => x === p[n] || p[n] === "*") && !have.includes(p[path.length])) have.push(p[path.length]);
  }
  for (const e of m.edits.values()) {
    const k = e.path[path.length];
    if (e.path.length > path.length && path.every((x, n) => x === e.path[n]) && !have.includes(k)) have.push(k);
  }
  const order = path.length ? valueAt(m.order, path) : m.order;
  const rank = new Map(isTable(order) ? Object.keys(order).map((k, n) => [k, n]                    ) : []);
  return have.filter((k) => !isFixed(m, path.concat(k))).sort((a, b) => (rank.get(a) ?? rank.size) - (rank.get(b) ?? rank.size));
}

function isSection(m               , path          )          {
  const e = m.edits.get(pathId(path));
  const v = e ? e.value : valueAt(m.doc.root, path);
  if (v !== undefined) return isTable(v) && !(e && !valueAt(m.doc.root, path));
  return Array.from(m.edits.values()).some((x) => x.value !== undefined && x.path.length > path.length && path.every((p, n) => p === x.path[n]));
}

function tableLink(m               , base        , path          )         {
  const n = countFields(valueAt(m.doc.root, path));
  const text = m.words.fields.get(pathId(path))?.text;
  return '<li><a class="mh-set-link" href="' + esc(settingsHref(base, pathId(path))) + '"><span><b>' + esc(labelOf(m, path)) + "</b>" + (text ? "<small>" + esc(text) + "</small>" : "") +
    '</span><small class="mh-count">' + n + (n === 1 ? " setting" : " settings") + '</small><span aria-hidden="true">›</span></a></li>';
}

const SMALL_TABLE = 8;

function renderTable(m               , base        , path          )         {
  const keys = childrenOf(m, path);
  const leaves = keys.filter((k) => !isSection(m, path.concat(k)));
  const subs = keys.filter((k) => isSection(m, path.concat(k)));
  const w = m.words.fields.get(pathId(path));
  const small = subs.filter((k) => countFields(valueAt(m.doc.root, path.concat(k))) <= SMALL_TABLE && !Object.values((valueAt(m.doc.root, path.concat(k)) || {})             ).some(isTable));
  const card = (title        , body        , act = "") => '<section class="mh-card mh-setcard">' + (title ? "<h2>" + esc(title) + act + "</h2>" : "") + body + "</section>";
  const remove = (k        ) => (w && w.add ? '<button class="mh-link" type="button" data-act="entry-remove" data-id="' + esc(pathId(path.concat(k))) + '">Remove</button>' : "");
  return (leaves.length ? card("", leaves.map((k) => renderField(m, path.concat(k))).join("")) : "") +
    small.map((k) => card(labelOf(m, path.concat(k)), childrenOf(m, path.concat(k)).map((x) => renderField(m, path.concat(k, x))).join("") || '<p class="mh-empty">Nothing is set here.</p>', remove(k))).join("") +
    (subs.length > small.length ? '<ul class="mh-set-links">' + subs.filter((k) => !small.includes(k)).map((k) => tableLink(m, base, path.concat(k))).join("") + "</ul>" : "") +
    (w && w.add ? '<form class="mh-form" data-act="entry-add" data-id="' + esc(pathId(path)) + '"><input name="name" aria-label="Name" placeholder="' + esc(w.example || "Name") + '" autocomplete="off"><button class="mh-btn" type="submit">' + esc(w.add) + "</button></form>" : "");
}

function cardsOf(m               , group        )                 {
  const known = (k        ) => valueAt(m.doc.root, splitPath(k)) !== undefined || Boolean(m.words.fields.get(pathId(splitPath(k)))?.type);
  return m.words.cards.filter((c) => c.group === group).map((c) => ({ ...c, keys: c.keys.filter(known) })).filter((c) => c.keys.length);
}

function renderCards(m               , group        , only = -1)         {
  return cardsOf(m, group).map((c, n) => (only >= 0 && only !== n ? "" : '<section class="mh-card mh-setcard"><h2>' + esc(c.label) + "</h2>" + (c.text ? '<p class="mh-doc">' + esc(c.text) + "</p>" : "") +
    (c.keys.includes("colors") ? renderPalettes(m) : "") + c.keys.filter((k) => k !== "colors").map((k) => renderField(m, splitPath(k))).join("") + "</section>")).join("");
}

function renderPalettes(m               )         {
  const now = (k        ) => words(shownValue(m, ["colors", k])).toLowerCase();
  return '<div class="mh-palettes" role="group" aria-label="Color sets">' + m.words.palettes.map((p, n) => {
    const on = Object.keys(p.colors).every((k) => words(p.colors[k]).toLowerCase() === now(k));
    return '<button type="button" data-act="palette" data-index="' + n + '" aria-pressed="' + on + '"><span class="mh-swatches" aria-hidden="true">' + ["bg", "fg", "accent", "cursor", "success", "error"].map((k) =>
      '<i style="background:' + (/^#[0-9a-f]{6}$/i.test(words(p.colors[k])) ? words(p.colors[k]) : "transparent") + '"></i>').join("") + "</span>" + esc(p.label) + "</button>";
  }).join("") + "</div>";
}

function renderSetup(m               , base        , step = -1)         {
  const start = m.words.groups[0];
  const text = (id        ) => words(shownValue(m, splitPath(id)));
  const name = text("user.name") || text("identity.fullname") || text("identity.username");
  const done = m.words.essentials.filter((k) => text(k).trim() && text(k) !== "").length, all = m.words.essentials.length;
  const cards = cardsOf(m, start.id);
  if (step >= 0 && step < cards.length) {
    return '<div class="mh-guide"><p class="mh-note">Step ' + (step + 1) + " of " + cards.length + '</p><progress max="' + cards.length + '" value="' + (step + 1) + '" aria-label="Guide"></progress></div>' + renderCards(m, start.id, step) +
      '<div class="mh-actions">' + (step ? '<button class="mh-btn" type="button" data-act="guide" data-step="' + (step - 1) + '">Back</button>' : "") +
      '<button class="mh-btn primary" type="button" data-act="guide" data-step="' + (step + 1 < cards.length ? step + 1 : -1) + '">' + (step + 1 < cards.length ? "Next" : "Finish") + "</button>" +
      (step + 1 < cards.length ? '<button class="mh-btn" type="button" data-act="guide" data-step="-1">Close the guide</button>' : "") + "</div>";
  }
  return '<section class="mh-card mh-profile"><span class="mh-avatar" aria-hidden="true">' + esc((name.trim()[0] || "M").toUpperCase()) + '</span><div><h2>' + esc(name || "Your profile") + "</h2>" +
    "<p>" + esc([text("identity.username") && "Signs in as " + text("identity.username"), text("identity.hostname") && "this machine is called " + text("identity.hostname"), text("mios.name") && "your assistant is " + text("mios.name")].filter(Boolean).join(", ")) + "</p></div>" +
    '<div class="mh-essentials"><label>' + (done === all ? "Everything important is filled in" : done + " of " + all + " important answers given") + '<progress max="' + all + '" value="' + done + '"></progress></label>' +
    '<button class="mh-btn' + (done === all ? "" : " primary") + '" type="button" data-act="guide" data-step="0">Setup guide</button></div></section>' + renderCards(m, start.id) +
    '<h2 class="mh-set-h">All settings</h2><ul class="mh-set-links">' + allGroups(m).slice(1).map((g) =>
      '<li><a class="mh-set-link" href="' + esc(settingsHref(base, g.id)) + '"><span><b>' + esc(g.label) + "</b><small>" + esc(g.text) + '</small></span><span aria-hidden="true">›</span></a></li>').join("") + "</ul>";
}

function renderGroup(m               , base        , g               )         {
  return renderCards(m, g.id) + '<h2 class="mh-set-h">' + (cardsOf(m, g.id).length ? "More" : "Settings") + '</h2><ul class="mh-set-links">' + g.tables.filter((t) => isTable(m.doc.root[t]) && childrenOf(m, [t]).length).map((t) => tableLink(m, base, [t])).join("") + "</ul>";
}

function valueText(m               , path          , v                       )         {
  return (v === undefined ? "not set" : isSecret(m, path, valueAt(m.doc.root, path)) ? (v === "" ? "not set" : "a secret") : typeof v === "boolean" ? (v ? "on" : "off") : typeof v === "string" ? v || "empty" : Array.isArray(v) && v.some(isTable) ? v.length + (v.length === 1 ? " entry" : " entries") : emitValue(v)).slice(0, 120);
}

function renderChanges(m               )         {
  const was = (e          ) => valueAt(m.doc.root, e.path);
  const say = (path          , v                       ) => valueText(m, path, v);
  const own = m.own ? Array.from(m.own.values()).filter((o) => !m.edits.has(pathId(o.path)) && valueAt(m.doc.root, o.path) !== undefined) : [];
  return '<section class="mh-card mh-setcard"><h2>Not saved yet</h2>' + (m.edits.size ? '<ul class="mh-notices">' + Array.from(m.edits.entries()).map(([id, e]) =>
    "<li><span><b>" + esc(labelOf(m, e.path)) + "</b><br><small>" + esc(crumbOf(m, e.path)) + "</small><br>" + esc(say(e.path, was(e))) + " → " + esc(say(e.path, e.value)) + '</span><button class="mh-btn" type="button" data-act="set-undo" data-id="' + esc(id) + '">Undo</button></li>').join("") + "</ul>"
    : '<p class="mh-empty">Nothing is waiting to be saved.</p>') + "</section>" +
    (m.own ? '<section class="mh-card mh-setcard"><h2>Changed by you</h2>' + (own.length ? own.slice(0, 200).map((o) => renderField(m, o.path, crumbOf(m, o.path))).join("") : '<p class="mh-empty">Every setting has its default value.</p>') + "</section>" : "");
}

const FOUND_MAX = 40;

function searchSettings(m               , query        )                                                              {
  const want = query.toLowerCase().split(/\s+/).filter(Boolean);
  const out                                                       = [];
  const walk = (t           , path          ) => {
    for (const k of Object.keys(t)) {
      const at = path.concat(k), id = pathId(at), w = m.words.fields.get(id);
      if (isFixed(m, at)) continue;
      const name = ((w && w.label) || humanName(k)).toLowerCase() + " " + k.toLowerCase();
      const rest = id.toLowerCase() + " " + ((w && w.text) || "").toLowerCase();
      const section = isTable(t[k]);
      if (want.every((x) => name.includes(x))) out.push({ path: at, rank: (w ? 0 : 2) + at.length / 10, section });
      else if (want.every((x) => name.includes(x) || rest.includes(x))) out.push({ path: at, rank: 4 + (w ? 0 : 2) + at.length / 10, section });
      if (section) walk(t[k]             , at);
    }
  };
  if (want.length) walk(m.doc.root, []);
  out.sort((a, b) => a.rank - b.rank);
  const fields = out.filter((x) => !x.section).map((x) => x.path), sections = out.filter((x) => x.section).map((x) => x.path);
  return { fields: fields.slice(0, FOUND_MAX), sections: sections.slice(0, 8), more: fields.length > FOUND_MAX };
}

function renderFound(m               , base        , query        )         {
  const r = searchSettings(m, query);
  if (!r.fields.length && !r.sections.length) return renderState("empty", "No setting is called “" + query.trim() + "”.", "Try another word.");
  return (r.fields.length ? '<section class="mh-card mh-setcard">' + r.fields.map((p) => renderField(m, p, crumbOf(m, p))).join("") + (r.more ? '<p class="mh-empty">There are more. Type another word to narrow it down.</p>' : "") + "</section>" : "") +
    (r.sections.length ? '<ul class="mh-set-links">' + r.sections.map((p) => tableLink(m, base, p)).join("") + "</ul>" : "");
}

function renderSettingsNav(m               , base        , item        )         {
  const groups = allGroups(m);
  const open = groups.find((g) => g.id === item) || (item && item !== "changes" ? groupOf(m, splitPath(item)) : undefined) || (item === "changes" ? undefined : groups[0]);
  const n = (m.own ? m.own.size : 0) + m.edits.size;
  const link = (id        , label        , on         , more = "") => '<li><a class="mh-nav-link' + (on ? " active" : "") + '" href="' + esc(settingsHref(base, id)) + '"' + (on ? ' aria-current="page"' : "") + ">" + esc(label) + more + "</a></li>";
  const list = "<ul>" + groups.map((g, i) => link(i ? g.id : "", g.label, g === open)).join("") + link("changes", "Your changes", item === "changes", n ? "<small>" + n + "</small>" : "") + "</ul>";
  return list + '<details class="mh-menu"><summary><span>' + esc(open ? open.label : "Your changes") + '</span><span class="mh-caret" aria-hidden="true">&#9662;</span></summary><div class="mh-drop">' + list + "</div></details>";
}

function renderSaveBar(m               , busy         , problems          , base        , title = "Nothing was saved.")         {
  const n = m.edits.size;
  if (!n && !problems.length) return "";
  return (problems.length ? '<div class="mh-problems" role="alert"><b>' + esc(title) + "</b><ul>" + problems.map((p) => "<li>" + esc(p) + "</li>").join("") + "</ul></div>" : "") + (!n ? "" :
    '<div class="mh-savebar"><a href="' + esc(settingsHref(base, "changes")) + '">' + n + (n === 1 ? " change" : " changes") + ' not saved</a>' +
    '<button class="mh-btn" type="button" data-act="set-undo-all"' + (busy ? " disabled" : "") + ">Undo all</button>" +
    '<button class="mh-btn primary" type="button" data-act="set-save"' + (busy ? " disabled" : "") + ">" + (busy ? "Saving..." : "Save") + "</button></div>");
}

function appliesText(m               , edits            )         {
  const when = new Map                  ();
  for (const e of edits) {
    const g = groupOf(m, e.path);
    const t = (g && g.applies) || "after the next restart of this machine";
    const name = labelOf(m, e.path);
    if (!(when.get(t) || []).includes(name)) when.set(t, (when.get(t) || []).concat(name));
  }
  return Array.from(when.entries()).map(([t, names]) => names.slice(0, 3).join(", ") + (names.length > 3 ? " and " + (names.length - 3) + " more" : "") + ": " + t + ".").join(" ");
}

function settingsPage(m               , base        , item        , query        , step        )         {
  if (query.trim()) return renderFound(m, base, query);
  const groups = allGroups(m);
  if (!groups.length) return renderTable(m, base, splitPath(item));
  if (!item || item === groups[0].id) return renderSetup(m, base, step);
  if (item === "changes") return renderChanges(m);
  const g = groups.find((x) => x.id === item);
  const note = (x                           ) => (x && x.applies ? '<p class="mh-doc">Changes here take effect ' + esc(x.applies) + ".</p>" : "");
  if (g) return '<h2 class="mh-set-title" tabindex="-1">' + esc(g.label) + "</h2>" + note(g) + renderGroup(m, base, g);
  let path = splitPath(item);
  if (path.length > 1 && !isSection(m, path)) path = path.slice(0, -1);
  if (!isTable(valueAt(m.doc.root, path))) return renderState("empty", "This setting does not exist.", "It may have been renamed. Use the search above.");
  const home = groupOf(m, path);
  return '<nav class="mh-crumbs" aria-label="You are here">' + (home ? '<a href="' + esc(settingsHref(base, home.id)) + '">' + esc(home.label) + "</a>" : "") + path.slice(0, -1).map((_p, n) =>
    '<a href="' + esc(settingsHref(base, pathId(path.slice(0, n + 1)))) + '">' + esc(labelOf(m, path.slice(0, n + 1))) + "</a>").join("") + "</nav>" +
    '<h2 class="mh-set-title" tabindex="-1">' + esc(labelOf(m, path)) + "</h2>" + note(home) + (m.words.fields.get(pathId(path))?.text ? '<p class="mh-doc">' + esc(m.words.fields.get(pathId(path))?.text) + "</p>" : "") + details(noteFor(m, pathId(path))) + renderTable(m, base, path);
}

function withPart(m               , f              , row        , part        , raw                  )            {
  const list = copyValue(f.value === undefined ? [] : f.value)               ;
  const r = list[row];
  const like = partLike(f, r, part);
  const spare = f.words.more?.includes(part) || (!(part in (f.words.entry || {})) && tables(f.value).some((x) => !(part in x)));
  if (typeof raw === "boolean") r[part] = raw;
  else if (raw === "" && isSecret(m, f.path.concat(part), r[part])) return list;
  else if (raw.trim() === "" && (spare || r[part] === undefined)) delete r[part];
  else if (like === undefined || typeof like === "string") r[part] = raw;
  else if (isNames(like)) r[part] = raw.split(",").map((x) => x.trim()).filter(Boolean);
  else r[part] = readControl({ ...f, words: { key: part }, kind: like instanceof TomlNum ? (/[.eE]/.test(like.raw) ? "number" : "whole") : "raw" }, raw, like)             ;
  return list;
}

function emptyEntry(f              )            {
  if (f.words.entry) return copyValue(f.words.entry)             ;
  const first = tables(f.value)[0] || newTable();
  return Object.assign(newTable(), Object.fromEntries(Object.keys(first).map((k) => [k, typeof first[k] === "string" ? "" : typeof first[k] === "boolean" ? false : copyValue(first[k])])));
}

function themeVars(m               )                     {
  const c = (k        ) => words(shownValue(m, ["colors", k]));
  return ([["--bg", c("bg")], ["--fg", c("fg")], ["--panel", c("accent")], ["--accent", c("cursor")], ["--ok", c("success")], ["--ok2", c("ansi_10_bright_green") || c("success")], ["--bad", c("error")],
    ["--mut", c("subtle") || c("muted")], ["--warn", c("warning")], ["--info", c("info")]]                      ).filter(([, v]) => /^#[0-9a-f]{6}$/i.test(v));
}

// ---- setpage.ts
const SIGNED_OUT = "You are signed out. Sign in to the Portal in another tab, then press Save again: your changes stay here.";

async function reason(r          )                    {
  const j = (await r.json().catch(() => ({})))                                          ;
  if (Array.isArray(j.errors) && j.errors.length) return j.errors;
  return [typeof j.error === "string" ? j.error : r.status === 429 ? "This machine is very busy. Try again in a moment." : "This machine refused it (" + r.status + ")."];
}

function serverStore(base        )                {
  const get = async (url        )                    => {
    const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
    if (r.status === 401) window.location.href = "/login";
    if (!r.ok) throw { words: await reason(r) };
    return r;
  };
  return {
    base, saved: "Saved.",
    read: async () => (await get("/portal/config")).text(),
    about: async () => {
      const j = (await (await get("/portal/config?about=1")).json())                                                                          ;
      if (typeof j.shipped !== "string" || !Array.isArray(j.own)) return null;
      return { shipped: j.shipped, own: new Map(j.own.map((o) => [pathId(o.path), { path: o.path, below: o.below === null ? undefined : parseToml("v = " + o.below).root.v }])) };
    },
    write: async (edits, check) => {
      let r          ;
      try {
        let tries = 5;
        do {
          const now = await fetch("/portal/config", { credentials: "same-origin", cache: "no-store" });
          if (now.status === 401) return [SIGNED_OUT];
          if (!now.ok) return reason(now);
          const text = await now.text();
          const wrong = check ? check(text) : [];
          if (wrong.length) return wrong;
          const mark = now.headers.get("etag");
          r = await fetch("/portal/config", { method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json", ...(mark ? { "If-Match": mark } : {}) }, body: JSON.stringify({ toml: editToml(text, edits) }) });
        } while (r.status === 412 && --tries);
      } catch (_e) {
        return ["This machine did not answer. Open the page again to see what is saved."];
      }
      if (r.ok) return [];
      if (r.status === 401) return [SIGNED_OUT];
      return reason(r);
    },
  };
}

function nameOf(el                    )         {
  return el ? el.tagName + JSON.stringify(el.dataset) + (el.getAttribute("href") || "") + (el.dataset.appOf ? (el                    ).value : "") : "";
}

function mountSettings(box             , store               , say                        )               {
  let m                       = null;
  let shipped                 = null;
  let item = "", query = "", step = -1, busy = false;
  let problems           = [];
  let title                    ;
  const wrong = new Map                                                    ();
  box.className = "mh-settings";
  box.innerHTML = '<div class="mh-set-grid"><div class="mh-set-top"><input type="search" data-set-search placeholder="Search settings" aria-label="Search settings" autocomplete="off"></div>' +
    '<nav class="mh-set-nav" aria-label="Settings"></nav><div class="mh-set-body" tabindex="-1">' + renderState("loading", "Loading the settings...") + '</div><div class="mh-set-foot"></div></div>';
  const part = (cls        ) => box.querySelector             ("." + cls)               ;
  const find = (root             , name        ) => Array.from(root.querySelectorAll             ("input,select,textarea,button,a,summary")).find((x) => nameOf(x) === name);

  const redraw = (root             , html        )       => {
    const was = root.contains(document.activeElement) ? (document.activeElement                    ) : null;
    const name = nameOf(was), field = was?.closest             ("[data-field]")?.dataset.field;
    const typed = was && was.matches("input:not([type=checkbox],[type=color]),textarea") ? [was.value, was.selectionStart, was.selectionEnd]                                           : null;
    const row = (d         ) => (d.closest             ("[data-field]")?.dataset.field || "") + "|" + Array.from(d.closest("[data-field]")?.querySelectorAll("details") || []).indexOf(d                      );
    const open = new Set(Array.from(root.querySelectorAll("[data-field] details[open]")).map(row));
    root.innerHTML = html;
    root.querySelectorAll("[data-field] details").forEach((d) => { if (open.has(row(d))) d.setAttribute("open", ""); });
    if (!was) return;
    const same = find(root, name)                                ;
    const near = field && Array.from(root.querySelectorAll             ("[data-field]")).find((x) => x.dataset.field === field)?.querySelector             (".mh-control :is(input,select,textarea,summary,button)");
    const to = same || near || (root.hasAttribute("tabindex") ? root : null);
    to?.focus({ preventScroll: true });
    if (same && typed) {
      same.value = typed[0];
      if (typed[1] !== null) same.setSelectionRange(typed[1], typed[2]);
    }
  };
  const paintFoot = ()       => {
    if (!m) return;
    redraw(part("mh-set-foot"), renderSaveBar(m, busy, problems, store.base, title));
    redraw(part("mh-set-nav"), renderSettingsNav(m, store.base, item));
  };
  const paintState = (id        )       => {
    for (const el of box.querySelectorAll             ("[data-field]")) {
      const state = m && el.dataset.field === id ? el.querySelector("[data-field-state]") : null;
      if (state && m) state.innerHTML = renderFieldState(m, fieldOf(m, splitPath(id)), wrong.get(id)?.why);
    }
  };
  const paintAll = ()       => {
    if (!m) return;
    redraw(part("mh-set-body"), settingsPage(m, store.base, item, query, step));
    for (const [id, w] of wrong) {
      const el = find(part("mh-set-body"), w.at)                                ;
      if (el) el.value = w.typed;
      paintState(id);
    }
    paintFoot();
  };
  const tint = ()       => { if (m) for (const [k, v] of themeVars(m)) document.documentElement.style.setProperty(k, v); };
  const setEdit = (path          , value                       )       => {
    if (!m) return;
    const id = pathId(path);
    if (sameValue(value, valueAt(m.doc.root, path))) m.edits.delete(id);
    else m.edits.set(id, { path, value });
    problems = [];
    title = undefined;
    if (path[0] === "colors") tint();
  };
  const take = (id        , next                             , from                   )       => {
    if (!m) return;
    const path = splitPath(id);
    try {
      const v = next();
      const bad = checkValue(fieldOf(m, path), v);
      if (bad) throw new Error(bad);
      wrong.delete(id);
      setEdit(path, v);
    } catch (e) {
      wrong.set(id, { why: (e         ).message, at: nameOf(from || null), typed: from ? from.value : "" });
    }
    paintState(id);
    paintFoot();
  };
  const load = async ()                => {
    try {
      const text = await store.read();
      const edits = m ? m.edits : new Map                  ();
      m = makeModel(text, shipped, m ? m.own : null);
      m.edits = edits;
      paintAll();
    } catch (e) {
      const why = (e                        ).words || ["Open the page again in a moment."];
      part("mh-set-body").innerHTML = renderState("error", "The settings could not be read.", why.join(" "), '<button class="mh-btn" type="button" data-act="set-again">Try again</button>');
      return;
    }
    const about = await store.about().catch(() => null);
    if (!about || !m) return;
    shipped = about.shipped ? parseToml(about.shipped) : shipped;
    m = { ...makeModel(m.doc.text, shipped, about.own), edits: m.edits };
    paintAll();
  };
  const adopt = (text        )       => { if (m) m = { ...makeModel(text, shipped, m.own), edits: m.edits }; };
  const moved = (now        , edits            )           => {
    const root = parseToml(now).root, was = (m                 ).doc.root;
    const list = edits.filter((e) => { const v = valueAt(root, e.path); return !equalValue(v, valueAt(was, e.path)) && !equalValue(v, e.value); });
    if (list.length) adopt(now);
    return list.map((e) => "“" + labelOf(m                 , e.path) + "” was changed somewhere else in the meantime, to: " + valueText(m                 , e.path, valueAt(root, e.path)) + ". Press Save again to use your value.");
  };
  const settle = async (edits            )                => {
    let late = edits;
    for (const ms of [0, 1000, 3000, 5000]) {
      if (ms) await new Promise((done) => window.setTimeout(done, ms));
      const text = await store.read().catch(() => "");
      if (!text || !m) return;
      const now = parseToml(text).root;
      late = edits.filter((e) => !equalValue(valueAt(now, e.path), e.value) && !isSecret(m                 , e.path, valueAt(now, e.path)));
      if (!late.length) return;
    }
    problems = late.map((e) => "“" + labelOf(m                 , e.path) + "”: another settings file or program on this machine decides it.");
    title = "Saved, but this stayed as it was.";
  };
  const save = async ()                => {
    if (!m || busy) return;
    const edits = Array.from(m.edits.values());
    title = undefined;
    problems = edits.filter((e) => e.value === REDACTED_VALUE).map((e) => e.path.join(".") + " holds a placeholder instead of a password.")
      .concat(Array.from(wrong, ([id, w]) => "“" + labelOf(m                 , splitPath(id)) + "”: " + w.why), checkRules(m));
    if (problems.length) { paintFoot(); return; }
    const here = part("mh-set-foot").contains(document.activeElement);
    const back = ()       => { if (here && !box.contains(document.activeElement)) (box.querySelector             ('[data-act="set-save"]') || part("mh-set-body")).focus({ preventScroll: true }); };
    busy = true;
    paintFoot();
    const note = appliesText(m, edits);
    problems = await store.write(edits, (now) => moved(now, edits));
    busy = false;
    if (problems.length) { paintAll(); back(); return; }
    for (const e of edits) if (m.edits.get(pathId(e.path)) === e) m.edits.delete(pathId(e.path));
    adopt(editToml(m.doc.text, edits.map((e) => (typeof e.value === "string" && e.value && isSecret(m                 , e.path, valueAt((m                 ).doc.root, e.path)) ? { ...e, value: REDACTED_VALUE } : e))));
    say(store.saved + " " + note);
    paintAll();
    back();
    await settle(edits);
    await load();
  };

  box.addEventListener("input", (e) => {
    const t = e.target                    ;
    if (t.matches("[data-set-search]")) { query = t.value; paintAll(); return; }
    const id = t.dataset.set;
    if (!m || t.type === "checkbox" || t.tagName === "SELECT") return;
    const row = t.dataset.rowOf;
    if (row) { take(row, () => withPart(m                 , fieldOf(m                 , splitPath(row)), Number(t.dataset.row), t.dataset.part || "", t.value), t); return; }
    if (!id) return;
    const f = fieldOf(m, splitPath(id));
    take(id, () => {
      const v = readControl(f, t.value, valueAt((m                 ).doc.root, f.path));
      const ticked = f.kind === "apps" ? Array.from(box.querySelectorAll                  ("[data-app-of]")).filter((x) => x.dataset.appOf === id && x.checked).map((x) => x.value) : [];
      return f.kind === "apps" ? ticked.concat(v            ) : v;
    }, t);
    const shown = t.parentElement && t.type === "color" ? t.parentElement.querySelector("code") : null;
    if (shown) shown.textContent = t.value;
  });
  box.addEventListener("change", (e) => {
    const t = e.target                    ;
    if (!m) return;
    const app = t.dataset.appOf, row = t.dataset.rowOf, id = t.dataset.set;
    if (app) take(app, () => { const have = (shownValue(m                 , splitPath(app)) || [])            ; return t.checked ? have.concat(t.value) : have.filter((x) => x !== t.value); });
    else if (row && t.type === "checkbox") take(row, () => withPart(m                 , fieldOf(m                 , splitPath(row)), Number(t.dataset.row), t.dataset.part || "", t.checked));
    else if (id && t.type === "checkbox") take(id, () => t.checked);
    else if (id && t.tagName === "SELECT") take(id, () => t.value);
  });
  box.addEventListener("submit", (e) => {
    const form = e.target                   ;
    e.preventDefault();
    if (!m || form.dataset.act !== "entry-add") return;
    const path = splitPath(form.dataset.id || "");
    const name = (form.elements.namedItem("name")                    ).value.trim();
    const w = m.words.fields.get(pathId(path));
    if (!new RegExp("^(?:" + (w?.names || "[A-Za-z0-9][A-Za-z0-9_.-]*") + ")$").test(name) || valueAt(m.doc.root, path.concat(name)) !== undefined) { say("Type a new name of letters, digits and hyphens, for example " + ((w && w.example) || "name") + "."); return; }
    const entry = (w && w.entry) || {};
    for (const k of Object.keys(entry)) setEdit(path.concat(name, k), entry[k]);
    paintAll();
    Array.from(box.querySelectorAll             ("[data-field]")).find((x) => (x.dataset.field || "").startsWith(pathId(path.concat(name)) + "."))?.querySelector             ("[data-set]")?.focus();
  });
  box.addEventListener("click", (e) => {
    const b = (e.target           ).closest             ("[data-act]");
    if (!m || !b) { if (b && b.dataset.act === "set-again") void load(); return; }
    const act = b.dataset.act, id = b.dataset.id || "", path = splitPath(id);
    if (act === "set-save") void save();
    else if (act === "set-undo-all") { m.edits.clear(); wrong.clear(); problems = []; title = undefined; tint(); paintAll(); }
    else if (act === "set-undo") { m.edits.delete(id); wrong.delete(id); tint(); paintAll(); }
    else if (act === "set-default") {
      const below = m.own && m.own.get(id) ? m.own.get(id)?.below : undefined;
      setEdit(path, below === REDACTED_VALUE ? undefined : below);
      wrong.delete(id);
      paintAll();
    } else if (act === "guide") { step = Number(b.dataset.step); paintAll(); box.querySelector(".mh-set-body")?.scrollIntoView({ block: "nearest" }); }
    else if (act === "palette") {
      const p = m.words.palettes[Number(b.dataset.index)];
      for (const k of Object.keys(p.colors)) setEdit(["colors", k], p.colors[k]);
      paintAll();
    } else if (act === "row-add" || act === "row-remove") {
      const f = fieldOf(m, path);
      const rows = (Array.isArray(f.value) ? f.value : [])               ;
      take(id, () => (act === "row-add" ? rows.concat(emptyEntry(f)) : rows.filter((_r, n) => n !== Number(b.dataset.index))));
      paintAll();
      const rowsOf = Array.from(box.querySelectorAll             ("[data-field]")).find((x) => x.dataset.field === id)?.querySelectorAll             ("details.mh-row");
      if (act === "row-add" && rowsOf && rowsOf.length) { rowsOf[rowsOf.length - 1].setAttribute("open", ""); rowsOf[rowsOf.length - 1].querySelector("input")?.focus(); }
    } else if (act === "entry-remove") { for (const k of Array.from(m.edits.keys())) if (k.startsWith(id + ".")) m.edits.delete(k); setEdit(path, undefined); paintAll(); }
  });
  box.addEventListener("keydown", (e) => {
    if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "s") return;
    e.preventDefault();
    if (m && m.edits.size) void save();
  });
  window.addEventListener("beforeunload", (e) => { if (m && (m.edits.size || wrong.size)) e.preventDefault(); });
  void load();
  return {
    show: (next) => {
      if (next === item && !query) return;
      item = next;
      step = -1;
      query = "";
      (box.querySelector("[data-set-search]")                    ).value = "";
      paintAll();
    },
    reload: load,
    model: () => m,
  };
}

// ---- app.ts
const RENDERERS                                                   = {
  overview: renderOverview, services: renderServices, storage: renderStorage, network: renderNetwork, logs: renderTracing, accounts: renderAccounts,
  updates: renderUpdates, files: renderFiles, models: renderModels, apps: renderApps, terminals: renderTerminals, desktops: renderDesktops,
};
const FOCUSABLE = "a[href],button,summary,select,input,[tabindex]";
const RECENT_MAX = 8;
const embedded = typeof window !== "undefined" && window.parent !== window;

function q(sel        , root             = document)                     {
  return root.querySelector(sel)                      ;
}

function store(key        , value         )         {
  try {
    if (value !== undefined) window.localStorage.setItem("mios.portal." + key, value);
    return window.localStorage.getItem("mios.portal." + key) || "";
  } catch (_e) {
    return value || "";
  }
}

function stored   (key        )             {
  try {
    const v = JSON.parse(store(key));
    return Array.isArray(v) ? v : null;
  } catch (_e) {
    return null;
  }
}

let toastEnd = 0;

function toast(text        , quiet = false)       {
  const t = q("[data-toast]");
  if (!t) return;
  t.textContent = text;
  t.classList.toggle("open", !quiet);
  window.clearTimeout(toastEnd);
  toastEnd = window.setTimeout(() => t.classList.remove("open"), Math.max(2600, text.length * 70));
}

async function getJson(url        )                                          {
  const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
  if (r.status === 401) {
    window.location.href = "/login";
    return null;
  }
  return r.ok ? ((await r.json())                           ) : null;
}

function paint(el                    , html        )       {
  if (!el || (el                                  ).mhHtml === html) return;
  const at = el.contains(document.activeElement) ? Array.from(el.querySelectorAll(FOCUSABLE)).indexOf(document.activeElement           ) : -1;
  el.innerHTML = html;
  (el                                  ).mhHtml = html;
  if (at >= 0) (el.querySelectorAll(FOCUSABLE)[at]                           )?.focus({ preventScroll: true });
}

function setStyle(boot      , px        )       {
  let el = document.getElementById("mh-style");
  if (!el) {
    el = document.createElement("style");
    el.id = "mh-style";
    document.head.appendChild(el);
  }
  const css = homeCss(px, boot.glass);
  if (el.textContent !== css) el.textContent = css;
}

function setMode(boot      , given = "")       {
  const mode = given || (embedded ? "auto" : store("mode") || boot.mode || "dark");
  const light = mode === "light" || (mode === "auto" && window.matchMedia("(prefers-color-scheme:light)").matches);
  document.documentElement.setAttribute("data-theme", light ? "light" : "dark");
  document.querySelectorAll("[data-act=mode]").forEach((b) => b.setAttribute("aria-pressed", String(b.getAttribute("data-value") === mode)));
  q("meta[name=theme-color]")?.setAttribute("content", getComputedStyle(document.body).backgroundColor);
  document.querySelectorAll("[data-home-chat] iframe").forEach((f) => tintChat(f                     ));
  document.querySelectorAll("[data-peer-frame] iframe").forEach((f) => tellPeer(f                     ));
}

function tellPeer(f                   )       {
  if (f.src) f.contentWindow?.postMessage({ mios: "mode", mode: document.documentElement.getAttribute("data-theme") }, new URL(f.src).origin);
}

function isPhone(s           )          {
  return window.matchMedia("(max-width:" + s.view.phone_max_px + "px)").matches;
}

function setDrawer(s           , open         )       {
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
  if (phone && open) side.querySelector             (".mh-nav a")?.focus();
  else if (phone && was) burger.focus();
}

function navShown(s           )          {
  return isPhone(s) ? q(".mh-shell")?.getAttribute("data-nav-open") === "true" : store("nav") !== "hidden";
}

function peerOf(s           )                                       {
  if (!s.place.host || s.place.page === (s.view.nav[0] || { id: "" }).id) return null;
  const host = findHost(s.view, s.place.host);
  return host && host.self ? null : { host };
}

function paintNav(s           )       {
  const input = q("[data-act=nav-filter]")                           ;
  const text = input ? input.value : "";
  paint(q(".mh-nav"), text.trim() ? renderNavSearch(s.view, s.place, text) : renderNav(s.view, s.place));
}

function renderChrome(s           )       {
  paintNav(s);
  paint(q("[data-host-title]"), renderHostTitle(s.view, s.place));
  paint(q(".mh-hostlist"), renderHostList(s.view, s.place));
  paint(q('[data-head="' + s.place.page + '"]'), renderHead(s.view, s.place));
  const item = s.view.nav.find((n) => n.id === s.place.page);
  const host = s.place.host ? findHost(s.view, s.place.host) : undefined;
  document.title = [item ? item.label : "", host ? host.label : "", s.view.title].filter(Boolean).join(" - ");
}

function renderPage(s           )       {
  const id = s.place.page;
  const page = q('.mh-page[data-page="' + id + '"]');
  if (peerOf(s)) { showPeer(s); return; }
  const all = MACHINE_PAGES.includes(id) && !onSelf(s.view, s.place);
  page?.toggleAttribute("data-all", all);
  const slot = q('[data-slot="' + id + '"]');
  if (id === "home") paintHome(s);
  if (id === "logs") paintLogs(s);
  if (id === "chat" && !q('[data-frame="chat"] iframe')) openFrame("chat", s.view.chat, "Loading MiOS AI...", renderChatOff(s.view));
  const fn = RENDERERS[id];
  if (!slot || !(fn || all)) return;
  const open = Array.from(slot.querySelectorAll("details[data-desktop-host]")).filter((d) => d.hasAttribute("open")).map((d) => d.getAttribute("data-desktop-host"));
  paint(slot, all ? renderMachines(s.view, id) : fn(s.view, s.samples));
  if (id === "overview") fillConfig(s);
  if (id === "models") fillSwarm(s);
  if (id === "apps") { fillServices(s); fillAppSearch(); }
  if (id === "desktops") {
    slot.querySelectorAll("details[data-desktop-host]").forEach((d) => {
      if (open.includes(d.getAttribute("data-desktop-host"))) d.setAttribute("open", "");
    });
    loadOpenDesktops(s);
  }
}

function loadOpenDesktops(s           )       {
  renderDelivery(s);
  document.querySelectorAll(".mh-page:not([hidden]) details[data-desktop-host][open]").forEach((d) => void loadDesktops(s, d.getAttribute("data-desktop-host") || ""));
}

function showPeer(s           )       {
  const peer = peerOf(s);
  const box = q("[data-peer-frame]");
  if (!peer || !box) return;
  const host = peer.host;
  const label = (s.view.nav.find((n) => n.id === s.place.page) || { label: "" }).label;
  const src = host && host.online && host.portalUp !== false && host.kind === "mios" ? frameHref(host.portal, s.place.page, window.location, s.view.suffix) : "";
  const title = q("[data-peer-title]");
  if (title) title.textContent = label;
  paint(q("[data-peer-head]"), '<span class="mh-note">' + esc(host ? host.label : s.place.host) + "</span>");
  const why = renderPeer(s.view, s.place, src);
  paint(q("[data-peer-state]"), why);
  box.hidden = Boolean(why);
  q('.mh-page[data-page="@peer"]')?.toggleAttribute("data-framed", !why);
  if (why) { loadOpenDesktops(s); return; }
  let f = box.querySelector("iframe");
  if (!f) {
    f = document.createElement("iframe");
    box.appendChild(f);
  }
  f.title = label + " on " + (host ? host.label : "");
  if (f.getAttribute("src") !== src) f.src = src;
}

function mountStatus()       {
  const sec = q('[data-keep="status"]');
  const grid = q("[data-status-grid]");
  const api = (window                                                                                ).MiosStatus;
  if (!sec || !grid || !api) return;
  api.mount({
    grid, note: q("[data-status-note]"), ver: null,
    reveal: () => { sec.hidden = false; },
    cls: { card: "mh-card", up: "", down: "down", row: "mh-status-row", name: "mh-t", dot: "mh-dot", kv: "mh-kv", meta: "mh-meta" },
  });
}

function go(s           , place       , moveFocus = true)       {
  s.place = embedded ? { ...place, host: s.view.self.name } : place;
  const filter = q("[data-act=nav-filter]")                           ;
  if (filter && moveFocus) filter.value = "";
  const open = peerOf(s) ? "@peer" : place.page;
  document.querySelectorAll(".mh-page").forEach((p) => { (p               ).hidden = p.getAttribute("data-page") !== open; });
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

let settings                                                      = null;

function openSettings(s           )       {
  const box = q("[data-settings]");
  if (!box) return;
  if (!settings) {
    const store = serverStore("");
    settings = { store, view: mountSettings(box, store, toast) };
  }
  settings.store.base = routeHref(s.place.host, "settings");
  settings.view.show(s.place.item);
}

function openFrame(name        , src        , empty        , off = "")       {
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

function askForm()                                                   {
  const form = q("form[data-act=ask]")                          ;
  const input = form ? (form.querySelector("input[name=q]")                    ) : null;
  return form && input ? { mode: (form.querySelector("input[name=mode]:checked")                    ).value, input } : null;
}

function setAskMode(s           , mode        , keep = true)       {
  const radio = q('form[data-act=ask] input[name=mode][value="' + mode + '"]')                           ;
  if (radio) radio.checked = true;
  if (keep) store("ask", mode);
  paintHome(s);
}

function paintHome(s           )       {
  const f = askForm();
  if (!f) return;
  const note = renderHomeNote(s.view, f.mode);
  paint(q("[data-home-note]"), note);
  paint(q("[data-home-more]"), renderHomeMore(s.view, s.recent));
  const ai = f.mode === "ai";
  f.input.setAttribute("aria-label", ai ? "Ask MiOS AI" : "Search the web");
  f.input.placeholder = ai ? "Ask MiOS AI" : "Search the web";
  const button = q("form[data-act=ask] button[type=submit]");
  if (button) {
    button.textContent = ai ? "Ask" : "Search";
    button.hidden = Boolean(note);
  }
}

function saveRecent(s           , add         )       {
  if (add) s.recent = [add, ...s.recent.filter((r) => r.kind !== add.kind || r.q !== add.q)].slice(0, RECENT_MAX);
  store("recent", JSON.stringify(s.recent.map((r) => (JSON.stringify(r.turns || []).length > 60000 ? { kind: r.kind, q: r.q } : r))));
  paint(q("[data-home-more]"), renderHomeMore(s.view, s.recent));
}

async function webSearch(s           , text        )                {
  const out = q("[data-home-out]");
  const chat = q("[data-home-chat]");
  if (!out) return;
  if (chat) chat.hidden = true;
  out.hidden = false;
  paint(out, renderResults({ state: "loading", q: text, results: [] }));
  saveRecent(s, { kind: "web", q: text });
  let found                                 = null;
  try {
    found = await getJson("/portal/search?format=json&q=" + encodeURIComponent(text));
  } catch (_e) {
    found = null;
  }
  const ok = Boolean(found && Array.isArray(found.results));
  const outcome                = { state: ok ? "ok" : "error", q: text, results: ok && found ? (found.results                            ) : [] };
  paint(out, renderResults(outcome));
  toast(ok ? hitsOf(outcome).length + " results" : "The web search did not answer", true);
}

function tintChat(f                   )       {
  const root = f.contentDocument && f.contentDocument.documentElement;
  if (!root) return;
  const css = getComputedStyle(document.documentElement);
  for (const [to, from] of [["--fg", "--c-text"], ["--bg", "--c-page"], ["--accent", "--c-link"]]) root.style.setProperty(to, css.getPropertyValue(from));
  root.style.colorScheme = css.colorScheme;
}

function askChat(text        , turns                 )       {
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

function submitAsk(s           )       {
  const f = askForm();
  const text = f ? f.input.value.trim() : "";
  if (!f || !text || renderHomeNote(s.view, f.mode)) return;
  if (f.mode === "web") { void webSearch(s, text); return; }
  f.input.value = "";
  saveRecent(s, { kind: "ai", q: text });
  askChat(text, []);
}

function loadFeeds(s           )       {
  const id = peerOf(s) ? "" : s.place.page;
  const then = (url        , done                                             ) => void getJson(url).then(done, () => done(null));
  if (id === "overview") then("/portal/config/status", (j) => { s.config = j || { error: true }; fillConfig(s); });
  if (id === "models") then("/portal/swarm", (j) => { s.swarm = j || { error: true }; fillSwarm(s); });
  if (id === "apps" || id === "logs") then("/portal/stats", (j) => { s.stats = j || { error: true }; fillServices(s); paintLogs(s); });
  if (id === "overview" || id === "updates") {
    then("/portal/status", (j) => {
      const nodes = (j && Array.isArray(j.nodes) ? j.nodes : [])              ;
      s.spec = nodes.find((n) => n.local) || null;
      if (s.facts) setView(s, s.facts);
      if (s.place.page === id) renderPage(s);
    });
  }
}

function fillConfig(s           )       {
  const card = q('[data-fill="config"]');
  if (!card || !s.config) return;
  const j = s.config;
  const theme = String(j.theme || "unknown");
  const kvs                           = [["User", j.user], ["Version", j.version], ["Sections", j.sections], ["Override", j.override ? "present" : "none"], ["Theme", theme]];
  paint(card, "<h2>Configuration</h2>" + (j.error ? renderState("error", "The configuration status could not be read.")
    : kvs.map(([k, v]) => '<div class="mh-kv"><b>' + esc(k) + "</b><code>" + esc(v == null ? "?" : v) + "</code></div>").join("")) +
    '<div class="mh-actions"><a class="mh-btn" href="' + esc(routeHref("", "settings")) + '">Edit in Settings</a></div>');
}

function fillSwarm(s           )       {
  const grid = q('[data-fill="swarm"]');
  if (!grid || !s.swarm) return;
  const agents = (Array.isArray(s.swarm.agents) ? s.swarm.agents : [])                                  ;
  paint(grid, s.swarm.error ? renderState("error", "The list of agents could not be read.") : agents.map((n) => {
    const live = Array.isArray(n.live_models) && n.live_models.length ? (n.live_models            ).join(", ") : String(n.model || "-");
    return '<div class="mh-card' + (n.reachable ? "" : " off") + '"><h3>' + dot(n.reachable ? "ok" : "muted") + '<span class="mh-t">' + esc(n.name) + "</span></h3>" +
      '<div class="mh-kv"><b>Models</b><code>' + esc(live) + "</code></div>" +
      '<div class="mh-meta"><span class="mh-badge">' + esc(n.lane || n.role || "node") + "</span><span>" + esc(n.reachable ? n.ms + " ms" : "off: it does not answer") + "</span></div></div>";
  }).join("") || renderState("empty", "No agents are registered."));
}

function fillServices(s           )       {
  const box = q('[data-keep="services"]');
  if (!box) return;
  const ports = new Set(tilesOf(s.view).map((t) => t.port));
  const list = (s.stats && Array.isArray(s.stats.services) ? s.stats.services : [])                                  ;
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

function logSources(s           )                     {
  if (!s.stats) return null;
  const list = (Array.isArray(s.stats.services) ? s.stats.services : [])                                  ;
  return list.filter((x) => x.kind !== "terminal").map((x) => ({ name: String(x.name), port: Number(x.port), container: String(x.container || ""), ok: Boolean(x.ok) }));
}

function paintLogs(s           )       {
  if (s.place.page !== "logs") return;
  paint(q("[data-log-pick]"), renderLogPicker(logSources(s), s.place.item));
  const box = q("[data-log]");
  if (!box || box.getAttribute("data-port") === s.place.item) return;
  box.setAttribute("data-port", s.place.item);
  void readLog(s.place.item);
}

async function readLog(port        )                {
  const box = q("[data-log]");
  paint(box, renderLog(port ? "loading" : "idle"));
  if (!port) return;
  const d = await getJson("/portal/service/" + encodeURIComponent(port)).catch(() => null);
  if (box && box.getAttribute("data-port") === port) paint(box, d ? renderLog("ok", d) : renderLog("error"));
}

function fillAppSearch()       {
  const box = q('[data-keep="appsearch"]');
  if (!box || box.childElementCount) return;
  box.innerHTML = "<h2>Installed apps</h2>" +
    '<form class="mh-form" data-act="appsearch"><input name="q" type="search" placeholder="Search installed apps (browser, htop, steam)" aria-label="Search installed apps"><button class="mh-btn" type="submit">Search</button></form>' +
    '<div class="mh-grid" data-appsearch-results style="margin-top:12px"></div>';
}

async function appSearch(query        )                {
  const out = q("[data-appsearch-results]");
  if (!out) return;
  out.innerHTML = renderState("loading", "Searching...");
  try {
    const j = await getJson("/v1/app-search?limit=12&query=" + encodeURIComponent(query));
    if (!j) throw new Error("no answer");
    const hits = (Array.isArray(j.hits) ? j.hits : [])                                  ;
    out.innerHTML = hits.length ? hits.map((a) => '<div class="mh-card"><div class="mh-meta">' + esc(a.category || "app") + "</div><h3><span class=\"mh-t\">" + esc(a.name) + "</span></h3>" +
      (a.description ? '<div class="mh-kv">' + esc(a.description) + "</div>" : "") + (a.launch ? "<code>" + esc(a.launch) + "</code>" : "") + "</div>").join("")
      : renderState("empty", "No app is called " + query + ".");
  } catch (_e) {
    out.innerHTML = renderState("error", "The app search did not answer.");
  }
}

function embedTerminal(src        , title        )       {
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

function downloadRdp(text        , name        )       {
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

function renderDelivery(s           )       {
  const box = q(".mh-page:not([hidden]) [data-delivery]");
  if (!box) return;
  const any = Object.values(s.desktops)[0];
  const choices = any ? desktopOptions(any).delivery : ["both", "app", "browser"];
  if (!choices.includes(s.delivery)) s.delivery = choices[0];
  const label                         = { both: "App and browser", app: "Default app", browser: "Browser" };
  box.innerHTML = '<span class="mh-seg" role="group" aria-label="Open sessions in">' + choices.map((c) =>
    '<button type="button" data-act="delivery" data-value="' + esc(c) + '" class="' + (c === s.delivery ? "active" : "") + '" aria-pressed="' + (c === s.delivery) + '">' + esc(label[c] || c) + "</button>").join("") + "</span>";
}

function desktopSlot(host        )                          {
  return Array.from(document.querySelectorAll             (".mh-page:not([hidden]) [data-desktop-slot]")).find((el) => el.getAttribute("data-desktop-slot") === host);
}

function devicePlatform()         {
  const nav = navigator                                                         ;
  return clientPlatform(nav.userAgent, (nav.userAgentData && nav.userAgentData.platform) || "", nav.maxTouchPoints || 0);
}

function paintDesktops(s           , host        )       {
  const slot = desktopSlot(host);
  const facts = s.desktops[host];
  if (!slot || !facts) return;
  const dv = desktopOptions(facts, window.location.origin);
  const open = s.facts ? s.facts.ssot.ide_open : undefined;
  slot.innerHTML = renderIdeTiles(ideTiles(facts, open, devicePlatform())) + renderDesktopOptions(filterDelivery(dv, s.delivery), dv.state, dv.detail);
}

function copyText(text        )          {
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

async function loadDesktops(s           , host        )                {
  if (s.pending[host]) return;
  if (s.desktops[host]) { paintDesktops(s, host); return; }
  s.pending[host] = true;
  let j                      = null;
  try {
    j = (await getJson("/portal/home/desktops?host=" + encodeURIComponent(host)))                       ;
  } catch (_e) {
    j = null;
  }
  s.pending[host] = false;
  if (j && j.object === DESKTOPS_OBJECT) {
    s.desktops[host] = j;
    renderDelivery(s);
    paintDesktops(s, host);
    return;
  }
  const slot = desktopSlot(host);
  if (slot) slot.innerHTML = renderState("error", "The desktop sessions could not be listed.", "Close this card and open it again to try once more.");
}

function confirmed(el         )          {
  const warning = el.getAttribute("data-confirm");
  return !warning || window.confirm(warning + "\n\nContinue?");
}

function closeMenus()          {
  const open = q("details.mh-menu[open]");
  if (!open) return false;
  open.removeAttribute("open");
  open.querySelector("summary")?.focus();
  return true;
}

function wire(s           )       {
  document.addEventListener("click", (e) => {
    const t = e.target           ;
    const act = t.closest("[data-act]");
    const name = act ? act.getAttribute("data-act") : "";
    const value = (act && act.getAttribute("data-value")) || "";
    if (name === "nav-toggle") { setDrawer(s, !navShown(s)); return; }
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
    if (name === "launch" && act) { if (!confirmed(act)) e.preventDefault(); return; }
    if (name === "copy") { toast(copyText(value) ? "Copied" : "Copy refused: select the text instead", true); return; }
    if (name === "ide-app" && act) {
      toast(copyText(value) ? "Command copied: paste it in the app" : "Copy the command below, then paste it in the app");
      const open = act.getAttribute("data-open") || "";
      if (open) window.location.href = open;
      return;
    }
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
  window.addEventListener("blur", () => document.querySelectorAll("details.mh-menu[open]").forEach((d) => d.removeAttribute("open")));
  document.addEventListener("submit", (e) => {
    const form = e.target                   ;
    const act = form.getAttribute("data-act");
    const input = form.querySelector("input[name=q]")                           ;
    if (act !== "ask" && act !== "appsearch") return;
    e.preventDefault();
    if (act === "ask") submitAsk(s);
    else if (input && input.value.trim()) void appSearch(input.value.trim());
  });
  document.addEventListener("input", (e) => { if ((e.target           ).getAttribute("data-act") === "nav-filter") paintNav(s); });
  document.addEventListener("change", (e) => {
    const t = e.target                    ;
    if (t.getAttribute("name") === "mode") setAskMode(s, t.value);
    if (t.getAttribute("data-act") === "log-pick") window.location.hash = routeHref(s.place.host, "logs", t.value);
  });
  document.addEventListener("toggle", (e) => {
    const d = e.target               ;
    const host = d.getAttribute && d.getAttribute("data-desktop-host");
    if (host && (d                      ).open) void loadDesktops(s, host);
  }, true);
  document.addEventListener("pointermove", (e) => {
    const chart = (e.target           ).closest ? (e.target           ).closest(".mh-chart[data-values]") : null;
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
    const d = e.data                                                                                   ;
    const chat = document.querySelector("[data-home-chat] iframe")                            ;
    const peer = document.querySelector("[data-peer-frame] iframe")                            ;
    if (!d || typeof d !== "object") return;
    if (chat && e.source === chat.contentWindow && e.origin === window.location.origin && d.mios === "turns" && Array.isArray(d.turns)) {
      const first = d.turns.find((t) => t.role === "user");
      if (first) saveRecent(s, { kind: "ai", q: String(first.content).slice(0, 200), turns: d.turns });
    }
    if (embedded && e.source === window.parent && (d.mode === "dark" || d.mode === "light")) setMode(s.boot, d.mode);
    if (!peer || e.source !== peer.contentWindow || !peerOf(s)) return;
    if (d.mios === "ready") { tellPeer(peer); peer.src = peer.src; }
    else if (d.mios === "page" && d.page !== s.place.page && s.view.nav.some((n) => n.id === d.page)) window.location.hash = routeHref(s.place.host, String(d.page));
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !closeMenus() && isPhone(s) && navShown(s)) setDrawer(s, false);
    const typing = (e.target           ).matches("input,select,textarea");
    if (e.key === "/" && !typing && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      setDrawer(s, true);
      q("[data-act=nav-filter]")?.focus();
    }
    if (e.key === "Enter" && (e.target           ).getAttribute("data-act") === "nav-filter") q(".mh-nav a")?.click();
  });
  if (!embedded) window.matchMedia("(prefers-color-scheme:light)").addEventListener("change", () => setMode(s.boot));
  window.addEventListener("resize", () => {
    const main = q("#mh-main");
    if (main && !isPhone(s)) main.inert = false;
  });
  window.addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    s.installPrompt = e                                     ;
  });
}

function setView(s           , f       )       {
  s.view = buildView(f, s.spec);
  s.view.pins = stored        ("pins") || s.view.pins;
}

async function tick(s           )                {
  window.clearTimeout(s.timer);
  const foot = q("[data-foot]");
  try {
    const j = await getJson("/portal/home.json");
    if (!j || j.object !== FACTS_OBJECT) throw new Error("no facts");
    const first = !s.facts;
    s.facts = j                    ;
    setView(s, s.facts);
    const sample = sampleOf(s.last, s.facts.ts, s.view.host);
    if (sample) s.samples = s.samples.concat(sample).slice(-120);
    if (!s.last || s.facts.ts > s.last.t) s.last = { t: s.facts.ts, h: s.view.host };
    setStyle(s.boot, s.view.phone_max_px);
    if (first) go(s, s.place, false);
    else { renderChrome(s); renderPage(s); loadFeeds(s); }
    if (foot) foot.textContent = "Updated " + new Date(s.facts.ts * 1000).toLocaleTimeString();
  } catch (_e) {
    if (foot) foot.innerHTML = renderState("error", "This Portal does not answer.", "What you see may be old. It tries again by itself.");
  }
  const every = Math.max(5, s.view.refresh_s || 15) * 1000;
  if (!document.hidden) s.timer = window.setTimeout(() => void tick(s), every);
}

function bootPortalHome()       {
  const root = document.getElementById("mh-root");
  const bootEl = document.getElementById("mh-boot");
  if (!root || !bootEl) return;
  let boot      ;
  try {
    boot = JSON.parse(bootEl.textContent || "{}")        ;
  } catch (_e) {
    return;
  }
  const view = stubView(boot);
  view.pins = stored        ("pins") || view.pins;
  const signedIn = /^https?:\/\/[^/]+\/login(\?|$)/.test(document.referrer);
  const place = startPlace(window.location.hash, window.location.pathname, store("last"), signedIn, view.nav.map((n) => n.id));
  const s            = {
    boot, view, facts: null, place, timer: 0, delivery: store("delivery") || "both", desktops: {}, pending: {},
    stats: null, config: null, swarm: null, spec: undefined, last: null, samples: [], recent: stored        ("recent") || [], installPrompt: null,
  };
  setStyle(boot, boot.phone_max_px);
  root.innerHTML = renderShell(view, place);
  if (embedded) [document.documentElement, q(".mh-shell")].forEach((el) => el?.setAttribute("data-embed", "true"));
  wire(s);
  setMode(boot);
  if (!isPhone(s)) setDrawer(s, navShown(s));
  if (window.location.pathname === "/") window.history.replaceState(null, "", routeHref(place.host, place.page, place.item));
  go(s, place, false);
  setAskMode(s, store("ask") === "ai" ? "ai" : "web", false);
  if (embedded) window.parent.postMessage({ mios: "ready" }, "*");
  else if (place.page === "home" && window.matchMedia("(pointer:fine)").matches) askForm()?.input.focus();
  const status = document.createElement("script");
  status.src = "/portal/status.js";
  status.onload = mountStatus;
  document.body.appendChild(status);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) void tick(s); });
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js", { updateViaCache: "none" }).catch(() => undefined);
  void tick(s);
}

if (typeof document !== "undefined") bootPortalHome();
})();
