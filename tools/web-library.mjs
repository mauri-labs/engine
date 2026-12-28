import {lstat,mkdir,readFile,writeFile} from 'node:fs/promises'
import {dirname,join,resolve} from 'node:path'
import {fileURLToPath,pathToFileURL} from 'node:url'
import {declarationFor} from './declarations.mjs'
import {projectPath} from './files.mjs'
import {webSize} from './web-size.mjs'

// Standalone browser ES modules with no local imports. Extend only after
// confirming a candidate stays self-contained and free of viewer/WASM coupling.
export const GAMEPLAY_MODULES=Object.freeze([
  'gameplay/abilities',
  'gameplay/actions',
  'gameplay/ballistics',
  'gameplay/beliefs',
  'gameplay/building',
  'gameplay/camera',
  'gameplay/campaign',
  'gameplay/clock',
  'gameplay/combat',
  'gameplay/components',
  'gameplay/containers',
  'gameplay/convoy',
  'gameplay/cooperation',
  'gameplay/coordination',
  'gameplay/custody',
  'gameplay/decisions',
  'gameplay/dialogue',
  'gameplay/direction',
  'gameplay/districts',
  'gameplay/economy',
  'gameplay/effects',
  'gameplay/flow',
  'gameplay/forces',
  'gameplay/influence',
  'gameplay/intentions',
  'gameplay/inventory',
  'gameplay/isometric',
  'gameplay/mind',
  'gameplay/mission',
  'gameplay/perception',
  'gameplay/planner',
  'gameplay/prefabs',
  'gameplay/quests',
  'gameplay/render-graph',
  'gameplay/replica',
  'gameplay/search',
  'gameplay/seasons',
  'gameplay/senses',
  'gameplay/sequence',
  'gameplay/signals',
  'gameplay/social',
  'gameplay/squads',
  'gameplay/stats',
  'gameplay/substitution',
  'gameplay/supply',
  'gameplay/turns',
  'gameplay/weather',
])
export const LIBRARY_MODULES=Object.freeze([
  ...GAMEPLAY_MODULES,
  'frame-pacing',
  'scene-input',
  'adaptive-profile',
  'point-route',
  '2d/scene-state', '2d/parallel-systems', '2d/lit-pass', '2d/rapier',
  '2d/rig-limits', '2d/acoustics', '2d/timeline',
  '2d/commands',
  '2d/canvas',
  '2d/board',
  '2d/tap',
  '2d/loop',
  '2d/input',
  '2d/scene',
  '2d/frame', '2d/paint', '2d/gl-frame', '2d/gpu-frame',
  '2d/camera', '2d/tilemap', '2d/resources', '2d/motion', '2d/sound',
  '2d/contacts', '2d/panels', '2d/path', '2d/particles', '2d/particle-step',
  '2d/gpu-timer', '2d/gpu-clock', '2d/compute', '2d/work-queue', '2d/wasm-field',
  '2d/webgl2',
  '2d/webgpu',
  '2d/animation-graph', '2d/asset-cache', '2d/character', '2d/director',
  '2d/extensions', '2d/formation', '2d/instance', '2d/lights',
  '2d/locale', '2d/material', '2d/mixer', '2d/navmesh',
  '2d/normal-light', '2d/regions', '2d/rig', '2d/scene-doc',
  '2d/shapes', '2d/surfaces', '2d/systems', '2d/terrain',
  '2d/trace', '2d/worldgen',
])

const ALLOWED=new Set(LIBRARY_MODULES)

function moduleFile(name){
  if(typeof name!=='string'||!ALLOWED.has(name))
    throw Error('Unknown library module '+name+' (expected '+LIBRARY_MODULES.join(', ')+')')
  return name+'.mjs'
}

async function ensureNestedDirs(root,relativeFile){
  const parts=relativeFile.split('/')
  if(parts.length<2)return
  let part=root
  for(const segment of parts.slice(0,-1)){
    part=join(part,segment)
    try{
      const st=await lstat(part)
      if(st.isSymbolicLink())throw Error('Symlinks are unsupported')
      if(!st.isDirectory())throw Error('Expected an output directory')
    }catch(e){
      if(e.code!=='ENOENT')throw e
      await mkdir(part)
    }
  }
}

