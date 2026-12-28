import test from 'node:test'
import assert from 'node:assert/strict'
import {packageSource} from './package-source.mjs'

const BASE = 'https://cdn.example/packs/demo/'
const HASH = 'ab'.repeat(32)
const HASH_UPPER = HASH.toUpperCase()
const CATALOG = new TextEncoder().encode('{"ok":true}')
const SIGNATURE = Uint8Array.from({length: 64}, (_, i) => i)
const BLOCK = Uint8Array.of(1, 2, 3, 4)

function abortError() {
  const error = new Error('Aborted')
  error.name = 'AbortError'
  return error
}

function bytesResponse(data, init = {}) {
  const body = data instanceof Uint8Array ? data : Uint8Array.from(data)
  return new Response(body, {status: 200, ...init})
}

function streamResponse(chunks, init = {}) {
  const stream = new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(chunk instanceof Uint8Array ? chunk : Uint8Array.from(chunk))
      controller.close()
    },
  })
  return new Response(stream, {status: 200, ...init})
}

function deferred() {
  let resolve
  let reject
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return {promise, resolve, reject}
}

async function withFetch(handler, run) {
  const original = globalThis.fetch
  const calls = []
  globalThis.fetch = async (input, init = {}) => {
    const url = String(input)
    calls.push({url, init})
    if (init.signal?.aborted) throw abortError()
    return handler(url, init, calls)
  }
  try {
    return await run(calls)
  } finally {
    globalThis.fetch = original
  }
}

function files(map) {
  return (url, init) => {
    const name = url.slice(url.lastIndexOf('/') + 1)
    if (url.endsWith('/catalog.json') && map.catalog) return bytesResponse(map.catalog)
    if (url.endsWith('/catalog.sig') && map.signature) return bytesResponse(map.signature)
    const block = url.match(/\/blocks\/([0-9a-f]{64})$/)
    if (block && map.blocks?.[block[1]]) return bytesResponse(map.blocks[block[1]])
    return new Response('missing', {status: 404})
  }
}

test('packageSource update fetches relative catalog.json and catalog.sig', async () => {
  await withFetch(files({catalog: CATALOG, signature: SIGNATURE}), async (calls) => {
    const source = packageSource(BASE)
    const result = await source.update()
    assert.equal(result.catalog instanceof Uint8Array, true)
    assert.equal(result.signature instanceof Uint8Array, true)
    assert.deepEqual(result.catalog, CATALOG)
    assert.deepEqual(result.signature, SIGNATURE)
    const urls = calls.map((call) => call.url).sort()
    assert.deepEqual(urls, [BASE + 'catalog.json', BASE + 'catalog.sig'])
    for (const call of calls) {
      assert.equal(call.init.redirect, 'error')
      assert.equal(call.init.credentials, 'omit')
    }
  })
})

test('read fetches blocks/<lowercase sha-256> and returns exact bytes', async () => {
  await withFetch(files({blocks: {[HASH]: BLOCK}}), async (calls) => {
    const source = packageSource(BASE)
    const data = await source.read(HASH_UPPER, BLOCK.byteLength)
    assert.deepEqual(data, BLOCK)
    assert.equal(calls.length, 1)
    assert.equal(calls[0].url, BASE + 'blocks/' + HASH)
    assert.equal(calls[0].init.redirect, 'error')
    assert.equal(calls[0].init.credentials, 'omit')
  })
})

test('HTTPS and loopback bases are accepted; other schemes and hosts are rejected', () => {
  packageSource('https://cdn.example/packs/demo')
  packageSource('http://127.0.0.1:8080/packs/demo/')
  packageSource('http://localhost/packs/demo/')
  packageSource('http://[::1]/packs/demo/')
  assert.throws(() => packageSource('http://cdn.example/packs/demo/'), TypeError)
  assert.throws(() => packageSource('ftp://cdn.example/packs/demo/'), TypeError)
  assert.throws(() => packageSource('file:///tmp/packs/demo/'), TypeError)
})

test('base URLs with credentials, redirects targets, or URL escapes are rejected', () => {
  assert.throws(() => packageSource('https://user:pass@cdn.example/packs/demo/'), TypeError)
  assert.throws(() => packageSource('https://cdn.example/packs/demo/?x=1'), TypeError)
  assert.throws(() => packageSource('https://cdn.example/packs/demo/#frag'), TypeError)
  assert.throws(() => packageSource('https://cdn.example/packs/demo%2Fevil/'), TypeError)
})

test('update rejects oversized catalogs and signatures of the wrong length while streaming', async () => {
  const tooBig = new Uint8Array(4 * 1024 * 1024 + 1)
  await withFetch((url) => {
    if (url.endsWith('/catalog.json')) return streamResponse([tooBig.subarray(0, 1024), tooBig.subarray(1024)])
    return bytesResponse(SIGNATURE)
  }, async () => {
    await assert.rejects(packageSource(BASE).update())
  })

  await withFetch((url) => {
    if (url.endsWith('/catalog.sig')) return streamResponse([SIGNATURE.subarray(0, 32), Uint8Array.of(1)])
    return bytesResponse(CATALOG)
  }, async () => {
    await assert.rejects(packageSource(BASE).update())
  })

  await withFetch((url) => {
    if (url.endsWith('/catalog.sig')) return bytesResponse(SIGNATURE.subarray(0, 63))
    return bytesResponse(CATALOG)
  }, async () => {
    await assert.rejects(packageSource(BASE).update())
  })
})

