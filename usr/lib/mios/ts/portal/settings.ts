// AI-hint: The Settings page's model and HTML (pure strings, every value escaped), built from the settings file itself: every table and value in it is a section and a field, so a new setting appears by itself. [settings_page] adds the groups, the start page, words for people, allowed values and ranges; the comments in the shipped file explain the rest. A secret is never shown and its placeholder is never saved.
// AI-related: /usr/lib/mios/ts/portal/toml.ts, /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/ts/portal/editor.ts, /usr/share/mios/mios.toml [settings_page], /tests/test-portal-settings.sh
// AI-functions: REDACTED_VALUE, splitPath, wordsOf, makeModel, humanName, fieldOf, countFields, groupOf, searchSettings, isSecret, labelOf, readControl, checkValue, checkRules, shownValue, valueText, renderField, renderTable, renderSetup, renderGroup, renderChanges, renderFound, renderSettingsNav, renderSaveBar, appliesText, settingsPage, withPart, emptyEntry, themeVars

import { copyValue, emitValue, isTable, newTable, parseToml, pathId, TomlNum, valueAt } from "./toml.ts";
import type { TomlDoc, TomlEdit, TomlTable, TomlValue } from "./toml.ts";
import { esc, renderState } from "./render.ts";

/** What the server sends in place of every secret. */
export const REDACTED_VALUE = "<redacted>";

export interface SettingWords {
  key: string;
  label?: string;
  text?: string;
  options?: string[];
  /** Other values than the options are allowed too. */
  other?: boolean;
  /** The allowed values are the names in this table. */
  from?: string;
  min?: number;
  max?: number;
  /** A whole number may have decimals too. */
  decimal?: boolean;
  /** A list with exactly these numbers: the smallest and largest of each. */
  each?: [number, number][];
  /** Entries that stay: their shortcut or values change, but not their id and action. */
  keep?: string[];
  /** A setting the shipped file does not carry: its type. Emptied, it is taken out of the file again. */
  type?: "text" | "whole" | "number" | "switch" | "list" | "rows";
  /** A table people add entries to: the button, an example name and what a new entry holds. */
  add?: string;
  example?: string;
  entry?: TomlTable;
  /** Parts an entry can have or not. */
  more?: string[];
  /** What its names may look like, and the parts of which every entry has exactly one. */
  names?: string;
  one_of?: string[];
}

export interface SettingsGroup {
  id: string;
  label: string;
  text: string;
  applies: string;
  tables: string[];
}

interface SettingsCard {
  group: string;
  label: string;
  text: string;
  keys: string[];
}

interface SettingsChoice {
  id: string;
  label: string;
  text: string;
  group: string;
}

export interface SettingsWords {
  groups: SettingsGroup[];
  cards: SettingsCard[];
  essentials: string[];
  /** The UI level and the write tier of a path: the nearest listed path above a key decides. */
  levels: { admin: string[]; extras: string[] };
  hostTier: string[];
  fields: Map<string, SettingWords>;
  palettes: { label: string; colors: TomlTable }[];
  apps: SettingsChoice[];
  /** Only the machine's own files may set these. */
  fixed: string[];
  /** times x key stays below than (most: it may be the same; zero: 0 is always allowed). */
  rules: { key: string; times: number; than: string; most: boolean; zero: boolean }[];
}

/** What the person's own layer changed: pathId -> the value below it (undefined: there is none). */
export type OwnValues = Map<string, { path: string[]; below: TomlValue | undefined }>;

export interface SettingsModel {
  doc: TomlDoc;
  words: SettingsWords;
  notes: Map<string, string>;
  /** The shipped file's tables, for the order of things. */
  order: TomlTable;
  own: OwnValues | null;
  edits: Map<string, TomlEdit>;
  secretKeys: string[];
  secretPaths: string[];
  /** Secrets the root helper keeps: they have no lower value the page could go back to. */
  kept: string[];
}

export interface SettingField {
  id: string;
  path: string[];
  label: string;
  /** For people; note is the comment in the settings file, for those who want the details. */
  text: string;
  note: string;
  kind: "switch" | "choice" | "whole" | "number" | "text" | "long" | "secret" | "color" | "list" | "apps" | "rows" | "raw";
  value: TomlValue | undefined;
  options: string[];
  words: SettingWords;
}

/** A path from a dotted name; "quoted parts" may hold dots. */
export function splitPath(id: string): string[] {
  const out: string[] = [];
  for (const m of id.matchAll(/"((?:[^"\\]|\\.)*)"|([^."]+)/g)) out.push(m[2] !== undefined ? m[2] : String(JSON.parse('"' + m[1] + '"')));
  return out;
}

function words(v: TomlValue | undefined): string {
  return typeof v === "string" ? v : "";
}

function texts(v: TomlValue | undefined): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
}

function tables(v: TomlValue | undefined): TomlTable[] {
  return Array.isArray(v) ? v.filter(isTable) : [];
}

