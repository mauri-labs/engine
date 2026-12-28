// bun qa/viewer-size.mjs release=old/dist compact=new/dist
import {readFile} from 'node:fs/promises'
import {join} from 'node:path'
import {createHash} from 'node:crypto'
import {gzipSync} from 'node:zlib'

const builds=[]
for(const arg of process.argv.slice(2)){
  const split=arg.indexOf('=')
  if(split<1)throw Error('Expected label=directory')
  const files=[]
  for(const name of ['game_viewer.js','game_viewer_bg.wasm']){
    const data=await readFile(join(arg.slice(split+1),name))
    files.push({name,bytes:data.length,gzip:gzipSync(data,{level:6}).length,
      sha256:createHash('sha256').update(data).digest('hex')})
  }
  builds.push({label:arg.slice(0,split),files,gzip:files.reduce((n,f)=>n+f.gzip,0)})
}
if(!builds.length)throw Error('Pass label=directory for each build')
console.log(JSON.stringify({node:process.version,zlib:process.versions.zlib,level:6,builds},null,2))
