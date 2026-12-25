// AI-hint: Runs the whole startup file with stand-ins for the browser's AI modules. Argument: true or false, whether its own models are on.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const keptHere={};
const fs=require('fs'),vm=require('vm');
const requests=[],errors=[];
// The shipped chat records of a browser that wants version 12 of them.
const shipped=[{feature:'chat',kind:'params',model:'generic',model_choice_id:'0',version:'12.4',modules:'kept'},
  {feature:'chat',kind:'params',model:'generic',model_choice_id:'0',version:'11.4',modules:'old'},
  {feature:'chat',kind:'params',model:'cloud',model_choice_id:'1',version:'12.4'}];
const utils={GENERIC_MODEL_NAME:'generic',FEATURE_MAJOR_VERSIONS:{chat:12},FALLBACK_MODELS:{},
  checkMajorVersion:(version,major)=>version.split('.')[0]===String(major),
  _setRemoteClientForTesting(client){utils.client=client;},async refreshModelsDataCache(){}};
class Tabs {getTabsToSuggest(tabs,grouped){return tabs.map((t,i)=>i).filter(i=>!grouped.includes(i));}}
const AIWindow={isAvailable:true,chatStore:{async findConversationById(id){return id==='kept'?{id,messageCount:2}:null;}}},AIWindowUI={BROWSER_ID:'chat',async getAiWindowElement(win){return win.element;}};
// The browser's own service for its models, which nothing may reach unasked.
const service='https://service.example/v1',native=[];
class openAIEngine {static endpoint=service;constructor(feature,url){Object.assign(this,{feature,url});}get isCustomEndpoint(){return this.url!==service;}
  static async _createEngine(cfg){const parent=await modules.EngineProcess.EngineProcess.getMLEngineParent();return parent.getEngine({pipelineOptions:cfg});}}
const AuthProvider=new class {asked=0;hasToUConsent=false;async hasAccess(){return this.hasToUConsent;}async getToken(){this.asked++;return 'person';}};
const tool=async()=>[{url:'http://localhost:8700/'},{url:'https://page.example/'}];
const modules={Utils:utils,openAIEngine:{openAIEngine},
  Chat:{Chat:{async fetchWithHistory({tokenPromise}){const token=await tokenPromise;return token?[token,await AuthProvider.getToken()]:[token];}}},
  MemoriesManager:{MemoriesManager:{shouldEnableMemoriesFromSchedulers:()=>AuthProvider.hasToUConsent}},
  Tools:{toolFns:{getOpenTabs:tool,searchBrowsingHistory:async()=>({results:await tool()})},
    GetPageContent:{getPageContent:async({url_list})=>url_list.map(url=>({url,ok:true,content:'text'}))}},TelemetryUtils:{TelemetryEngine:class {}},IntentClassifier:{IntentClassifier:{async getPromptIntent(){return 'search';}}},
  AuthProvider:{AuthProvider},AIWindow:{AIWindow},AIWindowUI:{AIWindowUI},MemoriesSchedulers:{MemoriesSchedulers:{}},
  EngineProcess:{EngineProcess:{async getMLEngineParent(){return {async getEngine({pipelineOptions}){native.push([pipelineOptions.baseURL,pipelineOptions.featureId]);return {};}};}}},
  TextGenerationEngine:{TextGenerationEngine:{shouldRoute:()=>true}},LinkPreview:{LinkPreview:{canRunOnDevice:false}},
  SmartTabGrouping:{SmartTabGroupingManager:Tabs},TranslationsParent:{TranslationsParent:{}},
  ChatConversation:{ChatConversation:class {engine={isCustomEndpoint:true};tokenToUrl={A_1:'https://x.example/a'};runWithGenerator(r){return r.args;}
    async generatePrompt(...a){return a;}}},
  UrlTokenizer:{expandUrlTokens:(text,urls)=>text.replace(/§(\w+)§/g,(m,name)=>urls[name])},
  SpeechRecognitionFeature:{SpeechRecognitionFeature:{isBlocked:false}},AppConstants:{AppConstants:{}},AboutNewTab:{AboutNewTab:{}},GenAI:{GenAI:{chatProviders:new Map()}}};
