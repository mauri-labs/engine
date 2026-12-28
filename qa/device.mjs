// On a paired, unlocked iPhone: QA_DEVICE=<device> QA_HOST=<Mac LAN address> bun qa/device.mjs examples/arcade/dist report.json
import {spawnSync} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {writeFile} from 'node:fs/promises';
import {serveRoots} from './http.mjs';
const [site,out]=process.argv.slice(2);
if(!site||!out||!process.env.QA_HOST)throw Error('Specify site, output JSON and QA_HOST');
const token=randomUUID();
const renderer=process.env.QA_BACKEND==='webgpu'?'webgpu':'webgl2';
let done;
const finished=new Promise(r=>{done=r});
const observationMs=Number(process.env.QA_SECONDS||15)*1000;
const {server,port}=await serveRoots({release:site},'0.0.0.0',async(req,res,url)=>{
  if(url.pathname!=='/'+token)return false;
  if(req.method==='POST'){
    let body='';for await(const chunk of req){body+=chunk;if(body.length>16000)throw Error('Oversize report');}
    const result=JSON.parse(body);result.host=process.env.QA_SIMULATOR?'iOS Simulator':'manual or physical device';
    await writeFile(out,JSON.stringify(result,null,2)+'\n');res.end('OK');done(result);return true;
  }
  res.writeHead(200,{'Content-Type':'text/html','Cache-Control':'no-store'});
  res.end(`<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><style>*{margin:0}iframe{width:100vw;height:100dvh;border:0}</style><iframe src="/release/index.html?renderer=${renderer}"></iframe><script>
  async function main(){
    const frame=document.querySelector('iframe');
    const at=performance.now();while(!frame.contentWindow.engine){if(frame.contentWindow.engineError)throw Error(frame.contentWindow.engineError);if(performance.now()-at>90000)throw Error('Player start timeout');await new Promise(r=>setTimeout(r,20));}
    const game=frame.contentWindow.engine;
    const start=frame.contentWindow.performance.now();
    const x=game.state().entities.find(e=>e.id==='paddle').position[0];
    game.action('right',true);
    while(game.state().entities.find(e=>e.id==='paddle').position[0]===x) await new Promise(requestAnimationFrame);
    game.action('right',false);game.action('interact',true);
    const firstAction=frame.contentWindow.performance.now(); await new Promise(requestAnimationFrame);game.action('interact',false);
    const canvas=frame.contentDocument.querySelector('canvas'), intervals=[];
    const until=performance.now()+${observationMs};let last=await new Promise(requestAnimationFrame);
    let serveHeld=false, restartHeld=false, samples=0;
    while(performance.now()<until){
      const now=await new Promise(requestAnimationFrame);intervals.push(now-last);last=now;
      // Keep the workload playing even after a lost ball in a long soak.
      if(++samples % 4 === 0){
        const state=game.state();
        const px=state.entities.find(e=>e.id==='paddle')?.position[0]||0;
        const bx=state.entities.find(e=>e.id==='ball')?.position[0]||0;
        game.action('left',bx<px-.12);game.action('right',bx>px+.12);
        serveHeld=!serveHeld;game.action('interact',serveHeld);
        restartHeld=state.hud.status!=='playing' && !restartHeld;game.action('restart',restartHeld);
      }
    }
    intervals.sort((a,b)=>a-b); return {userAgent:navigator.userAgent,backend:game.backend(),readyMs:start,firstActionMs:firstAction,
      width:canvas.width,height:canvas.height,samples:intervals.length,p95:intervals[Math.ceil(intervals.length*.95)-1],p99:intervals[Math.ceil(intervals.length*.99)-1],
      worst:intervals.at(-1),longFrames:intervals.filter(t=>t>50).length,hud:game.state().hud,resources:game.stats?.(),warmupSeconds:${observationMs}/1000};
  }
  main().catch(e=>({error:e.message})).then(x=>fetch(location.href,{method:'POST',body:JSON.stringify(x)}));
  </script>`);return true;
});
const url='http://'+process.env.QA_HOST+':'+port+'/'+token;
try{
  if(process.env.QA_SIMULATOR){
    const launch=spawnSync('xcrun',['simctl','openurl',process.env.QA_SIMULATOR,url],{encoding:'utf8',timeout:20000});
    if(launch.status!==0)throw Error(launch.stderr||'Simulator Safari launch failed');
  }else if(process.env.QA_DEVICE){
    const launch=spawnSync('xcrun',['devicectl','device','process','launch','--device',process.env.QA_DEVICE,'--payload-url',url,'com.apple.mobilesafari'],{encoding:'utf8',timeout:20000});
    if(launch.status!==0)throw Error(launch.stderr||'Safari launch failed');
  }else console.log('Open in Safari:',url);
  let timer;
  try{const result=await Promise.race([finished,new Promise((_,bad)=>timer=setTimeout(()=>bad(Error('No device result received')),observationMs+120000))]);
    if(result.error || !result.samples || !result.firstActionMs) throw Error(result.error || 'Incomplete device result');
  }
  finally{clearTimeout(timer);}
}finally{server.closeAllConnections();server.close();}
