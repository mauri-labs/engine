// Signed catalog install: verify, resolve, reuse or fetch, then activate.
import {validateCatalog, resolvePackages, fileBlocks} from './package-catalog.mjs'

const MAX_CATALOG_JSON = 4 * 1024 * 1024
const MAX_IDS = 256
const SIGNATURE_BYTES = 64
const RANGE = /^(0|[1-9][0-9]*):(0|[1-9][0-9]*)$/
const SCOPE_MAX = 256

function fail(kind, message) {
  throw new kind(message)
}

function abortError() {
  const error = new Error('Aborted')
  error.name = 'AbortError'
  return error
}

function throwIfAborted(signal) {
  if (signal?.aborted) throw abortError()
}

function exactBytes(value, label) {
  if (Object.prototype.toString.call(value) !== '[object Uint8Array]') {
    fail(TypeError, label + ' must be a Uint8Array')
  }
  return new Uint8Array(value)
}

function asReadBytes(value) {
  if (value instanceof Uint8Array) return new Uint8Array(value)
  if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0))
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength))
  }
  fail(TypeError, 'Expected bytes')
}

function sameHash(left, right) {
  if (left.length !== right.length) return false
  let diff = 0
  for (let i = 0; i < left.length; i++) diff |= left.charCodeAt(i) ^ right.charCodeAt(i)
  return diff === 0
}

async function sha256Hex(bytes) {
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))
  let out = ''
  for (let i = 0; i < digest.length; i++) out += digest[i].toString(16).padStart(2, '0')
  return out
}

function versionParts(value) {
  const text = String(value)
  if (/^\d+(\.\d+)*$/.test(text)) return text.split('.').map((part) => Number(part))
  return null
}

function isOlder(next, current) {
  if (next === current) return false
  const a = versionParts(next)
  const b = versionParts(current)
  if (a && b) {
    const n = Math.max(a.length, b.length)
    for (let i = 0; i < n; i++) {
      const x = a[i] ?? 0
      const y = b[i] ?? 0
      if (x < y) return true
      if (x > y) return false
    }
    return false
  }
  return String(next) < String(current)
}

function requireScope(scope) {
  if (typeof scope !== 'string' || scope.length === 0 || scope.length > SCOPE_MAX) {
    fail(TypeError, 'Invalid scope')
  }
  return scope
}

function requireKey(publicKey) {
  if (publicKey == null || publicKey.type !== 'public') fail(TypeError, 'Invalid publicKey')
  if (publicKey.algorithm?.name !== 'Ed25519') fail(TypeError, 'Invalid publicKey')
  if (!Array.isArray(publicKey.usages) || !publicKey.usages.includes('verify')) {
    fail(TypeError, 'Invalid publicKey')
  }
  return publicKey
}

function requireStore(store) {
  if (store == null || typeof store !== 'object') fail(TypeError, 'Invalid store')
  for (const name of ['read', 'put', 'activate', 'current', 'confirm', 'rollback']) {
    if (typeof store[name] !== 'function') fail(TypeError, 'Invalid store')
  }
  return store
}

function parseKey(key) {
  if (typeof key !== 'string' || key.length === 0) fail(TypeError, 'Invalid key')
  const mark = key.indexOf('#')
  if (mark === -1) return {path: key, range: null}
  if (key.indexOf('#', mark + 1) !== -1) fail(Error, 'Invalid range')
  const path = key.slice(0, mark)
  const fragment = key.slice(mark + 1)
  const match = RANGE.exec(fragment)
  if (!path || !match) fail(Error, 'Invalid range')
  const offset = Number(match[1])
  const size = Number(match[2])
  if (!Number.isSafeInteger(offset) || !Number.isSafeInteger(size)) fail(Error, 'Invalid range')
  return {path, range: {offset, size}}
}

function waitForRead(read, hash, bytes, signal) {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(abortError())
      return
    }
    let settled = false
    const finish = (fn, value) => {
      if (settled) return
      settled = true
      signal?.removeEventListener('abort', onAbort)
      fn(value)
    }
    const onAbort = () => finish(reject, abortError())
    signal?.addEventListener('abort', onAbort, {once: true})
    Promise.resolve()
      .then(() => read(hash, bytes, signal))
      .then((value) => {
        if (signal?.aborted) {
          finish(reject, abortError())
          return
        }
        finish(resolve, value)
      }, (error) => {
        if (signal?.aborted) {
          finish(reject, abortError())
          return
        }
        finish(reject, error)
      })
  })
}