const texts=[],heard={},scripts=[],chosen={},later={};
const answer=body=>({json:async()=>body});
let say='local answer';const asked=[];
const extras={URL,Blob,FormData,fetch:async(url,options)=>{
  if(url.includes('translations-models'))return answer({data:[{fromLang:'de',toLang:'en'},{fromLang:'de',toLang:'en'},{fromLang:'en',toLang:'fr'}]});
  if(!options)return answer({data:shipped});
  if(url.endsWith('/audio/transcriptions'))return answer({text:'spoken '+options.body.get('language')});
  const body=JSON.parse(options.body);asked.push({url,...body});
  if(url.endsWith('/embeddings'))return answer({data:body.input.map(t=>({embedding:[t.length]}))});
  requests.push([url,body.model]);
  return answer({choices:[{message:{content:say}}]});}};
const ctx={locked:{},lockPref(k,v){ctx.locked[k]=v;},Ci:{},Cc:new Proxy({},{get:()=>({getService:()=>({loadAndRegisterSheet(){}})})}),
  Cu:{getGlobalForObject:()=>({L10nFileSource:{createMock:(...a)=>a[4][0].source},L10nRegistry:{getInstance:()=>({registerSources:x=>texts.push(...x)})}}),importGlobalProperties(names){for(const name of names)ctx[name]=extras[name];},reportError(e){errors.push(String(e));}},
  ChromeUtils:{importESModule(uri){
    const name=uri.split('/').pop().split('.')[0];
    if(modules[name])return modules[name];
    if(uri.endsWith('/SessionStore.sys.mjs'))return {SessionStore:{setCustomWindowValue:(_,key,value)=>{keptHere[key]=value;},getCustomWindowValue:(_,key)=>keptHere[key]||''}};
    throw new Error('not in this browser: '+uri);}},
  Services:{env:{get:name=>name==='MIOS_DESKTOP_PORTAL_GECKO_AI_BUILTIN_MODELS'?process.argv[2]:''},
    prefs:{unlockPref(key){delete ctx.locked[key];},getBoolPref:(key,other)=>key.endsWith('generateFromHistory')||other,setBoolPref(){},setStringPref(key,value){chosen[key]=value;},setIntPref(key,value){chosen[key]=value;},getStringPref:(key,other)=>other,
      getIntPref:()=>1792260000,clearUserPref(key){chosen[key]=null;},getDefaultBranch:()=>({deleteBranch(key){chosen[key]='own value';},setBoolPref(key,value){chosen[key]=value;}})},
    ppmm:{addMessageListener:(name,fn)=>{heard[name]=fn;},loadProcessScript:(url,later)=>scripts.push([url,later])},
    wm:{getMostRecentWindow:()=>({gBrowser:{selectedBrowser:{contentTitle:'Harbour',currentURI:{spec:'https://x.example/a'}}}}),getEnumerator:()=>[{gBrowser:{tabs:['https://x.example/','https://x.example/a'].map(spec=>({linkedBrowser:{currentURI:{spec},
      browsingContext:{currentWindowGlobal:{getActor:()=>({getText:async()=>({text:spec+'x'.repeat(99999)})})}}}}))}}]},
    obs:{addObserver(fn,topic){later[topic]=fn;}},io:{newURI:x=>x}}};
