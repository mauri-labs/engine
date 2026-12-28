// Persistent content-versioned geometry bytes in IndexedDB. No imports.

const PAYLOAD = 'payload'
const META = 'meta'
const STATE = 'state'
const TICK = 'tick'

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
    tx.onabort = () => reject(tx.error)
  })
  // A failed request can reject before the transaction is awaited.
  done.catch(() => {})
  return done
}

function asUint8Array(value) {
  if (value == null) return null
  if (value instanceof Uint8Array) return new Uint8Array(value)
  if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0))
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength))
  }
  return null
}

function validKey(key) {
  return key !== undefined && key !== null
}

function openDatabase(factory, name) {
  return new Promise((resolve) => {
    let settled = false
    const finish = (db) => {
      if (settled) {
        try {
          db?.close()
        } catch {
          /* ignore late close */
        }
        return
      }
      settled = true
      resolve(db)
    }
    let request
    try {
      request = factory.open(name, 1)
    } catch {
      finish(null)
      return
    }
    request.onupgradeneeded = () => {
      const db = request.result
      if (!db.objectStoreNames.contains(PAYLOAD)) db.createObjectStore(PAYLOAD)
      if (!db.objectStoreNames.contains(META)) db.createObjectStore(META)
      if (!db.objectStoreNames.contains(STATE)) db.createObjectStore(STATE)
    }
    request.onsuccess = () => {
      const db = request.result
      db.onversionchange = () => {
        try {
          db.close()
        } catch {
          /* ignore */
        }
      }
      finish(db)
    }
    request.onerror = () => finish(null)
    request.onblocked = () => finish(null)
  })
}

function collectMeta(store) {
  return new Promise((resolve, reject) => {
    const rows = []
    const request = store.openCursor()
    request.onsuccess = () => {
      const cursor = request.result
      if (!cursor) {
        resolve(rows)
        return
      }
      const value = cursor.value || {}
      const size = Number.isFinite(value.size) && value.size >= 0 ? value.size : 0
      const used = Number.isFinite(value.used) ? value.used : 0
      rows.push({key: cursor.key, size, used})
      cursor.continue()
    }
    request.onerror = () => reject(request.error)
  })
}

function nextTick(rows, stored) {
  let tick = Number.isFinite(stored) ? stored : 0
  for (const row of rows) if (row.used > tick) tick = row.used
  return tick + 1
}

function noopCache() {
  return {
    async read() {
      return null
    },
    async write() {},
    close() {},
  }
}

export function persistentGeometry({
  maxBytes,
  dbName = 'mauri-geometry-v1',
  indexedDB = globalThis.indexedDB,
} = {}) {
  if (!Number.isFinite(maxBytes) || maxBytes < 0) throw new TypeError('Invalid maxBytes')
  if (typeof dbName !== 'string' || dbName.length === 0) {
    throw new TypeError('Invalid dbName')
  }
  if (indexedDB == null || typeof indexedDB.open !== 'function') return noopCache()

  let db = null
  let opening = null
  let closed = false
  let tail = Promise.resolve()

  function enqueue(job) {
    const next = tail.then(job, job)
    tail = next.then(
      () => {},
      () => {},
    )
    return next
  }

  function connect() {
    if (closed) return Promise.resolve(null)
    if (db) return Promise.resolve(db)
    if (!opening) {
      opening = openDatabase(indexedDB, dbName)
        .then((opened) => {
          if (closed) {
            try {
              opened?.close()
            } catch {
              /* ignore */
            }
            return null
          }
          db = opened
          if (db) {
            db.onversionchange = () => {
              try {
                db.close()
              } catch {
                /* ignore */
              }
              if (!closed) {
                db = null
                opening = null
              }
            }
          }
          return db
        })
        .catch(() => null)
    }
    return opening
  }

  async function readNow(key) {
    if (closed || !validKey(key)) return null
    const conn = await connect()
    if (!conn || closed) return null
    try {
      const tx = conn.transaction([PAYLOAD, META, STATE], 'readwrite')
      const payload = tx.objectStore(PAYLOAD)
      const meta = tx.objectStore(META)
      const state = tx.objectStore(STATE)
      const done = transactionDone(tx)
      const stored = asUint8Array(await requestValue(payload.get(key)))
      if (!stored) {
        await done
        return null
      }
      const rec = await requestValue(meta.get(key))
      const tick = nextTick(rec ? [{used: rec.used}] : [], await requestValue(state.get(TICK)))
      const size = rec && Number.isFinite(rec.size) && rec.size >= 0 ? rec.size : stored.byteLength
      meta.put({size, used: tick}, key)
      state.put(tick, TICK)
      await done
      return stored
    } catch {
      return null
    }
  }

  async function writeNow(key, copy) {
    if (closed || !validKey(key)) return
    if (copy.byteLength > maxBytes) return
    const conn = await connect()
    if (!conn || closed) return
    try {
      const tx = conn.transaction([PAYLOAD, META, STATE], 'readwrite')
      const payload = tx.objectStore(PAYLOAD)
      const meta = tx.objectStore(META)
      const state = tx.objectStore(STATE)
      const done = transactionDone(tx)
      const rows = await collectMeta(meta)
      const storedTick = await requestValue(state.get(TICK))
      let total = 0
      let previous = 0
      for (const row of rows) {
        total += row.size
        if (row.key === key) previous = row.size
      }
      total -= previous
      const need = copy.byteLength
      if (total + need > maxBytes) {
        const victims = rows
          .filter((row) => row.key !== key)
          .sort((a, b) => a.used - b.used || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0))
        for (const victim of victims) {
          if (total + need <= maxBytes) break
          payload.delete(victim.key)
          meta.delete(victim.key)
          total -= victim.size
        }
      }
      if (total + need > maxBytes) {
        await done
        return
      }
      const tick = nextTick(rows, storedTick)
      payload.put(copy, key)
      meta.put({size: need, used: tick}, key)
      state.put(tick, TICK)
      await done
    } catch {
      // Quota, abort, or a closed connection leaves the cache unchanged.
    }
  }

  return {
    read(key) {
      return enqueue(() => readNow(key))
    },
    write(key, bytes) {
      if (!(bytes instanceof Uint8Array)) return enqueue(async () => {})
      const copy = new Uint8Array(bytes)
      return enqueue(() => writeNow(key, copy))
    },
    close() {
      closed = true
      const conn = db
      db = null
      opening = null
      if (conn) {
        try {
          conn.close()
        } catch {
          /* ignore */
        }
      }
    },
  }
}
