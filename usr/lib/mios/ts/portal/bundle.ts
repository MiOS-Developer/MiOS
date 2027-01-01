// AI-hint: Builds the MiOS Portal browser bundle usr/share/mios/portal/home.js and the Settings page as a file, usr/share/mios/configurator/mios.html, from the TypeScript modules beside it: strips the types (node:module stripTypeScriptTypes, position-preserving), drops the intra-bundle imports, export keywords and whole-line comments, refuses any other module syntax or a top-level name declared twice, and wraps the modules in one IIFE. home.js opens with const MIOS_VENDOR_STYLE: the vendor [theme.portal_style] of usr/share/mios/mios.toml at build time (vendorStyle), the fallback styles.ts withVendorStyle merges the boot data over and agent-pipe's portal_glass reads back when the installed mios.toml lacks keys. --check regenerates and diffs against the committed files (Law 8; check_portal_home_bundle).
// AI-related: /usr/share/mios/portal/home.js, /usr/lib/mios/ts/portal/app.ts, /automation/98-drift-checks.sh, /src/mios-rs/mios-tests/src/portal/build_and_launch.rs
// AI-functions: MODULES, stripTypes, bundleModule, vendorStyle, vendorStylePrelude, buildBundle, editorSeed, buildEditor, main

import { readFileSync, writeFileSync, mkdirSync, realpathSync, renameSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as nodeModule from "node:module";
import { emitValue, isTable, newTable, parseToml, pathId } from "./toml.ts";
import type { TomlTable, TomlValue } from "./toml.ts";
import { isSecret, makeModel } from "./settings.ts";
import { styleOf } from "./styles.ts";

/** Bundle order: every module imports only from modules before it. */
export const MODULES = ["facts.ts", "qr.ts", "links.ts", "desktops.ts", "view.ts", "styles.ts", "application-glyphs-generated.ts", "render.ts", "mesh.ts", "toml.ts", "settings.ts", "setpage.ts", "app.ts"];
const SRC_DIR = "usr/lib/mios/ts/portal";
const OUT = "usr/share/mios/portal/home.js";
const HEADER =
  "/* AI-hint: GENERATED -- the MiOS Portal home browser bundle, built from " + SRC_DIR + "/{" + MODULES.join(",") +
  "} by " + SRC_DIR + "/bundle.ts (types stripped, modules in one IIFE). Do not edit: regenerate with `node " + SRC_DIR +
  "/bundle.ts`; check_portal_home_bundle diffs it. */\n";

const IMPORT = /^import (type )?\{[^}]*\} from "\.\/([a-z][a-z-]*\.ts)";$/;

export function stripTypes(source: string): string {
  const strip = (nodeModule as unknown as { stripTypeScriptTypes?: (code: string, opts: { mode: string }) => string }).stripTypeScriptTypes;
  if (typeof strip !== "function") throw new Error("this runtime has no node:module stripTypeScriptTypes (Node >= 22.13 needed)");
  return strip(source, { mode: "strip" });
}

/** One module's bundle text plus the top-level names it declares. */
export function bundleModule(name: string, source: string, earlier: string[]): { text: string; names: string[] } {
  const lines = source.split("\n");
  lines.forEach((line, i) => {
    if (/^\s*import\b/.test(line)) {
      const m = IMPORT.exec(line.trim());
      if (!m) throw new Error(name + ":" + (i + 1) + ": imports must be single-line `import [type] {...} from \"./x.ts\";`");
      if (!m[1] && !earlier.includes(m[2])) throw new Error(name + ":" + (i + 1) + ": imports " + m[2] + ", which is not bundled before it");
    }
  });
  const stripped = stripTypes(source).split("\n").map((line) => (/^\s*import\b/.test(line) ? "" : line));
  const out: string[] = [];
  const names: string[] = [];
  let comment = false;
  for (const raw of stripped) {
    let line = raw.replace(/\s+$/, "");
    // Whole-line comments stay in the sources: the browser does not need them.
    const starts = /^\s*\/\*\*/.test(line);
    if (comment || starts || /^\s*\/\//.test(line)) {
      comment = (comment || starts) && !line.includes("*/");
      continue;
    }
    line = line.replace(/^export (?=(?:async )?function |const |let |class )/, "");
    if (/^\s*(?:export|import)\b/.test(line)) throw new Error(name + ": unsupported module syntax left after stripping: " + line.trim());
    const decl = /^(?:async )?function\*? ?([A-Za-z_$][\w$]*)|^(?:const|let|class) ([A-Za-z_$][\w$]*)/.exec(line);
    if (decl) names.push(decl[1] || decl[2]);
    if (line === "" && out.length && out[out.length - 1] === "") continue;
    out.push(line);
  }
  while (out.length && out[0] === "") out.shift();
  while (out.length && out[out.length - 1] === "") out.pop();
  return { text: "// ---- " + name + "\n" + out.join("\n") + "\n", names };
}