vm.createContext(ctx);vm.runInContext(fs.readFileSync(0,'utf8'),ctx);
if(process.argv[2]==='true')(async()=>{
  if(later['profile-after-change'])later['profile-after-change']();
  vm.runInContext("miosPublicAddress=async url=>/localhost/.test(url)?null:url",ctx);
  const {_createEngine}=openAIEngine,local=[];
  for(const [baseURL,featureId] of [[service,'chat'],['http://localhost:8700/v1','chat'],[service,'llm-telemetry'],[service,'title-generation']])
    local.push(Boolean((await _createEngine({baseURL,featureId,taskName:'text-generation'})).pipelineOptions));
  const ask=(url,feature='chat')=>modules.Chat.Chat.fetchWithHistory({conversation:{engine:new openAIEngine(feature,url)}});
  const result={errors,native,local,chosen,locked:ctx.locked,mios:await ask('http://localhost:8700/v1'),stranger:await ask(service),unasked:AuthProvider.asked,
    maker:(AuthProvider.hasToUConsent=true,await ask(service)),after:await AuthProvider.getToken(),
    memories:['history','conversation'].map(source=>modules.MemoriesManager.MemoriesManager.shouldEnableMemoriesFromSchedulers(source)),
    records:(await utils.client.get()).map(r=>[r.model_choice_id,r.model]),graded:await new modules.TelemetryUtils.TelemetryEngine().getTriggers()};
  const pages=['http://localhost:8700/','https://page.example/'];
  for(const url of [service,'http://localhost:8700/v1']){
    const talk=Object.assign(new modules.ChatConversation.ChatConversation(),{engine:new openAIEngine('chat',url)});
    const {toolFns,GetPageContent}=modules.Tools;
    result[url]=[await talk.generatePrompt('x',pages[0],{memoriesEnabled:true,contextMentions:pages.map(url=>({url}))}),await toolFns.getOpenTabs({},talk),
      (await toolFns.searchBrowsingHistory({},talk)).results,(await GetPageContent.getPageContent({url_list:pages},talk)).map(p=>p.ok)];
  }
  process.stdout.write(JSON.stringify(result));
})().catch(error=>{console.error(error,errors);process.exitCode=1;});
else (async()=>{
  const engine=await modules.openAIEngine.openAIEngine._createEngine({baseURL:'https://cloud.example/v1',modelId:'cloud'});
  const said=await engine.run({args:[{role:'user',content:'what is this?'}]});
  const result={native,chosen,requests:[...requests],errors:[...errors],said:said.text,records:await utils.client.get(),
    intent:await modules.IntentClassifier.IntentClassifier.getPromptIntent('what is this?')};
  const use=async(taskName,request,words)=>{
    say=words;asked.length=0;
    const parent=await modules.EngineProcess.EngineProcess.getMLEngineParent();
    const engine=await parent.getEngine({pipelineOptions:{taskName}});
    const pieces=[];
    if(request.prompt)for await(const piece of engine.runWithGenerator(request))pieces.push(piece.text);
    return {out:request.prompt?pieces:await engine.run(request),asked:[...asked]};
  };
  const tools=['get_page_content','search_the_web','run_search'].map(name=>({type:'function',function:{name}}));
  result.tools=await use('text-generation',{args:[{role:'system',content:'your tools'},{role:'user',content:'x'}],tools,inferenceParams:{tool_choice:'auto'}},'answer');
  result.chatName=await use('text-generation',{args:[{role:'user',content:'x'}]},'A name');
  result.addresses=new modules.ChatConversation.ChatConversation().runWithGenerator({args:[{role:'user',content:'Summarize page: §A_1§'}]});
  result.keyPoints=await use('llama-text-generation',{prompt:[{role:'user',content:'x'}]},'One. Two.');
  result.groupName=await use('text2text-generation',{args:['titles: a']},'"Linux News".');
  result.vectors=await use('feature-extraction',{args:[['a','bb']]},'');
  result.llama=modules.TextGenerationEngine.TextGenerationEngine.shouldRoute({backend:'llama.cpp'});
  result.canRun=modules.LinkPreview.LinkPreview.canRunOnDevice;
  result.page=await use('text-generation',{args:[{role:'user',content:'Summarize page: https://x.example/a'}],tools},'about harbours');
  say='{"tabs":[1]}';
  result.tabs=await new Tabs().findSimilarTabsLogisticRegression({groupedIndices:[0],alreadyGroupedIndices:[],
    allTabs:[{label:'one'},{label:'two'},{label:'three'}]});
  result.languages=await modules.TranslationsParent.TranslationsParent.getNonPivotLanguagePairs();
  const sent=[],port={postMessage:m=>sent.push(m),close(){}},page={innerWindowId:7,languageState:{}};
  const translator=await modules.EngineProcess.EngineProcess.getTranslationsEngineParent();
  translator.startTranslation({sourceLanguage:'de',targetLanguage:'en'},port,page);
  port.onmessage({data:{type:'TranslationsPort:GetEngineStatusRequest'}});
  asked.length=0;say='{"texts":["<b>harbour</b>"]}';
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:1,sourceText:'<b>Hafen</b>'}});
  // These two wait for the first answer and then go into one question, which comes back too short.
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:2,sourceText:'Stadt'}});
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:3,sourceText:'Land'}});
  await new Promise(r=>setTimeout(r,20));
  say='{"other":1}';
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:6,sourceText:'anders'}});
  await new Promise(r=>setTimeout(r,20));
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:4,sourceText:'weg'}});
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:5,sourceText:'nie gefragt'}});
  translator.discardTranslations(7);
  await new Promise(r=>setTimeout(r,20));
  result.translation={sent,asked:asked.map(a=>a.messages[1].content),ready:page.languageState.isEngineReady};
  const spoken=[];
  for(const isBlocked of [false,true]){
    modules.SpeechRecognitionFeature.SpeechRecognitionFeature.isBlocked=isBlocked;
    await heard['mios:speech']({target:{sendAsyncMessage:(n,m)=>spoken.push(m)},data:{id:1,audio:new ArrayBuffer(4),type:'audio/ogg',language:'de-DE'}});
  }
  result.speech={spoken,everyProcess:scripts.map(x=>x[1]),url:scripts[0][0].slice(0,5)};
  result.texts=texts.join('');result.locked=ctx.locked;
  // The browser's own ways into its chat sidebar.
  const opened=[],chat={shown:false,pinned:false,hold(){},show(){chat.shown=true;},hide(){chat.shown=chat.pinned=false;},pin(on){chat.pinned=on;},box:{getBoundingClientRect(){}},focus(){}};
  const on={},fire=async name=>{for(const run of on[name]||[])await run();};
  const win={addEventListener:(name,run)=>{(on[name]||=[]).push(run);},_miosPanels:{tabs:{inUse:()=>false,hold(){},show(){},hide(){}},chat},document:{getElementById:()=>null},
    element:{conversation:null,get conversationId(){return this.conversation&&this.conversation.id;},openConversation:c=>opened.push(c)},SidebarController:{async show(){return true;},hide(){},isOpen:false,_state:{}}};
  ctx.win=win;vm.runInContext('routeSidebarToPanels(win)',ctx);
  const before=AIWindowUI.isSidebarOpen(win);
  await AIWindowUI.openSidebar(win,'talk');
  AIWindowUI.closeSidebar(win);
  result.sidebar={before,after:AIWindowUI.isSidebarOpen(win),opened:[...opened],ownTabs:AIWindow._aiWindowTabStateManagers.has(win)};
  // The tab panel opens the browser's launcher expanded (Zen's tab panel has no launcher: tabs.opening is guarded).
  result.launcherExpanded=win.SidebarController._state.launcherExpanded===true;
  // The panel is pinned, the browser closes its own sidebar, the window comes back, and the person closes the panel.
  chat.pin(true);win.SidebarController.hide({dismissPanel:false});
  result.pin=[chat.pinned,keptHere['mios-pinned']];
  Object.assign(chat,{shown:false,pinned:false});await fire('SSWindowStateReady');
  result.pin.push(chat.shown&&chat.pinned);
  win.SidebarController.hide();result.pin.push(chat.pinned,keptHere['mios-pinned']);
  // A conversation is shown, the window comes back with a new empty chat, and later the person starts a new chat.
  win.element.conversation={id:'kept',messageCount:2};await fire('ai-window:opened-conversation');
  result.conversation=[keptHere['mios-conversation']];
  win.element.conversation={id:'fresh',messageCount:0};opened.length=0;await fire('SSWindowStateReady');
  result.conversation.push(opened.map(c=>c.id));
  win.element.conversation={id:'kept',messageCount:2};opened.length=0;await fire('SSWindowStateReady');
  result.conversation.push(opened.length);
  win.element.conversation={id:'empty',messageCount:0};await fire('ai-window:conversation-changed');
  result.conversation.push(keptHere['mios-conversation']);
  AIWindow.isAvailable=false;
  result.off=[AIWindow.isAIWindowActive(win),vm.runInContext('miosChatOff()',ctx)];
  process.stdout.write(JSON.stringify(result));
})().catch(error=>{console.error(error,errors);process.exitCode=1;});
