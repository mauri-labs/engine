import {test} from 'node:test'
import assert from 'node:assert/strict'
import {MeshoptSimplifier as opt} from 'meshoptimizer'
import {proxyIndices} from './proxy-simplify.mjs'

const STRIDE = 14
const RATIO = 0.26
const SILHOUETTE_TOL = 0.02

await opt.ready

function directions() {
  const out = []
  const add = (x, y, z) => {
    const len = Math.hypot(x, y, z)
    out.push([x / len, y / len, z / len])
  }
  for (const s of [-1, 1]) {
    add(s, 0, 0)
    add(0, s, 0)
    add(0, 0, s)
  }
  for (const a of [-1, 1])
    for (const b of [-1, 1]) {
      add(a, b, 0)
      add(a, 0, b)
      add(0, a, b)
      for (const c of [-1, 1]) add(a, b, c)
    }
  return out
}

const DIRECTIONS = directions()

function icosahedron() {
  const t = (1 + Math.sqrt(5)) / 2
  const verts = [
    [-1, t, 0],
    [1, t, 0],
    [-1, -t, 0],
    [1, -t, 0],
    [0, -1, t],
    [0, 1, t],
    [0, -1, -t],
    [0, 1, -t],
    [t, 0, -1],
    [t, 0, 1],
    [-t, 0, -1],
    [-t, 0, 1],
  ]
  const faces = [
    [0, 11, 5],
    [0, 5, 1],
    [0, 1, 7],
    [0, 7, 10],
    [0, 10, 11],
    [1, 5, 9],
    [5, 11, 4],
    [11, 10, 2],
    [10, 7, 6],
    [7, 1, 8],
    [3, 9, 4],
    [3, 4, 2],
    [3, 2, 6],
    [3, 6, 8],
    [3, 8, 9],
    [4, 9, 5],
    [2, 4, 11],
    [6, 2, 10],
    [8, 6, 7],
    [9, 8, 1],
  ]
  return {verts, faces}
}

function midpoint(a, b) {
  return [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2, (a[2] + b[2]) / 2]
}

function icosphere({radius, subdiv, center = [0, 0, 0], color = [1, 1, 1, 1]}) {
  let {verts, faces} = icosahedron()
  for (let s = 0; s < subdiv; s++) {
    const next = []
    const cache = new Map()
    const mid = (i, j) => {
      const key = i < j ? `${i},${j}` : `${j},${i}`
      let id = cache.get(key)
      if (id !== undefined) return id
      id = verts.length
      verts.push(midpoint(verts[i], verts[j]))
      cache.set(key, id)
      return id
    }
    for (const [a, b, c] of faces) {
      const ab = mid(a, b),
        bc = mid(b, c),
        ca = mid(c, a)
      next.push([a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca])
    }
    faces = next
  }
  const packed = []
  for (const p of verts) {
    const len = Math.hypot(p[0], p[1], p[2]) || 1
    const nx = p[0] / len,
      ny = p[1] / len,
      nz = p[2] / len
    const x = center[0] + nx * radius,
      y = center[1] + ny * radius,
      z = center[2] + nz * radius
    const u = 0.5 + Math.atan2(nz, nx) / (Math.PI * 2)
    const v = 0.5 - Math.asin(Math.max(-1, Math.min(1, ny))) / Math.PI
    packed.push(x, y, z, nx, ny, nz, u, v, color[0], color[1], color[2], color[3], -1, -1)
  }
  const indices = []
  for (const [a, b, c] of faces) {
    const ia = a * STRIDE,
      ib = b * STRIDE,
      ic = c * STRIDE
    const ax = packed[ia],
      ay = packed[ia + 1],
      az = packed[ia + 2]
    const bx = packed[ib] - ax,
      by = packed[ib + 1] - ay,
      bz = packed[ib + 2] - az
    const cx = packed[ic] - ax,
      cy = packed[ic + 1] - ay,
      cz = packed[ic + 2] - az
    const nx = by * cz - bz * cy,
      ny = bz * cx - bx * cz,
      nz = bx * cy - by * cx
    const mx = (ax + packed[ib] + packed[ic]) / 3 - center[0]
    const my = (ay + packed[ib + 1] + packed[ic + 1]) / 3 - center[1]
    const mz = (az + packed[ib + 2] + packed[ic + 2]) / 3 - center[2]
    if (nx * mx + ny * my + nz * mz < 0) indices.push(a, c, b)
    else indices.push(a, b, c)
  }
  return {
    vertices: Float32Array.from(packed),
    indices: Uint32Array.from(indices),
    center,
    radius,
  }
}

