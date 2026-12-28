const STRIDE = 14
// position(3, unused as attr), normal(3), uv0(2), color(4), uv1(2)
const ATTR_WEIGHTS = [0, 0, 0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.25, 0.25, 0.25, 0.25, 0.25, 0.25]
const RIGID_TARGET_ERROR = 0.04
const MIN_COMPONENT_TRIS = 4
const SILHOUETTE_DIR_COUNT = 26
const SILHOUETTE_DIRS = new Float64Array(SILHOUETTE_DIR_COUNT * 3)
{
  let w = 0
  for (let dx = -1; dx <= 1; dx++) {
    for (let dy = -1; dy <= 1; dy++) {
      for (let dz = -1; dz <= 1; dz++) {
        if (dx === 0 && dy === 0 && dz === 0) continue
        const len = Math.hypot(dx, dy, dz)
        SILHOUETTE_DIRS[w++] = dx / len
        SILHOUETTE_DIRS[w++] = dy / len
        SILHOUETTE_DIRS[w++] = dz / len
      }
    }
  }
}

function spread10(v) {
  v &= 0x3ff
  v = (v | (v << 16)) & 0x030000ff
  v = (v | (v << 8)) & 0x0300f00f
  v = (v | (v << 4)) & 0x030c30c3
  v = (v | (v << 2)) & 0x09249249
  return v
}

function simplifyMesh(opt, vertices, src, targetIndices, targetError, vertexLock = null) {
  if (!opt || opt.supported === false || typeof opt.simplifyWithAttributes !== 'function') {
    return src.slice()
  }
  const [out] = opt.simplifyWithAttributes(
    src,
    vertices,
    STRIDE,
    vertices,
    STRIDE,
    ATTR_WEIGHTS,
    vertexLock,
    targetIndices,
    targetError,
    ['LockBorder'],
  )
  if (!(out instanceof Uint32Array) || out.length < 3 || out.length % 3 !== 0 || out.length > src.length) {
    return src.slice()
  }
  return out
}

// Weld by position for connectivity only. Attribute seams still have distinct
// vertex IDs in the simplifier, but all copies of an extreme point stay locked.
function findComponents(vertices, src, vCount) {
  const posId = new Map()
  const vRep = new Int32Array(vCount).fill(-1)
  let uniquePos = 0
  let referencedCount = 0
  for (let i = 0; i < src.length; i++) {
    const v = src[i]
    if (vRep[v] !== -1) continue
    referencedCount++
    const o = v * STRIDE
    const key = `${vertices[o]},${vertices[o + 1]},${vertices[o + 2]}`
    let id = posId.get(key)
    if (id === undefined) {
      id = uniquePos++
      posId.set(key, id)
    }
    vRep[v] = id
  }

  const parent = new Int32Array(uniquePos)
  const size = new Int32Array(uniquePos)
  for (let i = 0; i < uniquePos; i++) {
    parent[i] = i
    size[i] = 1
  }
  const find = (x) => {
    while (parent[x] !== x) x = parent[x] = parent[parent[x]]
    return x
  }
  const unite = (a, b) => {
    let ra = find(a)
    let rb = find(b)
    if (ra === rb) return
    if (size[ra] < size[rb]) {
      const tmp = ra
      ra = rb
      rb = tmp
    }
    parent[rb] = ra
    size[ra] += size[rb]
  }
  for (let i = 0; i < src.length; i += 3) {
    const a = vRep[src[i]]
    unite(a, vRep[src[i + 1]])
    unite(a, vRep[src[i + 2]])
  }

  const triCount = src.length / 3
  const compMap = new Map()
  const comps = []
  for (let t = 0; t < triCount; t++) {
    const root = find(vRep[src[t * 3]])
    let comp = compMap.get(root)
    if (!comp) {
      comp = {id: comps.length, tris: [], minTris: 0}
      compMap.set(root, comp)
      comps.push(comp)
    }
    comp.tris.push(t)
  }
  return {vRep, comps, referencedCount}
}

