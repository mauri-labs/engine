import test from 'node:test'
import assert from 'node:assert/strict'
import {memoryPackageStore} from './package-store.mjs'
import {installPackages} from './package-client.mjs'

const encoder = new TextEncoder()

async function active(store,scope,id) {
  const record = await store.current(scope,id)
  if (!record) return
  const {version,hashes:[descriptor,...hashes]}=record
  assert.ok(await store.read(scope,descriptor))
  return {version,hashes}
}

async function sha256Hex(bytes) {
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))
  return Array.from(digest, (b) => b.toString(16).padStart(2, '0')).join('')
}

async function fileEntry(path, payload) {
  const data = payload instanceof Uint8Array ? payload : encoder.encode(payload)
  return {path, bytes: data.byteLength, sha256: await sha256Hex(data), data}
}

function pack(over = {}) {
  return {
    id: 'scene-base',
    kind: 'scene',
    quality: 'base',
    access: 'public',
    depends: [],
    files: [],
    ...over,
  }
}

function catalogBody(over = {}) {
  return {
    format: 1,
    id: 'demo',
    version: '1.0.0',
    requires: [],
    packages: [],
    ...over,
  }
}

async function signCatalog(body, pair) {
  const keys = pair ?? await crypto.subtle.generateKey({name: 'Ed25519'}, true, ['sign', 'verify'])
  const catalog = encoder.encode(JSON.stringify(body))
  const signature = new Uint8Array(await crypto.subtle.sign({name: 'Ed25519'}, keys.privateKey, catalog))
  return {pair: keys, publicKey: keys.publicKey, catalog, signature}
}

function blobMap(entries) {
  const blobs = new Map()
  for (const entry of entries) blobs.set(entry.sha256, entry.data)
  return blobs
}

function reader(blobs, log = []) {
  return async (hash, bytes, signal) => {
    log.push({hash, bytes, aborted: Boolean(signal?.aborted)})
    if (signal?.aborted) {
      const error = new Error('Aborted')
      error.name = 'AbortError'
      throw error
    }
    const data = blobs.get(hash)
    if (!data) throw new Error('offline miss ' + hash)
    if (data.byteLength !== bytes) throw new Error('size mismatch')
    return new Uint8Array(data)
  }
}

async function sceneCatalog(version, payload, over = {}) {
  const main = await fileEntry('scenes/main.json', payload)
  const body = catalogBody({
    version,
    packages: [pack({files: [{path: main.path, bytes: main.bytes, sha256: main.sha256}]})],
    ...over,
  })
  return {body, main}
}

test('installPackages verifies, fetches misses and loads active bytes with ranges', async () => {
  const store = memoryPackageStore()
  const {body, main} = await sceneCatalog('1.0.0', '{"ok":true}')
  const signed = await signCatalog(body)
  const log = []
  const session = await installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['scene-base'],
    features: [],
    read: reader(blobMap([main]), log),
    maxBytes: 1000,
  })
  assert.equal(log.length, 1)
  assert.equal(log[0].hash, main.sha256)
  assert.equal(log[0].bytes, main.bytes)
  assert.deepEqual(await session.load('scenes/main.json'), main.data)
  assert.deepEqual(await session.load('scenes/main.json#1:2'), main.data.slice(1, 3))
  await assert.rejects(session.load('scenes/main.json#01:2'))
  await assert.rejects(session.load('scenes/main.json#1'))
  await assert.rejects(session.load('scenes/main.json#0:99'))
  assert.equal(session.stats.fetched, 1)
  assert.equal(session.stats.reused, 0)
  await session.confirm()
  assert.deepEqual(await active(store,'public','demo'), {
    version: '1.0.0',
    hashes: [main.sha256],
  })
})

