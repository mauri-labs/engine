// Playwright page.addInitScript(installWasmCounters), before loading wasm.
// Test-only counters for the main realm's asynchronous WebAssembly instantiation.
// window.readWasmCounters() reports instances, live exported memory bytes and
// calls into instrumented function imports. Never install in a shipping player.
module.exports=function installWasmCounters(){
  let instances=0,imports=0,memories=[]
  const seen=new WeakSet(),wrapped=new WeakMap(),exported=new WeakSet()
  const source=Function.prototype.toString
  // Re-imported wasm exports link directly; wrapping them would change identity
  // and reject types such as v128.
  const isWasm=fn=>exported.has(fn)||/^function \d+\(\)\s*\{\s*\[native code\]\s*\}$/.test(source.call(fn))
  const isObject=v=>v!==null&&(typeof v==='object'||typeof v==='function')
  // An empty target keeps frozen import objects readable without mutating them.
  const view=(obj,map)=>new Proxy(Object.create(null),{
    get:(_,key)=>map(Reflect.get(obj,key,obj)),
    has:(_,key)=>Reflect.has(obj,key),
    ownKeys:()=>Reflect.ownKeys(obj),
    getPrototypeOf:()=>Reflect.getPrototypeOf(obj),
    getOwnPropertyDescriptor(_,key){
      const d=Reflect.getOwnPropertyDescriptor(obj,key)
      if(d){
        d.configurable=true
        if('value' in d)d.value=map(d.value)
      }
      return d
    }
  })
  const counted=fn=>{
    if(typeof fn!=='function'||isWasm(fn))return fn
    let w=wrapped.get(fn)
    if(!w)wrapped.set(fn,w=function(...args){imports++;return Reflect.apply(fn,this,args)})
    return w
  }
  const instrument=obj=>view(obj,ns=>isObject(ns)?view(ns,counted):ns)
  const record=result=>{
    instances++
    const instance=result instanceof WebAssembly.Instance?result:result.instance
    for(const value of Object.values(instance.exports)){
      if(typeof value==='function')exported.add(value)
      if(value instanceof WebAssembly.Memory&&!seen.has(value)){
        seen.add(value)
        memories.push(new WeakRef(value))
      }
    }
    return result
  }
  for(const key of ['instantiate','instantiateStreaming']){
    const orig=WebAssembly[key]
    if(typeof orig!=='function')continue
    WebAssembly[key]=function(...args){
      if(isObject(args[1]))args[1]=instrument(args[1])
      return orig.apply(this,args).then(record)
    }
  }
  window.readWasmCounters=function(){
    let bytes=0
    memories=memories.filter(ref=>{
      const memory=ref.deref()
      if(memory)bytes+=memory.buffer.byteLength
      return !!memory
    })
    return {instances,bytes,imports}
  }
}
