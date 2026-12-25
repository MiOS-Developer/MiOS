// AI-hint: Makes a small stand-in browser release (update archive, checksums, version list) and reads a built package back: every file's hash and the entries of its jar.
// AI-related: src/mios-rs/mios-tests/src/portal/windows_pack.rs, usr/libexec/mios/mios-portal-winpack
// Usage: node windows_pack.js make|look, with a JSON request on standard input.
const fs = require("fs"), path = require("path"), zlib = require("zlib");
const sha = data => require("crypto").createHash("sha256").update(data).digest("hex");
const u16 = (...n) => Buffer.concat(n.map(v => { const b = Buffer.alloc(2); b.writeUInt16LE(v); return b; }));
const u32 = (...n) => Buffer.concat(n.map(v => { const b = Buffer.alloc(4); b.writeUInt32LE(v); return b; }));
const be32 = (...n) => Buffer.concat(n.map(v => { const b = Buffer.alloc(4); b.writeUInt32BE(v); return b; }));
const ask = JSON.parse(fs.readFileSync(0, "utf8"));
const write = (file, data) => { fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, data); };

function png(width, height) {
  const chunk = (kind, data) => { const body = Buffer.concat([Buffer.from(kind), data]); return Buffer.concat([be32(data.length), body, be32(zlib.crc32(body))]); };
  const row = Buffer.concat([Buffer.from([0]), Buffer.alloc(width * 4, Buffer.from([255, 113, 57, 255]))]);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", Buffer.concat([be32(width, height), Buffer.from([8, 6, 0, 0, 0])])),
    chunk("IDAT", zlib.deflateSync(Buffer.alloc(row.length * height, row))), chunk("IEND", Buffer.alloc(0))]);
}

const FTL = `# upstream brand

-brand-shorter-name = Firefox
-brand-short-name = Firefox
-brand-shortcut-name = Firefox
-brand-full-name = Mozilla Firefox
-brand-product-name = Firefox
-vendor-short-name = Mozilla
trademarkInfo = Firefox and the Firefox logos are trademarks.
`;
// The pref names the official branding file defines; the values are placeholders.
const PREFS = ["startup.homepage_override_url", "startup.homepage_welcome_url", "startup.homepage_welcome_url.additional", "app.update.interval",
  "app.update.promptWaitTime", "app.update.url.manual", "app.update.url.details", "app.releaseNotesURL", "app.releaseNotesURL.aboutDialog",
  "app.releaseNotesURL.prompt", "app.update.checkInstallTime.days", "app.update.badgeWaitTime", "devtools.selfxss.count"];
const INI = `; This file is not used. If you modify it and want the application to use
; your modifications, move it under the browser/ subdirectory and start with
; the "-app /path/to/browser/application.ini" argument.
[App]
Vendor=Mozilla
Name=Firefox
RemotingName=firefox
Version=1.0
BuildID=20200101000000
SourceRepository=https://upstream.example/src
ID={00000000-0000-0000-0000-000000000000}

[Gecko]
MinVersion=1.0
MaxVersion=1.0

[XRE]
EnableProfileMigrator=1

[Crash Reporter]
Enabled=1
ServerURL=https://upstream.example/submit

[AppUpdate]
URL=https://upstream.example/update.xml
`;
const CSS = `/* upstream */

@import url("chrome://browser/skin/a.css");
@import url("chrome://browser/skin/b.css");

:root,
body {
  height: 100%;
}
`;

// Name, content and whether it is deflated, in file order.
function entries(extraPref) {
  const prefs = [...PREFS, ...(extraPref ? [extraPref] : [])].map(name => `pref("${name}", 1);\n`).join("");
  const art = "chrome/browser/content/branding/";
  return [
    ["chrome/browser/content/browser/browser.js", "// untouched, deflated\n".repeat(200), true],
    ["localization/en-US/branding/brand.ftl", FTL],
    ["localization/de/branding/brand.ftl", FTL, true],
    ["chrome/en-US/locale/branding/brand.properties", "\nbrandShorterName=Firefox\nbrandShortName=Firefox\nbrandFullName=Mozilla Firefox\n"],
    ["defaults/preferences/firefox-branding.js", prefs],
    ["chrome/browser/skin/classic/browser/browser-shared.css", CSS, true],
    [art + "icon16.png", png(16, 16)], [art + "icon32.png", png(32, 32)], [art + "about.png", png(30, 20)],
    [art + "about-logo.svg", '<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><circle r="9"/></svg>'],
    [art + "about-wordmark.svg", '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 172 42"><path d="M0 0"/></svg>'],
    [art + "aboutDialog.css", "#rightBox { margin: 0 }\n"],
    [art + "document.ico", "\0\0\x01\0upstream-ico"],
    ["modules/untouched.sys.mjs", "export const x = 1;\n"],
    ["res/untouched.bin", Buffer.alloc(16384, Buffer.from([...Array(256).keys()])), true],
  ];
}

