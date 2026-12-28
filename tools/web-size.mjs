import {readFile,readdir,lstat} from 'node:fs/promises'
import {join,resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import {gzipSync} from 'node:zlib'
import {projectPath,exists} from './files.mjs'

async function budgetLimits(root,keys,label){
  const config=await projectPath(root,'web-budget.json')
  const limits=await exists(config)?JSON.parse(await readFile(config,'utf8')):{}
  if(!limits || typeof limits!=='object'||Array.isArray(limits))throw Error('web-budget.json must be an object')
  for(const [key,value] of Object.entries(limits)){
    if(!keys.includes(key)||!Number.isSafeInteger(value)||value<0)
      throw Error('Invalid web-budget.json limit '+key+' (expected '+label+')')
  }
  return limits
}

async function listLibraryFiles(stage){
  const files=[]
  async function walk(dir,prefix){
    for(const entry of await readdir(dir,{withFileTypes:true})){
      const rel=prefix?prefix+'/'+entry.name:entry.name
      if(entry.isSymbolicLink())throw Error('Symlinks are unsupported: '+rel)
      if(entry.isDirectory())await walk(join(dir,entry.name),rel)
      else if(entry.isFile()&&/\.(html|m?js|wasm)$/.test(entry.name))files.push(rel)
    }
  }
  try{
    if((await lstat(stage)).isSymbolicLink())throw Error('Symlinks are unsupported')
  }catch(e){
    if(e.code==='ENOENT')return files
    throw e
  }
  await walk(stage,'')
  return files.sort()
}

async function librarySize(root,stage){
  const limits=await budgetLimits(root,['library','total'],'library or total in bytes')
  const gzipBytes={library:0,total:0}
  const files=[]
  for(const path of await listLibraryFiles(stage)){
    const data=await readFile(await projectPath(stage,path))
    const gzip=gzipSync(data,{level:6}).length
    files.push({path,group:'library',bytes:data.length,gzip})
    gzipBytes.library+=gzip
    gzipBytes.total+=gzip
  }
  files.sort((a,b)=>b.gzip-a.gzip)
  const failures=Object.entries(limits).filter(([k,n])=>gzipBytes[k]>n)
  if(failures.length)throw Error('Web gzip budget exceeded: '+failures.map(([k,n])=>{
    const largest=files.find(f=>k==='total'||k===f.group)
    return k+' '+gzipBytes[k]+' > '+n+(largest?' (largest '+largest.path+', '+largest.gzip+')':'')
  }).join(', '))
  return {version:1,mode:'library',gzipLevel:6,gzipBytes,limits,files}
}

// Measure executable code separately from scene data and retained district archives.
export async function webSize(root,stage,options={}){
  if(options?.mode==='library')return librarySize(root,stage)
  const limits=await budgetLimits(root,['viewer','game','player','total'],'viewer, game, player or total in bytes')
  const gzipBytes={viewer:0,game:0,player:0,total:0}
  const files=[]
  const names=['game_viewer.js','game_viewer_bg.wasm','game.js','game_bg.wasm']
  for(const entry of await readdir(stage,{withFileTypes:true}))
    if(entry.isFile()&&/\.(m?js|html)$/.test(entry.name)&&!names.includes(entry.name))names.push(entry.name)
  for(const name of await readdir(join(stage,'msgpack'),{recursive:true}))
    if(/\.m?js$/.test(name))names.push('msgpack/'+name)
  for(const path of names.sort()){
    const group=/^game_viewer[._]/.test(path)?'viewer':/^game[._]/.test(path)?'game':'player'
    const data=await readFile(join(stage,path))
    const gzip=gzipSync(data,{level:6}).length
    files.push({path,group,bytes:data.length,gzip})
    gzipBytes[group]+=gzip
    gzipBytes.total+=gzip
  }
  files.sort((a,b)=>b.gzip-a.gzip)
  const failures=Object.entries(limits).filter(([k,n])=>gzipBytes[k]>n)
  if(failures.length)throw Error('Web gzip budget exceeded: '+failures.map(([k,n])=>{
    const largest=files.find(f=>k==='total'||k===f.group)
    return k+' '+gzipBytes[k]+' > '+n+' (largest '+largest.path+', '+largest.gzip+')'
  }).join(', '))
  return {version:1,gzipLevel:6,gzipBytes,limits,files}
}

async function main(argv){
  const library=argv[0]==='--library'
  const [root,stage]=library?argv.slice(1):argv
  if(!root||!stage||argv.length!==(library?3:2))
    throw Error('Usage: bun tools/web-size.mjs [--library] <root> <stage>')
  const report=await webSize(root,stage,library?{mode:'library'}:{})
  process.stdout.write(JSON.stringify(report,null,2)+'\n')
}

if(process.argv[1]&&pathToFileURL(resolve(process.argv[1])).href===import.meta.url){
  main(process.argv.slice(2)).catch(error=>{
    console.error(error.message||error)
    process.exitCode=1
  })
}