function numeric(v: TomlValue | undefined): number | undefined {
  return v instanceof TomlNum ? Number(v.raw) : undefined;
}

export function wordsOf(root: TomlTable): SettingsWords {
  const t = valueAt(root, ["settings_page"]);
  const s = isTable(t) ? t : newTable();
  const fields = new Map<string, SettingWords>();
  for (const f of tables(s.fields)) {
    const key = words(f.key);
    fields.set(pathId(splitPath(key)), { key, label: words(f.label), text: words(f.text), options: texts(f.options), other: f.other === true, from: words(f.from),
      min: numeric(f.min), max: numeric(f.max), decimal: f.decimal === true, names: words(f.names), more: texts(f.more), one_of: texts(f.one_of), type: words(f.type) as SettingWords["type"], keep: texts(f.keep),
      each: Array.isArray(f.each) ? f.each.map((r): [number, number] => { const [a, b] = (r as TomlValue[]).map((x) => numeric(x) as number); return [a, b]; }) : undefined, add: words(f.add), example: words(f.example), entry: isTable(f.entry) ? f.entry : undefined });
  }
  return {
    groups: tables(s.groups).map((g) => ({ id: words(g.id), label: words(g.label), text: words(g.text), applies: words(g.applies), tables: texts(g.tables) })),
    cards: tables(s.cards).map((c) => ({ group: words(c.group), label: words(c.label), text: words(c.text), keys: texts(c.keys) })),
    essentials: texts(s.essentials), fields,
    levels: { admin: texts(valueAt(s, ["levels", "admin"])), extras: texts(valueAt(s, ["levels", "extras"])) }, hostTier: texts(valueAt(s, ["tiers", "host"])),
    palettes: tables(s.palettes).map((p) => ({ label: words(p.label), colors: isTable(p.colors) ? p.colors : newTable() })),
    apps: tables(s.apps).map((a) => ({ id: words(a.id), label: words(a.label), text: words(a.text), group: words(a.group) })),
    fixed: texts(s.fixed),
    rules: tables(s.rules).map((r) => ({ key: words(r.key), times: numeric(r.times) || 1, than: words(r.than), most: r.most === true, zero: r.zero === true })),
  };
}

/** text: the settings in use. shipped: the settings file with its comments, when it is at hand. */
export function makeModel(text: string, shipped: TomlDoc | null, own: OwnValues | null): SettingsModel {
  const doc = parseToml(text);
  const secret = (k: string): string[] => texts(valueAt(doc.root, ["security", "secret_keys", k]) || (shipped ? valueAt(shipped.root, ["security", "secret_keys", k]) : undefined));
  let w = wordsOf(doc.root);
  if (!w.groups.length && shipped) w = wordsOf(shipped.root);
  return { doc, words: w, notes: shipped ? shipped.notes : doc.notes, order: shipped ? shipped.root : doc.root, own, edits: new Map(), secretKeys: secret("keys").map((k) => k.toLowerCase()),
    secretPaths: secret("paths"), kept: texts(valueAt(doc.root, ["security", "operator_tier", "values"])) };
}

const SHORT_NAMES = "ai api cpu gpu npu id ids ip url urls ui os ssh rdp vnc dns mcp vm vms usb tls http https hdr fps ram osk wsl wsl2 k3s tpm nfs lan vpn dpi pin sql json toml html css mios vllm ttl".split(" ");
const UNITS_OF: Record<string, string> = { s: "seconds", ms: "ms", px: "pixels", pct: "%", mb: "MB", gb: "GB", mib: "MiB", gib: "GiB", hz: "Hz", min: "minutes", days: "days", hours: "hours", bytes: "bytes" };

/** "expand_ms" -> "Expand (ms)" */
export function humanName(key: string): string {
  const parts = key.split(/[_\s-]+/).filter(Boolean);
  const unit = parts.length > 1 ? UNITS_OF[parts[parts.length - 1]] : undefined;
  if (unit) parts.pop();
  const text = parts.map((p) => (p === "mios" ? "MiOS" : SHORT_NAMES.includes(p.toLowerCase()) ? p.toUpperCase() : p)).join(" ");
  return (text.charAt(0).toUpperCase() + text.slice(1) || key) + (unit ? " (" + unit + ")" : "");
}

function noteFor(m: SettingsModel, id: string): string {
  const note = (m.notes.get(id) || "").replace(/^\[[^\]]*\]\s*(?:--|-|:)?\s*/, "").replace(/^AI-[a-z]+:\s*/, "").replace(/\s+/g, " ").trim();
  return note.length > 420 ? note.slice(0, note.lastIndexOf(" ", 420)) + " ..." : note;
}

export function isSecret(m: SettingsModel, path: string[], v: TomlValue | undefined): boolean {
  if (v === REDACTED_VALUE || m.secretPaths.includes(path.filter((p) => !/^\d+$/.test(p)).join("."))) return true;
  const leaf = path[path.length - 1].toLowerCase();
  return m.secretKeys.some((k) => k === leaf || k === "mios_" + leaf);
}

