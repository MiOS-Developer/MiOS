// AI-hint: The Settings page as a file, usr/share/mios/configurator/mios.html: the same page as in the Portal, for a machine without one (before an install, for `mios build`, and behind `miosd config-server`). Opened as a file it edits a mios.toml of the person's choice: only the values they change are written into it. The installers put their staged mios.toml into the page as window.MIOS_BOOTSTRAP_TOML.
// AI-related: /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/ts/portal/bundle.ts, /usr/share/mios/configurator/mios.html, /build-mios.ps1, /usr/libexec/mios/mios-configurator-launch, /tests/test-portal-settings.sh
// AI-functions: fileStore, bootEditor

import { homeCss, styleOf } from "./styles.ts";
import { esc } from "./render.ts";
import { copyValue, editToml, isTable, parseToml, pathId, sameValue, valueAt } from "./toml.ts";
import type { TomlEdit, TomlTable } from "./toml.ts";
import type { OwnValues } from "./settings.ts";
import { splitPath, themeVars } from "./settings.ts";
import { mountSettings, serverStore } from "./setpage.ts";
import type { SettingsStore } from "./setpage.ts";

interface FileHandle {
  name: string;
  getFile(): Promise<File>;
  createWritable(): Promise<{ write(text: string): Promise<void>; close(): Promise<void> }>;
}

interface PickerWindow {
  MIOS_BOOTSTRAP_TOML?: string;
  showOpenFilePicker?: (o: unknown) => Promise<FileHandle[]>;
  showSaveFilePicker?: (o: unknown) => Promise<FileHandle>;
}

/** Every value of a file as a change to another one. */
function leavesOf(t: TomlTable, path: string[] = []): TomlEdit[] {
  return Object.keys(t).flatMap((k): TomlEdit[] => {
    const v = t[k];
    return isTable(v) && Object.keys(v).length ? leavesOf(v, path.concat(k)) : [{ path: path.concat(k), value: copyValue(v) }];
  });
}

export interface FileStore extends SettingsStore {
  open(text: string, handle: FileHandle | null): void;
  name(): string;
}

/** A settings file on this computer over the values MiOS ships (seed). */
export function fileStore(seed: string, start: string, save: (text: string, handle: FileHandle | null) => Promise<FileHandle | null>): FileStore {
  let file = start;
  let handle: FileHandle | null = null;
  const base = parseToml(seed).root;
  // The whole settings file of an install is shown and changed as it is; a person's own file holds only their changes.
  const whole = (): boolean => valueAt(parseToml(file).root, splitPath("settings_page.groups")) !== undefined;
  const shown = (): string => (whole() ? file : editToml(seed, leavesOf(parseToml(file).root).filter((e) => !sameValue(e.value, valueAt(base, e.path)))));
  return {
    base: "#", saved: "Saved as mios.toml.",
    open: (text, h) => { parseToml(text); file = text; handle = h; },
    name: () => (handle ? handle.name : file ? "mios.toml" : "New settings file"),
    read: async () => shown(),
    about: async () => {
      if (whole()) return { shipped: file, own: null };
      const own: OwnValues = new Map();
      for (const e of leavesOf(parseToml(file).root)) if (!sameValue(e.value, valueAt(base, e.path))) own.set(pathId(e.path), { path: e.path, below: valueAt(base, e.path) });
      return { shipped: seed, own };
    },
    write: async (edits, check) => {
      if (handle) {
        try {
          file = await (await handle.getFile()).text(); // another program may have changed it
        } catch (_e) {
          handle = null;
        }
      }
      const wrong = check ? check(shown()) : [];
      if (wrong.length) return wrong;
      // A value that is the shipped one again leaves the person's file.
      const all = whole();
      const next = editToml(file, edits.map((e) => (!all && sameValue(e.value, valueAt(base, e.path)) ? { path: e.path, value: undefined } : e)));
      try {
        handle = await save(next, handle);
      } catch (e) {
        if ((e as Error).name === "AbortError") return ["You closed the window that asks where to save."];
        handle = null;
        return ["The file could not be written: " + (e as Error).message + " Press Save again to choose another place."];
      }
      file = next;
      return [];
    },
  };
}

/** The file an installer waits for: it opens this page with ?suggested_path=... */
function awaitedFile(): string {
  return new URLSearchParams(window.location.search).get("suggested_path") || "";
}