test('offline install reuses verified SHA256 blocks without calling read', async () => {
  const store = memoryPackageStore()
  const {body, main} = await sceneCatalog('1.0.0', 'cached-bytes')
  await store.put('public', main.sha256, main.data)
  const signed = await signCatalog(body)
  let reads = 0
  const session = await installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['scene-base'],
    read: async () => {
      reads++
      throw new Error('offline')
    },
  })
  assert.equal(reads, 0)
  assert.equal(session.stats.reused, 1)
  assert.equal(session.stats.fetched, 0)
  assert.deepEqual(await session.load('scenes/main.json'), main.data)
})

test('downgrade is rejected and the active generation stays loadable', async () => {
  const store = memoryPackageStore()
  const newer = await sceneCatalog('2.0.0', 'version-two')
  const older = await sceneCatalog('1.0.0', 'version-one')
  const signedNew = await signCatalog(newer.body)
  const first = await installPackages({
    store,
    publicKey: signedNew.publicKey,
    catalog: signedNew.catalog,
    signature: signedNew.signature,
    ids: ['scene-base'],
    read: reader(blobMap([newer.main])),
  })
  await first.confirm()
  const signedOld = await signCatalog(older.body, signedNew.pair)
  await assert.rejects(installPackages({
    store,
    publicKey: signedOld.publicKey,
    catalog: signedOld.catalog,
    signature: signedOld.signature,
    ids: ['scene-base'],
    read: reader(blobMap([older.main])),
  }))
  assert.deepEqual(await active(store,'public','demo'), {
    version: '2.0.0',
    hashes: [newer.main.sha256],
  })
  assert.deepEqual(await first.load('scenes/main.json'), newer.main.data)
})

test('corrupt payloads are rejected and leave the previous activation intact', async () => {
  const store = memoryPackageStore()
  const good = await sceneCatalog('1.0.0', 'good-bytes')
  const signedGood = await signCatalog(good.body)
  const session = await installPackages({
    store,
    publicKey: signedGood.publicKey,
    catalog: signedGood.catalog,
    signature: signedGood.signature,
    ids: ['scene-base'],
    read: reader(blobMap([good.main])),
  })
  await session.confirm()

  const next = await sceneCatalog('1.1.0', 'next-bytes')
  const signedNext = await signCatalog(next.body, signedGood.pair)
  await assert.rejects(installPackages({
    store,
    publicKey: signedNext.publicKey,
    catalog: signedNext.catalog,
    signature: signedNext.signature,
    ids: ['scene-base'],
    read: async () => encoder.encode('tampered'),
  }))
  assert.deepEqual(await active(store,'public','demo'), {
    version: '1.0.0',
    hashes: [good.main.sha256],
  })
  assert.equal(await store.read('public', next.main.sha256), undefined)
  assert.deepEqual(await session.load('scenes/main.json'), good.main.data)
})

test('cancellation ignores late read results and does not activate', async () => {
  const store = memoryPackageStore()
  const {body, main} = await sceneCatalog('1.0.0', 'late-bytes')
  const signed = await signCatalog(body)
  const controller = new AbortController()
  let release
  let began
  const started = new Promise((resolve) => {
    began = resolve
  })
  const pending = installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['scene-base'],
    signal: controller.signal,
    read: () => {
      began()
      return new Promise((resolve) => {
        release = resolve
      })
    },
  })
  await started
  controller.abort()
  await assert.rejects(pending, {name: 'AbortError'})
  release(new Uint8Array(main.data))
  await Promise.resolve()
  await Promise.resolve()
  await active(store,'public','demo')
  assert.equal(await active(store,'public','demo'), undefined)
  assert.equal(await store.read('public', main.sha256), undefined)

  const loadController = new AbortController()
  const retry = await installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['scene-base'],
    read: reader(blobMap([main])),
  })
  loadController.abort()
  await assert.rejects(retry.load('scenes/main.json', loadController.signal), {name: 'AbortError'})
})