/** The words for a setting; a key with a * stands for the same part of every entry of a table. */
function wordsAt(m: SettingsModel, path: string[]): SettingWords | undefined {
  return m.words.fields.get(pathId(path)) || (path.length > 2 ? m.words.fields.get(pathId(path.slice(0, -2).concat("*", path[path.length - 1]))) : undefined);
}

export function labelOf(m: SettingsModel, path: string[]): string {
  const named = m.words.fields.get(pathId(path.slice(0, -1)))?.add; // an entry a person named is called just that
  return wordsAt(m, path)?.label || (named ? path[path.length - 1] : humanName(path[path.length - 1] || ""));
}

/** The value in use, with what was changed on the page and not saved yet. */
export function shownValue(m: SettingsModel, path: string[]): TomlValue | undefined {
  const e = m.edits.get(pathId(path));
  return e ? e.value : valueAt(m.doc.root, path);
}

export function fieldOf(m: SettingsModel, path: string[]): SettingField {
  const id = pathId(path);
  const w: SettingWords = wordsAt(m, path) || { key: id };
  const v = shownValue(m, path);
  const was = valueAt(m.doc.root, path);
  const like = v === undefined ? was : v;
  let options = w.options || [];
  if (w.from) {
    const t = valueAt(m.doc.root, splitPath(w.from));
    options = isTable(t) ? Object.keys(t) : options;
  }
  let kind: SettingField["kind"] = "text";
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

/** What a control holds -> the value it stands for. Throws an Error that says in words what is wrong. */
export function readControl(f: SettingField, raw: string | boolean, was: TomlValue | undefined): TomlValue | undefined {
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
    // Where an empty line or a space in front means something, every line counts as it is.
    if (!list.some((x) => typeof x === "string" && (x === "" || x !== x.trim()))) lines = lines.map((l) => l.trim()).filter(Boolean);
    else while (lines.length && !lines[lines.length - 1] && list[list.length - 1] !== "") lines.pop();
    return lines.map((l) => {
      const item = f.kind === "apps" ? l.replace(/^https?:\/\/(?:dl\.)?flathub\.org\/apps\/(?:details\/)?/i, "").split("/")[0] : l;
      if (f.kind === "apps" && !/^([a-z0-9-]+:)?[A-Za-z][\w-]*(\.[\w-]+){2,}$/.test(item)) throw new Error("“" + item + "” is no name of a program, such as org.gnome.Maps.");
      if (nums && !/^([+-]?\d+(\.\d+)?|0x[0-9A-Fa-f]+)$/.test(item)) throw new Error("“" + item + "” is not a number.");
      return nums ? new TomlNum(item) : item;
    });
  }
  if (f.kind === "color") return text.toLowerCase() === words(was).toLowerCase() ? was : text.toUpperCase();
  return f.kind === "long" ? raw.replace(/\r\n/g, "\n") : words(was) !== words(was).trim() ? raw : text; // some texts end with a space on purpose
}

