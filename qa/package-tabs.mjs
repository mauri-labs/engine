// Real shared IndexedDB transactions in independent browsing contexts.
import assert from 'node:assert/strict'
import {createServer} from 'node:http'
import {readFile} from 'node:fs/promises'
import {once} from 'node:events'
import {chromium} from '../tools/node_modules/playwright-core/index.mjs'

const files=new Map()
for(const name of ['package-store','package-client','package-catalog']){
  files.set('/'+name+'.mjs',await readFile(new URL('../web/'+name+'.mjs',import.meta.url)))
}
const server=createServer((req,res)=>{
  if(req.url==='/')return res.writeHead(200,{'content-type':'text/html'}).end('<!doctype html><title>Storage</title>')
  if(!files.has(req.url))return res.writeHead(404).end()
  res.writeHead(200,{'content-type':'text/javascript'}).end(files.get(req.url))
})
server.listen(0,'127.0.0.1')
await once(server,'listening')
let browser
try{
  browser=await chromium.launch({channel:'chrome'})
  const context=await browser.newContext()
  async function open(){
    const page=await context.newPage()
    await page.goto('http://127.0.0.1:'+server.address().port)
    await page.evaluate(async()=>{
      const {openPackageStore}=await import('/package-store.mjs')
      window.store=await openPackageStore('room')
      const {installPackages,beginPackageStartup}=await import('/package-client.mjs')
      window.startup=async()=>{
        const signal=(window.attempt=new AbortController()).signal
        window.start=await beginPackageStartup(store,{namespace:'room',id:'test',signal})
        return start.restored
      }
      window.load=async({key,catalog,signature},ids,online)=>{
        const publicKey=await crypto.subtle.importKey('raw',new Uint8Array(key),'Ed25519',false,['verify'])
        window.reads=0
        const source=online?{catalog:new Uint8Array(catalog),signature:new Uint8Array(signature)}:{}
        window.session=await installPackages({store,id:'test',publicKey,...source,ids,
          read:async hash=>{reads++;return new Uint8Array([online[hash]])}})
        return [session.stats.reused,reads]
      }
    })
    return page
  }
  const a=await open(), b=await open()
  const fixture=await a.evaluate(async()=>{
    const pair=await crypto.subtle.generateKey('Ed25519',true,['sign','verify'])
    const blocks={}
    async function pack(id,byte,depends){
      const digest=await crypto.subtle.digest('SHA-256',new Uint8Array([byte]))
      const sha256=Array.from(new Uint8Array(digest),n=>n.toString(16).padStart(2,'0')).join('')
      blocks[sha256]=byte
      return {id,depends,access:'public',kind:'scene',quality:'base',files:[{path:id+'.bin',bytes:1,sha256}]}
    }
    const catalog=new TextEncoder().encode(JSON.stringify({format:1,id:'test',version:1,requires:[],
      packages:[await pack('floor',7,[]),await pack('chair',8,['floor'])]}))
    const signature=await crypto.subtle.sign('Ed25519',pair.privateKey,catalog)
    const key=await crypto.subtle.exportKey('raw',pair.publicKey)
    return {blocks,key:[...new Uint8Array(key)],signature:[...new Uint8Array(signature)],catalog:[...catalog]}
  })
  assert.deepEqual(await a.evaluate(f=>load(f,['floor'],f.blocks),fixture),[0,1])
  await a.evaluate(()=>session.confirm())
  const before=await a.evaluate(()=>store.current('public','test'))
  assert.deepEqual(await b.evaluate(f=>load(f,['chair'],f.blocks),fixture),[1,1])
  await assert.rejects(a.evaluate(()=>store.confirm('public','test',1,[])))
  await assert.rejects(a.evaluate(p=>store.confirm('public','test',p.version,p.hashes),before),/Stale confirm/)
  await assert.rejects(a.evaluate(p=>store.rollback('public','test',p.version,p.hashes),before),/Stale rollback/)
  await assert.rejects(a.evaluate(()=>session.load('floor.bin')),/Inactive installation/)
  assert.equal(await b.evaluate(async()=>(await session.load('chair.bin'))[0]),8)
  await a.close()
  await b.close()
  const c=await open()
  assert.deepEqual(await c.evaluate(f=>load(f,['floor']),fixture),[1,0])
  await assert.rejects(c.evaluate(()=>session.confirm()),/partial/)
  assert.deepEqual(await c.evaluate(f=>load(f,['chair']),fixture),[2,0])
  await c.evaluate(()=>session.rollback())
  assert.deepEqual(await c.evaluate(()=>store.current('public','test')),before)
  await assert.rejects(c.evaluate(f=>load(f,['chair']),fixture),/Incomplete/)
  assert.deepEqual(await c.evaluate(f=>load(f,['floor']),fixture),[1,0])
  assert.equal(await c.evaluate(async()=>(await session.load('floor.bin'))[0]),7)
  // Exit between activation and the first successful frame. Another tab
  // cannot restore while the current owner is still preparing resources.
  assert.equal(await c.evaluate(()=>startup()),false)
  assert.deepEqual(await c.evaluate(f=>load(f,['chair'],f.blocks),fixture),[2,0])
  const d=await open()
  await assert.rejects(d.evaluate(()=>startup()),/busy/)
  await c.close()
  const restored=await d.evaluate(()=>startup())
  assert.equal(restored,true)
  assert.deepEqual(await d.evaluate(()=>store.current('public','test')),before)
  assert.deepEqual(await d.evaluate(f=>load(f,['floor']),fixture),[1,0])
  await d.evaluate(()=>start.release())
  assert.equal(await d.evaluate(()=>startup()),false)
  await d.evaluate(()=>attempt.abort())
  assert.equal(await d.evaluate(()=>startup()),false)
  await d.evaluate(()=>start.release())
  await d.evaluate(()=>store.clearScope('public'))
  assert.equal(await d.evaluate(()=>store.current('public','test')),undefined)
  console.log('PASS IndexedDB, concurrent tabs, one new block, stale writes, offline reopen and rollback')
}finally{
  await browser?.close()
  server.close()
}
