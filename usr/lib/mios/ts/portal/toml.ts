// AI-hint: TOML for the Settings page: reads a settings file into tables with the place and the comment of every value, and changes single values in the text so that everything else (order, comments, numbers as written) stays as it was. Numbers and dates keep their written form: a 1.0 never comes back as a 1.
// AI-related: /usr/lib/mios/ts/portal/settings.ts, /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/ts/portal/editor.ts, /tests/test-portal-settings.sh
// AI-functions: TomlNum, newTable, isTable, pathId, parseToml, emitValue, emitKey, valueAt, copyValue, sameValue, equalValue, editToml

/** A number or a date, as written. */
export class TomlNum {
  raw: string;
  constructor(raw: string) {
    this.raw = raw;
  }
}

export interface TomlTable {
  [key: string]: TomlValue;
}
export type TomlValue = string | boolean | TomlNum | TomlValue[] | TomlTable;

/** One `key = value` line: the value's place, the whole statement's place, and its [table] (head) with the key as written there. */
interface TomlSpan {
  start: number;
  end: number;
  from: number;
  to: number;
  head: number;
}

/** One [table] or [[row]] header: where its line starts, where its keys start and where the next header starts. */
interface TomlHead {
  path: string[];
  row: boolean;
  from: number;
  body: number;
  to: number;
}

export interface TomlDoc {
  text: string;
  root: TomlTable;
  spans: Map<string, TomlSpan>;
  heads: TomlHead[];
  /** pathId of a key or table -> the comment written for it. */
  notes: Map<string, string>;
  /** Tables made by dotted keys: pathId -> head. */
  dotted: Map<string, number>;
}

export function newTable(): TomlTable {
  return Object.create(null) as TomlTable;
}

export function isTable(v: TomlValue | undefined): v is TomlTable {
  return typeof v === "object" && v !== null && !Array.isArray(v) && !(v instanceof TomlNum);
}

export function pathId(path: string[]): string {
  return path.map((p) => (/^[A-Za-z0-9_-]+$/.test(p) ? p : JSON.stringify(p))).join(".");
}

const TOML_ESC: Record<string, string> = { b: "\b", t: "\t", n: "\n", f: "\f", r: "\r", e: "\x1b", '"': '"', "\\": "\\" };