function buildSilhouetteLock(vertices, count, vRep, localToGlobal) {
  let minX = Infinity,
    minY = Infinity,
    minZ = Infinity
  let maxX = -Infinity,
    maxY = -Infinity,
    maxZ = -Infinity
  for (let lv = 0; lv < count; lv++) {
    const o = lv * STRIDE
    const x = vertices[o]
    const y = vertices[o + 1]
    const z = vertices[o + 2]
    if (!Number.isFinite(x) || !Number.isFinite(y) || !Number.isFinite(z)) {
      return {lock: null, skip: true}
    }
    if (x < minX) minX = x
    if (x > maxX) maxX = x
    if (y < minY) minY = y
    if (y > maxY) maxY = y
    if (z < minZ) minZ = z
    if (z > maxZ) maxZ = z
  }

  const diag = Math.hypot(maxX - minX, maxY - minY, maxZ - minZ)
  if (!(diag > 0) || !Number.isFinite(diag)) {
    return {lock: null, skip: true}
  }
  const cx = (minX + maxX) * 0.5
  const cy = (minY + maxY) * 0.5
  const cz = (minZ + maxZ) * 0.5
  const eps = diag * 1e-6
  const eps2 = diag * diag * 1e-9

  const bestDot = new Float64Array(SILHOUETTE_DIR_COUNT).fill(-Infinity)
  const bestDist2 = new Float64Array(SILHOUETTE_DIR_COUNT).fill(-1)
  const bestVertex = new Int32Array(SILHOUETTE_DIR_COUNT).fill(-1)
  const bestX = new Float64Array(SILHOUETTE_DIR_COUNT)
  const bestY = new Float64Array(SILHOUETTE_DIR_COUNT)
  const bestZ = new Float64Array(SILHOUETTE_DIR_COUNT)

  for (let lv = 0; lv < count; lv++) {
    const o = lv * STRIDE
    const x = vertices[o]
    const y = vertices[o + 1]
    const z = vertices[o + 2]
    const rx = x - cx
    const ry = y - cy
    const rz = z - cz
    const dist2 = rx * rx + ry * ry + rz * rz
    for (let d = 0; d < SILHOUETTE_DIR_COUNT; d++) {
      const doff = d * 3
      const dot = rx * SILHOUETTE_DIRS[doff] + ry * SILHOUETTE_DIRS[doff + 1] + rz * SILHOUETTE_DIRS[doff + 2]
      const bd = bestDot[d]
      const bdist = bestDist2[d]
      if (
        bestVertex[d] === -1 ||
        dot > bd + eps ||
        (Math.abs(dot - bd) <= eps &&
          (dist2 > bdist + eps2 ||
            (Math.abs(dist2 - bdist) <= eps2 &&
              (x < bestX[d] || (x === bestX[d] && (y < bestY[d] || (y === bestY[d] && z < bestZ[d])))))))
      ) {
        bestDot[d] = dot
        bestDist2[d] = dist2
        bestVertex[d] = lv
        bestX[d] = x
        bestY[d] = y
        bestZ[d] = z
      }
    }
  }

  const lockedPos = new Set()
  for (let d = 0; d < SILHOUETTE_DIR_COUNT; d++) {
    const lv = bestVertex[d]
    if (lv !== -1) {
      lockedPos.add(vRep[localToGlobal ? localToGlobal[lv] : lv])
    }
  }

  const lock = new Uint8Array(count)
  let lockedCount = 0
  for (let lv = 0; lv < count; lv++) {
    if (lockedPos.has(vRep[localToGlobal ? localToGlobal[lv] : lv])) {
      lock[lv] = 1
      lockedCount++
    }
  }
  return {lock, skip: lockedCount >= count}
}

function copyComponentIndices(src, tris) {
  const out = new Uint32Array(tris.length * 3)
  for (let i = 0; i < tris.length; i++) {
    const s = tris[i] * 3
    const d = i * 3
    out[d] = src[s]
    out[d + 1] = src[s + 1]
    out[d + 2] = src[s + 2]
  }
  return out
}

