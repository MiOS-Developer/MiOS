// AI-hint: Builds the MiOS Portal browser bundle usr/share/mios/portal/home.js and the Settings page as a file, usr/share/mios/configurator/mios.html, from the TypeScript modules beside it: strips the types (node:module stripTypeScriptTypes, position-preserving), drops the intra-bundle imports, export keywords and whole-line comments, refuses any other module syntax or a top-level name declared twice, and wraps the modules in one IIFE. --check regenerates and diffs against the committed files (Law 8; check_portal_home_bundle).
// AI-related: /usr/share/mios/portal/home.js, /usr/lib/mios/ts/portal/app.ts, /automation/98-drift-checks.sh, /tests/test-portal-home.sh
// AI-functions: MODULES, stripTypes, bundleModule, buildBundle, editorSeed, buildEditor, main

import { readFileSync, writeFileSync, mkdirSync, renameSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as nodeModule from "node:module";
import { emitValue, isTable, newTable, parseToml, pathId, valueAt } from "./toml.ts";
import type { TomlTable } from "./toml.ts";

/** Bundle order: every module imports only from modules before it. */
export const MODULES = ["facts.ts", "links.ts", "desktops.ts", "view.ts", "styles.ts", "render.ts", "toml.ts", "settings.ts", "setpage.ts", "app.ts"];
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
export const EDITOR_MODULES = ["facts.ts", "links.ts", "styles.ts", "render.ts", "toml.ts", "settings.ts", "setpage.ts", "editor.ts"];
const EDITOR_OUT = "usr/share/mios/configurator/mios.html";
const SETTINGS = "usr/share/mios/mios.toml";

/** What the file knows without a Portal: the tables [portal.settings].offline names, without comments and passwords, and their words. */
export function editorSeed(toml: string): string {
  const { root } = parseToml(toml);
  const s = valueAt(root, ["portal", "settings"]) as TomlTable;
  const offline = s.offline as string[];
  const out = newTable();
  const settings = newTable();
  for (const k of Object.keys(s)) settings[k] = s[k];
  settings.fields = (s.fields as TomlTable[]).filter((f) => offline.includes(String(f.key).split(".")[0]));
  for (const t of offline) out[t] = root[t];
  out.desktop = Object.assign(newTable(), { session: valueAt(root, ["desktop", "session"]), flatpaks: valueAt(root, ["desktop", "flatpaks"]) });
  out.portal = Object.assign(newTable(), { settings });
  out.security = Object.assign(newTable(), { secret_keys: valueAt(root, ["security", "secret_keys"]) });
  for (const p of valueAt(root, ["security", "secret_keys", "paths"]) as string[]) {
    const at = valueAt(out, p.split(".").slice(0, -1));
    if (isTable(at) && typeof at[p.split(".").pop() as string] === "string") at[p.split(".").pop() as string] = "";
  }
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
  const seed = editorSeed(readFileSync(join(root, SETTINGS), "utf8"));
  if (/<\/script/i.test(seed)) throw new Error(SETTINGS + ": a value holds </script");
  return "<!DOCTYPE html>\n<!-- AI-hint: GENERATED -- the Portal's Settings page as a file, for a machine without a Portal (before an install, mios build, miosd config-server), built from " + SRC_DIR +
    "/{" + EDITOR_MODULES.join(",") + "} and " + SETTINGS + " by " + SRC_DIR + "/bundle.ts. Do not edit: regenerate with `node " + SRC_DIR + "/bundle.ts`; check_portal_home_bundle diffs it. -->\n" +
    '<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">\n<title>MiOS Settings</title>\n</head><body><div id="ms-root"></div>\n' +
    '<script type="text/plain" id="ms-seed">\n' + seed + "</script>\n<script>\n" + buildBundle(root, EDITOR_MODULES, "") + "</script>\n</body></html>\n";
}

export function buildBundle(root: string, modules = MODULES, header = HEADER): string {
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
  return header + '(function () {\n"use strict";\n' + parts.join("\n") + "})();\n";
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

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) process.exit(main(process.argv.slice(2)));