/** The Settings page as a file: the same modules with editor.ts as their entry. */
export const EDITOR_MODULES = ["facts.ts", "qr.ts", "links.ts", "styles.ts", "application-glyphs-generated.ts", "render.ts", "toml.ts", "settings.ts", "setpage.ts", "editor.ts"];
const EDITOR_OUT = "usr/share/mios/configurator/mios.html";
const SETTINGS = "usr/share/mios/mios.toml";

/** The status & goals renderer, served as GET /portal/status.js (portal_status.status_js adds RETRY_MAX_S). */
const STATUS_OUT = "usr/share/mios/portal/status.js";
const STATUS_HEADER = "/* AI-hint: GENERATED -- the MiOS Portal status & goals renderer, built from " + SRC_DIR + "/status.ts by " + SRC_DIR +
  "/bundle.ts. Do not edit: regenerate with `node " + SRC_DIR + "/bundle.ts`; check_portal_home_bundle diffs it. */\n";

/** What the file knows without a Portal: the tables of the settings file but those in [settings_page].not_in_file, without comments and secrets. */
export function editorSeed(toml: string): string {
  const m = makeModel(toml, null, null);
  const root = m.doc.root;
  const without = (root.settings_page as TomlTable).not_in_file as string[];
  const out = newTable();
  const blank = (v: TomlValue, path: string[]): TomlValue => {
    if (isTable(v)) return Object.assign(newTable(), Object.fromEntries(Object.keys(v).map((k) => [k, blank(v[k], path.concat(k))])));
    return typeof v === "string" && path.length > 1 && isSecret(m, path, v) ? "" : v;
  };
  for (const t of Object.keys(root)) if (!without.includes(t)) out[t] = blank(root[t], [t]);
  const page = out.settings_page as TomlTable;
  page.fields = (page.fields as TomlTable[]).filter((f) => !without.includes(String(f.key).split(".")[0]));
  const lines: string[] = [];
  const emit = (t: TomlTable, path: string[]): void => {
    const own = Object.keys(t).filter((k) => !isTable(t[k]));
    if (own.length && path.length) lines.push("[" + pathId(path) + "]");
    for (const k of own) {
      const v = t[k];
      lines.push(pathId([k]) + " = " + (Array.isArray(v) && v.some(isTable) ? "[\n" + v.map((x) => emitValue(x) + ",\n").join("") + "]" : emitValue(v)));
    }
    for (const k of Object.keys(t)) if (isTable(t[k])) emit(t[k] as TomlTable, path.concat(k));
  };
  emit(out, []);
  return lines.join("\n") + "\n";
}

