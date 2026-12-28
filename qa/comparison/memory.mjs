// One fresh browser process tree per game. macOS ps reports resident bytes per process.
import {createRequire} from 'node:module';
import {execFile} from 'node:child_process';
import {promisify} from 'node:util';
import {writeFile} from 'node:fs/promises';
import {serveRoots} from '../http.mjs';
const ps=promisify(execFile);
const {chromium}=createRequire(new URL('../../tools/package.json',import.meta.url))('playwright-core');
const [out,...args]=process.argv.slice(2);
if(process.platform!=='darwin'||!out||!args.length) throw Error('Usage on macOS: bun qa/comparison/memory.mjs out.json sdk=directory godot=directory');
const roots=Object.fromEntries(args.map(pair=>pair.split('=')));
const {server,port}=await serveRoots(roots);
async function snapshot(pid) {
  const {stdout}=await ps('ps',['-ax','-o','pid=,ppid=,rss=,command='],{maxBuffer:8*1024*1024});
  const children=new Map();
  for(const line of stdout.split('\n')){
    const row=line.match(/^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/);
    if(!row)continue;
    const [,id,parent,rss,command]=row;
    if(!children.has(+parent))children.set(+parent,[]);
    children.get(+parent).push({id:+id,rss:Number(rss)*1024,command});
  }
  const work=[...children.values()].flat().filter(p=>p.id===pid);
  const bytes={total:0,renderers:0,gpu:0};
  for(const proc of work){
    bytes.total+=proc.rss;
    if(proc.command.includes('--type=renderer'))bytes.renderers+=proc.rss;
    if(proc.command.includes('--type=gpu-process'))bytes.gpu+=proc.rss;
    work.push(...(children.get(proc.id)||[]));
  }
  return bytes;
}
const runs=[];
try {
  for(let r=0;r<3;r++)for(const name of (r%2?Object.keys(roots).reverse():Object.keys(roots))){
    const instance=await chromium.launchServer({executablePath:process.env.CHROME_PATH||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',ignoreDefaultArgs:['--enable-unsafe-swiftshader']});
    try{
      const browser=await chromium.connect(instance.wsEndpoint());
      const page=await browser.newPage({viewport:{width:960,height:540}});
      const pid=instance.process().pid;
      const idle=await snapshot(pid),samples=[];let done=false;
      const start=performance.now();
      const monitor=(async()=>{while(!done){
        samples.push({tMs:Math.round(performance.now()-start),...await snapshot(pid)});
        await new Promise(ok=>setTimeout(ok,80));
      }})();
      try{
        await page.goto('http://127.0.0.1:'+port+'/'+name+'/?renderer=webgl2');
        await page.waitForFunction(()=>window.engine||window.__benchReady===true,null,{timeout:60000});
        await page.keyboard.down('Space');await page.waitForTimeout(120);await page.keyboard.up('Space');
        await page.waitForTimeout(4000);
      } finally {done=true;await monitor;}
      const peak=Math.max(...samples.map(s=>s.total));
      runs.push({name,repeat:r+1,idle,samples,peak,peakMinusIdle:peak-idle.total});
      await writeFile(out,JSON.stringify({method:'Fresh Chrome per run. Sum of ps RSS of browser and all descendants, sampled during load and 4 seconds of play. Shared pages may be counted more than once. Sampling can miss peaks.',runs})+'\n');
      console.log(name,r+1,Math.round((peak-idle.total)/1048576)+' MiB');
    }finally{await instance.close();}
  }
}finally{server.close();}
