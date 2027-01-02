// AI-hint: A small document for tests: as much of the browser's DOM as the Portal's Settings page uses (elements from HTML text, selectors, focus, events), so that setpage.ts runs in node with keys and clicks and without a browser.
// AI-related: /tests/portal-home/settings.test.ts, /usr/lib/mios/ts/portal/setpage.ts
// AI-functions: El, openPage

const VOID = ["input", "br", "hr", "img"];
const plain = (s: string): string => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&[a-z0-9#]+;/g, (x) => (x === "&amp;" ? "&" : "."));
const doc: { activeElement: El | null; body: El | null } = { activeElement: null, body: null };

/** The parts of "a b, c:is(d, e)" that sep separates outside of brackets. */
function parts(text: string, sep: string): string[] {
  const out = [""];
  let depth = 0;
  for (const c of text.trim()) {
    if ("([".includes(c)) depth++;
    if (")]".includes(c)) depth--;
    if (c === sep && !depth) out.push("");
    else out[out.length - 1] += c;
  }
  return out.map((x) => x.trim()).filter(Boolean);
}

export class El {
  tagName: string;
  attrs = new Map<string, string>();
  nodes: (El | string)[] = [];
  parent: El | null = null;
  on: [string, (e: unknown) => void][] = [];
  typed: string | null = null;
  selectionStart = 0;
  selectionEnd = 0;
  style = { setProperty: (): void => undefined, removeProperty: (): void => undefined };
  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
  }
  get dataset(): Record<string, string> {
    return Object.fromEntries(Array.from(this.attrs).filter(([k]) => k.startsWith("data-")).map(([k, v]) => [k.slice(5).replace(/-([a-z])/g, (_m, c: string) => c.toUpperCase()), v]));
  }
  get classList() { return { add: () => undefined, remove: () => undefined }; }
  get type(): string { return this.tagName === "SELECT" ? "select-one" : this.getAttribute("type") || "text"; }
  get tabIndex(): number { return Number(this.getAttribute("tabindex") || 0); }
  get checked(): boolean { return this.hasAttribute("checked"); }
  set checked(on: boolean) { this.toggleAttribute("checked", on); }
  set className(v: string) { this.attrs.set("class", v); }
  get value(): string {
    if (this.typed !== null) return this.typed;
    if (this.tagName === "SELECT") return (this.querySelector("option[selected]") || this.querySelector("option"))?.getAttribute("value") || "";
    return this.tagName === "TEXTAREA" ? this.textContent.replace(/^\n/, "") : this.getAttribute("value") || "";
  }
  set value(v: string) { this.typed = v; }
  get textContent(): string { return this.nodes.map((n) => (typeof n === "string" ? n : n.textContent)).join(""); }
  set textContent(text: string) { this.nodes = [text]; }
  set innerHTML(html: string) {
    if (this !== doc.activeElement && this.contains(doc.activeElement)) doc.activeElement = doc.body;
    this.nodes = [];
    let at: El = this;
    for (const m of html.matchAll(/<(\/?)([a-z0-9]+)((?:\s+[a-z-]+(?:="[^"]*")?)*)\s*>|([^<]+)/gi)) {
      if (m[4]) at.nodes.push(plain(m[4]));
      else if (m[1]) at = at.parent || this;
      else {
        const el = new El(m[2]);
        for (const a of m[3].matchAll(/([a-z-]+)(?:="([^"]*)")?/gi)) el.attrs.set(a[1], plain(a[2] || ""));
        el.parent = at;
        at.nodes.push(el);
        if (!VOID.includes(m[2])) at = el;
      }
    }
  }
  get parentElement(): El | null { return this.parent; }
  get id(): string { return this.getAttribute("id") || ""; }
  set id(v: string) { this.attrs.set("id", v); }
  appendChild(child: El): El { child.parent = this; this.nodes.push(child); return child; }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  toggleAttribute(k: string, on: boolean): void { if (on) this.attrs.set(k, ""); else this.attrs.delete(k); }
  all(): El[] { return this.nodes.flatMap((n) => (typeof n === "string" ? [] : [n, ...n.all()])); }
  contains(x: El | null): boolean { return x === this || Boolean(x?.parent && this.contains(x.parent)); }
  matches(selector: string): boolean {
    return parts(selector, ",").some((one) => {
      const steps = parts(one, " ");
      const last = steps.pop() as string;
      if (!this.is(last)) return false;
      let up = this.parent;
      while (steps.length && up) { if (up.is(steps[steps.length - 1])) steps.pop(); up = up.parent; }
      return !steps.length;
    });
  }
  private is(simple: string): boolean {
    return Array.from(simple.matchAll(/^[a-z0-9]+|[.#][\w-]+|\[[^\]]+\]|:(?:is|not)\((?:[^()]|\([^()]*\))*\)/gi), (m) => m[0]).every((p) => {
      if (p[0] === ".") return (this.getAttribute("class") || "").split(" ").includes(p.slice(1));
      if (p[0] === "#") return this.id === p.slice(1);
      if (p[0] === "[") { const [k, v] = p.slice(1, -1).split("="); return v === undefined ? this.hasAttribute(k) : this.getAttribute(k) === v.replace(/"/g, ""); }
      if (p.startsWith(":is(")) return this.matches(p.slice(4, -1));
      return p.startsWith(":not(") ? !this.matches(p.slice(5, -1)) : this.tagName === p.toUpperCase();
    });
  }
  closest(selector: string): El | null { return this.matches(selector) ? this : this.parent?.closest(selector) || null; }
  querySelectorAll(selector: string): El[] { return this.all().filter((x) => x.matches(selector)); }
  querySelector(selector: string): El | null { return this.querySelectorAll(selector)[0] || null; }
  focus(): void { if (!this.hasAttribute("disabled")) doc.activeElement = this; }
  setSelectionRange(a: number, b: number): void { this.selectionStart = a; this.selectionEnd = b; }
  scrollIntoView(): void { /* nothing to scroll */ }
  addEventListener(type: string, f: (e: unknown) => void): void { this.on.push([type, f]); }
  fire(type: string, more: object = {}): void {
    const e = { target: this, preventDefault: () => undefined, ...more };
    for (let at: El | null = this; at; at = at.parent) at.on.filter(([t]) => t === type).forEach(([, f]) => f(e));
  }
}

/** The global document and window, with an empty box to put the page in. Waiting takes no time. */
export function openPage(location: object = {}): { box: El; focused: () => El | null } {
  const body = new El("body"), box = new El("div");
  body.nodes.push(box);
  box.parent = body;
  doc.body = doc.activeElement = body;
  Object.assign(globalThis, {
    document: Object.assign(doc, { documentElement: new El("html"), head: { appendChild: () => undefined }, createElement: (tag: string) => new El(tag),
      getElementById: (id: string) => body.querySelector('[id="' + id + '"]') }),
    window: { location, addEventListener: () => undefined, setTimeout: (f: () => void) => setTimeout(f, 0) },
  });
  return { box, focused: () => doc.activeElement };
}