async function verifyBlock(data, hash, bytes) {
  if (data.byteLength !== bytes) fail(Error, 'Block size mismatch')
  const digest = await sha256Hex(data)
  if (!sameHash(digest, hash)) fail(Error, 'Block hash mismatch')
  return data
}

export async function installPackages({
  store,
  id,
  publicKey,
  catalog,
  signature,
  ids,
  features,
  scope = 'public',
  read,
  signal,
  maxBytes,
} = {}) {
  throwIfAborted(signal)
  requireStore(store)
  requireKey(publicKey)
  scope = requireScope(scope)
  const offline = catalog === undefined && signature === undefined
  let pinned
  if (offline) {
    pinned = await store.current(scope, id)
    if (!pinned) fail(Error, 'No installed catalog')
    const bytes = await store.read(scope, pinned.hashes[0])
    if (!bytes || await sha256Hex(bytes) !== pinned.hashes[0]) fail(Error, 'Missing catalog')
    signature = bytes.subarray(0, SIGNATURE_BYTES)
    catalog = bytes.subarray(SIGNATURE_BYTES)
  }
  const catalogBytes = exactBytes(catalog, 'catalog')
  const signatureBytes = exactBytes(signature, 'signature')
  if (catalogBytes.byteLength === 0 || catalogBytes.byteLength > MAX_CATALOG_JSON) {
    fail(RangeError, 'Catalog exceeds size limit')
  }
  if (signatureBytes.byteLength !== SIGNATURE_BYTES) fail(Error, 'Invalid signature')
  if (!Array.isArray(ids) || !ids.length || ids.length > MAX_IDS) fail(TypeError, 'Invalid ids')

  let verified = false
  try {
    verified = await crypto.subtle.verify(
      {name: 'Ed25519'},
      publicKey,
      signatureBytes,
      catalogBytes,
    )
  } catch {
    fail(Error, 'Invalid signature')
  }
  if (!verified) fail(Error, 'Invalid signature')
  throwIfAborted(signal)

  let parsed
  try {
    parsed = JSON.parse(new TextDecoder('utf-8', {fatal: true}).decode(catalogBytes))
  } catch {
    fail(Error, 'Invalid catalog')
  }

  const options = {}
  if (features !== undefined) options.features = features
  if (maxBytes !== undefined) options.maxBytes = maxBytes
  const validated = validateCatalog(parsed, options)
  const resolved = resolvePackages(validated, ids)
  if (scope === 'public') {
    for (const pack of resolved) {
      if (pack.access !== 'public') fail(Error, 'Private package rejected for public scope')
    }
  }

  if (id !== undefined && validated.id !== id) fail(Error, 'Wrong catalog')
  const {version} = validated
  const root = validated.id
  const current = pinned ?? await store.current(scope, root)
  if (current && isOlder(version, current.version)) fail(Error, 'Catalog downgrade rejected')
  const descriptor = new Uint8Array(SIGNATURE_BYTES + catalogBytes.length)
  descriptor.set(signatureBytes)
  descriptor.set(catalogBytes, SIGNATURE_BYTES)
  const fingerprint = await sha256Hex(descriptor)
  const files = new Map()
  const blocks = new Map()
  for (const pack of resolved) {
    for (const file of pack.files) {
      files.set(file.path, file)
      for (const {sha256: hash, bytes} of fileBlocks(file)) {
        if (blocks.has(hash) && blocks.get(hash) !== bytes) fail(Error, 'Conflicting block size')
        blocks.set(hash, bytes)
      }
    }
  }

  let hashes = [fingerprint, ...blocks.keys()]
  let subset = false
  if (current?.version === version) {
    if (current.hashes[0] !== fingerprint) fail(Error, 'Immutable installation changed')
    const active = new Set(current.hashes.slice(1))
    if (offline) {
      for (const hash of blocks.keys()) if (!active.has(hash)) fail(Error,'Incomplete installation')
      subset = blocks.size !== active.size
      hashes = current.hashes
    } else {
      for (const hash of active) if (!blocks.has(hash)) fail(Error,'Cannot shrink active installation')
      // A caller can list the same roots in a different order.
      if (active.size === blocks.size) hashes = current.hashes
    }
  }
  const matches = record => record && record.version === version &&
    record.hashes.length === hashes.length && record.hashes.every((hash,i) => hash === hashes[i])
  const stats = {packages: resolved.length, files: files.size, reused: 0, fetched: 0, bytes: 0}
  for (const [hash, bytes] of blocks) {
    throwIfAborted(signal)
    const cached = await store.read(scope, hash)
    throwIfAborted(signal)
    if (cached?.length === bytes && await sha256Hex(cached) === hash) {
      stats.reused++
    } else {
      if (offline || typeof read !== 'function') fail(Error, 'Missing block ' + hash)
      const fetched = asReadBytes(await waitForRead(read, hash, bytes, signal))
      await verifyBlock(fetched, hash, bytes)
      throwIfAborted(signal)
      await store.put(scope, hash, fetched)
      stats.fetched++
    }
    stats.bytes += bytes
  }
  throwIfAborted(signal)
  if (!offline) await store.put(scope, fingerprint, descriptor)
  throwIfAborted(signal)
  // Publish one pointer for the entire dependency closure, after all writes.
  await store.activate(scope, root, version, hashes, current ?? null)
  if (signal?.aborted && !matches(current)) await store.rollback(scope,root,version,hashes)
  throwIfAborted(signal)

  async function check(loadSignal) {
    throwIfAborted(signal)
    throwIfAborted(loadSignal)
    if (!matches(await store.current(scope,root))) fail(Error,'Inactive installation')
    throwIfAborted(signal)
    throwIfAborted(loadSignal)
  }

  return {
    stats,
    readOnly: subset,
    async load(key, loadSignal) {
      const {path, range} = parseKey(key)
      const entry = files.get(path)
      if (!entry) fail(Error, 'Unknown key ' + path)
      const begin = range?.offset ?? 0
      const end = range ? begin + range.size : entry.bytes
      if (end > entry.bytes || range?.size === 0) fail(Error, 'Invalid range')
      await check(loadSignal)
      const output = new Uint8Array(end - begin)
      let cursor = 0
      for (const {sha256,bytes} of fileBlocks(entry)) {
        if (cursor >= end) break
        const next = cursor + bytes
        if (next > begin) {
          const data = await store.read(scope, sha256)
          if (!data) fail(Error, 'Missing block')
          await verifyBlock(data,sha256,bytes)
          throwIfAborted(loadSignal)
          throwIfAborted(signal)
          const left = Math.max(cursor,begin)
          output.set(data.subarray(left - cursor, Math.min(next,end) - cursor), left - begin)
        }
        cursor = next
      }
      if (!range && entry.chunks) await verifyBlock(output,entry.sha256,entry.bytes)
      await check(loadSignal)
      return output
    },
    async confirm() {
      await check()
      if (subset) fail(Error,'Cannot confirm a partial installation')
      await store.confirm(scope, root, version, hashes)
    },
    async rollback() {
      if (subset) fail(Error,'Cannot rollback a partial installation')
      await store.rollback(scope, root, version, hashes)
    },
  }
}

