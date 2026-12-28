const test=require('node:test')
const assert=require('node:assert/strict')
const vm=require('node:vm')
const install=require('./browser-wasm-counters.cjs')

const head=[0,97,115,109,1,0,0,0]
const name=s=>[s.length,...Buffer.from(s)]
const section=(id,body)=>[id,body.length,...body]
// (import "env" "f" (func (param i32) (result i32))) (memory 1)
// exports memory, again (same memory) and run(x) = f(x)
const wasm=Uint8Array.from([...head,
  ...section(1,[1,0x60,1,0x7f,1,0x7f]),
  ...section(2,[1,...name('env'),...name('f'),0,0]),
  ...section(3,[1,0]),
  ...section(5,[1,0,1]),
  ...section(7,[3,...name('memory'),2,0,...name('again'),2,0,...name('run'),0,1]),
  ...section(10,[1,6,0,0x20,0,0x10,0,0x0b])])
// (import "env" "m" (memory 1)) (export "memory" (memory 0))
const shared=Uint8Array.from([...head,...section(2,[1,...name('env'),...name('m'),2,0,1]),
  ...section(7,[1,...name('memory'),2,0])])
// (import "env" "f" (func (param i32) (result i32))) (export "f" (func 0))
const relay=Uint8Array.from([...head,...section(1,[1,0x60,1,0x7f,1,0x7f]),
  ...section(2,[1,...name('env'),...name('f'),0,0]),...section(7,[1,...name('f'),0,0])])
const page=65536
const stream=bytes=>new Response(bytes,{headers:{'content-type':'application/wasm'}})

function setup(){
  const W=Object.create(WebAssembly)
  const context={WebAssembly:W}
  context.window=context
  vm.runInNewContext('('+install+')()',context)
  const read=()=>{
    const c={...context.readWasmCounters()}
    assert.deepEqual(Object.keys(c).sort(),['bytes','imports','instances'])
    for(const v of Object.values(c))assert.ok(Number.isSafeInteger(v)&&v>=0)
    return c
  }
  return {W,read}
}

test('counts both instantiate shapes, dedups memory and leaves imports intact',async()=>{
  const {W,read}=setup()
  assert.deepEqual(read(),{instances:0,bytes:0,imports:0})
  const f=Object.freeze(x=>x+1)
  const env=Object.freeze({f})
  const imports=Object.freeze({env})
  const result=await W.instantiate(wasm,imports)
  assert.ok(result.module instanceof WebAssembly.Module)
  assert.equal(result.instance.exports.run(4),5)
  const instance=await W.instantiate(result.module,imports)
  assert.ok(instance instanceof WebAssembly.Instance)
  assert.equal(instance.exports.run(1),2)
  assert.equal(instance.exports.run(2),3)
  assert.equal(imports.env,env)
  assert.equal(env.f,f)
  assert.deepEqual(read(),{instances:2,bytes:2*page,imports:3})
  instance.exports.memory.grow(1)
  assert.deepEqual(read(),{instances:2,bytes:3*page,imports:3})
  assert.deepEqual(read(),read())
})

test('counts instantiateStreaming and shared exported memory once',async()=>{
  const {W,read}=setup()
  const memory=new WebAssembly.Memory({initial:2})
  const imports={env:{m:memory,f:x=>x}}
  const a=await W.instantiateStreaming(stream(shared),imports)
  const b=await W.instantiateStreaming(Promise.resolve(stream(shared)),imports)
  assert.equal(a.instance.exports.memory,memory)
  assert.equal(b.instance.exports.memory,memory)
  const c=await W.instantiateStreaming(stream(wasm),imports)
  assert.equal(c.instance.exports.run(7),7)
  assert.deepEqual(read(),{instances:3,bytes:3*page,imports:1})
})

test('preserves inherited getters, import errors and rejections',async()=>{
  const {W,read}=setup()
  const boom=new Error('boom')
  const env=Object.create({get f(){return ()=>{throw boom}}})
  const {instance}=await W.instantiate(wasm,{env})
  assert.throws(()=>instance.exports.run(0),e=>e===boom)
  const before=read()
  assert.deepEqual(before,{instances:1,bytes:page,imports:1})
  await assert.rejects(W.instantiate(new Uint8Array([1,2,3]),{env}),WebAssembly.CompileError)
  await assert.rejects(W.instantiate(wasm),TypeError)
  await assert.rejects(W.instantiate(wasm,1),TypeError)
  await assert.rejects(W.instantiate(wasm,{env:{}}),WebAssembly.LinkError)
  await assert.rejects(W.instantiate(wasm,{env:1}),TypeError)
  await assert.rejects(W.instantiateStreaming(new Response(wasm),{env}),TypeError)
  assert.deepEqual(read(),before)
})

test('links re-imported wasm exports directly',async()=>{
  const {W,read}=setup()
  const {instance:{exports:{run}}}=await W.instantiate(wasm,{env:{f:x=>x+1}})
  const {instance:{exports:{f}}}=await W.instantiate(relay,{env:{f:run}})
  assert.equal(f,run)
  assert.equal(f(1),2)
  assert.deepEqual(read(),{instances:2,bytes:page,imports:1})
})