async function outputRoot(dir){
  if(typeof dir!=='string'||!dir||dir.includes('\0'))
    throw Error('Expected an explicit output directory')
  const abs=resolve(dir)
  let part=abs
  const missing=[]
  for(;;){
    try{
      const st=await lstat(part)
      if(st.isSymbolicLink())throw Error('Symlinks are unsupported')
      if(!st.isDirectory())throw Error('Expected an output directory')
      break
    }catch(e){
      if(e.code!=='ENOENT')throw e
      missing.push(part)
      const parent=dirname(part)
      if(parent===part)throw Error('Expected an output directory')
      part=parent
    }
  }
  for(const path of missing.reverse())await mkdir(path)
  return abs
}

async function writeNew(path,data){
  try{
    await writeFile(path,data,{flag:'wx'})
  }catch(e){
    if(e.code==='EEXIST')throw Error('Refusing to overwrite existing file '+path)
    throw e
  }
}

async function assertAbsent(path){
  try{
    await lstat(path)
  }catch(e){
    if(e.code==='ENOENT')return
    throw e
  }
  throw Error('Refusing to overwrite existing file '+path)
}

// Copy chosen allowlisted modules into an explicit directory. Never deletes or
// replaces user files. All current allowlisted modules are self-contained.
// Pass {types:true} to also stage .d.mts for selected 2d/* and gameplay/* modules.
export async function webLibrary(output,names,options){
  if(!Array.isArray(names)||!names.length)
    throw Error('Expected one or more library module names')
  const types=options?.types===true
  const seen=new Set()
  const selected=[]
  for(const name of names){
    const file=moduleFile(name)
    if(seen.has(file))throw Error('Duplicate library module '+name)
    seen.add(file)
    selected.push({name,file})
  }
  const root=await outputRoot(output)
  const jobs=[]
  for(const {name,file} of selected){
    const source=fileURLToPath(new URL('../web/'+file,import.meta.url))
    if((await lstat(source)).isSymbolicLink())
      throw Error('Symlinks are unsupported: '+file)
    await ensureNestedDirs(root,file)
    const dest=await projectPath(root,file)
    let decl=null
    if(types&&(name.startsWith('2d/')||name.startsWith('gameplay/'))){
      const declFile=name+'.d.mts'
      await ensureNestedDirs(root,declFile)
      decl={file:declFile,dest:await projectPath(root,declFile),text:await declarationFor(name)}
    }
    jobs.push({file,source,dest,decl})
  }
  // Validate parent segments before probing destinations so a nested path whose
  // parent is a file yields "Expected an output directory" instead of ENOTDIR.
  for(const {dest,decl} of jobs){
    await assertAbsent(dest)
    if(decl)await assertAbsent(decl.dest)
  }
  const staged=[]
  for(const {file,source,dest,decl} of jobs){
    await writeNew(dest,await readFile(source))
    staged.push(file)
    if(decl){
      await writeNew(decl.dest,decl.text)
      staged.push(decl.file)
    }
  }
  return {version:1,output:root,files:staged}
}

async function main(argv){
  const [output,...rest]=argv
  let types=false
  const names=[]
  for(const arg of rest){
    if(arg==='--types'){types=true;continue}
    names.push(arg)
  }
  if(!output||!names.length)
    throw Error('Usage: bun tools/web-library.mjs <output-dir> [--types] <module> [module...]')
  const staged=await webLibrary(output,names,types?{types:true}:undefined)
  const report=await webSize(staged.output,staged.output,{mode:'library'})
  process.stdout.write(JSON.stringify({...report,staged},null,2)+'\n')
}

if(process.argv[1]&&pathToFileURL(resolve(process.argv[1])).href===import.meta.url){
  main(process.argv.slice(2)).catch(error=>{
    console.error(error.message||error)
    process.exitCode=1
  })
}
