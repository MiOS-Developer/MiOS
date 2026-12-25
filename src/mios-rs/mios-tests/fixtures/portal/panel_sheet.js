// AI-hint: Prints the style sheet that the startup file gives the Portal's panels.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const fs=require('fs'),vm=require('vm');
const text=fs.readFileSync(0,'utf8'),ctx=vm.createContext({});
vm.runInContext(text.slice(text.indexOf('\nconst miosPanelOptions = ')).match(/^[\s\S]*?\n\};?\n/)[0],ctx);
const from=text.indexOf('\nconst miosGlassTheme = '),to=text.indexOf('\nfunction ensureMiOSChatProvider(');
process.stdout.write(JSON.stringify(vm.runInContext(text.slice(from,to)+'\nmiosPanelSheet();',ctx)));
