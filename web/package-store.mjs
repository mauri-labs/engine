// Transactional content-addressed package store. Owner checks hashes externally.
// No imports: IndexedDB and the in-memory backend share one interface.

const HASH = /^[0-9a-f]{64}$/
const SCOPE_MAX = 256
const ID_MAX = 256
const VERSION_MAX = 128
const HASHES_MAX = 8192
const PACKAGES_MAX = 4096
const BLOCKS_MAX = 65536
const BLOCKS = 'blocks'
const PACKAGES = 'packages'
const SIZES = 'sizes'
const META = 'meta'
const DB_VERSION = 2

function fail(kind, message) {
  throw new kind(message)
}

function quotaError() {
  const error = new Error('Quota exceeded')
  error.name = 'QuotaExceededError'
  return error
}

function text(value, max, label) {
  if (typeof value !== 'string' || value.length === 0 || value.length > max) {
    fail(TypeError, 'Invalid ' + label)
  }
  return value
}

function normalizeHash(hash) {
  if (typeof hash !== 'string') fail(TypeError, 'Invalid hash')
  const value = hash.toLowerCase()
  if (!HASH.test(value)) fail(TypeError, 'Invalid hash')
  return value
}

function normalizeHashes(hashes) {
  if (!Array.isArray(hashes) || hashes.length > HASHES_MAX) fail(TypeError, 'Invalid hashes')
  return hashes.map(normalizeHash)
}

function normalizeVersion(version) {
  if (typeof version === 'number') {
    if (!Number.isFinite(version)) fail(TypeError, 'Invalid version')
    return version
  }
  return text(version, VERSION_MAX, 'version')
}

function normalizeExpected(expected) {
  if (expected === undefined) return undefined
  if (expected === null) return null
  if (typeof expected !== 'object' || Array.isArray(expected)) fail(TypeError, 'Invalid expected')
  return {
    version: normalizeVersion(expected.version),
    hashes: normalizeHashes(expected.hashes),
  }
}

function sameVersion(left, right) {
  return left === right
}

function asBytes(data) {
  if (data instanceof Uint8Array) return new Uint8Array(data)
  if (data instanceof ArrayBuffer) return new Uint8Array(data.slice(0))
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength))
  }
  fail(TypeError, 'Expected bytes')
}

function copyRecord(record) {
  if (!record) return undefined
  return {version: record.version, hashes: record.hashes.slice()}
}

function recordConfirmed(record) {
  if (!record) return false
  if (record.confirmed === true) return true
  if (record.confirmed === false) return false
  return record.previous == null
}

function clonePackage(record) {
  if (!record) return undefined
  return {
    version: record.version,
    hashes: record.hashes.slice(),
    previous: record.previous
      ? {
          version: record.previous.version,
          hashes: record.previous.hashes.slice(),
          confirmed: record.previous.confirmed !== false,
        }
      : null,
    confirmed: recordConfirmed(record),
  }
}

function pinSet(packages) {
  const pins = new Set()
  for (const record of packages) {
    for (const hash of record.hashes) pins.add(hash)
    if (record.previous) {
      for (const hash of record.previous.hashes) pins.add(hash)
    }
  }
  return pins
}

function sameHashes(left, right) {
  return left.length === right.length && left.every((hash, index) => hash === right[index])
}

function matchesExpected(current, expected) {
  if (expected === undefined) return true
  if (expected === null) return current == null
  if (!current) return false
  return sameVersion(current.version, expected.version) && sameHashes(current.hashes, expected.hashes)
}

function nextActivation(current, version, hashes) {
  if (current && sameVersion(current.version, version) && sameHashes(current.hashes, hashes)) {
    return null
  }
  return {
    version,
    hashes: hashes.slice(),
    previous: current
      ? (current.previous
          ? {
              version: current.previous.version,
              hashes: current.previous.hashes.slice(),
              confirmed: current.previous.confirmed !== false,
            }
          : {
              version: current.version,
              hashes: current.hashes.slice(),
              confirmed: recordConfirmed(current),
            })
      : null,
    confirmed: false,
  }
}