async function saveFile(text: string, handle: FileHandle | null): Promise<FileHandle | null> {
  const pick = (window as unknown as PickerWindow).showSaveFilePicker;
  const to = handle || (pick ? await pick({ suggestedName: awaitedFile().split(/[\\/]/).pop() || "mios.toml", startIn: "downloads", types: [{ description: "MiOS settings", accept: { "text/plain": [".toml"] } }] }) : null);
  if (to) {
    const w = await to.createWritable();
    await w.write(text);
    await w.close();
    return to;
  }
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
  a.download = "mios.toml";
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(a.href), 4000);
  return null;
}

export function bootEditor(): void {
  const root = document.getElementById("ms-root");
  const seed = document.getElementById("ms-seed")?.textContent || "";
  if (!root) return;
  const win = window as unknown as PickerWindow;
  const local = window.location.protocol === "file:";
  const staged = win.MIOS_BOOTSTRAP_TOML || "", awaited = local ? awaitedFile() : "";
  const files = fileStore(seed, staged.trim() ? staged : "", saveFile);
  const store: SettingsStore = local ? files : serverStore("#");
  const style = document.createElement("style");
  // The file's own [theme.portal_style] (the seed is the settings file): there is no Portal to resolve it.
  style.textContent = homeCss(0, undefined, styleOf(parseToml(seed).root));
  document.head.appendChild(style);
  root.innerHTML = '<div class="mh-shell" data-nav-hidden="true"><header class="mh-top"><a class="mh-brand" href="' + (local ? "#" : "/") + '">Mi<b>OS</b></a>' +
    (local ? '<span class="mh-note mh-t mh-file" data-file></span><button class="mh-btn" type="button" data-file-act="new">New</button><button class="mh-btn" type="button" data-file-act="open">Open a file</button><input type="file" accept=".toml,text/plain" hidden>' : "") +
    '</header><main class="mh-main" id="mh-main" tabindex="-1"><header class="mh-page-head"><h1 tabindex="-1">Settings</h1></header>' +
    (awaited ? '<section class="mh-card mh-doc"><b>The installer waits for this file:</b> <code>' + esc(awaited) + "</code><br>Choose “Open a file” and open it, change what you want, and save. Then go back to the installer and press Enter.</section><br>" : "") + '<div data-settings></div></main><div class="mh-toast" data-toast role="status"></div></div>';
  const toast = root.querySelector<HTMLElement>("[data-toast]") as HTMLElement;
  const say = (text: string): void => {
    toast.textContent = text + (local && text.startsWith(store.saved) ? (awaited ? " Go back to the installer and press Enter." : " Keep it in .config/mios in your home folder, then run “mios build”.") : "");
    toast.classList.add("open");
    window.setTimeout(() => toast.classList.remove("open"), 10000);
  };
  const item = (): string => {
    try { return decodeURIComponent(window.location.hash.replace(/^#\/?/, "")); } catch (_e) { return ""; }
  };
  const view = mountSettings(root.querySelector("[data-settings]") as HTMLElement, store, say);
  const paint = (): void => {
    const m = view.model();
    if (m) for (const [k, v] of themeVars(m)) document.documentElement.style.setProperty(k, v);
    const name = root.querySelector("[data-file]");
    if (name) name.innerHTML = esc(files.name());
  };
  const opened = async (text: string, handle: FileHandle | null): Promise<void> => {
    try {
      files.open(text, handle);
      await view.reload();
      paint();
    } catch (e) {
      say("This is no MiOS settings file. " + (e as Error).message);
    }
  };
  const input = root.querySelector<HTMLInputElement>("input[type=file]");
  input?.addEventListener("change", () => { const f = input.files && input.files[0]; if (f) void f.text().then((t) => opened(t, null)); });
  root.addEventListener("click", (e) => {
    const act = (e.target as Element).closest<HTMLElement>("[data-file-act]")?.dataset.fileAct;
    if (act === "new") void opened("", null);
    if (act !== "open") return;
    if (!win.showOpenFilePicker) { input?.click(); return; }
    void win.showOpenFilePicker({ types: [{ description: "MiOS settings", accept: { "text/plain": [".toml"] } }] }).then(async ([h]) => opened(await (await h.getFile()).text(), h)).catch(() => undefined);
  });
  window.addEventListener("hashchange", () => {
    view.show(item());
    root.querySelector("h1")?.focus();
  });
  view.show(item());
  void view.reload().then(paint);
}

if (typeof document !== "undefined") bootEditor();
