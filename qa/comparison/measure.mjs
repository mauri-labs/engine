// bun qa/comparison/measure.mjs results.json sdk=/path/to/site godot=/path/to/site
import { createRequire } from 'node:module';
import { writeFile, mkdir } from 'node:fs/promises';
import { dirname } from 'node:path';
import { serveRoots } from '../http.mjs';
const require=createRequire(new URL('../../tools/package.json',import.meta.url));
const {chromium}=require('playwright-core');
const [out,...args]=process.argv.slice(2);
if(!out||!args.length)throw Error('Usage: measure.mjs output.json engine=site [...]');
const roots=Object.fromEntries(args.map(arg=>[arg.slice(0,arg.indexOf('=')),arg.slice(arg.indexOf('=')+1)]));
const {server,port}=await serveRoots(roots);
const browser=await chromium.launch({executablePath:process.env.CHROME_PATH||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',ignoreDefaultArgs:['--enable-unsafe-swiftshader']});
const sys=await (await browser.newBrowserCDPSession()).send('SystemInfo.getInfo');
const hardware=sys.gpu.devices.map(d=>d.deviceString);
if(hardware.join(' ').match(/swiftshader|llvmpipe/i)){await browser.close();server.close();throw Error('Hardware renderer required');}
const report={chrome:browser.version(),hardware,model:'untextured shared cubes / one light / orbit',samples:[]};
const repeats=Number(process.env.REPEATS||5);
const sides=(process.env.SIDES||'0,8,24').split(',').map(Number);
try{
  await mkdir(dirname(out),{recursive:true});
  for(let r=1;r<=repeats;r++)for(const side of sides)for(const name of (r%2?Object.keys(roots):Object.keys(roots).reverse())){
    const context=await browser.newContext({viewport:{width:960,height:540},deviceScaleFactor:1});
    try{
      const page=await context.newPage(); const errors=[];
      page.on('pageerror',e=>errors.push(String(e)));
      await page.addInitScript(()=>{
        let ready;
        Object.defineProperty(window,'__benchReady',{configurable:true,get:()=>ready,set:v=>{
          ready=v;if(v&&!window.__readyTime)window.__readyTime=performance.now();
        }});
      });
      const file=name==='sdk'?'grid.html':'index.html';
      await page.goto('http://127.0.0.1:'+port+'/'+name+'/'+file+'?side='+side+'&renderer=webgl2');
      await page.waitForFunction(()=>window.__benchReady===true,null,{timeout:90000});
      const data=await page.evaluate(async()=>{
        const raw=[];let prev,startFrames;
        for(let i=0;i<241;i++){const now=await new Promise(requestAnimationFrame);if(i===60)startFrames=window.__benchFrames;if(i>60)raw.push(+(now-prev).toFixed(3));prev=now;}
        const vals=raw.toSorted((a,b)=>a-b),pct=p=>vals[Math.ceil(vals.length*p)-1];
        const canvas=document.querySelector('canvas');
        return {sceneObjects:window.__benchCount,engineFrames:window.__benchFrames-startFrames,graphics:window.__benchStats?.(),readyMs:window.__readyTime,canvas:[canvas.width,canvas.height],frameIntervalsMs:raw,
          p50:pct(.50),p95:pct(.95),p99:pct(.99),worst:vals.at(-1),over50:vals.filter(t=>t>50).length,
          backend:window.__benchBackend||'WebGL2 requested',transfer:performance.getEntriesByType('resource').reduce((n,e)=>n+e.transferSize,0)};
      });
      if(data.sceneObjects!==side*side || !(data.engineFrames>0) || errors.length) throw Error(JSON.stringify({name,side,count:data.sceneObjects,frames:data.engineFrames,errors}));
      report.samples.push({name,side,repeat:r,...data,errors});
      await writeFile(out,JSON.stringify(report)+'\n');
      console.log(name,side,r,Math.round(data.readyMs),data.p95,data.p99,data.canvas.join('x'));
    }finally{await context.close();}
  }
}finally{await browser.close();server.close();}