function simplifyRigidComponents(opt, vertices, src, vCount, targetTris) {
  if (!opt || opt.supported === false || typeof opt.simplifyWithAttributes !== 'function') {
    return src.slice()
  }

  const {vRep, comps, referencedCount} = findComponents(vertices, src, vCount)
  if (comps.length === 1 && referencedCount === vCount) {
    const triCount = src.length / 3
    if (triCount <= MIN_COMPONENT_TRIS) return src.slice()
    const {lock, skip} = buildSilhouetteLock(vertices, vCount, vRep, null)
    if (skip) return src.slice()
    const singleTargetTris = Math.max(MIN_COMPONENT_TRIS, targetTris)
    return simplifyMesh(opt, vertices, src, singleTargetTris * 3, RIGID_TARGET_ERROR, lock)
  }

  // Reserve small components before distributing the remaining budget.
  // Compact each part so the error is relative to its size, not cell size.
  let reservedFloor = 0
  let remainingReducible = 0
  for (const comp of comps) {
    const compTris = comp.tris.length
    comp.minTris = Math.min(compTris, MIN_COMPONENT_TRIS)
    reservedFloor += comp.minTris
    remainingReducible += compTris - comp.minTris
  }
  let remainingExtra = Math.max(0, targetTris - reservedFloor)

  const order = comps.slice().sort((a, b) => a.tris.length - b.tris.length || a.id - b.id)
  const results = new Array(comps.length)
  const globalToLocal = new Int32Array(vCount).fill(-1)

  for (const comp of order) {
    const tris = comp.tris
    const compTris = tris.length
    const reducible = compTris - comp.minTris
    const share = remainingReducible > 0 ? Math.round(reducible * (remainingExtra / remainingReducible)) : 0
    const compTargetTris = Math.min(compTris, comp.minTris + share)

    let kept
    if (compTris <= MIN_COMPONENT_TRIS || compTargetTris >= compTris) {
      kept = copyComponentIndices(src, tris)
    } else {
      const compIndices = new Uint32Array(compTris * 3)
      const localToGlobal = []
      for (let i = 0; i < compTris; i++) {
        const s = tris[i] * 3
        const d = i * 3
        for (let k = 0; k < 3; k++) {
          const gv = src[s + k]
          let lv = globalToLocal[gv]
          if (lv === -1) {
            lv = localToGlobal.length
            globalToLocal[gv] = lv
            localToGlobal.push(gv)
          }
          compIndices[d + k] = lv
        }
      }
      const compVCount = localToGlobal.length
      const compVerts = new Float32Array(compVCount * STRIDE)
      for (let lv = 0; lv < compVCount; lv++) {
        const gv = localToGlobal[lv]
        globalToLocal[gv] = -1
        const so = gv * STRIDE
        const doff = lv * STRIDE
        for (let k = 0; k < STRIDE; k++) compVerts[doff + k] = vertices[so + k]
      }

      const {lock, skip} = buildSilhouetteLock(compVerts, compVCount, vRep, localToGlobal)
      if (skip) {
        kept = copyComponentIndices(src, tris)
      } else {
        const outLocal = simplifyMesh(
          opt,
          compVerts,
          compIndices,
          compTargetTris * 3,
          RIGID_TARGET_ERROR,
          lock,
        )
        kept = new Uint32Array(outLocal.length)
        for (let i = 0; i < outLocal.length; i++) kept[i] = localToGlobal[outLocal[i]]
      }
    }

    results[comp.id] = kept
    const actualTris = kept.length / 3
    remainingExtra = Math.max(0, remainingExtra - Math.max(0, actualTris - comp.minTris))
    remainingReducible -= reducible
  }

  let totalLen = 0
  for (let i = 0; i < results.length; i++) totalLen += results[i].length
  const out = new Uint32Array(totalLen)
  let w = 0
  for (let i = 0; i < results.length; i++) {
    out.set(results[i], w)
    w += results[i].length
  }
  return out
}

