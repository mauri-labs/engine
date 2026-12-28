import {test} from 'node:test'
import assert from 'node:assert/strict'
import {checkpointWriter} from './app.mjs'

function fixture(initial=null) {
  let state=initial,tail=Promise.resolve()
  const storage={getItem:()=>state,setItem:(_,s)=>{state=s}}
  const locks={request(_,fn){const result=tail.then(fn);tail=result.catch(()=>{});return result}}
  return {open:()=>checkpointWriter('a',storage,locks),state:()=>state}
}
const save=(base,revision)=>JSON.stringify({base,revision})
test('an earlier tab cannot replace a newer save',async()=>{
  const store=fixture(), first=store.open(),second=store.open()
  await first.write(save(0,1))
  await assert.rejects(second.write(save(0,2)),/stale/)
  assert.equal(store.state(),save(0,1))
})
test('coalesces staged revisions and keeps the last durable envelope on failure',async()=>{
  const store=fixture(save(0,1)),writer=store.open()
  const pending=writer.write(save(1,3))
  await writer.write(save(3,5))
  await pending
  assert.equal(store.state(),save(3,5))
  await assert.rejects(writer.write(save(5,2)))
  assert.equal(store.state(),save(3,5))
})
test('refuses to silently replace unreadable checkpoints',()=>{
  assert.throws(()=>fixture('{').open())
  assert.throws(()=>fixture(save(0,-1)).open())
})
