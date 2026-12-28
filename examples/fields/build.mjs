// Produce an offline HTML with exactly one algorithm in the dedicated worker.
import {createRequire} from 'node:module'
import {mkdir,readFile,writeFile} from 'node:fs/promises'
import {fileURLToPath} from 'node:url'
import {join,resolve} from 'node:path'
import {gzipSync} from 'node:zlib'
const {build}=createRequire(new URL('../../tools/package.json',import.meta.url))('esbuild')
const root=fileURLToPath(new URL('../../',import.meta.url))
const [, , dest, mode]=process.argv
if(!dest || !['js','wasm'].includes(mode))throw Error('Usage: bun examples/fields/build.mjs OUT js|wasm')
const out=resolve(dest)
const wasmPath='target/wasm32-unknown-unknown/release/mauri_grid2.wasm'
const wasm=mode==='wasm' ? await readFile(join(root,wasmPath)) : null
const inputs=new Set()
async function bundle(file,define) {
  const result=await build({absWorkingDir:root,entryPoints:['examples/fields/'+file+'.mjs'],
    define,write:false,bundle:true,minify:true,format:'esm',target:'es2022',metafile:true})
  for(const path in result.metafile.inputs)inputs.add(path)
  return result.outputFiles[0].text
}
const worker=await bundle('worker',{WASM_ONLY:JSON.stringify(!!wasm)})
if(inputs.has(wasm?'web/2d/path.mjs':'web/2d/wasm-field.mjs'))throw Error('Unrequested algorithm')
const js=await bundle('main',{
  FIELD_WORKER:JSON.stringify('data:text/javascript;base64,'+Buffer.from(worker).toString('base64')),
  WASM_URL:JSON.stringify(wasm?'data:application/wasm;base64,'+wasm.toString('base64'):null)
})
if(wasm)inputs.add(wasmPath)
const html=`<!doctype html><html lang="ru"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Маяк · Карта пути</title>
<style>body{margin:0;background:#061727;display:grid;place-items:center;height:100dvh}
canvas{width:min(100vw,177.777dvh);touch-action:none}</style>
<canvas id="game" width="640" height="360"></canvas>
<script type="module">${js.replace(/<\/script/gi,'<\\/script')}</script></html>`
const report={mode,inputs:[...inputs],worker:Buffer.byteLength(worker),wasm:wasm?.length??0,
  html:Buffer.byteLength(html),gzip:gzipSync(html).length}
await mkdir(out,{recursive:true})
await writeFile(join(out,'index.html'),html)
await writeFile(join(out,'report.json'),JSON.stringify(report,null,2)+'\n')
console.log(report)