test('public scope rejects private packages and a private scope may install them', async () => {
  const store = memoryPackageStore()
  const secret = await fileEntry('priv/secret.json', 'private-data')
  const body = catalogBody({
    packages: [
      pack({
        id: 'priv-pack',
        access: 'private',
        files: [{path: secret.path, bytes: secret.bytes, sha256: secret.sha256}],
      }),
    ],
  })
  const signed = await signCatalog(body)
  await assert.rejects(installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['priv-pack'],
    scope: 'public',
    read: reader(blobMap([secret])),
  }))
  assert.equal(await active(store,'public','demo'), undefined)

  const session = await installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['priv-pack'],
    scope: 'account',
    read: reader(blobMap([secret])),
  })
  assert.deepEqual(await session.load('priv/secret.json'), secret.data)
  assert.deepEqual(await active(store,'account','demo'), {
    version: '1.0.0',
    hashes: [secret.sha256],
  })
})

test('signature is checked before parse and invalid types or features fail closed', async () => {
  const store = memoryPackageStore()
  const {body, main} = await sceneCatalog('1.0.0', 'feat-bytes', {requires: ['physics']})
  const signed = await signCatalog(body)
  const badSig = new Uint8Array(signed.signature)
  badSig[0] ^= 0xff
  await assert.rejects(installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: encoder.encode('{not-json'),
    signature: badSig,
    ids: ['scene-base'],
    features: ['physics'],
    read: reader(blobMap([main])),
  }))
  await assert.rejects(installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog.buffer,
    signature: signed.signature,
    ids: ['scene-base'],
    features: ['physics'],
    read: reader(blobMap([main])),
  }))
  await assert.rejects(installPackages({
    store,
    publicKey: signed.publicKey,
    catalog: signed.catalog,
    signature: signed.signature,
    ids: ['scene-base'],
    features: [],
    read: reader(blobMap([main])),
  }))
  assert.equal(await active(store,'public','demo'), undefined)
})

test('dependencies resolve before activation and rollback restores the prior set', async () => {
  const store = memoryPackageStore()
  const tex = await fileEntry('tex/a.png', 'tex-bytes')
  const scene = await fileEntry('scenes/main.json', 'scene-bytes')
  const v1 = catalogBody({
    version: '1.0.0',
    packages: [
      pack({id: 'tex', kind: 'texture', files: [{path: tex.path, bytes: tex.bytes, sha256: tex.sha256}]}),
      pack({
        id: 'scene-base',
        depends: ['tex'],
        files: [{path: scene.path, bytes: scene.bytes, sha256: scene.sha256}],
      }),
    ],
  })
  const signed1 = await signCatalog(v1)
  const first = await installPackages({
    store,
    publicKey: signed1.publicKey,
    catalog: signed1.catalog,
    signature: signed1.signature,
    ids: ['scene-base'],
    read: reader(blobMap([tex, scene])),
  })
  await first.confirm()
  assert.deepEqual((await active(store,'public','demo')).hashes, [tex.sha256,scene.sha256])

  const tex2 = await fileEntry('tex/a.png', 'tex-bytes-2')
  const scene2 = await fileEntry('scenes/main.json', 'scene-bytes-2')
  const v2 = catalogBody({
    version: '2.0.0',
    packages: [
      pack({id: 'tex', kind: 'texture', files: [{path: tex2.path, bytes: tex2.bytes, sha256: tex2.sha256}]}),
      pack({
        id: 'scene-base',
        depends: ['tex'],
        files: [{path: scene2.path, bytes: scene2.bytes, sha256: scene2.sha256}],
      }),
    ],
  })
  const signed2 = await signCatalog(v2, signed1.pair)
  const second = await installPackages({
    store,
    publicKey: signed2.publicKey,
    catalog: signed2.catalog,
    signature: signed2.signature,
    ids: ['scene-base'],
    read: reader(blobMap([tex2, scene2])),
  })
  assert.deepEqual(await second.load('tex/a.png'), tex2.data)
  await second.rollback()
  assert.deepEqual(await active(store,'public','demo'), {
    version: '1.0.0',
    hashes: [tex.sha256,scene.sha256],
  })
  assert.deepEqual(await first.load('scenes/main.json'), scene.data)
})