function restoredPackage(record) {
  return {
    version: record.previous.version,
    hashes: record.previous.hashes.slice(),
    previous: null,
    confirmed: record.previous.confirmed !== false,
  }
}

function createQueue() {
  let tail = Promise.resolve()
  return function enqueue(job) {
    const next = tail.then(job, job)
    tail = next.then(() => {}, () => {})
    return next
  }
}

function memoryBackend(quotaBytes) {
  const scopes = new Map()

  function bucket(scope, create) {
    let entry = scopes.get(scope)
    if (!entry && create) {
      entry = {blocks: new Map(), packages: new Map(), bytes: 0}
      scopes.set(scope, entry)
    }
    return entry
  }

  return {
    async read(scope, hash) {
      const data = bucket(scope, false)?.blocks.get(hash)
      return data ? new Uint8Array(data) : undefined
    },
    async put(scope, hash, data) {
      const entry = bucket(scope, true)
      const previous = entry.blocks.get(hash)
      const nextBytes = entry.bytes - (previous ? previous.byteLength : 0) + data.byteLength
      if (nextBytes > quotaBytes) throw quotaError()
      if (!previous && entry.blocks.size >= BLOCKS_MAX) fail(RangeError, 'Block metadata limit')
      entry.blocks.set(hash, data)
      entry.bytes = nextBytes
    },
    async getPackage(scope, id) {
      return clonePackage(bucket(scope, false)?.packages.get(id))
    },
    async activate(scope, id, version, hashes, expected) {
      const entry = bucket(scope, true)
      if (!hashes.every((hash) => entry.blocks.has(hash))) fail(Error, 'Missing block')
      const current = entry.packages.get(id)
      const next = nextActivation(current, version, hashes)
      if (!next) return
      if (!matchesExpected(copyRecord(current), expected)) fail(Error, 'Activation conflict')
      if (!current && entry.packages.size >= PACKAGES_MAX) fail(RangeError, 'Package metadata limit')
      entry.packages.set(id, next)
    },
    async confirm(scope, id, version, hashes) {
      const record = bucket(scope, false)?.packages.get(id)
      if (!record || !sameVersion(record.version, version) || !sameHashes(record.hashes, hashes)) {
        fail(Error, 'Stale confirm')
      }
      record.previous = null
      record.confirmed = true
    },
    async rollback(scope, id, version, hashes) {
      const entry = bucket(scope, false)
      const record = entry?.packages.get(id)
      if (!record || !sameVersion(record.version, version) || !sameHashes(record.hashes, hashes)) {
        fail(Error, 'Stale rollback')
      }
      if (record.previous) {
        entry.packages.set(id, restoredPackage(record))
        return
      }
      if (recordConfirmed(record)) fail(Error, 'Stale rollback')
      entry.packages.delete(id)
    },
    async trim(scope, maxBytes) {
      const entry = bucket(scope, false)
      if (!entry) return
      const pins = pinSet(entry.packages.values())
      let total = entry.bytes
      for (const [hash, data] of entry.blocks) {
        if (total <= maxBytes) break
        if (pins.has(hash)) continue
        entry.blocks.delete(hash)
        total -= data.byteLength
      }
      entry.bytes = total
    },
    async clearScope(scope) {
      scopes.delete(scope)
    },
    close() {},
  }
}

function requestValue(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result)
    request.onerror = () => reject(request.error)
  })
}

function transactionDone(tx) {
  const done = new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve()
    tx.onerror = () => reject(tx.error)
    tx.onabort = () => reject(tx.error || Error('Transaction aborted'))
  })
  done.catch(() => {})
  return done
}

function scopeRange(scope) {
  return IDBKeyRange.bound([scope], [scope, []], false, true)
}

