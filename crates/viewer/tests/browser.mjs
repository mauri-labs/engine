// Run after web/build.sh OUTPUT. Uses the actual renderer package without a game shell.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { serveRoots } from '../../../qa/http.mjs';
const { chromium } = createRequire(new URL('../../../tools/package.json', import.meta.url))('playwright-core');
const fixture = fileURLToPath(new URL('fixtures', import.meta.url));
if (!process.argv[2]) throw Error('Usage: bun browser.mjs BINDINGS_DIR [REPORT.json]');
const refRevision='e124e8d8d7330a5372bc2b4d00d39a4a9d7997ea';
const refURL='https://raw.githubusercontent.com/KhronosGroup/glTF-Sample-Assets/'+refRevision+'/Models/Fox/glTF-Binary/Fox.glb';
const refHash='d97044e701822bac5a62696459b27d7b375aada5de8574ed4362edbba94771f7';
const foxScene={camera:{eye:[3,1.6,2.4],target:[0,.7,0],fov:38},entities:[{asset:'Fox.glb',scale:[.022,.022,.022],animation:'Run'}]};
const referenceDir=await mkdtemp(resolve(tmpdir(),'game-render-ref-'));
const response=await fetch(refURL);
if(!response.ok)throw Error('Could not download fixture: '+response.status);
const glb=Buffer.from(await response.arrayBuffer());
assert.equal(createHash('sha256').update(glb).digest('hex'),refHash);
await writeFile(resolve(referenceDir,'Fox.glb'),glb);
await writeFile(resolve(referenceDir,'scene.json'),JSON.stringify(foxScene));
const native=process.env.ENGINE_VIEWER_BIN;
if(native)for(const [idx,t] of [0,.2].entries()){
  execFileSync(native,['capture',resolve(referenceDir,'scene.json'),resolve(referenceDir,'fox-'+idx+'.png'),String(t)]);
}
const {server, port}=await serveRoots({pkg:resolve(process.argv[2]),fixture,fox:referenceDir},undefined,async (_,res,url)=>{
  if(url.pathname!=='/')return false;
  res.setHeader('Content-Type','text/html');res.end('<canvas width="256" height="160"></canvas>');return true;
});
let browser;
try {
  browser=await chromium.launch({executablePath:process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true,ignoreDefaultArgs:['--enable-unsafe-swiftshader']});
  const results=[];
  for(const forceWebGL of [false,true]){
    const page=await browser.newPage();
    const errors=[];
    page.on('pageerror', e=>errors.push(String(e)));
    page.on('console',e=>{if(e.type()==='error' && !e.text().includes('favicon') && !e.text().includes('404'))errors.push(e.text());});
    await page.goto('http://127.0.0.1:'+port+'/');
    const record=await page.evaluate(async ({force,foxScene,checkNative})=>{
      const {default:init,Viewer}=await import('/pkg/game_viewer.js');await init();
      const canvas=document.querySelector('canvas'),viewer=await Viewer.create(canvas,force);
      const scene={camera:{eye:[0,0,3],target:[0,0,0],ortho_height:2},entities:[{asset:'fixture',animation:'Slide'}]};
      try {
        viewer.install_glb('fixture',new Uint8Array(await(await fetch('/fixture/animated-texture.glb')).arrayBuffer()));
        const buffer=document.createElement('canvas');buffer.width=canvas.width;buffer.height=canvas.height;
        const ctx=buffer.getContext('2d',{willReadFrequently:true});
        async function measure(t){
          viewer.render(JSON.stringify(scene),t);const blob=await new Promise(done=>canvas.toBlob(done));const frame=await createImageBitmap(blob);
          ctx.drawImage(frame,0,0);frame.close();const data=ctx.getImageData(0,0,buffer.width,buffer.height).data;
          let red=0,green=0,x=0;for(let i=0;i<data.length;i+=4){if(data[i]>180 && data[i+1]<105){red++;x+=(i/4)%buffer.width;}else if(data[i+1]>180 && data[i]<105){green++;x+=(i/4)%buffer.width;}}
          return {red,green,center:x/(red+green)};
        }
        const start=await measure(0), moved=await measure(.75);
        const stats=JSON.parse(viewer.stats());viewer.unload_glb('fixture');
        const after=JSON.parse(viewer.stats());
        viewer.install_glb('Fox.glb',new Uint8Array(await(await fetch('/fox/Fox.glb')).arrayBuffer()));
        async function pixels(blob){
          const frame=await createImageBitmap(blob);
          buffer.width=frame.width;buffer.height=frame.height;ctx.drawImage(frame,0,0);frame.close();
          return ctx.getImageData(0,0,buffer.width,buffer.height).data;
        }
        async function snapshot(t){
          viewer.render(JSON.stringify(foxScene),t);
          return pixels(await new Promise(done=>canvas.toBlob(done)));
        }
        function compare(a,b) {
          let foreground=0,orange=0,changed=0;
          for(let i=0;i<a.length;i+=4){
            const diff=(v,r,j)=>Math.abs(v[i+j]-r[j]);
            if(Math.max(diff(a,a,0),diff(a,a,1),diff(a,a,2))>15)foreground++;
            if(a[i]>a[i+1]*1.25 && a[i+1]>a[i+2]*1.3 && a[i]>110)orange++;
            if(Math.max(Math.abs(a[i]-b[i]),Math.abs(a[i+1]-b[i+1]),Math.abs(a[i+2]-b[i+2]))>15)changed++;
          }
          return {foregroundPixels:foreground,furPixels:orange,poseChangedPixels:changed};
        }
        const fox=compare(await snapshot(0),await snapshot(.2));
        let nativeFox;
        if(checkNative){
          const frames=await Promise.all([0,1].map(i=>fetch('/fox/fox-'+i+'.png').then(r=>r.blob()).then(pixels)));
          nativeFox=compare(...frames);
        }
        viewer.unload_glb('Fox.glb');
        const checker = {};
        for (const type of ['no-mip','mip']) {
          const key='checker-'+type;
          viewer.install_glb(key,new Uint8Array(await(await fetch('/fixture/'+key+'.glb')).arrayBuffer()));
          viewer.render(JSON.stringify({camera:{eye:[0,0,3],target:[0,0,0],ortho_height:2},entities:[{asset:key}]}),0);
          const image=await pixels(await new Promise(done=>canvas.toBlob(done)));
          let sum=0,sumSq=0;
          for(let y=64;y<96;y++)for(let x=112;x<144;x++){
            const v=image[(y*canvas.width+x)*4];sum+=v;sumSq+=v*v;
          }
          const mean=sum/1024;
          checker[type]={centerLumaMean:mean,centerLumaStd:Math.sqrt(Math.max(0,sumSq/1024-mean*mean)),
            textureBytes:JSON.parse(viewer.stats()).materialTextureBytes-after.materialTextureBytes};
          viewer.unload_glb(key);
        }
        return {backend:viewer.backend(),start,moved,textureBytes:stats.materialTextureBytes,textureBytesAfterUnload:after.materialTextureBytes,drawCalls:stats.drawCalls,fox,nativeFox,checker};
      }finally{viewer.free();}
    },{force:forceWebGL,foxScene,checkNative:!!native&&!forceWebGL});
    assert.deepEqual(errors,[]);
    assert.ok(record.start.red>100 && record.start.green>100,JSON.stringify(record));
    assert.ok(record.moved.center>record.start.center+40,JSON.stringify(record));
    assert.ok(record.textureBytes>record.textureBytesAfterUnload);
    for(const ref of [record.fox,record.nativeFox].filter(Boolean)){
      assert.ok(ref.foregroundPixels>1000 && ref.furPixels>300 && ref.poseChangedPixels>150,JSON.stringify(ref));
    }
    const coarse=record.checker['no-mip'], filtered=record.checker.mip;
    assert.equal(coarse.textureBytes,16384);
    assert.equal(filtered.textureBytes,21844);
    assert.ok(coarse.centerLumaStd>80 && filtered.centerLumaStd<3 && filtered.centerLumaMean>=182 && filtered.centerLumaMean<=193,JSON.stringify(record.checker));
    results.push(record);await page.close();
  }
  const text=JSON.stringify({browser:browser.version(),fixture:{url:refURL,sha256:refHash,clip:'Run',times:[0,.2]},results},null,2)+'\n';process.stdout.write(text);
  if(process.argv[3])await writeFile(process.argv[3],text);
} finally {await browser?.close();server.close();await rm(referenceDir,{recursive:true,force:true});}