test('read requires the exact streamed block length and bounds blocks to 1 MiB', async () => {
  await withFetch(() => streamResponse([BLOCK.subarray(0, 2), BLOCK.subarray(2)]), async () => {
    const data = await packageSource(BASE).read(HASH, BLOCK.byteLength)
    assert.deepEqual(data, BLOCK)
  })

  await withFetch(() => bytesResponse(BLOCK.subarray(0, 3)), async () => {
    await assert.rejects(packageSource(BASE).read(HASH, BLOCK.byteLength))
  })

  await withFetch(() => bytesResponse(Uint8Array.of(...BLOCK, 9)), async () => {
    await assert.rejects(packageSource(BASE).read(HASH, BLOCK.byteLength))
  })

  await assert.rejects(packageSource(BASE).read(HASH, 1024 * 1024 + 1))
  await assert.rejects(packageSource(BASE).read('not-a-hash', 4))
})

test('identical pending reads coalesce and abort only after the last subscriber', async () => {
  const gates = []
  await withFetch((url, init) => {
    const gate = deferred()
    gates.push(gate)
    init.signal?.addEventListener('abort', () => gate.reject(abortError()), {once: true})
    return gate.promise.then(() => bytesResponse(BLOCK))
  }, async (calls) => {
    const source = packageSource(BASE)
    const first = new AbortController()
    const second = new AbortController()
    const a = source.read(HASH, BLOCK.byteLength, first.signal)
    const b = source.read(HASH, BLOCK.byteLength, second.signal)
    await Promise.resolve()
    assert.equal(calls.length, 1)
    first.abort()
    await assert.rejects(a, {name: 'AbortError'})
    assert.equal(calls[0].init.signal.aborted, false)
    gates[0].resolve()
    assert.deepEqual(await b, BLOCK)

    const third = new AbortController()
    const pending = source.read(HASH, BLOCK.byteLength, third.signal)
    await Promise.resolve()
    third.abort()
    await assert.rejects(pending, {name: 'AbortError'})
    assert.equal(calls.at(-1).init.signal.aborted, true)
  })
})

test('read concurrency is limited to 4 and the wait queue is bounded at 256', async () => {
  const held = []
  const release = deferred()
  await withFetch((url, init) => {
    const gate = deferred()
    held.push({url, gate, signal: init.signal})
    release.promise.then(gate.resolve)
    init.signal?.addEventListener('abort', () => gate.reject(abortError()), {once: true})
    return gate.promise.then(() => bytesResponse(Uint8Array.of(1)))
  }, async (calls) => {
    const source = packageSource(BASE)
    const hashAt = (i) => i.toString(16).padStart(64, '0')
    const pending = []
    for (let i = 0; i < 6; i++) pending.push(source.read(hashAt(i), 1))
    await Promise.resolve()
    await Promise.resolve()
    assert.equal(calls.length, 4)

    held[0].gate.resolve()
    assert.deepEqual(await pending[0], Uint8Array.of(1))
    await Promise.resolve()
    await Promise.resolve()
    assert.equal(calls.length, 5)

    release.resolve()
    await Promise.all(pending.slice(1))
  })

  const all = deferred()
  await withFetch(() => {
    return all.promise.then(() => bytesResponse(Uint8Array.of(1)))
  }, async () => {
    const source = packageSource(BASE)
    const hashAt = (i) => i.toString(16).padStart(64, '0')
    const pending = []
    for (let i = 0; i < 4 + 256; i++) pending.push(source.read(hashAt(i), 1))
    await Promise.resolve()
    await assert.rejects(source.read(hashAt(4 + 256), 1))
    all.resolve()
    await Promise.all(pending)
  })
})

test('failed fetches are not retried by the source module', async () => {
  await withFetch(() => {
    throw new Error('network down')
  }, async (calls) => {
    await assert.rejects(packageSource(BASE).read(HASH, BLOCK.byteLength), /network down/)
    assert.equal(calls.length, 1)
  })

  await withFetch(() => new Response('nope', {status: 500}), async (calls) => {
    await assert.rejects(packageSource(BASE).update())
    assert.equal(calls.length >= 1, true)
    assert.equal(calls.length <= 2, true)
  })
})

test('update and read honor an already aborted signal without fetching', async () => {
  await withFetch(() => {
    throw new Error('should not fetch')
  }, async (calls) => {
    const source = packageSource(BASE)
    const controller = new AbortController()
    controller.abort()
    await assert.rejects(source.update(controller.signal), {name: 'AbortError'})
    await assert.rejects(source.read(HASH, BLOCK.byteLength, controller.signal), {name: 'AbortError'})
    assert.equal(calls.length, 0)
  })
})

test('compressed wire length cannot substitute for the decoded block size', async () => {
  for (const length of [2, 8]) {
    const headers={'content-length':String(length),'content-encoding':'br'}
    await withFetch(()=>streamResponse([BLOCK],{headers}),async()=>{
      assert.deepEqual(await packageSource(BASE).read(HASH,4), BLOCK)
    })
    await withFetch(()=>streamResponse([BLOCK, [9]],{headers}),async()=>{
      await assert.rejects(packageSource(BASE).read(HASH,4),/size limit|body length/)
    })
  }
})