function openGrid({nx, ny, size, origin, color = [0.8, 0.8, 0.82, 1]}) {
  const packed = []
  const indices = []
  for (let y = 0; y <= ny; y++)
    for (let x = 0; x <= nx; x++) {
      const u = x / nx,
        v = y / ny
      const px = origin[0] + (u - 0.5) * size[0]
      const py = origin[1]
      const pz = origin[2] + (v - 0.5) * size[1]
      packed.push(px, py, pz, 0, 1, 0, u, v, color[0], color[1], color[2], color[3], u, v)
    }
  const stride = nx + 1
  for (let y = 0; y < ny; y++)
    for (let x = 0; x < nx; x++) {
      const i = y * stride + x
      indices.push(i, i + stride, i + 1, i + 1, i + stride, i + stride + 1)
    }
  return {vertices: Float32Array.from(packed), indices: Uint32Array.from(indices), origin, size}
}

function mergeMeshes(meshes) {
  let vCount = 0,
    iCount = 0
  for (const m of meshes) {
    vCount += m.vertices.length / STRIDE
    iCount += m.indices.length
  }
  const vertices = new Float32Array(vCount * STRIDE)
  const indices = new Uint32Array(iCount)
  let vOff = 0,
    iOff = 0
  const ranges = []
  for (const m of meshes) {
    const n = m.vertices.length / STRIDE
    vertices.set(m.vertices, vOff * STRIDE)
    for (let i = 0; i < m.indices.length; i++) indices[iOff + i] = m.indices[i] + vOff
    ranges.push({start: vOff, count: n, triangles: m.indices.length / 3})
    vOff += n
    iOff += m.indices.length
  }
  return {vertices, indices, ranges}
}

function usedMask(indices, vCount) {
  const used = new Uint8Array(vCount)
  for (const i of indices) used[i] = 1
  return used
}

function support(vertices, used, dir) {
  let best = -Infinity
  for (let i = 0; i < used.length; i++) {
    if (!used[i]) continue
    const o = i * STRIDE
    const s = vertices[o] * dir[0] + vertices[o + 1] * dir[1] + vertices[o + 2] * dir[2]
    if (s > best) best = s
  }
  return best
}

function assertSilhouette(label, vertices, before, after) {
  const vCount = vertices.length / STRIDE
  const used0 = usedMask(before, vCount)
  const used1 = usedMask(after, vCount)
  for (const dir of DIRECTIONS) {
    const opp = [-dir[0], -dir[1], -dir[2]]
    const s0 = support(vertices, used0, dir)
    const s1 = support(vertices, used1, dir)
    const extent = s0 + support(vertices, used0, opp)
    const allowed = SILHOUETTE_TOL * Math.max(extent, 1e-6)
    assert.ok(
      s1 + 1e-5 >= s0 - allowed,
      `${label} support [${dir.map((n) => n.toFixed(3)).join(',')}] dropped ${s0 - s1} beyond 2% of ${extent}`,
    )
    const width = s1 + support(vertices, used1, opp)
    assert.ok(
      width + 1e-5 >= extent * (1 - SILHOUETTE_TOL),
      `${label} silhouette width ${width} < 98% of ${extent} along [${dir.map((n) => n.toFixed(3)).join(',')}]`,
    )
  }
}

function assertReduced(label, before, after) {
  assert.ok(after instanceof Uint32Array, `${label} returns Uint32Array`)
  assert.equal(after.length % 3, 0)
  assert.ok(after.length >= 3, `${label} keeps triangles`)
  assert.ok(after.length < before.length, `${label} reduces indices`)
  const remain = after.length / before.length
  assert.ok(remain <= 0.5, `${label} remaining ratio ${remain} is not a meaningful reduction`)
  assert.ok(remain >= 0.08, `${label} remaining ratio ${remain} collapsed too far`)
}

function assertValidIndices(vertices, indices) {
  const vCount = vertices.length / STRIDE
  for (const i of indices) assert.ok(i < vCount)
}

function borderVertices(indices) {
  const counts = new Map()
  const add = (a, b) => {
    const key = a < b ? `${a},${b}` : `${b},${a}`
    counts.set(key, (counts.get(key) ?? 0) + 1)
  }
  for (let i = 0; i < indices.length; i += 3) {
    add(indices[i], indices[i + 1])
    add(indices[i + 1], indices[i + 2])
    add(indices[i + 2], indices[i])
  }
  const border = new Set()
  for (const [key, n] of counts) {
    if (n !== 1) continue
    const [a, b] = key.split(',').map(Number)
    border.add(a)
    border.add(b)
  }
  return border
}

function trianglesTouching(indices, start, count) {
  let n = 0
  const end = start + count
  for (let i = 0; i < indices.length; i += 3) {
    const a = indices[i],
      b = indices[i + 1],
      c = indices[i + 2]
    if ((a >= start && a < end) || (b >= start && b < end) || (c >= start && c < end)) n++
  }
  return n
}