function migrateLegacy(tx) {
  const blocks = tx.objectStore(BLOCKS)
  const packages = tx.objectStore(PACKAGES)
  const sizes = tx.objectStore(SIZES)
  const meta = tx.objectStore(META)
  const totals = new Map()

  function bucket(scope) {
    let entry = totals.get(scope)
    if (!entry) {
      entry = {blocks: 0, packages: 0, bytes: 0}
      totals.set(scope, entry)
    }
    return entry
  }

  blocks.openCursor().onsuccess = (event) => {
    const cursor = event.target.result
    if (!cursor) {
      packages.openCursor().onsuccess = (packageEvent) => {
        const packageCursor = packageEvent.target.result
        if (!packageCursor) {
          for (const [scope, entry] of totals) meta.put(entry, scope)
          return
        }
        const key = packageCursor.key
        if (Array.isArray(key) && typeof key[0] === 'string') {
          bucket(key[0]).packages += 1
          const record = clonePackage(packageCursor.value)
          if (record) packages.put(record, key)
        }
        packageCursor.continue()
      }
      return
    }
    const key = cursor.key
    if (Array.isArray(key) && typeof key[0] === 'string') {
      const data = asStoredBytes(cursor.value)
      const size = data ? data.byteLength : 0
      sizes.put(size, key)
      const entry = bucket(key[0])
      entry.blocks += 1
      entry.bytes += size
    }
    cursor.continue()
  }
}

function openDatabase(factory, name) {
  return new Promise((resolve, reject) => {
    let blocked = false
    let request
    try {
      request = factory.open(name, DB_VERSION)
    } catch (error) {
      reject(error)
      return
    }
    request.onupgradeneeded = (event) => {
      const db = request.result
      if (!db.objectStoreNames.contains(BLOCKS)) db.createObjectStore(BLOCKS)
      if (!db.objectStoreNames.contains(PACKAGES)) db.createObjectStore(PACKAGES)
      if (!db.objectStoreNames.contains(SIZES)) db.createObjectStore(SIZES)
      if (!db.objectStoreNames.contains(META)) db.createObjectStore(META)
      if (event.oldVersion > 0 && event.oldVersion < DB_VERSION) migrateLegacy(request.transaction)
    }
    request.onsuccess = () => {
      const db = request.result
      if (blocked) {
        db.close()
        return
      }
      db.onversionchange = () => db.close()
      resolve(db)
    }
    request.onerror = () => reject(request.error)
    request.onblocked = () => {
      blocked = true
      reject(Error('IndexedDB open blocked'))
    }
  })
}

function idbKey(scope, second) {
  return [scope, second]
}

function asStoredBytes(value) {
  if (value == null) return undefined
  if (value instanceof Uint8Array) return new Uint8Array(value)
  if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0))
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength))
  }
  return undefined
}

