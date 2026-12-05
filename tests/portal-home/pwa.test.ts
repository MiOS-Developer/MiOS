// AI-hint: Unit test for the Portal's remote-desktop additions of 5 December (owner 15:40, 16:15, 16:25): an RDP row's Tailscale Service name among its addresses, the served web apps with their addresses (service, route, else the Portal's proxy), the Portal's install link with per-platform steps and QR codes, and the notice while a changed password still waits for the IDE or Guacamole.
// AI-related: /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/ts/portal/qr.ts, /tests/fixtures/portal-home/facts.json, /tests/fixtures/portal-home/desktops.json
// AI-functions: facts, blade

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import type { DesktopFacts, Facts } from "../../usr/lib/mios/ts/portal/facts.ts";
import { desktopOptions, servedAddresses, serviceAddress } from "../../usr/lib/mios/ts/portal/desktops.ts";
import { buildView, noticesFor } from "../../usr/lib/mios/ts/portal/view.ts";
import { renderAddresses, renderDesktops, renderInstall } from "../../usr/lib/mios/ts/portal/render.ts";

const FIX = join(resolve(dirname(fileURLToPath(import.meta.url)), "../.."), "tests/fixtures/portal-home");
const facts = (): Facts => JSON.parse(readFileSync(join(FIX, "facts.json"), "utf8")) as Facts;
function blade(): DesktopFacts {
  const d = JSON.parse(readFileSync(join(FIX, "desktops.json"), "utf8"));
  return { ...d.blade, catalogue: d.catalogue };
}

test("an RDP row lists its Tailscale Service name beside the node's own address", () => {
  const d = blade();
  const gnome = d.targets.find((t) => t.entry === "gnome" && t.transport === "rdp");
  assert.ok(gnome);
  gnome.service = "rdp-gnome.tail1234.ts.net:8340";
  const opt = desktopOptions(d, "https://mios-1.tail1234.ts.net").options.find((o) => o.id === "gnome:rdp");
  assert.ok(opt);
  assert.deepEqual(opt.addresses.at(-1), { kind: "app", label: "RDP service name", value: "rdp-gnome.tail1234.ts.net:8340", tailnet: true });
  // Only an RDP row's, only a tailnet name with a port.
  for (const bad of ["rdp-gnome.example.com:8340", "rdp-gnome.tail1234.ts.net", "x y.ts.net:1"]) assert.equal(serviceAddress({ ...gnome, service: bad }), null, bad);
  assert.equal(serviceAddress({ ...gnome, transport: "vnc" }), null);
});

test("the served web apps: their service, their route, else the Portal's proxy", () => {
  const f = facts();
  f.ssot.home.served = [{ label: "Open WebUI", service: "open-webui" }, { label: "IDE (code-server)", service: "code-server" },
    { label: "Guacamole (browser desktops)", service: "guacamole" }, { label: "Cockpit", service: "cockpit" }];
  f.ssot.services.items["code-server"] = { enabled: true, routes: ["code_server"] };
  f.ssot.services.items["guacamole"] = { enabled: false, routes: ["guacamole"] };
  f.ssot.services.items["cockpit"] = { enabled: false, routes: ["cockpit"] };
  f.ssot.serve.routes.guacamole.enabled = false;                 // the owner's 04:50 choice: Guacamole only behind the Portal
  f.ssot.ports.code_server = 8900;
  const got = servedAddresses(f.ssot, "mios-1.tail1234.ts.net", "tail1234.ts.net", "https://mios-1.tail1234.ts.net/");
  assert.deepEqual(got.map((x) => [x.label, x.value]), [
    ["Open WebUI", "https://open-webui.tail1234.ts.net:8200/"],
    ["IDE (code-server)", "https://code-server.tail1234.ts.net:8900/"],
    ["Guacamole (browser desktops)", "https://mios-1.tail1234.ts.net/portal/proxy/8220/guacamole/"],
    ["Cockpit", "https://mios-1.tail1234.ts.net:8110/"],
  ]);
  assert.deepEqual(servedAddresses(f.ssot, "mios-1.tail1234.ts.net", "tail1234.ts.net", "").map((x) => x.label),
    ["Open WebUI", "IDE (code-server)", "Cockpit"], "no Portal address, no proxy link");
  f.ssot.home.served = [{ label: "Nothing", service: "no-such" }];
  assert.deepEqual(servedAddresses(f.ssot, "mios-1.tail1234.ts.net", "tail1234.ts.net", "https://p/"), []);
});

test("the Remote desktops page lists the served apps and the Portal's install link with steps and QR codes", () => {
  const f = facts();
  f.ssot.home.served = [{ label: "Open WebUI", service: "open-webui" }];
  f.app = { steps: [{ platform: "iPhone and iPad", steps: "Safari, Share, Add to Home Screen." }, { platform: "Android", steps: "Chrome, Install app." }] };
  const v = buildView(f);
  assert.equal(v.desktops.portal, "https://mios-1.tail1234.ts.net/");
  const html = renderDesktops(v);
  assert.ok(html.includes("Served on this machine") && html.includes("https://open-webui.tail1234.ts.net:8200/"));
  assert.ok(html.includes("The Portal as an app") && html.includes("<dt>Android</dt>"));
  assert.ok((html.match(/<svg class="mh-qr"/g) || []).length >= 2, "every address has its QR code");
  assert.ok(html.includes('data-act="copy" data-value="https://mios-1.tail1234.ts.net/"'));
  assert.equal(renderInstall("", f.app.steps), "", "no Portal route, nothing to install");
  assert.ok(!renderAddresses([{ kind: "browser", label: "x", value: "https://a/" + "b".repeat(300), tailnet: true }]).includes("<svg"), "too long for a QR code: none");
});

test("a changed password that still waits is said on the page", () => {
  const f = facts();
  f.credentials_pending = { code_server: { since: 1733431080, why: "connected" }, guacamole: { since: 0, why: "running" }, "x-unknown": { since: 1, why: "running" } };
  const notes = noticesFor(f, [], null).filter((n) => /password/.test(n.text));
  assert.equal(notes.length, 2);
  assert.ok(/^The IDE \(code-server\) still takes the old password \(changed at .+\): it takes the new one as soon as nobody is connected/.test(notes[0].text), notes[0].text);
  assert.ok(notes[1].text.startsWith("Guacamole (browser desktops) still takes the old password: it takes the new one at its next restart."));
  assert.deepEqual(noticesFor(facts(), [], null).filter((n) => /password/.test(n.text)), []);
});
