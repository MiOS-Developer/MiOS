// AI-hint: The Settings page at work: shows the pages of settings.ts, keeps what a person changes until it is saved or undone, and saves through a store. The store of the Portal and of `miosd config-server` is GET and POST /portal/config: the settings in use are read again right before saving and only the changed values are written into them, so the server's own checks, sign-in and layers decide as before.
// AI-related: /usr/lib/mios/ts/portal/settings.ts, /usr/lib/mios/ts/portal/app.ts, /usr/lib/mios/ts/portal/editor.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py
// AI-functions: serverStore, mountSettings

import { editToml, pathId, parseToml, sameValue, valueAt } from "./toml.ts";
import type { TomlDoc, TomlEdit, TomlValue } from "./toml.ts";
import { appliesText, checkRules, checkValue, emptyEntry, fieldOf, makeModel, readControl, REDACTED_VALUE, renderFieldState, renderSaveBar, renderSettingsNav, settingsPage, shownValue, splitPath, themeVars, withPart } from "./settings.ts";
import type { OwnValues, SettingsModel } from "./settings.ts";
import { renderState } from "./render.ts";

export interface SettingsStore {
  /** The address of the page; a group or table is added to it. */
  base: string;
  read(): Promise<string>;
  /** The shipped settings file with its comments, and what the person's own layer changed. */
  about(): Promise<{ shipped: string; own: OwnValues | null } | null>;
  /** [] when the changes are saved, else what is wrong, in words. */
  write(edits: TomlEdit[]): Promise<string[]>;
  saved: string;
}