// Hold a Web Lock between selecting a package and confirming the first frame.
// Closing a tab releases it even when the JS cleanup never runs. Recovery
// must not invalidate a different tab that is still preparing its first frame.
export async function beginPackageStartup(store, {namespace, scope='public', id, signal}) {
  throwIfAborted(signal)
  requireStore(store)
  scope = requireScope(scope)
  if (typeof namespace !== 'string' || !namespace || namespace.length > 256 ||
      typeof id !== 'string' || !id || id.length > 128 || !signal)
    throw TypeError('Invalid startup scope')
  const locks = globalThis.navigator?.locks
  if (!locks) throw Error('Web Locks required for crash recovery')
  const name = 'mauri-package:' + JSON.stringify([namespace,scope,id])
  let release
  const held = new Promise(resolve => { release = resolve })
  let acquired, denied
  const ready = new Promise((resolve,reject) => { acquired = resolve; denied = reject })
  const owner = locks.request(name, {ifAvailable:true}, async lock => {
    if (!lock) throw Error('Package startup busy')
    throwIfAborted(signal)
    const restored = await store.restorePending(scope,id)
    throwIfAborted(signal)
    signal.addEventListener('abort',release,{once:true})
    acquired(restored)
    await held
    signal.removeEventListener('abort',release)
  })
  owner.catch(denied)
  return {restored:await ready, release() { release(); return owner }}
}
