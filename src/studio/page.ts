import { plotScript, plotStyle } from './plots.js';

// This dashboard is self-contained and reads only the supplied summary.
// All values derived from a workload are inserted with textContent.
export function page(json: string) {
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>Fast Anything · Studio</title>
<style>
:root{color-scheme:dark;--bg:#141515;--panel:#1b1c1c;--fg:#f5f2e9;--muted:#a5a7a5;--line:#343634;--accent:#ff7239;--good:#84e5b3;--warn:#ffd496;--bad:#ff8e86;--code:'Cascadia Mono',Consolas,monospace}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.5 'Segoe UI',system-ui,sans-serif;font-variant-numeric:tabular-nums}
a{color:var(--accent);text-decoration:none}a:hover{text-decoration:underline}
button,input,select{font:inherit;color:inherit;border:1px solid var(--line);border-radius:7px;background:var(--bg);padding:9px 13px}
button,select{cursor:pointer}button:focus-visible,select:focus-visible,input:focus-visible,a:focus-visible{outline:2px solid var(--accent);outline-offset:3px}
main,.top{width:min(1340px,93%);margin:auto}
header{border-bottom:1px solid var(--line)}.top,.brand,.split,.filters,.row,.legend{display:flex;align-items:center;gap:14px}
.top{min-height:74px;justify-content:space-between}.brand{gap:9px;font-weight:720;font-size:19px;letter-spacing:-.7px}.brand strong{color:var(--accent);font-weight:550}
.meta{color:var(--muted);font:12px var(--code)}main{padding:42px 0 34px}
h1,h2,h3,p{margin:0}h1{font-size:clamp(28px,3vw,44px);line-height:1.13;font-weight:620;letter-spacing:-1.6px;overflow-wrap:anywhere}
h2{font-size:24px;line-height:1.22;letter-spacing:-.7px;overflow-wrap:anywhere}h3{font-size:16px;font-weight:580;margin-bottom:16px}
.kicker,.stamp{font:12px var(--code);letter-spacing:1.15px;text-transform:uppercase;color:var(--muted)}
.kicker{margin-bottom:10px}.split{justify-content:space-between;flex-wrap:wrap}
.stats{display:flex;gap:32px}.stat b{display:block;font:600 26px/1.15 var(--code);color:var(--fg)}small,.stat{font-size:13px;color:var(--muted)}
.content{display:grid;grid-template-columns: minmax(262px,27%) minmax(0,1fr);gap:24px;margin-top:30px}
aside,#main{min-width:0}.filters{display:grid;grid-template-columns:minmax(0,1fr) 102px;gap:8px}.filters input,.filters select{min-width:0;width:100%;font-size:14px;padding:9px}
#list{margin-top:11px;display:grid;align-content:start;max-height:calc(100vh - 200px);overflow-y:auto;gap:6px;padding:3px}
.item{border:1px solid transparent;text-align:left;padding:13px;background:transparent;overflow:hidden}
.item:hover{background:#242625}.item[aria-current=true]{border-color:#88462a;background:#30231d;box-shadow:inset 3px 0 var(--accent)}
.item span{display:block;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.item .name{font-weight:600;margin:4px 0}.stamp{font-size:11px}
.state{display:inline-block;font:12px var(--code);text-transform:uppercase;color:var(--muted);letter-spacing:.5px}
.good{color:var(--good)!important}.warn{color:var(--warn)!important}.bad{color:var(--bad)!important}
.box{padding:23px;border:1px solid var(--line);background:var(--panel);border-radius:12px}
#main{display:grid;grid-template-columns:minmax(0,1fr);gap:16px;align-content:start}.stamp + h2{margin-top:6px}
.hero{background:linear-gradient(120deg,#252521,var(--panel) 70%)}.hero .split{margin:0 0 12px}
.metrics{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:16px;margin:25px 0 8px}
.metric b{display:block;font-size:clamp(18px,2.1vw,30px);letter-spacing:-.9px;overflow-wrap:anywhere;line-height:1.2}
.metric small{display:block;margin-bottom:5px}
.line{padding-top:14px;margin-top:14px;border-top:1px solid var(--line);overflow-wrap:anywhere}
.row{padding:12px 0;justify-content:space-between;border-top:1px solid var(--line);flex-wrap:wrap}
.row strong,.barlabel{overflow-wrap:anywhere;font-weight:550}.row span{font:14px var(--code)}
.bar{margin:13px 0;display:grid;grid-template-columns:minmax(95px,27%) minmax(28px,1fr) 90px;gap:14px;align-items:center}
.rail{height:11px;background:#303231;border-radius:3px;overflow:hidden}.fill{height:100%;border-radius:3px;background:var(--accent)}
.bar output{text-align:right;font:13px var(--code)}
.barlabel{font-size:14px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.muted{color:var(--muted)}.samples{display:flex;align-items:flex-end;gap:4px;height:118px;margin:18px 0 10px}
.cluster{display:flex;gap:2px;height:100%;align-items:flex-end;flex:1}
.cluster i{display:block;flex:1;min-height:1px;max-width:22px;border-radius:2px 2px 0 0}.legend{font-size:12px;color:var(--muted);flex-wrap:wrap}
.legend i{display:inline-block;width:10px;height:10px;border-radius:2px;margin-right:5px}
.note{font-size:13px;color:var(--muted);margin:10px 0 0}.box,.split,.trial,.row>*,.metric{min-width:0;max-width:100%;overflow-wrap:anywhere}.trial{font-size:14px;text-overflow:ellipsis}.selection{display:none}
footer{border-top:1px solid var(--line);padding-top:18px;margin-top:30px;font-size:13px;color:var(--muted)}
@media(max-width:820px){.content{grid-template-columns:minmax(0,1fr);gap:16px}main{padding-top:23px}.stats{gap:17px}.stat b{font-size:19px}
#list{display:flex;max-height:none;overflow-x:auto}.item{flex:0 0 235px}.box{padding:17px}.meta{font-size:11px}.version{display:none}.split{gap:10px}}
@media(max-width:480px){.trial{width:100%}.selection{display:block;color:var(--muted);font:13px/1.5 var(--code);margin-top:12px}.brand{font-size:17px}.top{min-height:58px}.metrics{gap:8px}.bar{grid-template-columns:94px minmax(30px,1fr) 80px;gap:8px}.bar output{font-size:12px}.metric b{font-size:17px}.metric small{font-size:12px}.cluster,.samples{gap:1px}.stats{width:100%;justify-content:space-between}}
${plotStyle}
</style></head>
<body><header><div class="top">
<div class="brand"><svg aria-hidden="true" width="31" height="28" viewBox="0 0 32 28"><g transform="skewX(-13) translate(7,1)"><path fill="currentColor" d="M0 0h24v6H0zM0 10h17v6H0z"/><path fill="#ff7239" d="M0 20h8v6H0z"/></g></svg>
Fast Anything <strong>Studio</strong></div><div class="meta"><span class="version" id="version"></span>LOCAL SNAPSHOT</div></div></header>
<main><div class="split"><div><p class="kicker">Project</p><h1 id="project"></h1></div><div class="stats" id="stats"></div></div>
<div class="content">
<aside><div class="filters"><input type="search" id="query" aria-label="Filter results" placeholder="Find a run…">
<select id="type" aria-label="Run type"><option value="">All runs</option><option value="optimization">Scans</option><option value="size">Build size</option><option value="resources">Resources</option><option value="leaks">Memory checks</option><option value="service">HTTP</option><option value="guard">Guard</option><option value="investigate">History</option></select></div>
<nav id="list" aria-label="Saved runs"></nav></aside>
<section id="main" aria-live="polite"></section></div>
<footer>Saved on this machine. Run <code>fast studio</code> again to refresh. <span id="status"></span></footer></main>
<script type="application/json" id="data">${json}</script>
<script>
'use strict';
const id=s=>document.getElementById(s),data=JSON.parse(id('data').textContent),main=id('main'),list=id('list');
const words={guard:'Guard',optimization:'Scan',service:'HTTP service',investigate:'Investigation',resources:'Resources',leaks:'Memory check',size:'Build size'};
const time=s=>s>=1?s.toFixed(2)+' s':(1000*s).toFixed(s<.01?2:1)+' ms';
const ratio=n=>n.toFixed(2)+'×',pct=n=>(100*n).toFixed(1)+'%';
const date=v=>new Date(v).toLocaleString(undefined,{month:'short',day:'numeric',hour:'2-digit',minute:'2-digit'});
const tone=s=>['stable','verified','keep','applied','pass','passed'].includes(s)?'good':['growth','mismatch','rejected','regression'].includes(s)?'bad':s==='inconclusive'?'warn':'';
function put(parent,tag,text='',cls=''){
 const e=document.createElement(tag);e.className=cls;e.textContent=text;parent.append(e);return e;
}
function box(name,cls=''){
 const section=put(main,'section','','box '+cls);
 if(name) put(section,'h3',name);
 return section;
}
function metric(parent,name,value,cls=''){
 const cell=put(parent,'div','','metric');
 put(cell,'small',name);put(cell,'b',value,cls);
}
function row(parent,label,value,text,cls=''){
 const cell=put(parent,'div','','row');
 put(cell,'strong',label);
 put(cell,'span',value,cls);
 if(text) put(cell,'small',text);
}
function bar(parent,label,value,scale,hue,title){
 const b=put(parent,'div','','bar');
 const l=put(b,'div',label,'barlabel');l.title=title||label;
 const fill=put(put(b,'div','','rail'),'div','','fill');
 fill.style.width=Math.max(0,Math.min(100,scale*100))+'%';fill.style.background=hue;
 put(b,'output',value);
}
${plotScript}
function trialView(host,t,winner){
 host.replaceChildren();
 put(host,'p',t.id+' · '+t.label+' · '+t.status,'selection');
 if(t.state==='prepared'){put(host,'p','This draft has no verification result.','note');return}
 if(t.passing)put(host,'p','Passing tests · '+t.passing.before+' → '+(t.passing.after??'unconfirmed'),'note');
 if(t.suite)put(host,'p','Reviewed checks · '+t.suite.passed+' of '+t.suite.total+' passed · '+t.suite.status,'note');
 const x=t.timing;
 if(!x){put(host,'p','This trial has no timing result. Open the full report to review the available checks.','note');return}
 const goal=x.resources?.find(r=>r.selected);
 if(goal){
   put(host,'h3',goal.label,'line');
   row(host,goal.change,goal.before+' → '+goal.after,winner?'verified':'observed only',winner?'good':'');
 }
 if(x.slowdown!=null)put(host,'p','Maximum elapsed time increase '+pct(x.slowdown),'note');
 const metrics=put(host,'div','','metrics');
 metric(metrics,'Speed ratio',ratio(x.ratio),goal?'':tone(t.state));
 metric(metrics,'Memory change',x.memory==null?'Unknown':(x.memory>1?'+':'')+pct(x.memory-1));
 metric(metrics,'Control noise',pct(x.noise));
 const max=Math.max(x.before,x.after);
 bar(host,'Original',time(x.before),x.before/max,'#959e9f');
 bar(host,'Candidate',time(x.after),x.after/max,t.state==='keep'?'#84e5b3':'#ff7239');
 put(host,'p','95% speed interval '+ratio(x.low)+' to '+ratio(x.high)+(t.replay?' · '+t.replay+(t.commandReplay?' command inputs checked':' calls replayed'):'')+' · '+t.status,'note');
 if(t.sensitivity)put(host,'p',t.sensitivity,'note');
 if(x.recheck)put(host,'p',x.recheck,x.disagreement?'note warn':'note');
 if(x.limits?.length){
   put(host,'h3','Limits for every measured run','line');
   for(const check of x.limits)put(host,'p',check,'note');
 }
 if(x.resources?.some(r=>!r.selected)){
   put(host,'h3','Other measurements','line');
   for(const r of x.resources)if(!r.selected)row(host,r.label,r.before+' → '+r.after,r.change);
   put(host,'p','Medians for the same workload. Graphics readings are sampled on the launched process. I/O counts depend on the operating system.','note');
 }
 runsView(host,x.plots);
}
function memoryTrend(body,series,counter){
 const top=Math.max(1,...series.flat());
 const mb=n=>(n/1048576).toFixed(2)+' MiB';
 const colors=['#ff7239','#97c0ff'];
 const chart=put(body,'div','','samples');
 chart.setAttribute('role','img');
 chart.setAttribute('aria-label',(counter?'Server process memory. ':'Retained memory after collection. ')+series.map((run,i)=>'Run '+(i+1)+' from '+mb(run[0])+' to '+mb(run[10])).join('. '));
 for(let i=0;i<11;i++){
   const cluster=put(chart,'div','','cluster');
   series.forEach((run,n)=>{
     const bar=put(cluster,'i');
     bar.style.background=colors[n];bar.style.height=pct(run[i]/top);
     bar.title='Run '+(n+1)+' · '+(i===0?'after warmup':'batch '+i)+' · '+mb(run[i]);
   });
 }
 const legend=put(body,'div','','legend');
 colors.forEach((color,i)=>{const label=put(legend,'span');put(label,'i').style.background=color;label.append('Run '+(i+1))});
 put(legend,'span','After warmup through batch 10');
}
let selected=data.items[0]?.id;
function show(item){
 main.replaceChildren();
 if(!item){
  const b=box(data.items.length?'No runs match':'Start with a local measurement');
  put(b,'p',data.items.length?'Clear the search or choose a different type.':'Run a scan, service measurement or guard check, then rebuild Studio.','muted');return;
 }
 const hero=box(null,'hero'),head=put(hero,'div','','split');
 put(head,'div',words[item.kind]+'   /   '+date(item.date),'stamp');
 put(head,'span',item.state,'state '+tone(item.state));
 put(hero,'h2',item.title);
 if(item.kind!=='optimization'){
   if(item.note)put(hero,'p',item.note,'note');
   const body=box(item.kind==='service'?'Request latency':item.kind==='resources'?'Resource use per run':item.kind==='size'?'Build size and delivery':item.kind==='leaks'?(item.processCounter?'Server process memory':'Memory after garbage collection'):'Revision comparison');
   if(item.kind==='leaks'&&item.series)memoryTrend(body,item.series,item.processCounter);
   for(const r of item.rows) if(r)row(body,r.label,r.value,r.detail);
   if(item.kind==='resources')runsView(body,item.plots);
   return;
 }
 const m=put(hero,'div','','metrics');
 metric(m,'Scan run',time(item.seconds));metric(m,'Files mapped',item.files.toLocaleString());metric(m,'Trial results',item.resultCount.toLocaleString());
 let caption=item.level+' · '+item.id;
 if(item.draftCount) caption+=' · '+item.draftCount.toLocaleString()+(item.draftCount===1?' unverified draft':' unverified drafts');
 if(item.index) caption+=' · '+item.index.reused+' files reused';
 put(hero,'div',caption,'meta line');
 if(item.decision)put(hero,'p',item.decision,'note');
 if(item.search){
   const stop={running:'running',exhausted:'search complete',budget:'time budget reached',limit:'trial limit reached','needs-edit':'draft prepared',cancelled:'interrupted'};
   const tried=item.search.tried;
   const count=Number.isSafeInteger(tried)?' · '+tried+(tried===1?' trial':' trials'):'';
   put(hero,'p','Search · '+item.search.goal+count+' · '+item.search.elapsed.toFixed(1)+'s of '+item.search.budget+'s · '+(stop[item.search.stop]||item.search.stop),'note');
 }
 if(item.report && /^[a-z0-9-]+$/.test(item.id)){
   const link=put(hero,'a','Open full report and flame graph ↗');link.href='./'+item.id+'/report.html';
 }
 if(item.trials.length){
   const b=box(null),top=put(b,'div','','split');
   put(top,'h3',item.draftCount?(item.resultCount?'Trials and drafts':'Drafts'):'Trial comparison');
   const select=put(top,'select','','trial');select.setAttribute('aria-label','Select a trial or draft');
   for(const t of item.trials){
     const o=put(select,'option',t.id+' · '+t.label+' · '+(t.id===item.winner?'winner':t.status));o.value=t.id;
   }
   const total=item.resultCount+item.draftCount;
   if(item.trials.length<total)put(b,'p','Showing '+item.trials.length+' of '+total.toLocaleString()+' saved entries. Older entries are omitted.','note');
   const detail=put(b,'div');
   select.value=item.winner||item.currentAttempt||item.trials[item.trials.length-1].id;
   const update=()=>{select.title=select.selectedOptions[0].textContent;trialView(detail,item.trials.find(t=>t.id===select.value),select.value===item.winner)};
   select.onchange=update;update();
 }
 if(item.hot.length){
   const b=box('Where the time went');
   const most=Math.max(.0000001,...item.hot.map(t=>t.share));
   item.hot.forEach(t=>bar(b,t.label,pct(t.share),t.share/most,'#ff7239',t.file+' · '+t.line+' · '+time(t.seconds)));
   put(b,'p','Sampled self time. Bar lengths are relative to the most expensive function.','note');
 }
 if(item.phases){
   const b=box('Scan breakdown');
   const most=Math.max(1,...Object.values(item.phases));
   for(const [key,label] of [['snapshotMs','Snapshot'],['workerMs','Worker'],['analysisMs','Analysis']]){
     const n=item.phases[key];bar(b,label,time(n/1000),n/most,'#aaa4f7');
   }
 }
}
function filter(){
 const q=id('query').value.toLowerCase(),type=id('type').value;
 const items=data.items.filter(x=>(!type||x.kind===type)&&[x.title,x.state,x.id,words[x.kind]].join(' ').toLowerCase().includes(q));
 list.replaceChildren();if(!items.some(x=>x.id===selected))selected=items[0]?.id;
 for(const item of items){
   const b=put(list,'button','','item');b.setAttribute('aria-current',String(item.id===selected));
   put(b,'span',words[item.kind]+'  /  '+date(item.date),'stamp');
   put(b,'span',item.title,'name');put(b,'span',item.state,'state '+tone(item.state));
   b.onclick=()=>{selected=item.id;for(const c of list.children)c.setAttribute('aria-current',String(c===b));show(item);};
 }
 show(items.find(x=>x.id===selected));
}
id('version').textContent=data.version+'  /  ';id('project').textContent=data.project;
for(const [n,label] of [[data.items.length,'Saved runs'],[data.verified,'Verified sessions'],[data.items.filter(s=>s.state==='regression').length,'Regressions']]){
 const s=put(id('stats'),'div','','stat');put(s,'b',n);s.append(label);
}
if(data.skipped)id('status').textContent=data.skipped+' unreadable sessions skipped.';
id('query').oninput=filter;id('type').onchange=filter;filter();
</script></body></html>`;
}
