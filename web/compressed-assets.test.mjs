import test from 'node:test'
import assert from 'node:assert/strict'
import {gzipSync} from 'node:zlib'
import {unpackAsset, unpackResponse, initialAsset, assetInstaller, retryAsset, preloadAssets, precompileWasm} from './compressed-assets.mjs'
test('offline and streamed payloads decode identically',async()=>{
  const input=Uint8Array.from([0,255,3,42]),encoded=gzipSync(input).toString('base64')
  assert.deepEqual(await unpackAsset(encoded),input)
  assert.deepEqual(await unpackAsset({url:'data:application/octet-stream;base64,'+encoded}),input)
  await assert.rejects(unpackAsset('AAAA'))
})


test('compressed Wasm can compile directly from the response', async () => {
  const wasm = Uint8Array.of(0,97,115,109,1,0,0,0)
  const response = await unpackResponse(gzipSync(wasm).toString('base64'), 'application/wasm')
  assert.equal(response.headers.get('content-type'), 'application/wasm')
  await WebAssembly.instantiateStreaming(response)
})

test('launch does not fetch full geometry unless the preview fails or is absent', async () => {
  const calls = []
  const load = async key => {
    calls.push(key)
    if (key === 'bad') throw Error('missing')
    return key
  }
  assert.deepEqual(await initialAsset('full','small',load), {bytes:'small',preview:true})
  assert.deepEqual(calls,['small'])
  const fallback = await initialAsset('full','bad',load)
  assert.equal(fallback.preview,false)
  assert.equal(fallback.previewError.message,'missing')
  assert.equal(fallback.bytes,'full')
  assert.deepEqual(await initialAsset('full',null,load), {bytes:'full',preview:false})
  assert.deepEqual(calls,['small','bad','full','full'])
})

test('preloading, selection and peer demand share installation, failed installs can retry', async () => {
  const loads = [], installs = []
  const assets = assetInstaller(async key => {
    loads.push(key)
    if (loads.length === 1) throw Error('offline')
    return key + '-data'
  }, async (key,bytes) => {
    assert.equal(bytes,key + '-data')
    installs.push(key)
    if (installs.length === 1) throw Error('invalid')
  })
  assets.prefetch('a')
  await assert.rejects(assets.ensure('a'),/offline/)
  assets.prefetch('a')
  await assert.rejects(assets.ensure('a'),/invalid/)
  assets.prefetch('a')
  await Promise.all([assets.ensure('a'),assets.ensure('a'),assets.ensure('b')])
  await assets.ensure('a')
  assert.deepEqual(loads,['a','a','a','b'])
  assert.deepEqual(installs,['a','a','b'])
})

test('background retries recover and are bounded', async () => {
  let calls = 0
  const load = () => { if (++calls < 3) throw Error('offline'); return 42 }
  await assert.rejects(retryAsset(load,[0]),/offline/)
  assert.equal(calls,2)
  calls = 0
  assert.equal(await retryAsset(load,[0,0]),42)
})

test('head preload can run before player code and transfers each response once', async () => {
  const embedded = (0,eval)('('+preloadAssets.toString()+')')
  const source = {url:'unused-network-url'}, calls = []
  const preloaded = embedded([source,source], async (url,options) => {
    calls.push([url,options.priority])
    return new Response(gzipSync('scene'))
  })
  assert.deepEqual(calls,[[source.url,'high']])
  assert.equal(new TextDecoder().decode(await unpackAsset(source,{preloaded})),'scene')
  assert.equal(preloaded.size,0)
})

const minimalWasm = Uint8Array.of(0,97,115,109,1,0,0,0)

test('precompileWasm compiles a preloaded module once through the supplied unpacker', async () => {
  const source = {url:'unused-network-url'}, calls = [], unpacked = []
  const preloaded = preloadAssets([source], async url => {
    calls.push(url)
    return new Response(gzipSync(minimalWasm))
  })
  const compiled = precompileWasm(source, preloaded, (...args) => {
    unpacked.push(args)
    return unpackResponse(...args)
  })
  assert.ok(compiled instanceof Promise)
  assert.equal(unpacked.length,1)
  assert.equal(unpacked[0][0],source)
  assert.equal(unpacked[0][1],'application/wasm')
  assert.deepEqual(Object.keys(unpacked[0][2]),['preloaded'])
  assert.equal(unpacked[0][2].preloaded,preloaded)
  assert.equal(preloaded.size,0)
  assert.equal(precompileWasm(source,preloaded),null)
  assert.ok(await compiled instanceof WebAssembly.Module)
  assert.deepEqual(calls,[source.url])
})