/** Throws an Error with the line number when the text is not TOML. */
export function parseToml(text: string): TomlDoc {
  let i = text.charCodeAt(0) === 0xfeff ? 1 : 0;
  const root = newTable();
  const doc: TomlDoc = { text, root, spans: new Map(), heads: [{ path: [], row: false, from: 0, body: i, to: text.length }], notes: new Map(), dotted: new Map() };
  const inline = new Set<TomlValue>();
  const fail = (what: string): never => {
    throw new Error("Line " + (text.slice(0, i).split("\n").length) + ": " + what);
  };
  const blank = (): void => {
    while (text[i] === " " || text[i] === "\t") i++;
  };
  /** Blanks, line ends and comments inside an array. */
  const gap = (): void => {
    for (;;) {
      while (i < text.length && " \t\r\n".includes(text[i])) i++;
      if (text[i] !== "#") return;
      while (i < text.length && text[i] !== "\n") i++;
    }
  };
  const escape = (): string => {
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
  const str = (): string => {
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
  const keys = (): string[] => {
    const out: string[] = [];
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
  const value = (): TomlValue => {
    const c = text[i];
    if (c === '"' || c === "'") return str();
    if (c === "[") {
      i++;
      const out: TomlValue[] = [];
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
  const put = (table: TomlTable, path: string[], v: TomlValue): void => {
    let at = table;
    for (const k of path.slice(0, -1)) at = step(at, k);
    const last = path[path.length - 1];
    if (last in at) fail("“" + path.join(".") + "” is there twice");
    at[last] = v;
  };
  const step = (at: TomlTable, k: string): TomlTable => {
    if (!(k in at)) at[k] = newTable();
    let next = at[k];
    if (Array.isArray(next)) next = next[next.length - 1];
    if (!isTable(next) || inline.has(next)) return fail("“" + k + "” is already a value");
    return next;
  };
  let table = root;
  let above: string[] = [];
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
    let path: string[];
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

export function emitKey(path: string[]): string {
  return pathId(path);
}

export function emitValue(v: TomlValue): string {
  if (typeof v === "string") return JSON.stringify(v).replace(/\x7f/g, "\\u007f");
  if (typeof v === "boolean") return String(v);
  if (v instanceof TomlNum) return v.raw;
  if (Array.isArray(v)) return "[" + v.map(emitValue).join(", ") + "]";
  const items = Object.keys(v).map((k) => emitKey([k]) + " = " + emitValue(v[k]));
  return items.length ? "{ " + items.join(", ") + " }" : "{}";
}

export function valueAt(root: TomlTable, path: string[]): TomlValue | undefined {
  let at: TomlValue | undefined = root;
  for (const k of path) at = isTable(at) && k in at ? at[k] : undefined;
  return at;
}

export function copyValue(v: TomlValue): TomlValue {
  if (Array.isArray(v)) return v.map(copyValue);
  return isTable(v) ? Object.assign(newTable(), Object.fromEntries(Object.keys(v).map((k) => [k, copyValue(v[k])]))) : v;
}

/** The same value? 1 and 1.0 are not. */
export function sameValue(a: TomlValue | undefined, b: TomlValue | undefined): boolean {
  return a === b || (a !== undefined && b !== undefined && emitValue(a) === emitValue(b));
}

/** The same for the machine? 1.50 and 1.5 are, whoever wrote the file. */
export function equalValue(a: TomlValue | undefined, b: TomlValue | undefined): boolean {
  if (a instanceof TomlNum && b instanceof TomlNum) return a.raw === b.raw || Number(a.raw.replace(/_/g, "")) === Number(b.raw.replace(/_/g, ""));
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((x, n) => equalValue(x, b[n]));
  if (isTable(a) && isTable(b)) return Object.keys(a).length === Object.keys(b).length && Object.keys(a).every((k) => k in b && equalValue(a[k], b[k]));
  return a === b;
}

export interface TomlEdit {
  path: string[];
  /** undefined takes the value out. */
  value: TomlValue | undefined;
}

/** The text with these values changed, added or taken out, and nothing else. */
export function editToml(text: string, edits: TomlEdit[]): string {
  const doc = parseToml(text);
  const cuts: { from: number; to: number; text: string }[] = [];
  const fresh = new Map<string, { path: string[]; lines: string[] }>();
  const rewritten = new Map<string, TomlEdit>();
  const under = (path: string[], top: string[]) => top.every((k, n) => path[n] === k);
  const cutTables = (path: string[]) => doc.heads.forEach((h) => { if (h.path.length >= path.length && path.length && under(h.path, path)) cuts.push({ from: h.from, to: h.to, text: "" }); });
  const add = (path: string[], v: TomlValue): void => {
    if (isTable(v) && Object.keys(v).length) {
      for (const k of Object.keys(v)) add(path.concat(k), v[k]);
      return;
    }
    const parent = path.slice(0, -1);
    const line = (key: string[]) => emitKey(key) + " = " + emitValue(v) + "\n";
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
    // A value inside an inline { } table: the line that holds it is written anew.
    let top = e.path.length - 1;
    while (top > 0 && !doc.spans.has(pathId(e.path.slice(0, top)))) top--;
    if (top > 0) {
      const holder = e.path.slice(0, top);
      const tree = rewritten.get(pathId(holder))?.value || copyValue(valueAt(doc.root, holder) as TomlValue);
      let at = tree as TomlTable;
      for (const k of e.path.slice(top, -1)) at = (isTable(at[k]) ? at[k] : (at[k] = newTable())) as TomlTable;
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
        fresh.set("[[" + pathId(e.path), { path: e.path, lines: (e.value as TomlTable[]).map((r) => "[[" + emitKey(e.path) + "]]\n" + Object.keys(r).map((k) => emitKey([k]) + " = " + emitValue(r[k]) + "\n").join("")) });
      } else if (e.value !== undefined) add(e.path, e.value);
    }
  }
  for (const e of rewritten.values()) {
    const span = doc.spans.get(pathId(e.path));
    if (span) cuts.push({ from: span.start, to: span.end, text: emitValue(e.value as TomlValue) });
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
