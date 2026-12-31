// AI-hint: Runs parts of the Portal browser's startup file (mios-autoconfig.cfg) without the browser: stdin {path, what, ...}, one JSON answer on stdout.
// AI-related: src/mios-rs/mios-tests/src/portal/product_browser.rs, usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl
const fs = require('fs'), vm = require('vm');
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const lines = input.path ? fs.readFileSync(input.path, 'utf8').split('\n') : [];

// A context with these top-level functions and constants of the startup file. As in the browser, the functions are there first
// and the constants follow in the order of the file, so one that is used above its place throws.
function take(names, more) {
  const ctx = vm.createContext({ URL, encodeURIComponent, ...more });
  const places = names.split(' ').map(name => {
    const at = lines.findIndex(line => new RegExp(`^(async )?(function|const) ${name}\\b`).test(line));
    if (at < 0) throw new Error('missing ' + name);
    return at;
  });
  const late = at => lines[at].startsWith('const ');
  for (const at of places.sort((a, b) => late(a) - late(b) || a - b)) {
    let code = '', done = false;
    for (let i = at; !done && i < lines.length; i++) {
      code += lines[i] + '\n';
      if (/[;}]$/.test(lines[i])) try { new vm.Script(code); done = true; } catch { }
    }
    vm.runInContext(code.replace(/^const /, 'var '), ctx);
  }
  return ctx;
}
const appInfo = os => os === null ? undefined : { OS: os };