/** The settings of a running MiOS machine. */
export function serverStore(base: string): SettingsStore {
  const get = async (url: string): Promise<Response> => {
    const r = await fetch(url, { credentials: "same-origin", cache: "no-store" });
    if (r.status === 401) window.location.href = "/login";
    if (!r.ok) throw new Error("HTTP " + r.status);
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
    write: async (edits) => {
      let r: Response;
      try {
        const toml = editToml(await (await get("/portal/config")).text(), edits);
        r = await fetch("/portal/config", { method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ toml }) });
      } catch (_e) {
        return ["This machine did not answer. Open the page again to see what is saved."];
      }
      if (r.ok) return [];
      if (r.status === 401) window.location.href = "/login";
      const j = (await r.json().catch(() => ({}))) as { error?: string; errors?: string[] };
      return Array.isArray(j.errors) && j.errors.length ? j.errors : [j.error || "This machine refused the change (" + r.status + ")."];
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

/** The page inside box; say shows a short message. */
export function mountSettings(box: HTMLElement, store: SettingsStore, say: (text: string) => void): SettingsView {
  let m: SettingsModel | null = null;
  let shipped: TomlDoc | null = null;
  let item = "", query = "", step = -1, busy = false;
  let problems: string[] = [];
  const wrong = new Map<string, string>();
  box.className = "mh-settings";
  box.innerHTML = '<div class="mh-set-grid"><div class="mh-set-top"><input type="search" data-set-search placeholder="Search settings" aria-label="Search settings" autocomplete="off"></div>' +
    '<nav class="mh-set-nav" aria-label="Settings"></nav><div class="mh-set-body">' + renderState("loading", "Loading the settings...") + '</div><div class="mh-set-foot"></div></div>';
  const part = (cls: string) => box.querySelector<HTMLElement>("." + cls) as HTMLElement;

  const paintFoot = (): void => {
    if (!m) return;
    part("mh-set-foot").innerHTML = renderSaveBar(m, busy, problems, store.base);
    part("mh-set-nav").innerHTML = renderSettingsNav(m, store.base, item);
  };
  const paintAll = (): void => {
    if (!m) return;
    // What is open stays open, and the keyboard stays in its field.
    const open = Array.from(box.querySelectorAll("details.mh-row")).map((d) => d.hasAttribute("open"));
    const at = (document.activeElement as HTMLElement | null)?.dataset?.set;
    part("mh-set-body").innerHTML = settingsPage(m, store.base, item, query, step);
    box.querySelectorAll("details.mh-row").forEach((d, n) => d.toggleAttribute("open", Boolean(open[n])));
    if (at) Array.from(box.querySelectorAll<HTMLElement>("[data-set]")).find((x) => x.dataset.set === at)?.focus({ preventScroll: true });
    paintFoot();
  };
  const tint = (): void => { if (m) for (const [k, v] of themeVars(m)) document.documentElement.style.setProperty(k, v); };
  const setEdit = (path: string[], value: TomlValue | undefined): void => {
    if (!m) return;
    const id = pathId(path);
    if (sameValue(value, valueAt(m.doc.root, path))) m.edits.delete(id);
    else m.edits.set(id, { path, value });
    problems = [];
    if (path[0] === "colors") tint();
  };
  const paintField = (id: string): void => {
    if (!m) return;
    for (const el of box.querySelectorAll<HTMLElement>("[data-field]")) {
      const state = el.dataset.field === id ? el.querySelector("[data-field-state]") : null;
      if (state) state.innerHTML = renderFieldState(m, fieldOf(m, splitPath(id)), wrong.get(id));
    }
    paintFoot();
  };
  /** Takes what a control holds; a value that is not allowed is named under the field and never saved. */
  const take = (id: string, next: () => TomlValue | undefined): void => {
    if (!m) return;
    const path = splitPath(id);
    try {
      const v = next();
      const bad = checkValue(fieldOf(m, path), v);
      if (bad) throw new Error(bad);
      wrong.delete(id);
      setEdit(path, v);
    } catch (e) {
      wrong.set(id, (e as Error).message);
    }
    paintField(id);
  };
  const load = async (): Promise<void> => {
    try {
      const text = await store.read();
      const edits = m ? m.edits : new Map<string, TomlEdit>();
      m = makeModel(text, shipped, m ? m.own : null);
      m.edits = edits;
      paintAll();
    } catch (_e) {
      part("mh-set-body").innerHTML = renderState("error", "The settings could not be read.", "Open the page again in a moment.", '<button class="mh-btn" type="button" data-act="set-again">Try again</button>');
      return;
    }
    const about = await store.about().catch(() => null);
    if (!about || !m) return;
    shipped = about.shipped ? parseToml(about.shipped) : shipped;
    m = { ...makeModel(m.doc.text, shipped, about.own), edits: m.edits };
    paintAll();
  };
  const save = async (): Promise<void> => {
    if (!m || busy) return;
    const edits = Array.from(m.edits.values());
    problems = edits.filter((e) => e.value === REDACTED_VALUE).map((e) => e.path.join(".") + " holds a placeholder instead of a password.").concat(Array.from(wrong.values()), checkRules(m));
    if (problems.length) { paintFoot(); return; }
    busy = true;
    paintFoot();
    const note = appliesText(m, edits);
    problems = await store.write(edits);
    busy = false;
    if (problems.length) { paintFoot(); return; }
    edits.forEach((e) => m?.edits.delete(pathId(e.path)));
    say(store.saved + " " + note);
    await load();
  };

  box.addEventListener("input", (e) => {
    const t = e.target as HTMLInputElement;
    if (t.matches("[data-set-search]")) { query = t.value; paintAll(); return; }
    const id = t.dataset.set;
    if (!m || t.type === "checkbox" || t.tagName === "SELECT") return;
    const row = t.dataset.rowOf;
    if (row) { take(row, () => withPart(m as SettingsModel, fieldOf(m as SettingsModel, splitPath(row)), Number(t.dataset.row), t.dataset.part || "", t.value)); return; }
    if (!id) return;
    const f = fieldOf(m, splitPath(id));
    take(id, () => {
      const v = readControl(f, t.value, valueAt((m as SettingsModel).doc.root, f.path));
      const ticked = f.kind === "apps" ? Array.from(box.querySelectorAll<HTMLInputElement>("[data-app-of]")).filter((x) => x.dataset.appOf === id && x.checked).map((x) => x.value) : [];
      return f.kind === "apps" ? ticked.concat(v as string[]) : v;
    });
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
    if (!/^[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(name) || valueAt(m.doc.root, path.concat(name)) !== undefined) { say("Type a new name of letters, digits and hyphens, for example " + ((w && w.example) || "name") + "."); return; }
    const entry = (w && w.entry) || {};
    for (const k of Object.keys(entry)) setEdit(path.concat(name, k), entry[k]);
    paintAll();
  });
  box.addEventListener("click", (e) => {
    const b = (e.target as Element).closest<HTMLElement>("[data-act]");
    if (!m || !b) { if (b && b.dataset.act === "set-again") void load(); return; }
    const act = b.dataset.act, id = b.dataset.id || "", path = splitPath(id);
    if (act === "set-save") void save();
    else if (act === "set-undo-all") { m.edits.clear(); wrong.clear(); problems = []; tint(); paintAll(); }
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
    } else if (act === "entry-remove") { for (const k of Array.from(m.edits.keys())) if (k.startsWith(id + ".")) m.edits.delete(k); setEdit(path, undefined); paintAll(); }
  });
  window.addEventListener("beforeunload", (e) => { if (m && m.edits.size) e.preventDefault(); });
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
