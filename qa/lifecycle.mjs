// Usage: bun qa/lifecycle.mjs [puzzle-export-directory] [output.json]
// Run the same Rust game, input and GPU resource transitions on both browser backends.
import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { serveRoots } from './http.mjs';

const { chromium } = createRequire(new URL('../tools/package.json', import.meta.url))('playwright-core');
const puzzle = resolve(process.argv[2] || fileURLToPath(new URL('../examples/puzzle/dist', import.meta.url)));
const fixture = fileURLToPath(new URL('../crates/viewer/tests/fixtures', import.meta.url));
const base = JSON.parse(await readFile(resolve(puzzle, 'scene.json')));
const mesh = { id:'test-mesh', shape:'mesh', asset:'/fixture/animated-texture.glb', animation:'Slide', position:[0,1,0] };
const level = (...objects) => JSON.stringify({...base, entities:[...base.entities, ...objects]});
const cases = new Map([
  ['/case/with.json', level(mesh)],
  ['/case/without.json', level()],
  ['/case/broken.json', level(mesh, {...mesh,id:'bad-mesh',asset:'/case/bad.glb'})],
  ['/case/version.json', JSON.stringify({...base,version:42})],
]);
const { server, port } = await serveRoots({puzzle,fixture}, undefined, (_req,res,url) => {
  const body = cases.get(url.pathname);
  if (body) {
    res.writeHead(200,{'Content-Type':'application/json'}).end(body);
    return true;
  }
  if(url.pathname==='/case/bad.glb'){
    res.writeHead(200,{'Content-Type':'model/gltf-binary'}).end('corrupt glb');
    return true;
  }
  return false;
});
let browser;
try {
  browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless:true, ignoreDefaultArgs:['--enable-unsafe-swiftshader'],
  });
  const results=[];
  for(const backend of ['webgpu','webgl2']){
    const page=await browser.newPage({viewport:{width:480,height:320},deviceScaleFactor:1});
    const errors=[];
    page.on('pageerror', error=>errors.push(String(error)));
    page.on('console', message=>{if(message.type()==='error')errors.push(message.text());});
    try {
      await page.goto('http://127.0.0.1:'+port+'/puzzle/?paused&renderer='+backend);
      await page.waitForFunction(()=>window.engine || window.engineError);
      assert.equal(await page.evaluate(()=>window.engineError),undefined);
      const recordedBackend=await page.evaluate(()=>window.engine.backend());
      assert.equal(recordedBackend,backend==='webgpu'?'BrowserWebGpu':'Gl');
      const first=await page.evaluate(()=>{
        const e=window.engine;
        for(const [x,z] of [[-1,0],[0,-1],[0,1],[1,0],[1,0],[0,-1]]){
          e.step(1/60,{x,z});
          for(let i=0;i<8;i++)e.step(1/60);
        }
        const {hud,tick}=e.state();
        const transition=e.step(1/60,{interact:true}).game_events.find(x=>x.kind==='load_scene');
        return {title:hud.title,status:hud.status,score:hud.score,tick,transition:transition?.name};
      });
      assert.equal(first.status,'won');
      assert.equal(first.score,2);
      assert.equal(first.transition,'assets/next.json');
      await page.waitForFunction(()=>window.engineError || (!window.engine.stats().changing && window.engine.state().hud.title==='Switchyard II'));
      assert.equal(await page.evaluate(()=>window.engineError),undefined);
      const second=await page.evaluate(()=>{
        const e=window.engine;
        for(const [x,z] of [[0,-1],[1,0],[1,0],[-1,0],[-1,0],[0,1],[0,1],[1,0],[1,0]]){
          for(let i=0;i<9;i++)e.step(1/60,{x,z});
        }
        const {hud,tick}=e.state();
        const another=e.step(1/60,{interact:true}).game_events.some(x=>x.kind==='load_scene');
        return {title:hud.title,status:hud.status,score:hud.score,tick,message:hud.message,another};
      });
      assert.equal(second.status,'won');
      assert.equal(second.score,2);
      assert.match(second.message,/Both levels complete/);
      assert.equal(second.another,false);
      const churn=await page.evaluate(async ()=>{
        const e=window.engine;
        const modules=await Promise.all(['/puzzle/game.js','/puzzle/game_viewer.js'].map(async p=>(await import(p)).default()));
        const sample=()=>{
          const stats=e.stats();
          return {
            pages:modules.map(module=>module.memory.buffer.byteLength/65536),
            assets:stats.loadedAssets, pending:stats.pendingAssets,
            entities:stats.world.entities, graphics:stats.graphics,
          };
        };
        const series=[];
        for(let i=0;i<10;i++){
          const asset=!(i%2);
          await e.changeScene(asset?'/case/with.json':'/case/without.json');
          series.push(sample());
        }
        const beforeState=JSON.stringify(e.state());
        const rollback=[];
        for(const url of ['/case/version.json','/case/broken.json']){
          let error;
          try{await e.changeScene(url);}catch(reason){error=String(reason);}
          rollback.push({url,error,sameState:JSON.stringify(e.state())===beforeState,resources:sample()});
        }
        const tick=e.state().tick;
        e.step(1/60);
        return {series,rollback,continued:e.state().tick===tick+1};
      });
      const baseline=churn.series[1], loaded=churn.series[0];
      // Compare resident resources separately from cumulative traffic and
      // per-frame incremental writes, which depend on the preceding frame.
      function resident(graphics){
        const {assetInputBytesTotal,assetGeometryTextureBytesTotal,instanceUploadBytes,...live}=graphics;
        assert(instanceUploadBytes>=0 && instanceUploadBytes<=live.instanceBufferBytes);
        return live;
      }
      for(const [i,point] of churn.series.entries()){
        const expected=i%2?baseline:loaded;
        assert.equal(point.pending,0);
        assert.equal(point.assets,i%2?0:1);
        assert.deepEqual(resident(point.graphics),resident(expected.graphics));
        for(const key of ['assetInputBytesTotal','assetGeometryTextureBytesTotal']){
          assert(loaded.graphics[key]>0);
          assert.equal(point.graphics[key],loaded.graphics[key]*(1+Math.floor(i/2)));
        }
        assert.equal(point.entities,expected.entities);
        if(i>=2)assert.deepEqual(point.pages,churn.series[2].pages,'WASM page growth after warm-up');
      }
      assert.equal(loaded.graphics.modelCount,baseline.graphics.modelCount+1);
      assert.equal(loaded.graphics.meshCount,baseline.graphics.meshCount+1);
      assert.ok(loaded.graphics.vertexBytes>baseline.graphics.vertexBytes);
      assert.ok(loaded.graphics.indexBytes>baseline.graphics.indexBytes);
      assert.ok(loaded.graphics.materialTextureBytes>baseline.graphics.materialTextureBytes);
      for(const fail of churn.rollback){
        assert.ok(fail.error && fail.sameState);
        assert.equal(fail.resources.assets,0);
        assert.equal(fail.resources.pending,0);
        assert.deepEqual(resident(fail.resources.graphics),resident(baseline.graphics));
      }
      assert.ok(churn.continued);
      await page.evaluate(()=>window.engine.dispose());
      assert.deepEqual(errors,[]);
      results.push({
        backend:recordedBackend,levels:[first,second],switchCount:churn.series.length,
        wasmPages:churn.series.map(({pages})=>({game:pages[0],renderer:pages[1]})),
        loaded:{assets:loaded.assets,entities:loaded.entities,graphics:loaded.graphics},
        released:{assets:baseline.assets,entities:baseline.entities,graphics:baseline.graphics},
        rollback:churn.rollback.map(({url,error,sameState})=>({url,error,sameState,restoredGpuCounters:true})),
        gameplayContinued:churn.continued,
      });
    }finally{await page.close();}
  }
  const report=JSON.stringify({browser:browser.version(),pageBytes:65536,
    measurement:'Ten alternating scene changes in one live player. WebAssembly pages count committed linear-memory length; graphics counters count resources requested by the renderer. Device-driver residency and total process RSS are unmeasured.',results},null,2)+'\n';
  if(process.argv[3])await writeFile(resolve(process.argv[3]),report);
  else process.stdout.write(report);
}finally{
  await browser?.close();
  await new Promise(done=>server.close(done));
}
