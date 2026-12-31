// AI-hint: Runs the assistant menu and its web pages in the chat panel, with stand-in pages, names and accounts. Argument: true or false, whether the browser's own models are on.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const fs=require('fs'),vm=require('vm');
const text=fs.readFileSync(0,'utf8');
// As much of a document as the menu and the panel need.
class Node {
  constructor(name){Object.assign(this,{localName:name,children:[],heard:{},set:{},className:'',hidden:false,own:'',style:{}});
    this.classList={add:c=>{this.className+=' '+c;},toggle:(c,on)=>{this.className=this.className.split(' ').filter(x=>x!==c).concat(on?c:[]).join(' ');},contains:c=>this.className.split(' ').includes(c)};}
  get ownerDocument(){return doc;}
  get textContent(){return this.own+this.children.map(c=>c.textContent).join('');}
  set textContent(value){this.own=value;this.children=[];}
  appendChild(node){node.parentNode=this;this.children.push(node);return node;}
  append(...nodes){for(const node of nodes)if(node instanceof Node)this.appendChild(node);else this.own+=node;}
  insertBefore(){}
  remove(){this.parentNode.children=this.parentNode.children.filter(c=>c!==this);}
  setAttribute(key,value){this.set[key]=value;}
  toggleAttribute(key,on){this.set[key]=on;}
  hasAttribute(key){return Boolean(this.set[key]);}
  addEventListener(type,fn){this.heard[type]=fn;}
  getBoundingClientRect(){return {left:0,right:0,top:0,bottom:0,width:0,height:1};}
  getRootNode(){return this.root||this.parentNode.getRootNode();}
  contains(node){for(let at=node;at;at=at.parentNode)if(at===this)return true;return false;}
  closest(selector){for(let at=this;at;at=at.parentNode)if(at.fits(selector))return at;return null;}
  focus(){doc.activeElement=this;}
  fits(part){return part.split(',').some(one=>{const [,name,id,cls,not]=one.trim().match(/^([\w-]*)(?:#([\w-]+))?(?:\.([\w-]+))?(:not\(\[hidden\]\))?$/);
    return (!name||this.localName===name)&&(!id||this.id===id)&&(!cls||this.className.split(' ').includes(cls))&&(!not||!this.hidden);});}
  all(){return this.children.flatMap(c=>[c,...c.all()]);}
  querySelectorAll(selector){return selector.startsWith(':scope > ')?this.children.filter(c=>c.fits(selector.slice(9))):this.all().filter(c=>c.fits(selector));}
  querySelector(selector){return this.querySelectorAll(selector)[0]||null;}
  getElementById(id){return this.querySelector('#'+id);}
}
const uri=spec=>{const u=new URL(spec);return {spec,host:u.hostname,asciiHost:u.hostname,asciiHostPort:u.host,filePath:u.pathname};};
// What the names stand for: this computer, its networks, and the rest of the world.
const names={localhost:['127.0.0.1','::1'],'127.0.0.1':'127.0.0.1','192.168.1.2':'192.168.1.2','nas.example':'192.168.1.2','pc.tailnet.example':['8.8.4.4','100.101.2.3'],'page.example':['8.8.8.8','2001:db8::1']};
// The assistants' pages: what they load, and what their text box gets.
const loaded=[],told=[],opened=[],mios=[],still=[],prefs={};
const sites={'zeta.example':{box:true},'mail.zeta.example':{box:true},'alpha.example':{box:true,own:'/talk/abcd1234'},'sign-in.example':{box:false}};
class Page extends Node {
  constructor(){super('browser');this.currentURI=uri('https://none.example/');this.currentURI.spec='about:blank';const heard={};
    this.messageManager={addMessageListener:(key,fn)=>{heard[key]=fn;},removeMessageListener:key=>{delete heard[key];},loadFrameScript(){},
      sendAsyncMessage:(_,{key,way,question})=>{const site=sites[this.currentURI.host];if(way==='rest'){still.push(()=>heard[key]({data:'still'}));return;}
        if(way!=='look')told.push([this.currentURI.host,way,question]);
        setImmediate(()=>heard[key]({data:way==='look'?Boolean(site&&site.box):site.typed?'typed':'sent'}));}};}
  addProgressListener(watch){this.watch=watch;}
  fixupAndLoadURIString(url,{headers}){loaded.push([url,(headers&&headers.text)||null]);this.arrive(url);}
  arrive(url,from=url){this.currentURI=uri(url);setImmediate(()=>{
    this.watch.onStateChange({isTopLevel:true},{originalURI:uri(from),URI:uri(url)},3);
    const site=sites[this.currentURI.host];if(from===url&&site&&site.own)this.currentURI=uri(new URL(site.own,url).href);});}
}
const doc={createElementNS:(_,name)=>new Node(name),createXULElement:()=>new Page()};
const entry=(name,more)=>({name,id:name.toLowerCase().split(' ').pop(),iconUrl:'chrome://icons/'+name,maxLength:500,...more});
const GenAI={isBlocked:false,getPageUrl:({currentURI})=>/^http/.test(currentURI.spec)?currentURI.spec:undefined,
  async prepareChatPromptPrefix(){},buildChatPrompt:(question,context)=>question.value+context.selection,
  async handleAskChat(question){mios.push(question.value);},buildAskChatMenu(){},
  chatProviders:new Map([['https://zeta.example/new',entry('Zeta',{supportAutoSubmit:true})],['https://alpha.example',entry('Big Alpha',{header:'X-Ask'})],
    ['http://localhost:8080',entry('localhost')],['https://search.beta.example/ff?fr=some_widget',entry('Beta Search')]])};
const kept={};
// Whether the person has an account with the browser's maker, or gets one when asked to.
const account={has:false,gets:false,asked:0};
const names1={'0':{brandName:'MiOS AI'},'1':{shortName:'Gemini 3',brandName:'Gemini'},'2':{shortName:'Qwen 3',brandName:'Qwen'}};
const modules={GenAI,getCachedModelsData:()=>names1,AuthProvider:{get hasToUConsent(){return account.has;},isSignedIn:async()=>account.has},
  AIWindow:{async launchSignInFlow(){account.asked++;account.has=account.gets;return account.gets;}},SessionStore:{setCustomWindowValue:(_,key,value)=>{kept[key]=value;},getCustomWindowValue:(_,key)=>kept[key]||''},
  AIWindowUI:{BROWSER_ID:'ai-window-browser',openSidebar:async()=>{chat.shown=true;}}};
const ctx={URL,URLSearchParams,Ci:{nsIWebProgressListener:{STATE_STOP:1,STATE_IS_DOCUMENT:2,LOCATION_CHANGE_SAME_DOCUMENT:1},nsIWebProgress:{},nsIChannel:{[Symbol.hasInstance]:()=>true},nsIDNSService:{}},
  Cc:new Proxy({},{get:()=>({createInstance:()=>({setByteStringData(value){this.text=value;}})})}),ChromeUtils:{importESModule:()=>modules,generateQI(){}},miosPanelHeaderCss:'',
  Services:{env:{get:()=>process.argv[2]},scriptSecurityManager:{createNullPrincipal(){}},uuid:{generateUUID:()=>Math.random()},tm:{},
    io:{newURI:uri,hostnameIsLocalIPAddress:({host})=>host.startsWith('192.168.'),hostnameIsSharedIPAddress:({host})=>host.startsWith('100.')},
    dns:{asyncResolve(host,_,__,___,{onLookupComplete}){const ips=[names[host]].flat().filter(Boolean);
      setImmediate(()=>onLookupComplete(null,ips.length?{QueryInterface(){},hasMore:()=>ips.length,getNextAddrAsString:()=>ips.shift()}:null));}},prefs:{getStringPref:(key,other)=>prefs[key]||other,setStringPref:(key,value)=>{prefs[key]=value;},clearUserPref:key=>{delete prefs[key];}}}};
vm.createContext(ctx);
vm.runInContext(text.match(/^const mios(HomeUrl|ConfigUrl|ChatUrl|ChatName|LocalName|WebAllowed|BuiltIn) = .*;$/gm).join('\n')+
  text.match(/^function miosPinButton[\s\S]*?^}/m)[0]+
  text.slice(text.indexOf('\nconst miosAdd = '),text.indexOf('\nfunction allowSidebarInSmartWindow(')),ctx);
GenAI.chatProviders.set(vm.runInContext('miosChatUrl',ctx),entry('MiOS AI'));

const box=new Node('box'),stack=box.appendChild(new Node('stack'));
const place=Object.assign(stack.appendChild(new Node('browser')),{id:'ai-window-browser',isConnected:true});
const element=Object.assign(new Node('ai-window'),{mode:'sidebar',availableModels:{1:{model:'m',brandName:'MiOS AI'}},shadowRoot:new Node('root'),isConnected:true,
  conversation:{messages:[]},restoreModelChoiceOverride(choice){this.choice=choice;},
  submitChatMessage:({text})=>mios.push(text),onCreateNewChatClick(){this.conversation.messages=[];mios.push('new chat');},focusSmartbar(){this.asked=true;},loadStarterPrompts(){},requestUpdate(){}});
const root=element.shadowRoot;root.adoptedStyleSheets=[];
for(const id of ['aichat-browser','ai-window-smartbar'])root.appendChild(Object.assign(new Node('part'),{id}));
const inside=place.contentDocument=Object.assign(new Node('document'),{documentURI:'chrome://browser/content/aiwindow/aiWindow.html',querySelector:()=>element,
  defaultView:{innerWidth:300,innerHeight:500,browsingContext:{embedderElement:place},CSSStyleSheet:class{replaceSync(){}},ResizeObserver:class{observe(){}},MutationObserver:class{observe(){}}}});
Object.defineProperty(element,'ownerDocument',{value:inside});
const chat={box,shown:true,hold(){},pins:[]};
const win={document:Object.assign(doc,{querySelectorAll:()=>[place],getElementById:()=>place,l10n:{}}),_miosPanels:{chat},PopupNotifications:{_isActiveBrowser:()=>false},setTimeout:(fn)=>setImmediate(fn),
  ResizeObserver:class{observe(){}},openTrustedLinkIn:(...a)=>opened.push(a),addEventListener(){},gBrowser:{addTabsProgressListener(){},selectedBrowser:new Node('browser')}};
win.browsingContext={topChromeWindow:win};doc.defaultView=win;
Object.assign(ctx,{win});vm.runInContext('offerMiOSAgents(win)',ctx);

const list=new Node('panel-list');list.appendChild(new Node('hr'));list.root={host:new Node('input-model-select')};
const rows=()=>{inside.heard.showing({composedTarget:list});return list.querySelectorAll('.model-item');};
const choose=name=>rows().find(row=>row.textContent===name).heard.click();
const settled=async()=>{for(let i=0;i<60;i++)await new Promise(setImmediate);};
const ask=async(text,more)=>{element.submitChatMessage({text,...more});await settled();};
const pane=()=>stack.querySelector(':scope > .mios-web:not([hidden])'),page=()=>pane()&&pane().children[2];
const note=()=>{const n=pane().children[1];return n.hidden?'':n.textContent;};
const take=list=>list.splice(0);
const result={rows:rows().map(row=>[row.textContent,row.querySelector('img').src,row.querySelectorAll('img').length>1]),titles:list.querySelectorAll('h2').map(h=>h.textContent)};
if(process.argv[2]==='true')(async()=>{
  const pick=async name=>{choose(name);await settled();return [element.choice??null,kept['mios-agent']??'',account.asked];};
  result.refused=await pick('Gemini 3');await ask('one');
  account.gets=true;element.conversation.messages=[{modelId:vm.runInContext('miosChatName',ctx)}];
  result.signedIn=await pick('Gemini 3');await ask('two');result.heard=take(mios);
  result.tick=rows().filter(row=>row.querySelectorAll('img').length>1).map(row=>row.textContent);
  result.back=await pick('MiOS AI');await pick('Gemini 3');
  // To go on with something that the browser remembers.
  await ask('own',{skipPromptGeneration:true});result.own=[element.choice,kept['mios-agent'],take(mios)];await pick('Gemini 3');
  // The window comes back, and the account is gone.
  Object.assign(account,{has:false,gets:false});await ask('three');result.gone=[element.choice,kept['mios-agent'],take(mios),take(loaded)];
  process.stdout.write(JSON.stringify(result));
})().catch(e=>{console.error(e);process.exit(1);});
else if(rows().length>1)(async()=>{
  choose('Zeta');await settled();result.chosen=[take(loaded),Boolean(pane()),element.availableModels.mios.brandName,kept['mios-agent']];
  await ask('one');result.first=[take(loaded),take(told),note()];
  take(still).forEach(now=>now());await settled();result.answered=note();
  await ask('two',{contextPageUrl:'https://page.example/a',contextMentions:[{url:'http://localhost:8700/'},{url:'http://127.0.0.1/'},{url:'http://192.168.1.2/'},{url:'http://nas.example/'},{url:'https://pc.tailnet.example/'},{url:'https://gone.example/'},{url:'about:config'},{url:'https://page.example/b'}]});
  result.second=[take(loaded),take(told),note()];
  const zeta=page();result.asks=[win.PopupNotifications._isActiveBrowser(zeta)];
  choose('Big Alpha');await settled();page().arrive('https://elsewhere.example/');take(loaded);await settled();await ask('three');result.header=[take(loaded),take(told),element.availableModels.mios.brandName,zeta.parentNode.hidden];
  result.asks.push(win.PopupNotifications._isActiveBrowser(zeta));
  choose('MiOS AI');result.back=[pane(),rows().map(row=>row.querySelectorAll('img').length>1)];await ask('four');element.onCreateNewChatClick();result.mios=[take(mios),take(loaded)];
  choose('Zeta');result.again=[page()===zeta,take(loaded)];
  result.elsewhere=[];for(const other of ['https://elsewhere.example/','https://mail.zeta.example/']){zeta.arrive(other);await settled();await ask('five');result.elsewhere.push([take(loaded),take(told)]);}
  sites['zeta.example'].typed=true;await ask('six');result.typed=[take(told),note()];
  prefs['mios.portal.assistants.page.zeta']='https://zeta.example/chat/kept1234';pane().remove();choose('Zeta');await settled();result.kept=take(loaded);
  element.onCreateNewChatClick();await settled();result.renewed=[Boolean(pane()),take(loaded),take(mios)];sites['zeta.example']={box:false};await ask('seven');result.signIn=[take(loaded),take(told),note()];
  sites['zeta.example']={box:true};page().arrive('https://zeta.example/new');await settled();result.signedIn=[take(loaded),take(told)];
  chat.shown=false;await GenAI.handleAskChat({value:'What is '},{selection:'this',window:win});await settled();result.selected=[chat.shown,take(told),take(mios)];
  for(const pageUrl of ['https://page.example/a','http://localhost:8700/?key=1']){await GenAI.handleAskChat({value:'Summarize '},{contentType:'page',pageUrl,selection:pageUrl,window:win});await settled();}
  result.page=[take(told),take(mios),kept['mios-agent']];choose('Zeta');
  result.header_row=pane().children[0].children.map(part=>part.title||part.textContent||part.src);pane().children[0].children[0].heard.click();result.backButton=[pane(),kept['mios-agent'],element.asked];choose('Zeta');
  inside.heard['smartwindow-history-menu:open-chat']();result.old=[pane(),kept['mios-agent']];
  inside.heard['aiwindow-input-model-select:open-settings']({stopPropagation(){}});result.settings=opened;
  choose('Open WebUI');await settled();result.local=[take(loaded)];sites['localhost']={box:true};
  await ask('eight',{contextPageUrl:'http://localhost:8700/'});result.local.push(take(told),note());
  process.stdout.write(JSON.stringify(result));
})().catch(e=>{console.error(e);process.exit(1);});else process.stdout.write(JSON.stringify(result));
