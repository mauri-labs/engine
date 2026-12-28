import {webLibrary,GAMEPLAY_MODULES} from '../tools/web-library.mjs'
import {reference2d} from '../tools/reference2d.mjs'
import {readdir,writeFile,copyFile,readFile} from 'node:fs/promises'
import {resolve,join} from 'node:path'
import {pathToFileURL} from 'node:url'
import {execFileSync} from 'node:child_process'
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
const {build}=createRequire(new URL('../tools/package.json',import.meta.url))('esbuild')
const root=resolve(process.argv[2])
const names=(await readdir('web/gameplay')).filter(f=>/^[a-z-]+\.mjs$/.test(f)).sort()
assert.deepEqual(GAMEPLAY_MODULES.map(id=>id.split('/')[1]+'.mjs').sort(),names)
await webLibrary(root,GAMEPLAY_MODULES,{types:true})
const declarations=[]
for(const name of names){
  const path=join(root,'gameplay',name)
  const api=await import(pathToFileURL(path).href)
  const types=path.replace(/\.mjs$/,'.d.mts')
  declarations.push(types)
  const text=await readFile(types,'utf8')
  for(const key of Object.keys(api))assert.ok(text.includes(key),name+' untyped export '+key)
  assert.doesNotMatch(text,/\bany\b/)
}
await copyFile('LICENSE',join(root,'LICENSE'))
await writeFile(join(root,'API.md'),await reference2d(root,'gameplay'),{flag:'wx'})
const fixture=join(root,'dock.mts')
await writeFile(fixture,`import {createCooperation,commitEffects} from './gameplay/cooperation.mjs'
import {createCustody} from './gameplay/custody.mjs'
import {createConvoy,trace} from './gameplay/convoy.mjs'
const crew=createCooperation({fuel:1}),items=createCustody()
const result=commitEffects([crew,items],()=>items.registerLocation({id:'dock'}))
if(!result.ok)throw Error(result.message)
const run=createConvoy()
export const frames=trace([[1,1]])
`,{flag:'wx'})
const main=join(root,'shift.mts')
await writeFile(main,`import {createActions,type Plan} from './gameplay/actions.mjs'
const plan:Plan={action:'serve',ticks:2,locks:['desk']}
const sim=createActions()
sim.start('waiter',plan)
export const events=sim.tick(2)
`,{flag:'wx'})
execFileSync(process.execPath,['tools/node_modules/typescript/bin/tsc','--strict','--target','es2022','--module','nodenext','--noEmit',main,fixture,...declarations],{stdio:'inherit'})
const {metafile,outputFiles}=await build({entryPoints:[main],bundle:true,format:'esm',metafile:true,write:false})
assert.equal(Object.keys(metafile.inputs).length,2)
const module=await import('data:text/javascript;base64,'+Buffer.from(outputFiles[0].contents).toString('base64'))
assert.deepEqual(module.events.map(e=>[e.type,e.tick]),[['start',1],['finish',2]])
console.log('Strict TS, JS exports, standalone actions consumer, API reference:',names.length,'modules')