test('precompileWasm leaves the preload for the ordinary path when it cannot stream', async () => {
  const source = {url:'unused-network-url'}
  const preloaded = preloadAssets([source], async () => new Response(gzipSync(minimalWasm)))
  const unpack = () => assert.fail('unpack must not run')
  assert.equal(precompileWasm(undefined,preloaded,unpack),null)
  assert.equal(precompileWasm({},preloaded,unpack),null)
  assert.equal(precompileWasm({url:''},preloaded,unpack),null)
  assert.equal(precompileWasm({url:'other'},preloaded,unpack),null)
  assert.equal(precompileWasm(source,undefined,unpack),null)
  assert.equal(precompileWasm(source,new Map(),unpack),null)

  const compileStreaming = WebAssembly.compileStreaming
  const decompression = globalThis.DecompressionStream
  try {
    WebAssembly.compileStreaming = undefined
    assert.equal(precompileWasm(source,preloaded,unpack),null)
    WebAssembly.compileStreaming = compileStreaming
    globalThis.DecompressionStream = undefined
    assert.equal(precompileWasm(source,preloaded,unpack),null)
  } finally {
    WebAssembly.compileStreaming = compileStreaming
    globalThis.DecompressionStream = decompression
  }
  assert.equal(preloaded.size,1)
  assert.deepEqual(await unpackAsset(source,{preloaded}),minimalWasm)
})

test('precompileWasm failures stay handled and reach the consumer once', async () => {
  const unhandled = []
  const record = error => unhandled.push(error)
  process.on('unhandledRejection',record)
  try {
    for (const [respond, expected] of [
      [() => new Response(gzipSync(Uint8Array.of(1,2,3,4))), WebAssembly.CompileError],
      [() => new Response(Uint8Array.of(1,2,3,4)), Error],
      [() => new Response('missing',{status:404}), /Asset HTTP 404/],
      [() => { throw Error('offline') }, /offline/]
    ]) {
      const source = {url:'unused-network-url'}
      let requests = 0
      const preloaded = preloadAssets([source], async () => { requests++; return respond() })
      const compiled = precompileWasm(source,preloaded)
      await new Promise(resolve => setTimeout(resolve,20))
      assert.deepEqual(unhandled,[])
      await assert.rejects(compiled,expected)
      assert.equal(preloaded.size,0)
      assert.equal(precompileWasm(source,preloaded),null)
      assert.equal(requests,1)
    }
  } finally {
    process.off('unhandledRejection',record)
  }
})

test('precompileWasm runs standalone when embedded with a separate unpacker', async () => {
  const preload = (0,eval)('('+preloadAssets.toString()+')')
  const unpack = (0,eval)('('+unpackResponse.toString()+')')
  const embedded = (0,eval)('('+precompileWasm.toString()+')')
  const source = {url:'unused-network-url'}
  const preloaded = preload([source], async () => new Response(gzipSync(minimalWasm)))
  const compiled = embedded(source,preloaded,unpack)
  assert.equal(preloaded.size,0)
  assert.ok(await compiled instanceof WebAssembly.Module)
  assert.equal(embedded(source,preloaded,unpack),null)
})

test('preparing launch data consumes each response once before player startup', async () => {
  const {prepareAssets} = await import('./compressed-assets.mjs')
  const input = {url:'launch.bin'}, world = {url:'world.bin'}
  const raw = new Response(gzipSync('geometry'))
  const pending = preloadAssets([input,world],async url =>
    url===input.url ? raw : new Response(gzipSync('map')))
  const prepare = Function('return ('+prepareAssets+')')()
  const ready = prepare([input,input],pending,unpackResponse)
  await ready.get(input.url)
  assert.equal(raw.bodyUsed,true)
  assert.equal(pending.has(input.url),false)
  assert.equal(pending.has(world.url),true)
  assert.equal(new TextDecoder().decode(await unpackAsset(input,{preloaded:pending,ready})),'geometry')
  assert.equal(ready.size,0)
  assert.equal(new TextDecoder().decode(await unpackAsset(world,{preloaded:pending,ready})),'map')
})

test('an eagerly decoded but corrupt preview still falls back to the full asset', async () => {
  const {prepareAssets} = await import('./compressed-assets.mjs')
  const input = {url:'launch.bin'}, full = {url:'full.bin'}
  const pending = preloadAssets([input,full],async url =>
    new Response(url===input.url ? 'bad' : gzipSync('full')))
  const ready = prepareAssets([input],pending)
  const result = await initialAsset(full,input,source => unpackAsset(source,{preloaded:pending,ready}))
  assert.ok(result.previewError)
  assert.equal(new TextDecoder().decode(result.bytes),'full')
  assert.equal(ready.size+pending.size,0)
})
