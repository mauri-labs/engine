// node qa/crowd-bench.mjs DIST OUTPUT_DIR [webgl2|webgpu] [frames] [population]
import {createRequire} from "node:module";
import {mkdir,writeFile,readFile} from "node:fs/promises";
import {join,resolve} from "node:path";
import {fileURLToPath} from "node:url";
import {createHash} from "node:crypto";
import {serveRoots} from "./http.mjs";
import {splitSurveyor} from "./split-surveyor.mjs";
import {populations,policies,passedTiers} from "./crowd-runner.mjs";
const {chromium}=createRequire(new URL("../tools/package.json",import.meta.url))("playwright-core");
const [dist,out,backend="webgl2",rawFrames="240",only]=process.argv.slice(2);
if (!dist || !out) throw Error("Pass built viewer directory and output directory");
if(only!==undefined&&!populations.includes(Number(only)))throw Error("Unknown population");
const frames=Number(rawFrames),qa=fileURLToPath(new URL("./",import.meta.url));
const assets=resolve(qa,"../examples/switchpost/assets");
const hash=async path=>createHash("sha256").update(await readFile(path)).digest("hex");
const inputs={viewer:await hash(join(dist,"game_viewer_bg.wasm")),model:await hash(join(assets,"surveyor.glb")),
  runner:await hash(join(qa,"crowd-runner.mjs"))};
const split=process.env.MAURI_SPLIT_SURVEYOR==="1";
const smoothing=process.env.MAURI_SMOOTH_POSES==="1";
const sync=process.env.MAURI_SYNC_POSES==="1",profile=process.env.MAURI_GPU_TIME==="1";
const street=process.env.MAURI_STREET==="1";
const packed=process.env.MAURI_PACK_SURVEYOR==="1";
if(packed&&split)throw Error("Choose packed or split");
const prefix=backend+(packed?"-packed":"")+(street?"-street":"")+(sync?"-sync":"")+(profile?"-gpu":"")+(split?"-split":"")+(smoothing?"-smooth":"");
const extra=new Map();
if(packed){
  const {packSkinned}=await import("../tools/skinned-outfit.mjs");
  const parts=splitSurveyor(await readFile(join(assets,"surveyor.glb")));
  const {output,stats}=await packSkinned(parts.map(bytes=>({bytes})));
  if(stats.after!==1)throw Error("Expected one packed primitive");
  extra.set("/assets/surveyor.glb",output);
  inputs.packed=createHash("sha256").update(output).digest("hex");
}
if(profile)extra.set("/diagnostics.js",await readFile(join(qa,"../web/diagnostics.js")));
if(split){
  const [lower,upper]=splitSurveyor(await readFile(join(assets,"surveyor.glb")));
  extra.set("/lower.glb",lower);extra.set("/upper.glb",upper);
  extra.set("/appearance-pool.mjs",await readFile(join(qa,"../web/appearance-pool.mjs")));
  for(const [key,value] of extra)inputs[key]=createHash("sha256").update(value).digest("hex");
}
await mkdir(out,{recursive:true});
const site=await serveRoots({pkg:resolve(dist),assets},undefined,async(_,res,url)=>{
  if(extra.has(url.pathname)){
    res.setHeader("Content-Type",url.pathname.endsWith("js")?"text/javascript":"model/gltf-binary");
    res.end(extra.get(url.pathname));return true;
  }
  if(url.pathname==="/runner.mjs"){
    res.setHeader("Content-Type","text/javascript");res.end(await readFile(join(qa,"crowd-runner.mjs")));return true;
  }
  if(url.pathname!=="/")return false;
  res.setHeader("Content-Type","text/html");
  res.end('<style>body{margin:0}</style><canvas width="960" height="540"></canvas>');return true;
});
let browser;
const results=[];
try {
  browser=await chromium.launch({executablePath:process.env.CHROME_PATH ||
    (process.platform==="darwin"?"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome":undefined),
    headless:true,ignoreDefaultArgs:["--enable-unsafe-swiftshader"]});
  const controlPage=await browser.newPage();
  await controlPage.goto("http://127.0.0.1:"+site.port+"/");
  const control=await controlPage.evaluate(async backend=>(await import("/runner.mjs")).checkOcclusion(document.querySelector("canvas"),backend),backend);
  await controlPage.close();
  for(const [index,count] of populations.entries()) {
    if(only!==undefined&&count!==Number(only))continue;
    for(const policy of index%2 ? [...policies].reverse() : policies) {
      const name=[prefix,count,policy].join("-");
      const page=await browser.newPage({viewport:{width:960,height:540}});
      const errors=[];
      page.on("pageerror",e=>errors.push(e.message));
      try {
        await page.goto("http://127.0.0.1:"+site.port+"/");
        const report=await page.evaluate(async options=>{
          const {runCrowd}=await import("/runner.mjs");
          return runCrowd(document.querySelector("canvas"),options);
        },{count,policy,frames,backend,split,smoothing,sync,profile,street});
        await page.screenshot({path:join(out,name+".png")});
        if(report.hidden || errors.length) throw Error("Invalid run: "+JSON.stringify({hidden:report.hidden,errors}));
        await writeFile(join(out,name+".json"),JSON.stringify({...report,inputs})+"\n");
        if(report.backend!==(backend==="webgl2"?"Gl":"BrowserWebGpu"))throw Error("Unexpected renderer "+report.backend);
        results.push({name,count,policy,backend:report.backend,visible:report.visibility.visible,
          minPixels:Math.min(...report.visibility.pixels),cost:report.outfits?.total??report.resources.models.surveyor.frame,
          street,scenery:report.scenery,sync,profile,gpu:report.gpu && {...report.gpu,samples:undefined},interval:report.interval,submit:report.submit});
      } catch(error) {
        results.push({name,error:error.message,errors});
        process.exitCode=1;
      } finally {
        await page.close();
        await writeFile(join(out,prefix+"-summary.json"),JSON.stringify({inputs,control,passed:passedTiers(results),results},null,2)+"\n");
      }
    }
  }
} finally {
  await browser?.close();
  site.server.close();
}