// A plain zip, or the optimized layout: length to read ahead (three entries), directory, end record, entries.
function jar(rows, optimized) {
  const locals = [], central = [];
  let at = 0;
  for (const [name, content, deflated] of rows) {
    const data = Buffer.from(content), packed = deflated ? zlib.deflateRawSync(data) : data;
    const head = Buffer.concat([u16(20, 0, deflated ? 8 : 0, 0, 0x5021), u32(zlib.crc32(data), packed.length, data.length), u16(name.length, 0)]);
    locals.push(Buffer.concat([Buffer.from("PK\x03\x04"), head, Buffer.from(name), packed]));
    central.push({ at, row: start => Buffer.concat([Buffer.from("PK\x01\x02"), u16(0x314), head, u16(0, 0, 0), u32(0x1800000, start), Buffer.from(name)]) });
    at += locals[locals.length - 1].length;
  }
  const directory = shift => Buffer.concat(central.map(entry => entry.row(entry.at + shift)));
  const size = directory(0).length, body = Buffer.concat(locals);
  const end = start => Buffer.concat([Buffer.from("PK\x05\x06"), u16(0, 0, rows.length, rows.length), u32(size, start), u16(0)]);
  if (!optimized) return Buffer.concat([body, directory(0), end(at)]);
  const shift = 4 + size + 22;
  return Buffer.concat([u32(shift + central[3].at), directory(shift), end(4), body]);
}

function make({ dir, app, version, archive, omit, optimized, extra_pref, wrong_sum, no_versions }) {
  const files = [
    ["updatev3.manifest", 'type "complete"\nadd "firefox.exe"\n'], [app + ".exe", "MZ synthetic executable"], ["application.ini", INI],
    ["defaults/pref/channel-prefs.js", '/* upstream */\n\npref("app.update.channel", "release");\n'], ["omni.ja", jar(entries())],
    ["browser/omni.ja", jar(entries(extra_pref), optimized)], ["xul.dll", require("crypto").randomBytes(4096)], ...omit.map(name => [name, "upstream " + name]),
  ].map(([name, data]) => [name, Buffer.from(data)]);
  const blobs = [], index = [];
  let at = 8;
  for (const [name, data] of files) {
    write(path.join(dir, "upstream", name), data);
    const packed = require("child_process").execFileSync("xz", ["-c"], { input: data });
    blobs.push(packed);
    index.push(be32(at, packed.length, 0o644), Buffer.from(name + "\0"));
    at += packed.length;
  }
  const table = Buffer.concat(index);
  const mar = Buffer.concat([Buffer.from("MAR1"), be32(at), ...blobs, be32(table.length), table]);
  const release = path.join(dir, "archive/releases", version);
  write(path.join(release, archive), mar);
  write(path.join(release, "SHA256SUMS"), `${sha("x")}  linux-x86_64/other.tar.xz\n${sha(wrong_sum ? "something else" : mar)}  ${archive}\n`);
  fs.mkdirSync(path.join(dir, "versions"));
  if (!no_versions) write(path.join(dir, "versions/firefox_versions.json"), JSON.stringify({ LATEST_FIREFOX_VERSION: version }));
}

function read(data) {
  const optimized = data.toString("latin1", 4, 8) === "PK\x01\x02", rows = [];
  let at = optimized ? 4 : data.readUInt32LE(data.lastIndexOf("PK\x05\x06") + 16);
  const end = optimized ? data.length : at;
  for (; data.toString("latin1", at, at + 4) === "PK\x01\x02"; at += 46 + data.readUInt16LE(at + 28) + data.readUInt16LE(at + 30) + data.readUInt16LE(at + 32))
    rows.push({ name: data.toString("utf8", at + 46, at + 46 + data.readUInt16LE(at + 28)), method: data.readUInt16LE(at + 10),
      crc: data.readUInt32LE(at + 16), packed: data.readUInt32LE(at + 20), size: data.readUInt32LE(at + 24), at: data.readUInt32LE(at + 42) });
  rows.sort((a, b) => a.at - b.at);
  rows.forEach((row, i) => {
    const start = row.at + 30 + data.readUInt16LE(row.at + 26) + data.readUInt16LE(row.at + 28), packed = data.subarray(start, start + row.packed);
    const payload = row.method ? zlib.inflateRawSync(packed) : packed;
    if (zlib.crc32(payload) !== row.crc || payload.length !== row.size) throw new Error(row.name + " is damaged");
    row.span = sha(data.subarray(row.at, i + 1 < rows.length ? rows[i + 1].at : end));
    row.sha = sha(payload);
    row.text = payload.toString("utf8");
    if (row.name.endsWith(".png")) row.box = [payload.readUInt32BE(16), payload.readUInt32BE(20)];
  });
  return { ahead: optimized ? data.readUInt32LE(0) : null, order: rows.map(row => row.name), entries: Object.fromEntries(rows.map(row => [row.name, row])) };
}

function look({ dir, jar }) {
  const files = {};
  for (const name of fs.readdirSync(dir, { recursive: true }).sort())
    if (!fs.statSync(path.join(dir, name)).isDirectory()) files[name] = sha(fs.readFileSync(path.join(dir, name)));
  process.stdout.write(JSON.stringify({ files, ...(jar ? read(fs.readFileSync(path.join(dir, jar))) : {}) }));
}

({ make, look })[process.argv[2]](ask);
