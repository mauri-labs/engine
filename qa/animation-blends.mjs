// bun qa/animation-blends.mjs VIEWER_BINDINGS_DIR ENGINE_VIEWER_BIN [REPORT.json]
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { copyFile, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { serveRoots } from "./http.mjs";
const { chromium } = createRequire(new URL("../tools/package.json", import.meta.url))("playwright-core");
const [bindings, native, report] = process.argv.slice(2);
if (!native) throw Error("Expected browser viewer bindings directory and native engine-viewer binary");
const temp = await mkdtemp(join(tmpdir(), "sdk-poses-"));
const frames = [0, 0.5, 1].map(weight => ({
  camera: { eye: [0, 0.7, 3], target: [0, 0.7, 0], ortho_height: 1.6 },
  entities: [{asset: "surveyor.glb", animation_layers: [
    {clip: "Idle", time: 0.32, weight: 1 - weight},
    {clip: "Wave", time: 0.275, weight},
  ].filter(layer => layer.weight > 0)}],
}));
let server, browser;
try {
  await copyFile(new URL("../examples/switchpost/assets/surveyor.glb", import.meta.url), join(temp,"surveyor.glb"));
  let nativeBackend;
  for (const [index, frame] of frames.entries()) {
    const file = join(temp, "scene.json");
    await writeFile(file, JSON.stringify(frame));
    nativeBackend = execFileSync(resolve(native), ["capture", file, join(temp, index+".png")], {encoding:"utf8"}).trim();
  }
  const site = await serveRoots({pkg:resolve(bindings), assets:temp},undefined,async (_,res,url)=>{
    if(url.pathname!=="/") return false;
    res.setHeader("Content-Type","text/html"); res.end('<canvas width="384" height="256"></canvas>'); return true;
  });
  server = site.server;
  browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    headless: true, ignoreDefaultArgs: ["--enable-unsafe-swiftshader"],
  });
  const results = [];
  for (const mode of ["native","webgpu","webgl2"]) {
    const page = await browser.newPage();
    try {
      await page.goto("http://127.0.0.1:"+site.port+"/");
      const result = await page.evaluate(async ({mode,frames,nativeBackend})=>{
        const canvas = document.querySelector("canvas");
        const buffer = document.createElement("canvas");
        const ctx = buffer.getContext("2d",{willReadFrequently:true});
        async function silhouette(blob){
          const image = await createImageBitmap(blob);
          buffer.width=image.width;buffer.height=image.height;
          ctx.drawImage(image,0,0);image.close();
          const data = ctx.getImageData(0,0,buffer.width,buffer.height).data;
          // Empty pixels have the render-pass clear color. Exclude antialiased edge noise.
          return Uint8Array.from({length:data.length/4},(_,i)=>
            Math.max(...[0,1,2].map(c=>Math.abs(data[4*i+c]-data[c])))>22 ? 1 : 0);
        }
        const masks = [];
        let backend = nativeBackend;
        if(mode === "native") {
          for(let i=0; i<frames.length; i++) masks.push(await silhouette(await(await fetch("/assets/"+i+".png")).blob()));
        } else {
          const {default:init,Viewer}=await import("/pkg/game_viewer.js");await init();
          const viewer=await Viewer.create(canvas,mode==="webgl2");
          try {
            backend=viewer.backend();
            viewer.install_glb("surveyor.glb",new Uint8Array(await(await fetch("/assets/surveyor.glb")).arrayBuffer()));
            for(const frame of frames){
              viewer.render(JSON.stringify(frame),0);
              masks.push(await silhouette(await new Promise(done=>canvas.toBlob(done))));
            }
          } finally {viewer.free();}
        }
        const [idle,mixed,wave] = masks;
        let foreground=0,changedFromIdle=0,changedFromWave=0,onlyInIntermediatePose=0;
        for(let i=0;i<mixed.length;i++){
          foreground+=mixed[i];
          changedFromIdle+=mixed[i]!==idle[i];
          changedFromWave+=mixed[i]!==wave[i];
          onlyInIntermediatePose+=mixed[i] && !idle[i] && !wave[i];
        }
        return {mode,backend,width:buffer.width,height:buffer.height,foreground,changedFromIdle,changedFromWave,onlyInIntermediatePose};
      },{mode,frames,nativeBackend});
      assert.match(result.backend, mode === "webgpu" ? /BrowserWebGpu/i : mode === "webgl2" ? /^Gl$/i : /Metal|Vulkan|Dx12|Gl/i);
      // The arm occupies new screen positions between its endpoint silhouettes.
      assert(result.foreground>1000 && result.changedFromIdle>80 && result.changedFromWave>80 &&
        result.onlyInIntermediatePose>40,JSON.stringify(result));
      results.push(result);
    } finally {await page.close();}
  }
  const output=JSON.stringify({character:"surveyor.glb",weights:[0,0.5,1],results},null,2)+"\n";
  if(report) await writeFile(report,output);
  process.stdout.write(output);
} finally {
  await browser?.close();
  server?.closeAllConnections();server?.close();
  await rm(temp,{recursive:true,force:true});
}