function simplify(vertices, indices) {
  assert.equal(vertices.length % STRIDE, 0)
  assert.equal(opt.supported, true)
  return proxyIndices(opt, vertices, indices, RATIO)
}

test('dense rounded rigid proxy keeps axial and diagonal silhouette within 2%', () => {
  const mesh = icosphere({radius: 1.25, subdiv: 4, center: [0, 0, 0]})
  assert.ok(mesh.indices.length / 3 >= 4000)
  const out = simplify(mesh.vertices, mesh.indices)
  assertValidIndices(mesh.vertices, out)
  assertReduced('rounded rigid', mesh.indices, out)
  assertSilhouette('rounded rigid', mesh.vertices, mesh.indices, out)
})

test('batched disjoint objects keep silhouette, small object, and open borders', () => {
  const large = icosphere({radius: 1.4, subdiv: 4, center: [0, 0.2, 0], color: [0.7, 0.72, 0.75, 1]})
  const medium = icosphere({
    radius: 0.52,
    subdiv: 3,
    center: [3.1, 0.15, -0.35],
    color: [0.55, 0.4, 0.28, 1],
  })
  const small = icosphere({
    radius: 0.16,
    subdiv: 2,
    center: [-2.35, 1.05, 1.55],
    color: [0.2, 0.45, 0.8, 1],
  })
  const plate = openGrid({
    nx: 28,
    ny: 18,
    size: [2.4, 1.5],
    origin: [0.25, -1.85, 0.4],
  })
  const batch = mergeMeshes([large, medium, small, plate])
  const out = simplify(batch.vertices, batch.indices)
  assertValidIndices(batch.vertices, out)
  assertReduced('batched objects', batch.indices, out)
  assertSilhouette('batched objects', batch.vertices, batch.indices, out)

  // A combined bounding box can hide a missing silhouette in the interior.
  for (const {start, count} of batch.ranges) {
    const belongs = (v) => v >= start && v < start + count
    const retained = out.filter(belongs)
    assert.ok(retained.length, 'each original shape still contributes triangles')
    assertSilhouette('component ' + start, batch.vertices, batch.indices.filter(belongs), retained)
  }
  const smallRange = batch.ranges[2]
  const keptSmall = trianglesTouching(out, smallRange.start, smallRange.count)
  assert.ok(keptSmall >= 8, `small object retained ${keptSmall} triangles`)
  assert.ok(keptSmall < smallRange.triangles, 'small object still simplifies')

  const plateRange = batch.ranges[3]
  const plateBorders = [...borderVertices(plate.indices)].map((i) => i + plateRange.start)
  const used = usedMask(out, batch.vertices.length / STRIDE)
  for (const i of plateBorders) assert.equal(used[i], 1, `open border vertex ${i} retained`)
  const remainingBorders = borderVertices(out)
  assert.ok(remainingBorders.size >= plateBorders.length, 'open borders remain after simplify')
})

test('open bordered grid keeps locked rim vertices', () => {
  const plate = openGrid({nx: 32, ny: 24, size: [3, 2], origin: [0, 0, 0]})
  const beforeBorders = borderVertices(plate.indices)
  assert.ok(beforeBorders.size >= 2 * (32 + 24))
  const out = simplify(plate.vertices, plate.indices)
  assertValidIndices(plate.vertices, out)
  assertReduced('open grid', plate.indices, out)
  assertSilhouette('open grid', plate.vertices, plate.indices, out)
  const used = usedMask(out, plate.vertices.length / STRIDE)
  for (const i of beforeBorders) assert.equal(used[i], 1, `rim vertex ${i} retained`)
  assert.ok(borderVertices(out).size >= beforeBorders.size)
})

test('thin closed parts keep their outline when grouped across a wide cell', () => {
  // Flat normals and UVs must not be needed to keep an object from collapsing.
  const parts = [0, 45, 120].map((x, i) => {
    const mesh = icosphere({radius: i === 0 ? 6 : 0.65, subdiv: 3, center: [x, 0, 0]})
    for (let o = 0; o < mesh.vertices.length; o += STRIDE) {
      mesh.vertices[o + 1] *= 0.3
      mesh.vertices.fill(0, o + 3, o + STRIDE)
      mesh.vertices[o + 4] = 1
    }
    return mesh
  })
  const {vertices, indices, ranges} = mergeMeshes(parts)
  const out = simplify(vertices, indices)
  assertReduced('thin closed parts', indices, out)
  for (const {start, count} of ranges) {
    const belongs = (v) => v >= start && v < start + count
    const retained = out.filter(belongs)
    assert.ok(retained.length, 'part must survive independently of batch diameter')
    assertSilhouette('thin part', vertices, indices.filter(belongs), retained)
  }
})