test('an installation has one atomic root and can reopen using only its signed metadata',async()=>{
  const store = memoryPackageStore()
  const {body,main}=await sceneCatalog(1,'persisted')
  const signed=await signCatalog(body)
  const opts={store,publicKey:signed.publicKey,id:'demo',ids:['scene-base']}
  const a=await installPackages({...opts,...signed,read:reader(blobMap([main]))})
  await a.confirm()
  assert.equal((await store.current('public','demo')).version,1)
  const reopened=await installPackages(opts)
  assert.deepEqual(await reopened.load(main.path),main.data)
  await assert.rejects(installPackages({...opts,id:'wrong',...signed}))
  const changed=await sceneCatalog(1,'mutated')
  await assert.rejects(installPackages({...opts,...await signCatalog(changed.body,signed.pair),read:reader(blobMap([changed.main]))}))
  assert.deepEqual(await reopened.load(main.path),main.data)
})

test('expand one signed installation, retain offline subsets, fence stale bodies and restore', async () => {
  const store = memoryPackageStore()
  const base = await fileEntry('scene/room.json','room')
  const extra = await fileEntry('scene/chair.json','chair')
  const meta = ({path,bytes,sha256})=>({path,bytes,sha256})
  const body = catalogBody({packages:[
    pack({files:[meta(base)]}),
    pack({id:'chair',depends:['scene-base'],files:[meta(extra)]}),
  ]})
  const {catalog,signature,publicKey}=await signCatalog(body)
  const options={store,publicKey,catalog,signature,ids:['scene-base']}
  const first=await installPackages({...options,read:reader(blobMap([base]))})
  await first.confirm()
  const extend={...options,ids:['chair']}
  const offline={store,publicKey,id:'demo',ids:['scene-base'],read:()=>assert.fail('offline network read')}
  await assert.rejects(installPackages({...offline,ids:['chair']}))
  await assert.rejects(installPackages({...extend,read:async()=>{throw Error('network down')}}),/network down/)
  assert.deepEqual(await first.load(base.path),base.data)
  const log=[]
  const full=await installPackages({...extend,read:reader(blobMap([extra]),log)})
  assert.deepEqual(log.map(x=>x.hash),[extra.sha256])
  assert.equal(full.stats.reused,1)
  await assert.rejects(first.confirm())
  await assert.rejects(first.rollback())
  await assert.rejects(first.load(base.path))
  await assert.rejects(installPackages(options))
  const subset=await installPackages(offline)
  assert.equal(subset.readOnly,true)
  assert.equal(full.readOnly,false)
  assert.deepEqual(await subset.load(base.path),base.data)
  await assert.rejects(subset.load(extra.path))
  await assert.rejects(subset.confirm())
  await assert.rejects(subset.rollback())
  assert.deepEqual(await full.load(extra.path),extra.data)
  await full.rollback()
  await assert.rejects(full.load(extra.path))
  assert.deepEqual(await (await installPackages(offline)).load(base.path),base.data)
})

test('offline reopen with missing data never consults an attached network reader',async()=>{
  const store=memoryPackageStore()
  const {body,main}=await sceneCatalog('1.0.0','room')
  const {catalog,signature,publicKey}=await signCatalog(body)
  const options={store,publicKey,ids:['scene-base']}
  const first=await installPackages({...options,catalog,signature,read:reader(blobMap([main]))})
  await first.confirm()
  const incomplete={...store,read:(scope,hash)=>hash===main.sha256?undefined:store.read(scope,hash)}
  const log=[]
  await assert.rejects(installPackages({...options,store:incomplete,id:'demo',read:reader(blobMap([main]),log)}))
  assert.deepEqual(log,[])
})