const does = {
  // ensureMiOSChatProvider() twice over a map of providers.
  provider({ cases }) {
    return cases.map(({ url, providers, unsupported, throws }) => {
      const map = new Map(providers), errors = [];
      const ctx = take('ensureMiOSChatProvider', { miosChatUrl: url, miosChatName: 'MiOS AI', Cu: { reportError: e => errors.push(e) },
        ChromeUtils: { importESModule(uri) {
          if (uri !== 'moz-src:///browser/components/genai/GenAI.sys.mjs') throw new Error('wrong module');
          if (throws) throw new Error('private import error');
          return { GenAI: { chatProviders: unsupported ? null : map } };
        } },
        Services: { prefs: { setStringPref() { throw new Error('the selection must not change'); } } } });
      const first = ctx.ensureMiOSChatProvider(), once = JSON.stringify([...map]);
      const second = ctx.ensureMiOSChatProvider();
      return { first, second, stable: once === JSON.stringify([...map]), providers: [...map], errors };
    });
  },

  // The buttons of the tab panel's footer, and what three of them do.
  async footer({ panels }) {
    const did = [], errors = [];
    // The browser draws a button for each of getLauncherActions() and for nothing else.
    const bar = { requestUpdate() { }, updated() { }, getLauncherActions: () => [{ view: 'viewHistorySidebar' }], async showView() { } };
    const win = { document: { querySelector: () => bar }, openTrustedLinkIn() { }, _miosPanels: panels,
      _miosLayout: { toggle(name) { did.push('panel:' + name); }, fill() { did.push('fill'); } },
      SidebarController: { sidebars: new Map([['viewGenaiChatSidebar', {}]]), async toggle(view) { did.push(view); } } };
    const ctx = take('miosApps miosLoadSidebarComponents hydrateSidebarFooter miosOpenLauncherApp', {
      miosHomeUrl: 'home', miosConfigUrl: 'configure', miosFillKey: 'Ctrl+Alt+F', miosChatOff: () => false, syncSidebarShadow() { },
      Services: { prefs: { getStringPref: () => 'aichat,history,bookmarks' } }, Cu: { reportError: e => errors.push(String(e)) } });
    ctx.hydrateSidebarFooter(win);
    const buttons = bar.getLauncherActions().map(a => a.miosSidebar || a.view).sort();
    for (const view of ['mios-app-ai-chat', 'mios-app-terminal', 'mios-app-fill']) await bar.showView(view);
    return { buttons, did, errors };
  },

  // Panels over virtual time: a number waits, and the answer is the state (. hidden, S shown, P pinned, x pinned but hidden) at the start and after each wait.
  // A word goes to the tab panel, or to another as NAME:word; a word with + or - at its end holds the panel or lets it go; "all" adds the state of all three panels.
  steps({ cases }) {
    return cases.map(steps => {
      let now = 0, next = 1;
      const due = new Map();
      const timers = { setTimeout(fn, ms) { due.set(next, [now + ms, fn]); return next++; }, clearTimeout(id) { due.delete(id); } };
      const ctx = take('miosPanelState miosFillPins', {});
      const make = () => ctx.miosPanelState({ revealDelay: 100, hideDelay: 600 }, timers, () => { });
      const panels = { tabs: make(), chat: make(), term: make() };
      const one = p => p.pinned ? (p.shown ? 'P' : 'x') : p.shown ? 'S' : '.';
      let seen = one(panels.tabs);
      for (const step of steps.split(' ')) {
        const [name, word] = step.includes(':') ? step.split(':') : ['tabs', step];
        const p = panels[name];
        if (/^\d+$/.test(word)) {
          now += Number(word);
          for (const [id, [at, fn]] of [...due]) if (at <= now && due.delete(id)) fn();
          seen += one(p);
        } else if (word === 'all') seen += ' ' + Object.values(panels).map(one).join('');
        else if (word === 'fill' || word === 'unfill') ctx.miosFillPins(Object.values(panels), word === 'fill');
        else if (['edge', 'panel', 'away'].includes(word)) p.pointer(word);
        else if (/[+-]$/.test(word)) p.hold(word.slice(0, -1), word.endsWith('+'));
        else if (word === 'off') p.off = () => true;
        else if (word === 'pin' || word === 'unpin') p.pin(word === 'pin');
        else p[word]();
      }
      return seen;
    });
  },

  // miosPanelPlaces, miosPanelSize, miosEdgeDistance (in a window of 1000 x 600) and miosKeyMatches.
  layout({ cases }) {
    const ctx = take('miosPanelOptions miosPanelPlaces miosPanelSize miosEdgeDistance miosKeyMatches', {});
    const state = mark => ({ shown: 'SP'.includes(mark), pinned: mark === 'P' });
    return cases.map(([what, ...args]) => {
      if (what === 'size') return ctx.miosPanelSize(ctx.miosPanelOptions, ...args);
      if (what === 'edge') return ctx.miosEdgeDistance(...args, 1000, 600);
      if (what === 'key') return ctx.miosKeyMatches(...args);
      const [more, width, height, [tabs, chat, term], fill] = args;
      const place = ctx.miosPanelPlaces({ ...ctx.miosPanelOptions, ...more }, width, height, state(tabs), state(chat), state(term), Boolean(fill));
      // Every shown panel as "name left-right,top-bottom", with ~ when it floats over the page.
      const boxes = [['tabs', tabs], ['chat', chat], ['term', term]].filter(([, mark]) => mark !== '-').map(([name]) => {
        const box = place[name];
        const left = name === 'tabs' ? box.out : name === 'chat' ? width - box.out - box.width : box.left;
        if (box.out !== (box.beside ? 0 : 8)) throw new Error(`${name} keeps ${box.out} px from the edge`);
        const [l, r, t, b] = [left, left + box.width, box.top, box.top + box.height].map(Math.round);
        return `${name}${box.beside ? '' : '~'} ${l}-${r},${t}-${b}`;
      });
      return [...(place.below ? ['below'] : []), ...(place.fill ? ['fill'] : []), ...boxes].join(' ');
    });
  },

  // The constants that are worked out at startup, and the panels' style sheet.
  values({ os, built, glass }) {
    const ctx = take('miosTry miosHomeUrl miosTermKey miosTermPort miosTermEnabled miosTermUrl miosFillDefault miosFillKey miosPanelOptions ' +
      'miosGlassTheme miosGlassLight miosGlassColour miosPanelTokens miosPanelHeaderCss miosEdgeLight miosPanelSheet miosWindowsPortalGlassCss',
    { Services: { appinfo: appInfo(os), prefs: { getDefaultBranch: () => ({ getStringPref: (key, other) => built || other }) } } });
    return { home: ctx.miosHomeUrl, term: ctx.miosTermEnabled && ctx.miosTermUrl, fill: [ctx.miosFillKey, ctx.miosFillDefault],
      sheet: ctx.miosPanelSheet(), glass: (glass || []).map(args => ctx.miosWindowsPortalGlassCss(...args) !== '') };
  },

  // One window of the browser, made of the few parts hydrateMainWindowChrome() touches.
  window({ size, dpr = 1, steps, prefs, options, os, zen, popup, fillDefault = false, fillKey = 'Ctrl+Alt+F', terminal = true }) {
    const made = [], errors = [], sheets = [], watchers = [], set = new Map(Object.entries(prefs || {}));
    class El {
      constructor(tag, id) {
        Object.assign(this, { ownerDocument: doc, localName: tag, id: id || '', attrs: new Map(), children: [], heard: {},
          style: { setProperty(k, v) { this[k] = v; } } });
        made.push(this);
      }
      setAttribute(k, v) { this.attrs.set(k, String(v)); }
      getAttribute(k) { return this.attrs.get(k) ?? null; }
      hasAttribute(k) { return this.attrs.has(k); }
      removeAttribute(k) { this.attrs.delete(k); }
      toggleAttribute(k, on = !this.attrs.has(k)) { if (on) this.attrs.set(k, ''); else this.attrs.delete(k); return on; }
      appendChild(c) { c.parentNode = this; this.children.push(c); return c; }
      append(...c) { c.forEach(x => this.appendChild(x)); }
      addEventListener(t, f) { (this.heard[t] ??= []).push(f); }
      removeEventListener(t, f) { this.heard[t] = (this.heard[t] || []).filter(g => g !== f); }
      fire(t, ev) {
        for (const f of [...(this.heard[t] || [])]) f({ type: t, button: 0, pointerId: 1, preventDefault() { }, stopPropagation() { }, ...ev });
      }
      contains(x) { return x === this || this.children.some(c => c.contains(x)); }
      getBoundingClientRect() { return {}; }
      setPointerCapture() { }
      focus() { }
      fixupAndLoadURIString(url) { this.loaded = url; }
    }
    const doc = { activeElement: null, createElementNS: (ns, tag) => new El(tag), createXULElement: tag => new El(tag),
      getElementById: id => made.find(e => e.id === id && root.contains(e)) || null };
    const root = doc.documentElement = new El('html');
    // The parts that the browser itself brings; any other id is only there once the startup file has made it.
    for (const id of ['browser', zen ? 'navigator-toolbox' : 'sidebar-container', 'sidebar-box']) root.append(new El('box', id));
    const store = (k, v) => {
      if (v === undefined) set.delete(k); else set.set(k, v);
      watchers.forEach(([start, tell]) => k.startsWith(start) && tell());
    };
    const get = (k, other) => set.has(k) ? set.get(k) : other;
    const Services = { appinfo: appInfo(os), io: { newURI: uri => uri }, scriptSecurityManager: { createNullPrincipal: () => ({}) },
      prefs: { getIntPref: get, getBoolPref: get, setBoolPref: store, clearUserPref: k => store(k),
        setIntPref(k, v) { if (!Number.isInteger(v)) throw new Error(`not an int: ${k}=${v}`); store(k, v); },
        addObserver(start, tell) { watchers.push([start, tell]); }, removeObserver() { } } };
    let clock = 0;
    const win = new El('window');
    Object.assign(win, { document: doc, SidebarController: { inSingleTabWindow: Boolean(popup) }, innerWidth: size[0], innerHeight: size[1],
      desktopToDeviceScale: dpr, devicePixelRatio: dpr, performance: { now: () => clock += 1000 }, setTimeout: () => 1, clearTimeout() { },
      matchMedia: () => ({ matches: true, addEventListener() { } }), gBrowser: { selectedBrowser: { focus() { } } },
      windowUtils: { loadSheetUsingURIString(uri) { sheets.push(decodeURIComponent(uri)); }, USER_SHEET: 2 } });
    const ctx = take('miosTry miosPanelOptions miosPixel miosAdd miosPanelState miosPanelPlaces miosPanelSize miosFillPins miosKeyMatches ' +
      'miosPinButton hydrateMainWindowChrome miosTermPanel miosWindowsPortalGlassCss miosAcrylicWindows miosWindowsWindowChrome',
    { win, Services, Ci: {}, miosHomeUrl: 'https://portal.example/', miosTermEnabled: terminal, miosTermUrl: 'http://localhost/term',
      Cu: { reportError: e => errors.push(String(e)) }, miosFillDefault: fillDefault, miosFillKey: fillKey, miosPanelSheet: () => '',
      miosPageBeyond: () => () => { }, watchMiOSPanels() { }, hydrateChatSidebar() { }, miosZenWindow: () => Boolean(zen), miosZenWindowBefore() { },
      hydrateZenChrome() { }, miosAcrylicSheet: null,
      Cc: { '@mozilla.org/content/style-sheet-service;1': { getService: () => ({ loadAndRegisterSheet(uri) { sheets.push(decodeURIComponent(uri)); } }) } } });
    Object.assign(ctx.miosPanelOptions, options);
    ctx.hydrateMainWindowChrome(win);
    const panels = win._miosPanels || {};
    const whole = lengths => lengths.split(' ').map(v => Math.round(parseFloat(v)));
    const look = () => ({ page: whole(root.style['--mios-page-inset']), drag: root.getAttribute('mios-dragging'), resizing: root.hasAttribute('mios-resizing'),
      fill: root.hasAttribute('mios-fill'), edges: Object.values(panels).map(p => p.grip ? p.grip.getAttribute('edge') : null),
      loaded: made.filter(e => e.loaded).map(e => [e.loaded, e.parentNode.id, e.parentNode.parentNode.id]), prefs: Object.fromEntries([...set].filter(([k]) => k !== 'browser.tabs.allow_transparent_browser')
        .map(([k, v]) => [k.replace('mios.portal.', ''), v])) });
    const seen = [];
    for (const step of steps ? steps.split('; ') : []) {
      const [what, ...args] = step.split(' ');
      const [name, x, y] = args;
      if (what === 'show') panels[name].show();
      else if (what === 'hide') panels[name].hide();
      else if (what === 'pin') { panels[name].show(); panels[name].pin(true); }
      else if (what === 'click-pin') panels[name].pins[0].fire('click');
      else if (what === 'down') panels[name].grip.fire('pointerdown', { clientX: Number(x), clientY: Number(y) });
      else if (what === 'move') win.fire('pointermove', { clientX: Number(name), clientY: Number(x) });
      else if (what === 'up') win.fire('pointerup');
      else if (what === 'dblclick') panels[name].grip.fire('dblclick');
      else if (what === 'other') Services.prefs.setIntPref('mios.portal.size.' + name, Number(x));
      else if (what === 'fill-key') win.fire('keydown', { key: 'f', code: 'KeyF', ctrlKey: true, altKey: true, shiftKey: false, metaKey: false });
      else throw new Error('no step ' + what);
      seen.push(look());
    }
    if (errors.length) throw new Error(errors.join('\n'));
    return { seen, sheets, panels: Object.values(panels).map(p => p.box.id + ' ' + p.box.getAttribute('mios-side')), pixel: root.style['--mios-device-px'], grips: root.children.filter(e => e.id === 'mios-window-grip').length };
  },

  // Which of these settings the Settings page shows.
  async fields({ root, keys }) {
    const load = name => import(`${root}/usr/lib/mios/ts/portal/${name}.ts`);
    const [toml, settings] = [await load('toml'), await load('settings')];
    const shipped = fs.readFileSync(root + '/usr/share/mios/mios.toml', 'utf8');
    const model = settings.makeModel(shipped, toml.parseToml(shipped), null);
    return keys.filter(key => {
      const path = settings.splitPath(key);
      return settings.settingsPage(model, '#', toml.pathId(path.slice(0, -1)), '', -1).includes(`data-field="${toml.pathId(path)}"`);
    });
  }
};
Promise.resolve(does[input.what](input)).then(answer => process.stdout.write(JSON.stringify(answer)));