export function buildEditor(root: string): string {
  // No "<" in the data can end or comment out its script element.
  const seed = editorSeed(readFileSync(join(root, SETTINGS), "utf8")).replace(/</g, "\\u003c");
  return "<!DOCTYPE html>\n<!-- AI-hint: The Portal's Settings page as a file, for a machine without a Portal (before an install, mios build, miosd config-server). GENERATED IN FULL from " + SETTINGS +
    " and " + SRC_DIR + "/{" + EDITOR_MODULES.join(",") + "} by " + SRC_DIR + "/bundle.ts. Do not edit: regenerate with `node " + SRC_DIR + "/bundle.ts`; check_portal_home_bundle diffs it. -->\n" +
    '<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">\n<title>MiOS Settings</title>\n</head><body><div id="ms-root"></div>\n' +
    '<script type="text/plain" id="ms-seed">\n' + seed + "</script>\n<script>\n" + buildBundle(root, EDITOR_MODULES, "") + "</script>\n</body></html>\n";
}

/** The vendor [theme.portal_style] table of a settings file, as the page reads it (styles.ts styleOf). */
export function vendorStyle(toml: string): Record<string, unknown> {
  const style = styleOf(parseToml(toml).root);
  if (!style || !Object.keys(style).length) throw new Error(SETTINGS + " has no [theme.portal_style] table");
  return style;
}

/** home.js's first line in the IIFE: the build's vendor table, one line of JSON (portal_glass._SNAPSHOT reads it back). */
export function vendorStylePrelude(root: string): string {
  const json = JSON.stringify(vendorStyle(readFileSync(join(root, SETTINGS), "utf8"))).replace(/</g, "\\u003c");
  return "const MIOS_VENDOR_STYLE = " + json + ";\n";
}

export function buildBundle(root: string, modules = MODULES, header = HEADER, prelude = modules === MODULES ? vendorStylePrelude(root) : ""): string {
  const seen = new Map<string, string>();
  const parts: string[] = [];
  modules.forEach((name, i) => {
    const source = readFileSync(join(root, SRC_DIR, name), "utf8");
    const { text, names } = bundleModule(name, source, modules.slice(0, i));
    for (const n of names) {
      if (seen.has(n)) throw new Error(name + ": top-level " + n + " is already declared in " + seen.get(n));
      seen.set(n, name);
    }
    parts.push(text);
  });
  return header + '(function () {\n"use strict";\n' + prelude + parts.join("\n") + "})();\n";
}

function main(argv: string[]): number {
  const here = dirname(fileURLToPath(import.meta.url));
  let root = resolve(here, "../../../../..");
  let check = false;
  let out = "";
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--check") check = true;
    else if (argv[i] === "--root") root = resolve(argv[++i] || ".");
    else if (argv[i] === "--out") out = resolve(argv[++i] || "");
    else {
      process.stderr.write("usage: bundle.ts [--root DIR] [--check] [--out FILE]\n");
      return 2;
    }
  }
  const files: [string, string, () => string][] = [[OUT, out || join(root, OUT), () => buildBundle(root)]];
  if (!out) files.push([EDITOR_OUT, join(root, EDITOR_OUT), () => buildEditor(root)]);
  if (!out) files.push([STATUS_OUT, join(root, STATUS_OUT), () => buildBundle(root, ["status.ts"], STATUS_HEADER)]);
  let bad = 0;
  for (const [name, target, build] of files) {
    let text: string;
    try {
      text = build();
    } catch (e) {
      process.stderr.write("[portal-home bundle] ERROR: " + (e as Error).message + "\n");
      return 1;
    }
    if (check) {
      let have = "";
      try {
        have = readFileSync(target, "utf8");
      } catch (_e) {
        have = "";
      }
      if (have !== text) bad = 1;
      (have === text ? process.stdout : process.stderr).write("[portal-home bundle] " + name + (have === text ? " matches its sources\n" : " differs from " + SRC_DIR + "/*.ts -- regenerate: node " + SRC_DIR + "/bundle.ts\n"));
      continue;
    }
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target + ".tmp", text);
    renameSync(target + ".tmp", target);
    process.stdout.write("[portal-home bundle] wrote " + target + "\n");
  }
  return bad;
}

// The module's address has no links in it, so a checkout behind a link (/root on MiOS) compares by its real path.
if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) process.exit(main(process.argv.slice(2)));
