// AI-hint: Unit test for the Portal's QR encoder (usr/lib/mios/ts/portal/qr.ts): every version 1-10 and every mask gives module for module what the reference encoder (python3-qrcode, byte mode, error correction M) gives; too long a text gives none; the SVG carries a quiet zone and escapes its label.
// AI-related: /usr/lib/mios/ts/portal/qr.ts, /tests/portal-home/home.test.ts
// AI-functions: reference

import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";

import { qrMatrix, qrSvg } from "../../usr/lib/mios/ts/portal/qr.ts";

const PY = `
import json, sys
import qrcode, qrcode.util
out = []
for text, ver, mask in json.load(sys.stdin):
    q = qrcode.QRCode(version=ver, error_correction=qrcode.constants.ERROR_CORRECT_M, border=0, mask_pattern=mask)
    q.add_data(qrcode.util.QRData(text.encode(), mode=qrcode.util.MODE_8BIT_BYTE))
    q.make(fit=False)
    out.append(["".join("1" if c else "0" for c in row) for row in q.get_matrix()])
json.dump(out, sys.stdout)
`;

function reference(cases: [string, number, number][]): boolean[][][] | null {
  const r = spawnSync("python3", ["-I", "-c", PY], { input: JSON.stringify(cases), encoding: "utf8", maxBuffer: 64 << 20 });
  if (r.status !== 0) return null;
  return (JSON.parse(r.stdout) as string[][]).map((m) => m.map((row) => Array.from(row, (c) => c === "1")));
}

test("every version and mask matches the reference encoder module for module", (t) => {
  const texts = ["https://mios-b550.taildd86d0.ts.net/", "x", "https://mios-b550.taildd86d0.ts.net/portal/desktop?c=bWlvc0BtaW9zLWI1NTAAYwBkZWZhdWx0",
    "rdp-gnome.taildd86d0.ts.net:8340", "https://mios-b550.taildd86d0.ts.net/portal/proxy/8220/guacamole/#/client/" + "Z".repeat(60) + "?token=" + "a".repeat(40)];
  for (let n = 1; n <= 10; n++) texts.push("u".repeat([5, 20, 40, 60, 80, 100, 120, 150, 175, 205][n - 1]));
  const cases: [string, number, number][] = [];
  for (const text of texts) {
    const m = qrMatrix(text, 0);
    assert.ok(m, text);
    for (let mask = 0; mask < 8; mask++) cases.push([text, ((m as boolean[][]).length - 17) / 4, mask]);
  }
  const want = reference(cases);
  if (!want) { t.skip("python3-qrcode is not installed here"); return; }
  const versions = new Set(cases.map((c) => c[1]));
  for (let v = 1; v <= 10; v++) assert.ok(versions.has(v), "version " + v + " is tested");
  cases.forEach(([text, ver, mask], i) => assert.deepEqual(qrMatrix(text, mask), want[i], `${text.slice(0, 30)} v${ver} mask ${mask}`));
});

test("the chosen mask is one of the eight and too long a text has no code", () => {
  const auto = qrMatrix("https://mios-b550.taildd86d0.ts.net/");
  assert.ok(auto && [0, 1, 2, 3, 4, 5, 6, 7].some((m) => JSON.stringify(qrMatrix("https://mios-b550.taildd86d0.ts.net/", m)) === JSON.stringify(auto)));
  assert.equal(qrMatrix("u".repeat(214)), null);
  assert.equal(qrSvg("u".repeat(214), "x"), "");
});

test("the SVG has a quiet zone of four modules and an escaped label", () => {
  const svg = qrSvg("https://a/", 'Portal "install" <link>');
  const size = (qrMatrix("https://a/") as boolean[][]).length;
  assert.ok(svg.includes('viewBox="0 0 ' + (size + 8) + " " + (size + 8) + '"'));
  assert.ok(svg.includes('aria-label="Portal &quot;install&quot; &lt;link&gt;"'));
  assert.ok(!/M[0-3] |M\d+ [0-3]h/.test(svg), "no module inside the quiet zone");
});