function thinFoliageComponents(vertices, src, vCount, r, targetTris) {
  const triCount = src.length / 3
  const {comps} = findComponents(vertices, src, vCount)
  if (comps.length < 2) return null
  for (const comp of comps) {
    comp.cx = comp.cy = comp.cz = 0
    for (const t of comp.tris) {
      const a = src[t * 3] * STRIDE,
        b = src[t * 3 + 1] * STRIDE,
        c = src[t * 3 + 2] * STRIDE
      comp.cx += (vertices[a] + vertices[b] + vertices[c]) / 3
      comp.cy += (vertices[a + 1] + vertices[b + 1] + vertices[c + 1]) / 3
      comp.cz += (vertices[a + 2] + vertices[b + 2] + vertices[c + 2]) / 3
    }
  }

  const sizes = comps.map((c) => c.tris.length).sort((a, b) => a - b)
  const maxThinSize = Math.max(16, sizes[sizes.length >> 1] * 3)
  const protectedComps = []
  const thinComps = []
  let protectedTris = 0,
    thinTris = 0
  for (const c of comps) {
    const n = c.tris.length
    c.cx /= n
    c.cy /= n
    c.cz /= n
    if (n > maxThinSize || (n > 12 && n > triCount * 0.15)) {
      protectedComps.push(c)
      protectedTris += n
    } else {
      thinComps.push(c)
      thinTris += n
    }
  }
  if (thinComps.length < 2 || thinTris < triCount * 0.2) return null

  let minX = Infinity,
    minY = Infinity,
    minZ = Infinity
  let maxX = -Infinity,
    maxY = -Infinity,
    maxZ = -Infinity
  for (const c of thinComps) {
    if (c.cx < minX) minX = c.cx
    if (c.cx > maxX) maxX = c.cx
    if (c.cy < minY) minY = c.cy
    if (c.cy > maxY) maxY = c.cy
    if (c.cz < minZ) minZ = c.cz
    if (c.cz > maxZ) maxZ = c.cz
  }
  const sx = maxX > minX ? 1023 / (maxX - minX) : 0
  const sy = maxY > minY ? 1023 / (maxY - minY) : 0
  const sz = maxZ > minZ ? 1023 / (maxZ - minZ) : 0
  for (const c of thinComps) {
    const qx = Math.round((c.cx - minX) * sx)
    const qy = Math.round((c.cy - minY) * sy)
    const qz = Math.round((c.cz - minZ) * sz)
    c.morton = (spread10(qx) | (spread10(qy) << 1) | (spread10(qz) << 2)) >>> 0
  }
  thinComps.sort((a, b) => a.morton - b.morton || a.id - b.id)

  const keepFrac = targetTris > protectedTris ? (targetTris - protectedTris) / thinTris : Math.min(r, 0.15)
  const kept = [...protectedComps]
  let acc = 0.5
  for (const c of thinComps) {
    acc += keepFrac
    if (acc >= 1) {
      acc -= 1
      kept.push(c)
    }
  }
  if (kept.length === 0) kept.push(thinComps[0])

  let outTris = 0
  for (const c of kept) outTris += c.tris.length
  const out = new Uint32Array(outTris * 3)
  let w = 0
  for (const c of kept) {
    for (const t of c.tris) {
      const o = t * 3
      out[w++] = src[o]
      out[w++] = src[o + 1]
      out[w++] = src[o + 2]
    }
  }
  return out
}

export function proxyIndices(opt, vertices, indices, ratio, {foliage = false} = {}) {
  if (!indices || typeof indices.length !== 'number' || indices.length === 0) {
    return new Uint32Array(0)
  }
  const src = indices instanceof Uint32Array ? indices : new Uint32Array(indices)
  if (
    src.length < 3 ||
    src.length % 3 !== 0 ||
    !(vertices instanceof Float32Array) ||
    vertices.length < STRIDE ||
    vertices.length % STRIDE !== 0 ||
    !Number.isFinite(ratio) ||
    ratio >= 1
  ) {
    return src.slice()
  }

  const vCount = vertices.length / STRIDE
  for (let i = 0; i < src.length; i++) {
    if (src[i] >= vCount) return src.slice()
  }

  const triCount = src.length / 3
  if (triCount <= 2) return src.slice()

  const r = ratio <= 0 ? 0 : ratio
  const targetTris = Math.max(1, Math.round(triCount * r))
  if (targetTris >= triCount) return src.slice()

  if (foliage) {
    const thinned = thinFoliageComponents(vertices, src, vCount, r, targetTris)
    if (thinned) return thinned
    return simplifyMesh(opt, vertices, src, targetTris * 3, 0.1)
  }

  return simplifyRigidComponents(opt, vertices, src, vCount, targetTris)
}
