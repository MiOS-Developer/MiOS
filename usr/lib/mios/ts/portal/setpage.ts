// AI-hint: The Settings page at work: shows the pages of settings.ts, keeps what a person changes until it is saved or undone, and saves through a store. The store of the Portal and of `miosd config-server` is GET and POST /portal/config: the settings in use are read again right before saving, only the changed values are written into them, and a save that somebody else's save overtook is made again on top of it, so the server's own checks, sign-in and layers decide as before.
// AI-related: /usr/lib/mios/ts/portal/settings.ts, /usr/lib/mios/ts/portal/app.ts, /usr/lib/mios/ts/portal/editor.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py
// AI-functions: serverStore, mountSettings

import { editToml, equalValue, pathId, parseToml, sameValue, valueAt } from "./toml.ts";
import type { TomlDoc, TomlEdit, TomlValue } from "./toml.ts";
import { appliesText, checkRules, checkValue, emptyEntry, fieldOf, isSecret, labelOf, makeModel, readControl, REDACTED_VALUE, renderFieldState, renderSaveBar, renderSettingsNav, settingsPage, shownValue, splitPath, themeVars, valueText, withPart } from "./settings.ts";
import type { OwnValues, SettingsModel } from "./settings.ts";
import { renderState } from "./render.ts";

export interface SettingsStore {
  /** The address of the page; a group or table is added to it. */
  base: string;
  read(): Promise<string>;
  /** The shipped settings file with its comments, and what the person's own layer changed. */
  about(): Promise<{ shipped: string; own: OwnValues | null } | null>;
  /** [] when the changes are saved, else what is wrong, in words. check gets the settings as they are right before that. */
  write(edits: TomlEdit[], check?: (now: string) => string[]): Promise<string[]>;
  saved: string;
}

const SIGNED_OUT = "You are signed out. Sign in to the Portal in another tab, then press Save again: your changes stay here.";

/** Why the machine did not do it, in its own words. */
async function reason(r: Response): Promise<string[]> {
  const j = (await r.json().catch(() => ({}))) as { error?: unknown; errors?: string[] };
  if (Array.isArray(j.errors) && j.errors.length) return j.errors;
  return [typeof j.error === "string" ? j.error : r.status === 429 ? "This machine is very busy. Try again in a moment." : "This machine refused it (" + r.status + ")."];
}

