import {rangeBytes} from './range.mjs'
import {geometryCache} from './cache.mjs'
import {persistentGeometry} from './persistent.mjs'
import {unpackLevels} from './levels.mjs'
import {decodePages} from './decode.mjs'
export {projectedPixels, selectLevel} from './selection.mjs'

// Serial jobs keep peak worker memory bounded. One independent lane for visible
// page decodes so a background simplification cannot hold up a new selection.
function lane(url, fallback) {
  let worker,
    fail,
    serial = 0,
    tail = Promise.resolve(),
    closed = false,
    disabled = false
  function stop() {
    worker?.terminate()
    worker = null
    fail?.(Error('Geometry worker stopped'))
    fail = null
  }
  function submit(job, isLive) {
    const result = tail.then(async () => {
      if (closed || !isLive()) throw new DOMException('Released', 'AbortError')
      if (!worker && !disabled) {
        try {
          worker = new Worker(url, {type: 'module'})
        } catch {
          disabled = true
        }
      }
      if (!worker) return fallback(job)
      const id = ++serial
      return new Promise((resolve, reject) => {
        fail = reject
        worker.onmessage = ({data}) => {
          if (data.id !== id) return
          fail = null
          if (data.error) reject(Error(data.error))
          else resolve(data.bytes)
        }
        worker.onerror = () => {
          disabled = true
          worker?.terminate()
          worker = null
          fail = null
          resolve(fallback(job))
        }
        worker.postMessage({id, job})
      })
    })
    tail = result.catch(() => {})
    return result
  }
  return {
    submit,
    close() {
      closed = true
      stop()
    },
  }
}
const MiB = 1024 * 1024
export function geometryRuntime(
  viewer,
  {
    workerUrl = new URL('./geometry-worker.js', import.meta.url),
    memoryBytes = 20 * MiB,
    diskBytes = 80 * MiB,
    warn = (e) => console.warn('Geometry LOD', e),
    fetcher = fetch,
  } = {},
) {
  const mem = geometryCache({maxBytes: memoryBytes})
  let disk
  try {
    disk = persistentGeometry({maxBytes: diskBytes})
  } catch {
    disk = persistentGeometry({maxBytes: 0, indexedDB: null})
  }
  const loader = lane(workerUrl, (job) => decodePages(job.pages, job.sizes))
  const generator = lane(workerUrl, () => {
    throw Error('Worker unavailable, retaining loaded geometry')
  })
  const models = new Map()
  const stats = {downloads: 0, bytes: 0, hits: 0, generated: 0, swaps: 0}
  let closed = false
  const open = () => !closed
  async function cached(key, make) {
    return mem.get(key, async () => {
      const existing = await disk.read(key)
      if (existing) {
        stats.hits++
        return existing
      }
      const bytes = await make()
      if (!closed) void disk.write(key, bytes)
      return bytes
    })
  }
  // Geometry and textures can be refined separately. Each part has one immutable
  // URL and a manifest of byte lengths, so no extra header request is needed.
  async function read(url, descriptor, stage = 2) {
    const {hash, sizes, raw} = descriptor
    const total = sizes.reduce((a, b) => a + b, 0)
    if (
      !hash ||
      sizes.length < 2 ||
      sizes.length > 3 ||
      sizes.length !== raw.length ||
      !sizes.every((n) => Number.isSafeInteger(n) && n > 0) ||
      total > 128 * MiB ||
      ![0, 1, 2].includes(stage) ||
      closed
    )
      throw Error('Invalid geometry request')
    let offset = 0
    const pages = await Promise.all(
      sizes.slice(0, stage + 1).map((n, j) => {
        const start = offset
        offset += n
        return cached('page:' + hash + ':' + j, async () => {
          const b = await rangeBytes(url, start, start + n, {total, fetcher})
          stats.downloads++
          stats.bytes += b.length
          return b
        })
      }),
    )
    return loader.submit({pages, sizes: raw}, open)
  }
  function prepare(key, glb, {hash, budgets, policy = {}, preview = false}) {
    if (!hash || closed || !budgets.length || budgets.length > 6) throw Error('Invalid geometry policy')
    const state = {selected: 0, requested: 0, ready: false}
    const live = () => models.get(key) === state
    models.set(key, state)
    const cacheKey = 'indices:2:' + JSON.stringify([hash, preview, budgets, policy])
    state.promise = cached(cacheKey, async () => {
      const out = await generator.submit({glb, budgets, policy}, live)
      stats.generated++
      return out
    })
      .then((bytes) => {
        if (!live()) return false
        const levels = unpackLevels(bytes, budgets.length)
        levels.forEach((packed, i) => viewer.install_index_lod(key, i + 1, packed))
        state.ready = true
        select(key, state.requested)
        return true
      })
      .catch((e) => {
        if (live()) warn(e)
        return false
      })
    return state.promise
  }
  function select(key, level) {
    const state = models.get(key)
    if (!state) return
    state.requested = level
    if (!state.ready || level === state.selected) return
    viewer.select_index_lod(key, level)
    state.selected = level
    stats.swaps++
  }
  return {
    read,
    prepare,
    select,
    release: (key) => models.delete(key),
    async ready() {
      return Promise.all([...models.values()].map((s) => s.promise))
    },
    stats() {
      return {
        ...stats,
        memory: mem.bytes,
        levels: Object.fromEntries([...models].map(([k, s]) => [k, s.ready ? s.selected : null])),
      }
    },
    close() {
      closed = true
      models.clear()
      loader.close()
      generator.close()
      disk.close()
      mem.clear()
    },
  }
}
export {virtualScene} from './virtual.mjs'