/** "" or what is wrong with a value, in words. */
export function checkValue(f: SettingField, v: TomlValue | undefined): string {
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

/** A number, or a time such as "30s" or "2min" in seconds. */
function amount(v: TomlValue | undefined): number | undefined {
  const t = Array.isArray(v) ? v[v.length - 1] : v;
  const m = typeof t === "string" ? /^(\d+)\s*(s|sec|min|h)?$/.exec(t.trim()) : null;
  return m ? Number(m[1]) * (m[2] === "min" ? 60 : m[2] === "h" ? 3600 : 1) : numeric(t);
}

/** Changed settings that do not fit together, in words. */
export function checkRules(m: SettingsModel): string[] {
  const entries = Array.from(m.words.fields.values()).filter((w) => w.one_of?.length).flatMap((w) => {
    const top = splitPath(w.key);
    return childrenOf(m, top).filter((k) => isSection(m, top.concat(k)) && Array.from(m.edits.keys()).some((id) => id.startsWith(pathId(top.concat(k)) + ".")) && (w.one_of as string[]).filter((p) => words(shownValue(m, top.concat(k, p))).trim()).length !== 1)
      .map((k) => "“" + k + "” needs exactly one of these: " + (w.one_of as string[]).map((p) => labelOf(m, top.concat(k, p))).join(", ") + ".");
  });
  return entries.concat(m.words.rules.filter((r) => m.edits.has(pathId(splitPath(r.key))) || m.edits.has(pathId(splitPath(r.than)))).flatMap((r) => {
    const a = amount(shownValue(m, splitPath(r.key))), b = amount(shownValue(m, splitPath(r.than)));
    if (a === undefined || b === undefined || a * r.times < b || (r.most && a * r.times === b) || (r.zero && b === 0)) return [];
    return ["“" + labelOf(m, splitPath(r.key)) + "”" + (r.times === 1 ? "" : ", " + r.times + " times over,") + (r.most ? " must not be more than “" : " must be less than “") + labelOf(m, splitPath(r.than)) + "”."];
  }));
}

export function countFields(v: TomlValue | undefined): number {
  return isTable(v) ? Object.keys(v).reduce((n, k) => n + countFields(v[k]), 0) : 1;
}

const REST_GROUP: SettingsGroup = { id: "more", label: "Technical settings", text: "How MiOS is built and checked. Change these only when you know what they do.", applies: "", tables: [] };

const groupsOf = new WeakMap<TomlDoc, SettingsGroup[]>();

/** The groups of the sidebar; tables that no group names are in the last one. */
export function allGroups(m: SettingsModel): SettingsGroup[] {
  let all = groupsOf.get(m.doc);
  if (!all) {
    const named = new Set(m.words.groups.flatMap((g) => g.tables));
    const shows = (t: string) => isTable(m.doc.root[t]) && childrenOf(m, [t]).length > 0;
    const rest = Object.keys(m.doc.root).filter((t) => !named.has(t) && shows(t)).sort();
    all = m.words.groups.filter((g, n) => !n || g.tables.some(shows)).concat(rest.length ? { ...REST_GROUP, tables: rest } : []);
    groupsOf.set(m.doc, all);
  }
  return all;
}

export function groupOf(m: SettingsModel, path: string[]): SettingsGroup | undefined {
  return allGroups(m).find((g) => g.tables.includes(path[0]));
}

/** Is this the value of the person's own layer? */
function ownValue(m: SettingsModel, id: string): boolean {
  return Boolean(m.own && m.own.has(id));
}

function settingsHref(base: string, item: string): string {
  return base + (item ? "/" + encodeURIComponent(item) : "");
}

// ---------------------------------------------------------------- one field

/** What is said about a field, with its range and how to fill it in. */
function aboutText(f: SettingField): string {
  const more = (f.words.min !== undefined && f.words.max !== undefined ? " From " + f.words.min + " to " + f.words.max + "." : "") + (f.kind === "list" ? " One per line." : "");
  return (f.text + (f.text && more && !/[.!?]$/.test(f.text) ? "." : "") + more).trim();
}

function control(m: SettingsModel, f: SettingField, at: string): string {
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

/** The programs of the catalog to tick, and a box for any other. */
function appsControl(m: SettingsModel, f: SettingField, a: string): string {
  const have = texts(f.value);
  const ids = m.words.apps.map((x) => x.id);
  const groups = Array.from(new Set(m.words.apps.map((x) => x.group)));
  return '<div class="mh-apps">' + groups.map((g) => "<fieldset><legend>" + esc(g) + "</legend>" + m.words.apps.filter((x) => x.group === g).map((x) =>
    '<label class="mh-tick"><input type="checkbox" data-app-of="' + esc(f.id) + '" value="' + esc(x.id) + '"' + (have.includes(x.id) ? " checked" : "") + "><span><b>" + esc(x.label) + "</b> <small>" + esc(x.text) + "</small></span></label>").join("") + "</fieldset>").join("") +
    '<label class="mh-others">Other programs, one Flathub name or address per line<textarea rows="3"' + a + ">\n" + esc(have.filter((x) => !ids.includes(x)).join("\n")) + "</textarea></label></div>";
}

/** A value as this part has it somewhere: here, in another entry or in a new one. */
function partLike(f: SettingField, row: TomlTable | undefined, part: string): TomlValue | undefined {
  return row && row[part] !== undefined ? row[part] : tables(f.value).map((r) => r[part]).find((v) => v !== undefined) ?? (f.words.entry || {})[part];
}

/** A list of short names, which people separate by commas. */
function isNames(v: TomlValue | undefined): boolean {
  return Array.isArray(v) && v.every((x) => typeof x === "string" && x.trim() === x && x !== "" && !/[,\n]/.test(x));
}

/** A list of entries with the same parts: one card each. Keys of a part are in the first entry or in the description. */
function rowsControl(m: SettingsModel, f: SettingField): string {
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

/** The marks and buttons under a field: changed here, changed by the person, back to default. */
export function renderFieldState(m: SettingsModel, f: SettingField, problem = ""): string {
  const edited = m.edits.has(f.id);
  const own = ownValue(m, f.id);
  return (problem ? '<span class="mh-warning" role="alert">' + esc(problem) + "</span>" : "") +
    (edited ? '<span class="mh-badge warn">Not saved</span>' : "") + (edited || problem ? '<button class="mh-link" type="button" data-act="set-undo" data-id="' + esc(f.id) + '">Undo</button>' : own ? '<span class="mh-badge">Changed by you</span>' : "") +
    (own && !edited && !m.kept.includes(f.path.join(".")) ? '<button class="mh-link" type="button" data-act="set-default" data-id="' + esc(f.id) + '">Back to default</button>' : "");
}

/** The settings file's own comment, folded away. */
function details(note: string): string {
  return note ? '<details class="mh-more"><summary>Details</summary><p>' + esc(note) + "</p></details>" : "";
}

let fieldCount = 0;

export function renderField(m: SettingsModel, path: string[], crumb = ""): string {
  const f = fieldOf(m, path);
  const at = "mh-set-" + ++fieldCount;
  const wide = ["long", "list", "apps", "rows", "raw"].includes(f.kind);
  const about = aboutText(f);
  return '<div class="mh-field' + (wide ? " wide" : "") + '" data-field="' + esc(f.id) + '"><div class="mh-about"><label for="' + at + '">' + esc(f.label) + "</label>" +
    (crumb ? "<small>" + esc(crumb) + "</small>" : "") + (about ? '<p id="' + at + '-t">' + esc(about) + "</p>" : "") + details(f.note) + "</div>" +
    '<div class="mh-control">' + control(m, f, at) + '<div class="mh-set-state" data-field-state>' + renderFieldState(m, f) + "</div></div></div>";
}

// ---------------------------------------------------------------- pages

function crumbOf(m: SettingsModel, path: string[]): string {
  return path.slice(0, -1).map((_p, n) => labelOf(m, path.slice(0, n + 1))).join(" › ");
}

/** Part of what only the machine's own files may set? */
function isFixed(m: SettingsModel, path: string[]): boolean {
  return path.some((_p, n) => m.words.fixed.includes(pathId(path.slice(0, n + 1))));
}

function childrenOf(m: SettingsModel, path: string[]): string[] {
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
  const rank = new Map(isTable(order) ? Object.keys(order).map((k, n) => [k, n] as [string, number]) : []);
  return have.filter((k) => !isFixed(m, path.concat(k))).sort((a, b) => (rank.get(a) ?? rank.size) - (rank.get(b) ?? rank.size));
}

function isSection(m: SettingsModel, path: string[]): boolean {
  const e = m.edits.get(pathId(path));
  const v = e ? e.value : valueAt(m.doc.root, path);
  if (v !== undefined) return isTable(v) && !(e && !valueAt(m.doc.root, path));
  return Array.from(m.edits.values()).some((x) => x.value !== undefined && x.path.length > path.length && path.every((p, n) => p === x.path[n]));
}

function tableLink(m: SettingsModel, base: string, path: string[]): string {
  const n = countFields(valueAt(m.doc.root, path));
  const text = m.words.fields.get(pathId(path))?.text;
  return '<li><a class="mh-set-link" href="' + esc(settingsHref(base, pathId(path))) + '"><span><b>' + esc(labelOf(m, path)) + "</b>" + (text ? "<small>" + esc(text) + "</small>" : "") +
    '</span><small class="mh-count">' + n + (n === 1 ? " setting" : " settings") + '</small><span aria-hidden="true">›</span></a></li>';
}

const SMALL_TABLE = 8;

/** One table: its own fields, small tables in place, large ones behind a link. */
export function renderTable(m: SettingsModel, base: string, path: string[]): string {
  const keys = childrenOf(m, path);
  const leaves = keys.filter((k) => !isSection(m, path.concat(k)));
  const subs = keys.filter((k) => isSection(m, path.concat(k)));
  const w = m.words.fields.get(pathId(path));
  const small = subs.filter((k) => countFields(valueAt(m.doc.root, path.concat(k))) <= SMALL_TABLE && !Object.values((valueAt(m.doc.root, path.concat(k)) || {}) as TomlTable).some(isTable));
  const card = (title: string, body: string, act = "") => '<section class="mh-card mh-setcard">' + (title ? "<h2>" + esc(title) + act + "</h2>" : "") + body + "</section>";
  const remove = (k: string) => (w && w.add ? '<button class="mh-link" type="button" data-act="entry-remove" data-id="' + esc(pathId(path.concat(k))) + '">Remove</button>' : "");
  return (leaves.length ? card("", leaves.map((k) => renderField(m, path.concat(k))).join("")) : "") +
    small.map((k) => card(labelOf(m, path.concat(k)), childrenOf(m, path.concat(k)).map((x) => renderField(m, path.concat(k, x))).join("") || '<p class="mh-empty">Nothing is set here.</p>', remove(k))).join("") +
    (subs.length > small.length ? '<ul class="mh-set-links">' + subs.filter((k) => !small.includes(k)).map((k) => tableLink(m, base, path.concat(k))).join("") + "</ul>" : "") +
    (w && w.add ? '<form class="mh-form" data-act="entry-add" data-id="' + esc(pathId(path)) + '"><input name="name" aria-label="Name" placeholder="' + esc(w.example || "Name") + '" autocomplete="off"><button class="mh-btn" type="submit">' + esc(w.add) + "</button></form>" : "");
}

/** A group's cards with the settings this file knows. */
function cardsOf(m: SettingsModel, group: string): SettingsCard[] {
  const known = (k: string) => valueAt(m.doc.root, splitPath(k)) !== undefined || Boolean(m.words.fields.get(pathId(splitPath(k)))?.type);
  return m.words.cards.filter((c) => c.group === group).map((c) => ({ ...c, keys: c.keys.filter(known) })).filter((c) => c.keys.length);
}

function renderCards(m: SettingsModel, group: string, only = -1): string {
  return cardsOf(m, group).map((c, n) => (only >= 0 && only !== n ? "" : '<section class="mh-card mh-setcard"><h2>' + esc(c.label) + "</h2>" + (c.text ? '<p class="mh-doc">' + esc(c.text) + "</p>" : "") +
    (c.keys.includes("colors") ? renderPalettes(m) : "") + c.keys.filter((k) => k !== "colors").map((k) => renderField(m, splitPath(k))).join("") + "</section>")).join("");
}

function renderPalettes(m: SettingsModel): string {
  const now = (k: string) => words(shownValue(m, ["colors", k])).toLowerCase();
  return '<div class="mh-palettes" role="group" aria-label="Color sets">' + m.words.palettes.map((p, n) => {
    const on = Object.keys(p.colors).every((k) => words(p.colors[k]).toLowerCase() === now(k));
    return '<button type="button" data-act="palette" data-index="' + n + '" aria-pressed="' + on + '"><span class="mh-swatches" aria-hidden="true">' + ["bg", "fg", "accent", "cursor", "success", "error"].map((k) =>
      '<i style="background:' + (/^#[0-9a-f]{6}$/i.test(words(p.colors[k])) ? words(p.colors[k]) : "transparent") + '"></i>').join("") + "</span>" + esc(p.label) + "</button>";
  }).join("") + "</div>";
}

/** The start page: who this machine belongs to, how far the essentials are, and one card per topic; step >= 0 is the guide. */
export function renderSetup(m: SettingsModel, base: string, step = -1): string {
  const start = m.words.groups[0];
  const text = (id: string) => words(shownValue(m, splitPath(id)));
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

/** "common", "admin" or "extras": the longest listed path that is, or holds, this one. */
export function levelOf(m: SettingsModel, path: string[]): "common" | "admin" | "extras" {
  const id = pathId(path), has = (l: string[]) => l.some((p) => id === p || id.startsWith(p + "."));
  return has(m.words.levels.admin) ? "admin" : has(m.words.levels.extras) ? "extras" : "common";
}

/** Where a save of this setting is written. The vendor file is never one of them. */
export function tierOf(m: SettingsModel, path: string[]): "host" | "user" {
  const id = pathId(path);
  return m.words.hostTier.some((p) => id === p || id.startsWith(p + ".")) ? "host" : "user";
}

export function renderGroup(m: SettingsModel, base: string, g: SettingsGroup): string {
  const shown = g.tables.filter((t) => isTable(m.doc.root[t]) && childrenOf(m, [t]).length);
  const list = (ts: string[]) => '<ul class="mh-set-links">' + ts.map((t) => tableLink(m, base, [t])).join("") + "</ul>";
  const fold = (label: string, ts: string[]) => (ts.length ? '<details class="mh-set-fold"><summary>' + esc(label) + "</summary>" + list(ts) + "</details>" : "");
  const at = (l: string) => shown.filter((t) => levelOf(m, [t]) === l);
  return renderCards(m, g.id) + '<h2 class="mh-set-h">' + (cardsOf(m, g.id).length ? "More" : "Settings") + "</h2>" + list(at("common")) + fold("Admin settings", at("admin")) + fold("Extras", at("extras"));
}

/** A value in words; a secret is never said. */
export function valueText(m: SettingsModel, path: string[], v: TomlValue | undefined): string {
  return (v === undefined ? "not set" : isSecret(m, path, valueAt(m.doc.root, path)) ? (v === "" ? "not set" : "a secret") : typeof v === "boolean" ? (v ? "on" : "off") : typeof v === "string" ? v || "empty" : Array.isArray(v) && v.some(isTable) ? v.length + (v.length === 1 ? " entry" : " entries") : emitValue(v)).slice(0, 120);
}

/** Everything the person changed: in this visit (not saved yet) and before. */
export function renderChanges(m: SettingsModel): string {
  const was = (e: TomlEdit) => valueAt(m.doc.root, e.path);
  const say = (path: string[], v: TomlValue | undefined) => valueText(m, path, v);
  const own = m.own ? Array.from(m.own.values()).filter((o) => !m.edits.has(pathId(o.path)) && valueAt(m.doc.root, o.path) !== undefined) : [];
  return '<section class="mh-card mh-setcard"><h2>Not saved yet</h2>' + (m.edits.size ? '<ul class="mh-notices">' + Array.from(m.edits.entries()).map(([id, e]) =>
    "<li><span><b>" + esc(labelOf(m, e.path)) + "</b><br><small>" + esc(crumbOf(m, e.path)) + "</small><br>" + esc(say(e.path, was(e))) + " → " + esc(say(e.path, e.value)) + '</span><button class="mh-btn" type="button" data-act="set-undo" data-id="' + esc(id) + '">Undo</button></li>').join("") + "</ul>"
    : '<p class="mh-empty">Nothing is waiting to be saved.</p>') + "</section>" +
    (m.own ? '<section class="mh-card mh-setcard"><h2>Changed by you</h2>' + (own.length ? own.slice(0, 200).map((o) => renderField(m, o.path, crumbOf(m, o.path))).join("") : '<p class="mh-empty">Every setting has its default value.</p>') + "</section>" : "");
}

const FOUND_MAX = 40;

/** Every setting and section whose name, words or explanation hold all the words typed. */
export function searchSettings(m: SettingsModel, query: string): { fields: string[][]; sections: string[][]; more: boolean } {
  const want = query.toLowerCase().split(/\s+/).filter(Boolean);
  const out: { path: string[]; rank: number; section: boolean }[] = [];
  const walk = (t: TomlTable, path: string[]) => {
    for (const k of Object.keys(t)) {
      const at = path.concat(k), id = pathId(at), w = m.words.fields.get(id);
      if (isFixed(m, at)) continue;
      const name = ((w && w.label) || humanName(k)).toLowerCase() + " " + k.toLowerCase();
      const rest = id.toLowerCase() + " " + ((w && w.text) || "").toLowerCase();
      const section = isTable(t[k]);
      if (want.every((x) => name.includes(x))) out.push({ path: at, rank: (w ? 0 : 2) + at.length / 10, section });
      else if (want.every((x) => name.includes(x) || rest.includes(x))) out.push({ path: at, rank: 4 + (w ? 0 : 2) + at.length / 10, section });
      if (section) walk(t[k] as TomlTable, at);
    }
  };
  if (want.length) walk(m.doc.root, []);
  out.sort((a, b) => a.rank - b.rank);
  const fields = out.filter((x) => !x.section).map((x) => x.path), sections = out.filter((x) => x.section).map((x) => x.path);
  return { fields: fields.slice(0, FOUND_MAX), sections: sections.slice(0, 8), more: fields.length > FOUND_MAX };
}

export function renderFound(m: SettingsModel, base: string, query: string): string {
  const r = searchSettings(m, query);
  if (!r.fields.length && !r.sections.length) return renderState("empty", "No setting is called “" + query.trim() + "”.", "Try another word.");
  return (r.fields.length ? '<section class="mh-card mh-setcard">' + r.fields.map((p) => renderField(m, p, crumbOf(m, p))).join("") + (r.more ? '<p class="mh-empty">There are more. Type another word to narrow it down.</p>' : "") + "</section>" : "") +
    (r.sections.length ? '<ul class="mh-set-links">' + r.sections.map((p) => tableLink(m, base, p)).join("") + "</ul>" : "");
}

export function renderSettingsNav(m: SettingsModel, base: string, item: string): string {
  const groups = allGroups(m);
  const open = groups.find((g) => g.id === item) || (item && item !== "changes" ? groupOf(m, splitPath(item)) : undefined) || (item === "changes" ? undefined : groups[0]);
  const n = (m.own ? m.own.size : 0) + m.edits.size;
  const link = (id: string, label: string, on: boolean, more = "") => '<li><a class="mh-nav-link' + (on ? " active" : "") + '" href="' + esc(settingsHref(base, id)) + '"' + (on ? ' aria-current="page"' : "") + ">" + esc(label) + more + "</a></li>";
  const list = "<ul>" + groups.map((g, i) => link(i ? g.id : "", g.label, g === open)).join("") + link("changes", "Your changes", item === "changes", n ? "<small>" + n + "</small>" : "") + "</ul>";
  // A narrow page has the list behind a button.
  return list + '<details class="mh-menu"><summary><span>' + esc(open ? open.label : "Your changes") + '</span><span class="mh-caret" aria-hidden="true">&#9662;</span></summary><div class="mh-drop">' + list + "</div></details>";
}

/** The bar that follows the page while something is not saved. */
export function renderSaveBar(m: SettingsModel, busy: boolean, problems: string[], base: string, title = "Nothing was saved."): string {
  const n = m.edits.size;
  if (!n && !problems.length) return "";
  return (problems.length ? '<div class="mh-problems" role="alert"><b>' + esc(title) + "</b><ul>" + problems.map((p) => "<li>" + esc(p) + "</li>").join("") + "</ul></div>" : "") + (!n ? "" :
    '<div class="mh-savebar"><a href="' + esc(settingsHref(base, "changes")) + '">' + n + (n === 1 ? " change" : " changes") + ' not saved</a>' +
    '<button class="mh-btn" type="button" data-act="set-undo-all"' + (busy ? " disabled" : "") + ">Undo all</button>" +
    '<button class="mh-btn primary" type="button" data-act="set-save"' + (busy ? " disabled" : "") + ">" + (busy ? "Saving..." : "Save") + "</button></div>");
}

/** When the changes of these fields take effect: one sentence per group. */
export function appliesText(m: SettingsModel, edits: TomlEdit[]): string {
  const when = new Map<string, string[]>();
  for (const e of edits) {
    const g = groupOf(m, e.path);
    const t = (g && g.applies) || "after the next restart of this machine";
    const name = labelOf(m, e.path);
    if (!(when.get(t) || []).includes(name)) when.set(t, (when.get(t) || []).concat(name));
  }
  return Array.from(when.entries()).map(([t, names]) => names.slice(0, 3).join(", ") + (names.length > 3 ? " and " + (names.length - 3) + " more" : "") + ": " + t + ".").join(" ");
}

/** The page for an address: the start page, a group, "changes", or a table (an address of a field opens its table). */
export function settingsPage(m: SettingsModel, base: string, item: string, query: string, step: number): string {
  if (query.trim()) return renderFound(m, base, query);
  const groups = allGroups(m);
  if (!groups.length) return renderTable(m, base, splitPath(item));
  if (!item || item === groups[0].id) return renderSetup(m, base, step);
  if (item === "changes") return renderChanges(m);
  const g = groups.find((x) => x.id === item);
  const note = (x: SettingsGroup | undefined) => (x && x.applies ? '<p class="mh-doc">Changes here take effect ' + esc(x.applies) + ".</p>" : "");
  if (g) return '<h2 class="mh-set-title" tabindex="-1">' + esc(g.label) + "</h2>" + note(g) + renderGroup(m, base, g);
  let path = splitPath(item);
  if (path.length > 1 && !isSection(m, path)) path = path.slice(0, -1);
  if (!isTable(valueAt(m.doc.root, path))) return renderState("empty", "This setting does not exist.", "It may have been renamed. Use the search above.");
  const home = groupOf(m, path);
  return '<nav class="mh-crumbs" aria-label="You are here">' + (home ? '<a href="' + esc(settingsHref(base, home.id)) + '">' + esc(home.label) + "</a>" : "") + path.slice(0, -1).map((_p, n) =>
    '<a href="' + esc(settingsHref(base, pathId(path.slice(0, n + 1)))) + '">' + esc(labelOf(m, path.slice(0, n + 1))) + "</a>").join("") + "</nav>" +
    '<h2 class="mh-set-title" tabindex="-1">' + esc(labelOf(m, path)) + "</h2>" + note(home) + (m.words.fields.get(pathId(path))?.text ? '<p class="mh-doc">' + esc(m.words.fields.get(pathId(path))?.text) + "</p>" : "") + details(noteFor(m, pathId(path))) + renderTable(m, base, path);
}

/** The value with one part of one entry changed. A part an entry can do without is taken out when it is emptied. */
export function withPart(m: SettingsModel, f: SettingField, row: number, part: string, raw: string | boolean): TomlValue {
  const list = copyValue(f.value === undefined ? [] : f.value) as TomlTable[];
  const r = list[row];
  const like = partLike(f, r, part);
  const spare = f.words.more?.includes(part) || (!(part in (f.words.entry || {})) && tables(f.value).some((x) => !(part in x)));
  // A part that is a word in a new entry and a table in some entry (a shortcut's device: "none", a chord, or
  // { chord, ... }) takes either: text in braces is read as a table, any other text is the word itself.
  const either = typeof (f.words.entry || {})[part] === "string" && tables(f.value).some((x) => isTable(x[part]));
  const braced = either && typeof raw === "string" && raw.trim().startsWith("{");
  if (typeof raw === "boolean") r[part] = raw;
  else if (raw === "" && isSecret(m, f.path.concat(part), r[part])) return list;
  else if (raw.trim() === "" && (spare || r[part] === undefined)) delete r[part];
  else if (braced) r[part] = readControl({ ...f, words: { key: part }, kind: "raw" }, raw, like) as TomlValue;
  else if (either) r[part] = raw.trim();
  else if (like === undefined || typeof like === "string") r[part] = raw;
  else if (isNames(like)) r[part] = raw.split(",").map((x) => x.trim()).filter(Boolean);
  else r[part] = readControl({ ...f, words: { key: part }, kind: like instanceof TomlNum ? (/[.eE]/.test(like.raw) ? "number" : "whole") : "raw" }, raw, like) as TomlValue;
  return list;
}

export function emptyEntry(f: SettingField): TomlTable {
  if (f.words.entry) return copyValue(f.words.entry) as TomlTable;
  const first = tables(f.value)[0] || newTable();
  return Object.assign(newTable(), Object.fromEntries(Object.keys(first).map((k) => [k, typeof first[k] === "string" ? "" : typeof first[k] === "boolean" ? false : copyValue(first[k])])));
}

/** The page's own colors are [colors] of the settings file: the same roles the Portal's server sends with its pages. */
export function themeVars(m: SettingsModel): [string, string][] {
  const c = (k: string) => words(shownValue(m, ["colors", k]));
  return ([["--bg", c("bg")], ["--fg", c("fg")], ["--panel", c("accent")], ["--accent", c("cursor")], ["--ok", c("success")], ["--ok2", c("ansi_10_bright_green") || c("success")], ["--bad", c("error")],
    ["--mut", c("subtle") || c("muted")], ["--warn", c("warning")], ["--info", c("info")]] as [string, string][]).filter(([, v]) => /^#[0-9a-f]{6}$/i.test(v));
}