function idbBackend(db) {
  async function withTx(stores, mode, work) {
    const tx = db.transaction(stores, mode)
    const done = transactionDone(tx)
    try {
      const result = await work(tx)
      await done
      return result
    } catch (error) {
      try {
        tx.abort()
      } catch {
        /* already finished */
      }
      try {
        await done
      } catch {
        /* surface the original error */
      }
      throw error
    }
  }

  async function loadMeta(tx, scope) {
    const meta = await requestValue(tx.objectStore(META).get(scope))
    return {
      blocks: meta?.blocks || 0,
      packages: meta?.packages || 0,
      bytes: meta?.bytes || 0,
    }
  }

  function saveMeta(tx, scope, meta) {
    tx.objectStore(META).put(meta, scope)
  }

  async function eachScopeKey(store, scope, visit) {
    await new Promise((resolve, reject) => {
      const request = store.openKeyCursor(scopeRange(scope))
      request.onsuccess = () => {
        const cursor = request.result
        if (!cursor) {
          resolve()
          return
        }
        visit(cursor.key)
        cursor.continue()
      }
      request.onerror = () => reject(request.error)
    })
  }

  async function eachScopeValue(store, scope, visit) {
    await new Promise((resolve, reject) => {
      const request = store.openCursor(scopeRange(scope))
      request.onsuccess = () => {
        const cursor = request.result
        if (!cursor) {
          resolve()
          return
        }
        visit(cursor.key, cursor.value)
        cursor.continue()
      }
      request.onerror = () => reject(request.error)
    })
  }

  async function deleteScopeKeys(store, scope) {
    await new Promise((resolve, reject) => {
      const request = store.openKeyCursor(scopeRange(scope))
      request.onsuccess = () => {
        const cursor = request.result
        if (!cursor) {
          resolve()
          return
        }
        store.delete(cursor.key)
        cursor.continue()
      }
      request.onerror = () => reject(request.error)
    })
  }

  return {
    async read(scope, hash) {
      return withTx([BLOCKS], 'readonly', async (tx) => {
        return asStoredBytes(await requestValue(tx.objectStore(BLOCKS).get(idbKey(scope, hash))))
      })
    },
    async put(scope, hash, data) {
      const payload = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength)
      await withTx([BLOCKS, SIZES, META], 'readwrite', async (tx) => {
        const store = tx.objectStore(BLOCKS)
        const sizes = tx.objectStore(SIZES)
        const key = idbKey(scope, hash)
        const existing = await requestValue(store.getKey(key))
        const meta = await loadMeta(tx, scope)
        const previousSize = existing == null ? 0 : (await requestValue(sizes.get(key))) || 0
        if (existing == null) {
          if (meta.blocks >= BLOCKS_MAX) fail(RangeError, 'Block metadata limit')
          meta.blocks += 1
        }
        meta.bytes = meta.bytes - previousSize + data.byteLength
        store.put(payload, key)
        sizes.put(data.byteLength, key)
        saveMeta(tx, scope, meta)
      })
    },
    async getPackage(scope, id) {
      return withTx([PACKAGES], 'readonly', async (tx) => {
        return clonePackage(await requestValue(tx.objectStore(PACKAGES).get(idbKey(scope, id))))
      })
    },
    async activate(scope, id, version, hashes, expected) {
      await withTx([BLOCKS, PACKAGES, META], 'readwrite', async (tx) => {
        const blocks = tx.objectStore(BLOCKS)
        const packages = tx.objectStore(PACKAGES)
        for (const hash of hashes) {
          const key = await requestValue(blocks.getKey(idbKey(scope, hash)))
          if (key == null) fail(Error, 'Missing block')
        }
        const current = clonePackage(await requestValue(packages.get(idbKey(scope, id))))
        const next = nextActivation(current, version, hashes)
        if (!next) return
        if (!matchesExpected(copyRecord(current), expected)) fail(Error, 'Activation conflict')
        if (!current) {
          const meta = await loadMeta(tx, scope)
          if (meta.packages >= PACKAGES_MAX) fail(RangeError, 'Package metadata limit')
          meta.packages += 1
          saveMeta(tx, scope, meta)
        }
        packages.put(next, idbKey(scope, id))
      })
    },
    async confirm(scope, id, version, hashes) {
      await withTx([PACKAGES], 'readwrite', async (tx) => {
        const packages = tx.objectStore(PACKAGES)
        const record = clonePackage(await requestValue(packages.get(idbKey(scope, id))))
        if (!record || !sameVersion(record.version, version) || !sameHashes(record.hashes, hashes)) {
          fail(Error, 'Stale confirm')
        }
        if (record.previous || !record.confirmed) {
          record.previous = null
          record.confirmed = true
          packages.put(record, idbKey(scope, id))
        }
      })
    },
    async rollback(scope, id, version, hashes) {
      await withTx([PACKAGES, META], 'readwrite', async (tx) => {
        const packages = tx.objectStore(PACKAGES)
        const record = clonePackage(await requestValue(packages.get(idbKey(scope, id))))
        if (!record || !sameVersion(record.version, version) || !sameHashes(record.hashes, hashes)) {
          fail(Error, 'Stale rollback')
        }
        if (record.previous) {
          packages.put(restoredPackage(record), idbKey(scope, id))
          return
        }
        if (record.confirmed) fail(Error, 'Stale rollback')
        packages.delete(idbKey(scope, id))
        const meta = await loadMeta(tx, scope)
        meta.packages = Math.max(0, meta.packages - 1)
        saveMeta(tx, scope, meta)
      })
    },
    async trim(scope, maxBytes) {
      await withTx([BLOCKS, PACKAGES, SIZES, META], 'readwrite', async (tx) => {
        const blocks = tx.objectStore(BLOCKS)
        const packages = tx.objectStore(PACKAGES)
        const sizes = tx.objectStore(SIZES)
        const records = []
        await eachScopeValue(packages, scope, (_key, value) => {
          records.push(clonePackage(value))
        })
        const pins = pinSet(records)
        const meta = await loadMeta(tx, scope)
        let total = meta.bytes
        const rows = []
        await eachScopeKey(blocks, scope, (key) => {
          rows.push(key)
        })
        for (const key of rows) {
          if (total <= maxBytes) break
          if (pins.has(key[1])) continue
          const size = (await requestValue(sizes.get(key))) || 0
          blocks.delete(key)
          sizes.delete(key)
          total -= size
          meta.blocks = Math.max(0, meta.blocks - 1)
        }
        meta.bytes = total
        saveMeta(tx, scope, meta)
      })
    },
    async clearScope(scope) {
      await withTx([BLOCKS, PACKAGES, SIZES, META], 'readwrite', async (tx) => {
        await deleteScopeKeys(tx.objectStore(BLOCKS), scope)
        await deleteScopeKeys(tx.objectStore(PACKAGES), scope)
        await deleteScopeKeys(tx.objectStore(SIZES), scope)
        tx.objectStore(META).delete(scope)
      })
    },
    close() {
      db.close()
    },
  }
}