/** The settings of a running MiOS machine. */
export function serverStore(base: string): SettingsStore {
  const get = async (url: string): Promise<Response> => {
    const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
    if (r.status === 401) window.location.href = "/login";
    if (!r.ok) throw { words: await reason(r) };
    return r;
  };
  return {
    base, saved: "Saved.",
    read: async () => (await get("/portal/config")).text(),
    about: async () => {
      const j = (await (await get("/portal/config?about=1")).json()) as { shipped?: string; own?: { path: string[]; below: string | null }[] };
      if (typeof j.shipped !== "string" || !Array.isArray(j.own)) return null;
      return { shipped: j.shipped, own: new Map(j.own.map((o) => [pathId(o.path), { path: o.path, below: o.below === null ? undefined : parseToml("v = " + o.below).root.v }])) };
    },
    write: async (edits, check) => {
      let r: Response;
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

export interface SettingsView {
  /** Shows the start page (""), a group, "changes", or a table or field by its name. */
  show(item: string): void;
  /** Reads the settings again; what is not saved stays. */
  reload(): Promise<void>;
  model(): SettingsModel | null;
}

/** What a control or button is, to find it again after the page is drawn anew. */
function nameOf(el: HTMLElement | null): string {
  return el ? el.tagName + JSON.stringify(el.dataset) + (el.getAttribute("href") || "") + (el.dataset.appOf ? (el as HTMLInputElement).value : "") : "";
}

/** The page inside box; say shows a short message. */
export function mountSettings(box: HTMLElement, store: SettingsStore, say: (text: string) => void): SettingsView {
  let m: SettingsModel | null = null;
  let shipped: TomlDoc | null = null;
  let item = "", query = "", step = -1, busy = false;
  let problems: string[] = [];
  let title: string | undefined;
  /** Fields that hold something that is not allowed: why, and the control with what was typed. */
  const wrong = new Map<string, { why: string; at: string; typed: string }>();
  box.className = "mh-settings";
  box.innerHTML = '<div class="mh-set-grid"><div class="mh-set-top"><input type="search" data-set-search placeholder="Search settings" aria-label="Search settings" autocomplete="off"></div>' +
    '<nav class="mh-set-nav" aria-label="Settings"></nav><div class="mh-set-body" tabindex="-1">' + renderState("loading", "Loading the settings...") + '</div><div class="mh-set-foot"></div></div>';
  const part = (cls: string) => box.querySelector<HTMLElement>("." + cls) as HTMLElement;
  const find = (root: HTMLElement, name: string) => Array.from(root.querySelectorAll<HTMLElement>("input,select,textarea,button,a,summary")).find((x) => nameOf(x) === name);

  /** Draws a part of the page anew; the keyboard stays where it was, with what is being typed. */
  const redraw = (root: HTMLElement, html: string): void => {
    const was = root.contains(document.activeElement) ? (document.activeElement as HTMLInputElement) : null;
    const name = nameOf(was), field = was?.closest<HTMLElement>("[data-field]")?.dataset.field;
    const typed = was && was.matches("input:not([type=checkbox],[type=color]),textarea") ? [was.value, was.selectionStart, was.selectionEnd] as [string, number | null, number | null] : null;
    const row = (d: Element) => (d.closest<HTMLElement>("[data-field]")?.dataset.field || "") + "|" + Array.from(d.closest("[data-field]")?.querySelectorAll("details") || []).indexOf(d as HTMLDetailsElement);
    const open = new Set(Array.from(root.querySelectorAll("[data-field] details[open]")).map(row));
    root.innerHTML = html;
    root.querySelectorAll("[data-field] details").forEach((d) => { if (open.has(row(d))) d.setAttribute("open", ""); });
    if (!was) return;
    const same = find(root, name) as HTMLInputElement | undefined;
    const near = field && Array.from(root.querySelectorAll<HTMLElement>("[data-field]")).find((x) => x.dataset.field === field)?.querySelector<HTMLElement>(".mh-control :is(input,select,textarea,summary,button)");
    const to = same || near || (root.hasAttribute("tabindex") ? root : null);
    to?.focus({ preventScroll: true });
    if (same && typed) {
      same.value = typed[0];
      if (typed[1] !== null) same.setSelectionRange(typed[1], typed[2]);
    }
  };
  const paintFoot = (): void => {
    if (!m) return;
    redraw(part("mh-set-foot"), renderSaveBar(m, busy, problems, store.base, title));
    redraw(part("mh-set-nav"), renderSettingsNav(m, store.base, item));
  };
  const paintState = (id: string): void => {
    for (const el of box.querySelectorAll<HTMLElement>("[data-field]")) {
      const state = m && el.dataset.field === id ? el.querySelector("[data-field-state]") : null;
      if (state && m) state.innerHTML = renderFieldState(m, fieldOf(m, splitPath(id)), wrong.get(id)?.why);
    }
  };
  const paintAll = (): void => {
    if (!m) return;
    redraw(part("mh-set-body"), settingsPage(m, store.base, item, query, step));
    for (const [id, w] of wrong) {
      const el = find(part("mh-set-body"), w.at) as HTMLInputElement | undefined;
      if (el) el.value = w.typed;
      paintState(id);
    }
    paintFoot();
  };
  const tint = (): void => { if (m) for (const [k, v] of themeVars(m)) document.documentElement.style.setProperty(k, v); };
  const setEdit = (path: string[], value: TomlValue | undefined): void => {
    if (!m) return;
    const id = pathId(path);
    if (sameValue(value, valueAt(m.doc.root, path))) m.edits.delete(id);
    else m.edits.set(id, { path, value });
    problems = [];
    title = undefined;
    if (path[0] === "colors") tint();
  };
  /** Takes what a control holds; a value that is not allowed is named under the field and never saved. */
  const take = (id: string, next: () => TomlValue | undefined, from?: HTMLInputElement): void => {
    if (!m) return;
    const path = splitPath(id);
    try {
      const v = next();
      const bad = checkValue(fieldOf(m, path), v);
      if (bad) throw new Error(bad);
      wrong.delete(id);
      setEdit(path, v);
    } catch (e) {
      wrong.set(id, { why: (e as Error).message, at: nameOf(from || null), typed: from ? from.value : "" });
    }
    paintState(id);
    paintFoot();
  };
  const load = async (): Promise<void> => {
    try {
      const text = await store.read();
      const edits = m ? m.edits : new Map<string, TomlEdit>();
      m = makeModel(text, shipped, m ? m.own : null);
      m.edits = edits;
      paintAll();
    } catch (e) {
      const why = (e as { words?: string[] }).words || ["Open the page again in a moment."];
      part("mh-set-body").innerHTML = renderState("error", "The settings could not be read.", why.join(" "), '<button class="mh-btn" type="button" data-act="set-again">Try again</button>');
      return;
    }
    const about = await store.about().catch(() => null);
    if (!about || !m) return;
    shipped = about.shipped ? parseToml(about.shipped) : shipped;
    m = { ...makeModel(m.doc.text, shipped, about.own), edits: m.edits };
    paintAll();
  };
  /** Takes over the settings as the machine shows them; what is not saved stays. */
  const adopt = (text: string): void => { if (m) m = { ...makeModel(text, shipped, m.own), edits: m.edits }; };
  /** What was changed somewhere else since this page read it, in words. */
  const moved = (now: string, edits: TomlEdit[]): string[] => {
    const root = parseToml(now).root, was = (m as SettingsModel).doc.root;
    const list = edits.filter((e) => { const v = valueAt(root, e.path); return !equalValue(v, valueAt(was, e.path)) && !equalValue(v, e.value); });
    if (list.length) adopt(now);
    return list.map((e) => "“" + labelOf(m as SettingsModel, e.path) + "” was changed somewhere else in the meantime, to: " + valueText(m as SettingsModel, e.path, valueAt(root, e.path)) + ". Press Save again to use your value.");
  };
  /** The machine takes some things over after a moment. Names those it did not take over, because something else decides them. */
  const settle = async (edits: TomlEdit[]): Promise<void> => {
    let late = edits;
    for (const ms of [0, 1000, 3000, 5000]) {
      if (ms) await new Promise((done) => window.setTimeout(done, ms));
      const text = await store.read().catch(() => "");
      if (!text || !m) return;
      const now = parseToml(text).root;
      late = edits.filter((e) => !equalValue(valueAt(now, e.path), e.value) && !isSecret(m as SettingsModel, e.path, valueAt(now, e.path)));
      if (!late.length) return;
    }
    problems = late.map((e) => "“" + labelOf(m as SettingsModel, e.path) + "”: another settings file or program on this machine decides it.");
    title = "Saved, but this stayed as it was.";
  };
  const save = async (): Promise<void> => {
    if (!m || busy) return;
    const edits = Array.from(m.edits.values());
    title = undefined;
    problems = edits.filter((e) => e.value === REDACTED_VALUE).map((e) => e.path.join(".") + " holds a placeholder instead of a password.")
      .concat(Array.from(wrong, ([id, w]) => "“" + labelOf(m as SettingsModel, splitPath(id)) + "”: " + w.why), checkRules(m));
    if (problems.length) { paintFoot(); return; }
    const here = part("mh-set-foot").contains(document.activeElement);
    const back = (): void => { if (here && !box.contains(document.activeElement)) (box.querySelector<HTMLElement>('[data-act="set-save"]') || part("mh-set-body")).focus({ preventScroll: true }); };
    busy = true;
    paintFoot();
    const note = appliesText(m, edits);
    problems = await store.write(edits, (now) => moved(now, edits));
    busy = false;
    if (problems.length) { paintAll(); back(); return; }
    for (const e of edits) if (m.edits.get(pathId(e.path)) === e) m.edits.delete(pathId(e.path));
    adopt(editToml(m.doc.text, edits.map((e) => (typeof e.value === "string" && e.value && isSecret(m as SettingsModel, e.path, valueAt((m as SettingsModel).doc.root, e.path)) ? { ...e, value: REDACTED_VALUE } : e))));
    say(store.saved + " " + note);
    paintAll();
    back();
    await settle(edits);
    await load();
  };

  box.addEventListener("input", (e) => {
    const t = e.target as HTMLInputElement;
    if (t.matches("[data-set-search]")) { query = t.value; paintAll(); return; }
    const id = t.dataset.set;
    if (!m || t.type === "checkbox" || t.tagName === "SELECT") return;
    const row = t.dataset.rowOf;
    if (row) { take(row, () => withPart(m as SettingsModel, fieldOf(m as SettingsModel, splitPath(row)), Number(t.dataset.row), t.dataset.part || "", t.value), t); return; }
    if (!id) return;
    const f = fieldOf(m, splitPath(id));
    take(id, () => {
      const v = readControl(f, t.value, valueAt((m as SettingsModel).doc.root, f.path));
      const ticked = f.kind === "apps" ? Array.from(box.querySelectorAll<HTMLInputElement>("[data-app-of]")).filter((x) => x.dataset.appOf === id && x.checked).map((x) => x.value) : [];
      return f.kind === "apps" ? ticked.concat(v as string[]) : v;
    }, t);
    const shown = t.parentElement && t.type === "color" ? t.parentElement.querySelector("code") : null;
    if (shown) shown.textContent = t.value;
  });
  box.addEventListener("change", (e) => {
    const t = e.target as HTMLInputElement;
    if (!m) return;
    const app = t.dataset.appOf, row = t.dataset.rowOf, id = t.dataset.set;
    if (app) take(app, () => { const have = (shownValue(m as SettingsModel, splitPath(app)) || []) as string[]; return t.checked ? have.concat(t.value) : have.filter((x) => x !== t.value); });
    else if (row && t.type === "checkbox") take(row, () => withPart(m as SettingsModel, fieldOf(m as SettingsModel, splitPath(row)), Number(t.dataset.row), t.dataset.part || "", t.checked));
    else if (id && t.type === "checkbox") take(id, () => t.checked);
    else if (id && t.tagName === "SELECT") take(id, () => t.value);
  });
  box.addEventListener("submit", (e) => {
    const form = e.target as HTMLFormElement;
    e.preventDefault();
    if (!m || form.dataset.act !== "entry-add") return;
    const path = splitPath(form.dataset.id || "");
    const name = (form.elements.namedItem("name") as HTMLInputElement).value.trim();
    const w = m.words.fields.get(pathId(path));
    if (!new RegExp("^(?:" + (w?.names || "[A-Za-z0-9][A-Za-z0-9_.-]*") + ")$").test(name) || valueAt(m.doc.root, path.concat(name)) !== undefined) { say("Type a new name of letters, digits and hyphens, for example " + ((w && w.example) || "name") + "."); return; }
    const entry = (w && w.entry) || {};
    for (const k of Object.keys(entry)) setEdit(path.concat(name, k), entry[k]);
    paintAll();
    Array.from(box.querySelectorAll<HTMLElement>("[data-field]")).find((x) => (x.dataset.field || "").startsWith(pathId(path.concat(name)) + "."))?.querySelector<HTMLElement>("[data-set]")?.focus();
  });
  box.addEventListener("click", (e) => {
    const b = (e.target as Element).closest<HTMLElement>("[data-act]");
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
      const rows = (Array.isArray(f.value) ? f.value : []) as TomlValue[];
      take(id, () => (act === "row-add" ? rows.concat(emptyEntry(f)) : rows.filter((_r, n) => n !== Number(b.dataset.index))));
      paintAll();
      const rowsOf = Array.from(box.querySelectorAll<HTMLElement>("[data-field]")).find((x) => x.dataset.field === id)?.querySelectorAll<HTMLElement>("details.mh-row");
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
      (box.querySelector("[data-set-search]") as HTMLInputElement).value = "";
      paintAll();
    },
    reload: load,
    model: () => m,
  };
}
