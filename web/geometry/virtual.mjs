// Camera-driven virtual geometry and texture residency. No polling.
import {pagePool} from './page-pool.mjs'
import {rankPages} from './rank-pages.mjs'

const RANGE = /^bytes (\d+)-(\d+)\/(\d+|\*)$/i
const PAGE = 256
const SLOT = 260
const SLOT_BYTES = SLOT * SLOT * 4
const MAX_SIDE = 8
const MAX_PAGES = 256
const NEAR = 24
const MOVE = 2
const LOOK = 0.997
const CONCURRENCY = 4

function fail(message) {
  throw new Error(message)
}

function safeInt(value) {
  return Number.isSafeInteger(value)
}

function abortError() {
  return new DOMException('Aborted', 'AbortError')
}

function isAbort(error) {
  return error != null && error.name === 'AbortError'
}

function abortIf(signal) {
  if (signal?.aborted) throw abortError()
}

function binaryURL(manifestURL) {
  const href = String(manifestURL)
  const replaced = href.replace(/\.json(?=$|[?#])/i, '.bin')
  if (replaced === href) fail('Expected manifest URL ending in .json')
  return replaced
}

async function readBounded(response, limit, overflowMessage) {
  const stream = response.body
  if (!stream) return new Uint8Array(0)
  const reader = stream.getReader()
  const chunks = []
  let size = 0
  for (;;) {
    const {done, value} = await reader.read()
    if (done) break
    const chunk = value instanceof Uint8Array ? value : new Uint8Array(value)
    const next = size + chunk.byteLength
    if (next > limit) {
      try {
        await reader.cancel()
      } catch {}
      fail(overflowMessage)
    }
    chunks.push(chunk)
    size = next
  }
  const bytes = new Uint8Array(size)
  let offset = 0
  for (const chunk of chunks) {
    bytes.set(chunk, offset)
    offset += chunk.byteLength
  }
  return bytes
}

async function gunzipBounded(bytes, rawSize, signal) {
  abortIf(signal)
  if (!safeInt(rawSize) || rawSize <= 0 || rawSize > 64 * 1024 * 1024) fail('Invalid page size')
  const reader = new Blob([bytes]).stream().pipeThrough(new DecompressionStream('gzip')).getReader()
  const out = new Uint8Array(rawSize)
  let at = 0
  try {
    for (;;) {
      abortIf(signal)
      const {value, done} = await reader.read()
      if (done) break
      if (value.length > rawSize - at) {
        await reader.cancel()
        fail('Oversized page')
      }
      out.set(value, at)
      at += value.length
    }
  } catch (error) {
    try {
      await reader.cancel()
    } catch {}
    throw error
  }
  if (at !== rawSize) fail('Truncated page')
  return out
}

function requireRange(entry, total, label) {
  if (!entry || !safeInt(entry.offset) || !safeInt(entry.length) || entry.offset < 0 || entry.length <= 0)
    fail('Invalid ' + label + ' range')
  if (entry.offset + entry.length > total) fail(label + ' range exceeds file')
}

function validateManifest(manifest) {
  if (!manifest || manifest.version !== 1) fail('Unsupported virtual scene manifest')
  if (!safeInt(manifest.bytes) || manifest.bytes <= 0) fail('Invalid virtual scene size')
  requireRange(manifest.root, manifest.bytes, 'root')
  if (!Array.isArray(manifest.geometry)) fail('Invalid geometry pages')
  if (manifest.geometry.length > MAX_PAGES) fail('Too many geometry pages')
  const seen = new Set()
  for (const page of manifest.geometry) {
    if (!page || !safeInt(page.id) || page.id !== seen.size || seen.has(page.id))
      fail('Invalid geometry page id')
    seen.add(page.id)
    if (!Array.isArray(page.center) || page.center.length !== 3 || !page.center.every(Number.isFinite))
      fail('Invalid geometry page center')
    if (!(Number.isFinite(page.radius) && page.radius > 0)) fail('Invalid geometry page radius')
    if (!safeInt(page.first) || page.first < 0 || !safeInt(page.count) || page.count <= 0)
      fail('Invalid geometry page span')
    requireRange(page, manifest.bytes, 'geometry')
    if (!safeInt(page.rawSize) || page.rawSize <= 0) fail('Invalid geometry rawSize')
    if (!safeInt(page.triangles) || page.triangles < 0) fail('Invalid geometry triangles')
    if (!safeInt(page.coarseTriangles) || page.coarseTriangles < 0) fail('Invalid geometry coarseTriangles')
    if (!safeInt(page.gpuBytes) || page.gpuBytes < 0) fail('Invalid geometry gpuBytes')
  }
  const texture = manifest.texture
  if (
    !texture ||
    !safeInt(texture.width) ||
    texture.width <= 0 ||
    !safeInt(texture.height) ||
    texture.height <= 0
  )
    fail('Invalid texture size')
  if (!Array.isArray(texture.materials)) fail('Invalid texture materials')
  if (!Array.isArray(texture.pages)) fail('Invalid texture pages')
  const cols = Math.ceil(texture.width / PAGE)
  const rows = Math.ceil(texture.height / PAGE)
  if (cols * rows > MAX_PAGES || texture.pages.length > MAX_PAGES) fail('Too many texture pages')
  const texSeen = new Set()
  for (const page of texture.pages) {
    if (
      !page ||
      !safeInt(page.id) ||
      page.id !== texSeen.size ||
      page.id >= cols * rows ||
      texSeen.has(page.id)
    )
      fail('Invalid texture page id')
    texSeen.add(page.id)
    requireRange(page, manifest.bytes, 'texture')
    if (page.rawSize !== SLOT_BYTES) fail('Invalid texture rawSize')
  }
  return {cols, rows}
}

function textureTiles(texture, bounds, cols) {
  const [minX, minZ, maxX, maxZ] = bounds
  const spanX = maxX - minX
  const spanZ = maxZ - minZ
  return texture.pages.map((page) => {
    const tx = page.id % cols
    const ty = Math.floor(page.id / cols)
    const x0 = minX + ((tx * PAGE) / texture.width) * spanX
    const x1 = minX + (Math.min(texture.width, (tx + 1) * PAGE) / texture.width) * spanX
    const z0 = minZ + ((ty * PAGE) / texture.height) * spanZ
    const z1 = minZ + (Math.min(texture.height, (ty + 1) * PAGE) / texture.height) * spanZ
    const dx = x1 - x0
    const dz = z1 - z0
    return {
      id: page.id,
      center: [(x0 + x1) * 0.5, 0, (z0 + z1) * 0.5],
      radius: Math.max(0.5 * Math.hypot(dx, dz), 1e-3),
    }
  })
}

function snapshotCamera(camera, height, aspect) {
  return {
    eye: [camera.eye[0], camera.eye[1], camera.eye[2]],
    target: [camera.target[0], camera.target[1], camera.target[2]],
    up: camera.up ? [camera.up[0], camera.up[1], camera.up[2]] : null,
    fov: camera.fov,
    far: camera.far,
    ortho_height: camera.ortho_height,
    height,
    aspect,
  }
}

function appreciable(prev, camera, height, aspect) {
  if (!prev) return true
  if (prev.height !== height) return true
  if (!(Math.abs(prev.aspect - aspect) < 1e-4)) return true
  if (prev.fov !== camera.fov || prev.far !== camera.far || prev.ortho_height !== camera.ortho_height)
    return true
  const de = Math.hypot(camera.eye[0] - prev.eye[0], camera.eye[1] - prev.eye[1], camera.eye[2] - prev.eye[2])
  const dt = Math.hypot(
    camera.target[0] - prev.target[0],
    camera.target[1] - prev.target[1],
    camera.target[2] - prev.target[2],
  )
  if (de > MOVE || dt > MOVE) return true
  const ax = prev.target[0] - prev.eye[0]
  const ay = prev.target[1] - prev.eye[1]
  const az = prev.target[2] - prev.eye[2]
  const bx = camera.target[0] - camera.eye[0]
  const by = camera.target[1] - camera.eye[1]
  const bz = camera.target[2] - camera.eye[2]
  const al = Math.hypot(ax, ay, az)
  const bl = Math.hypot(bx, by, bz)
  if (al < 1e-8 || bl < 1e-8) return true
  return (ax * bx + ay * by + az * bz) / (al * bl) < LOOK
}

function withNear(ranked, pages, eye, keep) {
  const seen = new Set(ranked)
  const extra = []
  for (const page of pages) {
    if (seen.has(page.id)) continue
    const dx = page.center[0] - eye[0]
    const dy = page.center[1] - eye[1]
    const dz = page.center[2] - eye[2]
    const dist = Math.hypot(dx, dy, dz) - page.radius
    const limit = keep.has(page.id) ? NEAR * 1.25 : NEAR
    if (dist <= limit) extra.push({id: page.id, dist})
  }
  extra.sort((a, b) => a.dist - b.dist || a.id - b.id)
  return ranked.concat(extra.map((item) => item.id))
}

function fitBudget(ids, byId, budget, reserved) {
  let used = reserved
  const out = []
  for (const id of ids) {
    const page = byId.get(id)
    if (!page) continue
    if (used + page.gpuBytes > budget) continue
    used += page.gpuBytes
    out.push(id)
  }
  return out
}

function createFetcher(url, total, stats) {
  let whole = null
  let fallback = null

  const takeWhole = async (response) => {
    if (whole) {
      try {
        await response.body?.cancel()
      } catch {}
      return whole
    }
    if (!fallback) {
      fallback = (async () => {
        const length = response.headers.get('Content-Length')
        if (length != null && Number(length) !== total) fail('Content-Length mismatch')
        const body = await readBounded(response, total, 'Whole body size mismatch')
        if (body.byteLength !== total) fail('Whole body size mismatch')
        stats.bytes += body.byteLength
        whole = body
        return body
      })()
    } else {
      try {
        await response.body?.cancel()
      } catch {}
    }
    return fallback
  }

  return async function readRange(start, end, signal) {
    abortIf(signal)
    if (whole) return whole.slice(start, end)
    if (fallback) {
      const body = await fallback
      abortIf(signal)
      return body.slice(start, end)
    }
    stats.requests++
    const response = await fetch(url, {headers: {Range: `bytes=${start}-${end - 1}`}, signal})
    abortIf(signal)
    if (response.status === 206) {
      const header = response.headers.get('Content-Range')
      const match = header && RANGE.exec(header)
      if (!match) fail('Invalid Content-Range')
      const rangeStart = Number(match[1])
      const rangeEnd = Number(match[2])
      if (rangeStart !== start || rangeEnd !== end - 1) fail('Content-Range mismatch')
      if (match[3] !== '*') {
        const rangeTotal = Number(match[3])
        if (!safeInt(rangeTotal) || rangeTotal !== total) fail('Content-Range total mismatch')
      } else {
        fail('Content-Range total mismatch')
      }
      const bytes = await readBounded(response, end - start, 'Range body size mismatch')
      if (bytes.byteLength !== end - start) fail('Range body size mismatch')
      stats.bytes += bytes.byteLength
      return bytes
    }
    if (response.status === 200) {
      const body = await takeWhole(response)
      abortIf(signal)
      if (body.byteLength < end) fail('Whole body too short')
      return body.slice(start, end)
    }
    fail(`Unexpected status ${response.status}`)
  }
}

export async function virtualScene(
  viewer,
  key,
  manifestURL,
  {
    side = 6,
    budget = 48 * 1024 * 1024,
    bounds = [-168, -96, 168, 96],
    onChange = () => {},
    onError = console.warn,
  } = {},
) {
  if (!viewer) fail('Expected viewer')
  if (typeof key !== 'string' || key.length === 0) fail('Expected scene key')
  if (!Number.isInteger(side) || side < 1 || side > MAX_SIDE) fail('Invalid atlas side')
  if (!(Number.isFinite(budget) && budget >= side * side * SLOT_BYTES)) fail('Invalid GPU budget')
  if (
    !Array.isArray(bounds) ||
    bounds.length !== 4 ||
    !bounds.every(Number.isFinite) ||
    !(bounds[2] > bounds[0]) ||
    !(bounds[3] > bounds[1])
  )
    fail('Invalid world bounds')
  if (typeof onChange !== 'function') fail('Expected onChange')
  if (typeof onError !== 'function') fail('Expected onError')

  const stats = {
    requests: 0,
    bytes: 0,
    geometry: 0,
    geometryBytes: 0,
    atlas: 0,
    atlasBytes: 0,
    atlasCapacityBytes: side * side * SLOT_BYTES,
    evictions: 0,
    triangles: 0,
    errors: 0,
  }

  const report = (error) => {
    if (isAbort(error)) return
    stats.errors++
    try {
      onError(error)
    } catch {}
  }

  const notify = () => {
    try {
      onChange()
    } catch {}
  }

  stats.requests++
  const manifestResponse = await fetch(manifestURL)
  if (!manifestResponse.ok) fail(`Unexpected status ${manifestResponse.status}`)
  const manifestBytes = await readBounded(manifestResponse, 1024 * 1024, 'Manifest too large')
  stats.bytes += manifestBytes.byteLength
  const manifest = JSON.parse(new TextDecoder().decode(manifestBytes))
  const {cols} = validateManifest(manifest)

  const bin = binaryURL(manifestURL)
  const readRange = createFetcher(bin, manifest.bytes, stats)
  const packed = await readRange(manifest.root.offset, manifest.root.offset + manifest.root.length)
  const root = await gunzipBounded(packed, manifest.root.rawSize)
  viewer.install_virtual_scene(
    key,
    root,
    manifest.texture.width,
    manifest.texture.height,
    side,
    Uint32Array.from(manifest.texture.materials),
  )
  notify()

  const geometryById = new Map(manifest.geometry.map((page) => [page.id, page]))
  const textureById = new Map(manifest.texture.pages.map((page) => [page.id, page]))
  const geometryPages = manifest.geometry.map((page) => ({
    id: page.id,
    center: page.center,
    radius: page.radius,
  }))
  const atlasPages = textureTiles(manifest.texture, bounds, cols)
  const atlasGpu = side * side * SLOT_BYTES
  const reserved = atlasGpu
  const geometryResident = new Map()
  const atlasResident = new Map()

  const refreshStats = () => {
    stats.geometry = geometryResident.size
    stats.atlas = atlasResident.size
    let geometryBytes = 0
    let triangles = 0
    for (const id of geometryResident.keys()) {
      const page = geometryById.get(id)
      geometryBytes += page.gpuBytes
      triangles += page.triangles - page.coarseTriangles
    }
    stats.geometryBytes = geometryBytes
    stats.atlasBytes = atlasResident.size * SLOT_BYTES
    stats.triangles = triangles
  }

  const geometryPool = pagePool({
    capacity: manifest.geometry.length,
    concurrency: CONCURRENCY,
    load: async (id, signal) => {
      const page = geometryById.get(id)
      const packed = await readRange(page.offset, page.offset + page.length, signal)
      return gunzipBounded(packed, page.rawSize, signal)
    },
    install: (id, data) => {
      const page = geometryById.get(id)
      viewer.install_geometry_page(key, page.first, page.count, data)
      geometryResident.set(id, page.gpuBytes)
      refreshStats()
      notify()
    },
    remove: (id) => {
      const page = geometryById.get(id)
      if (geometryResident.has(id)) {
        geometryResident.delete(id)
        stats.evictions++
        refreshStats()
      }
      viewer.remove_geometry_page(key, page.first)
    },
    onError: (_id, error) => report(error),
  })

  const atlasPool = pagePool({
    capacity: side * side,
    concurrency: CONCURRENCY,
    load: async (id, signal) => {
      const page = textureById.get(id)
      const packed = await readRange(page.offset, page.offset + page.length, signal)
      return gunzipBounded(packed, page.rawSize, signal)
    },
    install: (id, rgba, slot) => {
      viewer.write_texture_page(key, id, slot, rgba)
      atlasResident.set(id, slot)
      refreshStats()
      notify()
    },
    remove: (id, slot) => {
      if (atlasResident.has(id)) {
        atlasResident.delete(id)
        stats.evictions++
        refreshStats()
      }
      viewer.remove_texture_page(key, id, slot)
    },
    onError: (_id, error) => report(error),
  })

  let last = null
  let disposed = false

  return {
    update(camera, height, aspect = 1.78) {
      if (disposed || !camera || !camera.eye || !camera.target || !(height > 0)) return
      const safeAspect = Number.isFinite(aspect) && aspect > 0 ? aspect : 1.78
      if (!appreciable(last, camera, height, safeAspect)) return
      last = snapshotCamera(camera, height, safeAspect)
      const geometryKeep = geometryPool.resident()
      const atlasKeep = atlasPool.resident()
      const focal = camera.ortho_height ? camera.target : camera.eye
      const geometryRanked = withNear(
        rankPages(geometryPages, camera, height, {aspect: safeAspect, keep: geometryKeep}),
        geometryPages,
        focal,
        geometryKeep,
      )
      const atlasRanked = withNear(
        rankPages(atlasPages, camera, height, {aspect: safeAspect, keep: atlasKeep, minPixels: 24}),
        atlasPages,
        focal,
        atlasKeep,
      )
      // Prefer nearby detail (including mirror and shadow casters) over
      // distant large clusters. Keep a margin before returning to a proxy.
      const distance = (p) =>
        Math.hypot(p.center[0] - focal[0], p.center[1] - focal[1], p.center[2] - focal[2])
      const nearest = (ids, pages, keep, range) =>
        ids
          .map((id) => {
            const p = pages[id]
            const d = distance(p) - p.radius
            return {id, d, score: d - (keep.has(id) ? 10 : 0)}
          })
          .filter((p) => p.score < range)
          .sort((a, b) => a.score - b.score)
          .map((p) => p.id)
      const geometryWanted = nearest(geometryRanked, geometryPages, geometryKeep, 42)
      geometryPool.update(fitBudget(geometryWanted, geometryById, budget, reserved))
      const tiles = nearest(
        atlasRanked,
        atlasPages,
        atlasKeep,
        camera.ortho_height ? camera.ortho_height : 55,
      )
      // Unused slots retain the last visible tiles until new work needs them.
      atlasPool.update([...tiles, ...atlasKeep])
    },
    idle() {
      return Promise.all([geometryPool.idle(), atlasPool.idle()]).then(() => {})
    },
    dispose() {
      if (disposed) return
      disposed = true
      geometryPool.dispose()
      atlasPool.dispose()
      geometryResident.clear()
      atlasResident.clear()
      refreshStats()
    },
    stats() {
      return {...stats}
    },
  }
}