function createStore(backend) {
  const enqueue = createQueue()
  return {
    read(scope, hash) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        hash = normalizeHash(hash)
        const data = await backend.read(scope, hash)
        return data ? new Uint8Array(data) : undefined
      })
    },
    put(scope, hash, data) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        hash = normalizeHash(hash)
        await backend.put(scope, hash, asBytes(data))
      })
    },
    activate(scope, id, version, hashes, expected) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        id = text(id, ID_MAX, 'id')
        version = normalizeVersion(version)
        hashes = normalizeHashes(hashes)
        expected = normalizeExpected(expected)
        await backend.activate(scope, id, version, hashes, expected)
      })
    },
    current(scope, id) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        id = text(id, ID_MAX, 'id')
        return copyRecord(await backend.getPackage(scope, id))
      })
    },
    restorePending(scope, id) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        id = text(id, ID_MAX, 'id')
        const record = await backend.getPackage(scope, id)
        if (!record || recordConfirmed(record)) return false
        if (!record.previous || record.previous.confirmed === false) return false
        await backend.rollback(scope, id, record.version, record.hashes)
        return true
      })
    },
    confirm(scope, id, version, hashes) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        id = text(id, ID_MAX, 'id')
        version = normalizeVersion(version)
        hashes = normalizeHashes(hashes)
        await backend.confirm(scope, id, version, hashes)
      })
    },
    rollback(scope, id, version, hashes) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        id = text(id, ID_MAX, 'id')
        version = normalizeVersion(version)
        hashes = normalizeHashes(hashes)
        await backend.rollback(scope, id, version, hashes)
      })
    },
    clearScope(scope) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        await backend.clearScope(scope)
      })
    },
    trim(scope, maxBytes) {
      return enqueue(async () => {
        scope = text(scope, SCOPE_MAX, 'scope')
        if (!Number.isFinite(maxBytes) || maxBytes < 0) fail(RangeError, 'Invalid maxBytes')
        await backend.trim(scope, maxBytes)
      })
    },
    close() {
      backend.close()
    },
  }
}

export function memoryPackageStore(options = {}) {
  const quotaBytes = options.quotaBytes
  if (quotaBytes !== undefined && (!Number.isFinite(quotaBytes) || quotaBytes < 0)) {
    fail(RangeError, 'Invalid quotaBytes')
  }
  return createStore(memoryBackend(quotaBytes === undefined ? Infinity : quotaBytes))
}

export async function openPackageStore(name) {
  text(name, SCOPE_MAX, 'name')
  const factory = globalThis.indexedDB
  if (factory == null || typeof factory.open !== 'function') fail(Error, 'IndexedDB is unavailable')
  const db = await openDatabase(factory, name)
  return createStore(idbBackend(db))
}
