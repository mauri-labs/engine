// Usage: bun qa/comparison/arcade.mjs results.json sdk=path godot=path [unity=path]
import {createRequire} from 'node:module';
import {mkdir,writeFile} from 'node:fs/promises';
import {dirname,join} from 'node:path';
import {execFileSync} from 'node:child_process';
import {serveRoots} from '../http.mjs';
const {chromium}=createRequire(new URL('../../tools/package.json',import.meta.url))('playwright-core');
const [out,...sites]=process.argv.slice(2);
const roots=Object.fromEntries(sites.map(x=>[x.slice(0,x.indexOf('=')),x.slice(x.indexOf('=')+1)]));
if (!out || !sites.length) throw Error('Missing output file or engine=directory');
const {server,port}=await serveRoots(roots);
const browser=await chromium.launch({executablePath:process.env.CHROME_PATH||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',ignoreDefaultArgs:['--enable-unsafe-swiftshader']});
try {
  const cdp=await browser.newBrowserCDPSession();
  const sys=await cdp.send('SystemInfo.getInfo');
  const gpu=sys.gpu.devices.map(d=>d.deviceString);
  if (/swiftshader|llvmpipe/i.test(gpu.join())) throw Error('Hardware GPU required');
  const report={game:'Orbit Breaker',gpu,browser:browser.version(),scenario:'Clean context, same scene, right then serve, 240 visible navigation RAF intervals. First accepted action measured in game.',samples:[]};
  await mkdir(dirname(out),{recursive:true});
  // Pre-fill the HTTP server compression cache so serialization of the first request is excluded.
  for(const [engine,path] of Object.entries(roots)) {
    const {readdir}=await import('node:fs/promises');
    for(const {name} of await readdir(path,{withFileTypes:true}))if(/\.(wasm|js|html|pck|json)$/.test(name))
      await (await fetch('http://127.0.0.1:'+port+'/'+engine+'/'+name)).arrayBuffer();
  }
  for(let rep=1;rep<=Number(process.env.REPEATS||5);rep++)for(const engine of (rep%2?Object.keys(roots):Object.keys(roots).reverse())) {
    const context=await browser.newContext({viewport:{width:960,height:540},deviceScaleFactor:1});
    try{
      const page=await context.newPage();const errors=[];
      page.on('pageerror',e=>errors.push(e.message));
      page.on('console',m=>{if(m.type()==='error')errors.push(m.text());});
      const address='http://127.0.0.1:'+port+'/'+engine+'/index.html?renderer=webgl2';
      await page.goto(address,{waitUntil:'domcontentloaded'});
      await page.waitForFunction(()=>window.engine || window.__benchReady || window.engineError,undefined,{timeout:60000,polling:'raf'});
      const state=await page.evaluate(()=>({error:window.engineError,backend:window.engine?.backend(),ready:performance.now()}));
      if(state.error)throw Error(state.error);
      await page.evaluate(()=>{
        window.__intervals=[];
        function sample(now) {
          if(window.__last!==undefined)window.__intervals.push(+(now-window.__last).toFixed(3));
          window.__last=now;
          if(!window.__actionTime && window.engine?.state().entities.find(e=>e.id==='paddle')?.position[0]>.001)window.__actionTime=performance.now();
          if(window.__intervals.length<241)requestAnimationFrame(sample);
        }
        requestAnimationFrame(sample);
      });
      await page.keyboard.down('ArrowRight');
      await page.waitForFunction(()=>window.__actionTime || window.__firstActionMs,null,{timeout:5000,polling:'raf'});
      await page.keyboard.up('ArrowRight');
      await page.keyboard.down('Space');await page.waitForTimeout(90);await page.keyboard.up('Space');
      let rss=0;
      for(let i=0;i<8;i++) {
        // Renderer RSS only, sampled while playing. OS+GPU process footprint and startup peak are separate quantities.
        const procs=(await cdp.send('SystemInfo.getProcessInfo')).processInfo.filter(p=>p.type.toLowerCase()==='renderer');
        if(process.platform==='darwin' && procs.length===1)try{rss=Math.max(rss,Number(execFileSync('ps',['-o','rss=','-p',String(procs[0].id)],{encoding:'utf8'}).trim())*1024);}catch{}
        await page.waitForTimeout(200);
      }
      await page.waitForFunction(()=>window.__intervals?.length>=240,null,{timeout:20000});
      const result=await page.evaluate(()=>{
        const raw=window.__intervals.slice(0,240);const vals=raw.toSorted((a,b)=>a-b);
        const cv=document.querySelector('canvas');
        return {firstActionMs:window.__actionTime||window.__firstActionMs,canvas:[cv.width,cv.height],
          p95:vals[Math.ceil(.95*vals.length)-1],p99:vals[Math.ceil(.99*vals.length)-1],worst:vals.at(-1),longFrames:vals.filter(v=>v>50).length,
          intervals:raw,score:(window.engine?.state().hud||window.__arcadeState)?.score,
          resources:performance.getEntriesByType('resource').reduce((n,e)=>n+e.transferSize,0)};
      });
      if(result.canvas.join()!=='960,540')throw Error('Canvas size differs: '+result.canvas);
      if(errors.length)throw Error(errors.join('\n'));
      if(rep===1)await page.screenshot({path:join(dirname(out),engine+'-arcade.png')});
      report.samples.push({engine,rep,readyMs:state.ready,backend:state.backend||'WebGL2',sampledRendererRssBytes:rss||null,...result});
      await writeFile(out,JSON.stringify(report)+'\n');
      console.log(engine,rep,Math.round(result.firstActionMs),result.p95,result.p99,result.score);
    }finally{await context.close();}
  }
}finally{await browser.close();server.close();}
