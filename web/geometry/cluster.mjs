// Reusable HLOD static proxy triangle merger. Opaque rigid items only.
// No scene, renderer, or game coupling.

function fail(kind, message) {
  throw new kind(message)
}

function isArrayLike(v) {
  return v != null && typeof v.length === 'number' && Number.isInteger(v.length)
}

function requireFiniteNumber(v, label) {
  if (typeof v !== 'number' || !Number.isFinite(v)) fail(TypeError, 'Expected finite ' + label)
  return v
}

function requireVec3(v, label) {
  if (!isArrayLike(v) || v.length !== 3) fail(TypeError, 'Expected ' + label + ' with 3 components')
  return [
    requireFiniteNumber(+v[0], label + '[0]'),
    requireFiniteNumber(+v[1], label + '[1]'),
    requireFiniteNumber(+v[2], label + '[2]'),
  ]
}

function requireFloats(buf, stride, label) {
  if (!(buf instanceof Float32Array)) fail(TypeError, 'Expected ' + label + ' Float32Array')
  if (buf.length % stride !== 0) fail(RangeError, 'Expected ' + label + ' length multiple of ' + stride)
  for (let i = 0; i < buf.length; i++)
    if (!Number.isFinite(buf[i])) fail(RangeError, 'Non-finite ' + label + ' at ' + i)
  return buf
}

function requireIndices(buf, vertexCount) {
  if (!(buf instanceof Uint32Array)) fail(TypeError, 'Expected indices Uint32Array')
  if (buf.length % 3 !== 0) fail(RangeError, 'Expected triangle indices length multiple of 3')
  for (let i = 0; i < buf.length; i++)
    if (buf[i] >= vertexCount) fail(RangeError, 'Index ' + buf[i] + ' out of range')
  return buf
}

// Column-major 4x4, local -> world. Last row must be [0,0,0,1].
function readAffine(matrix) {
  if (!isArrayLike(matrix) || matrix.length !== 16) fail(TypeError, 'Expected 16-element column-major matrix')
  const m = new Float64Array(16)
  for (let i = 0; i < 16; i++) m[i] = requireFiniteNumber(+matrix[i], 'matrix[' + i + ']')
  if (m[3] !== 0 || m[7] !== 0 || m[11] !== 0 || m[15] !== 1)
    fail(RangeError, 'Expected an invertible affine placement')

  const a00 = m[0],
    a10 = m[1],
    a20 = m[2]
  const a01 = m[4],
    a11 = m[5],
    a21 = m[6]
  const a02 = m[8],
    a12 = m[9],
    a22 = m[10]

  // Inverse transpose of the 3x3 basis: cofactor matrix / det, applied as rows.
  const c00 = a11 * a22 - a12 * a21
  const c01 = a12 * a20 - a10 * a22
  const c02 = a10 * a21 - a11 * a20
  const c10 = a02 * a21 - a01 * a22
  const c11 = a00 * a22 - a02 * a20
  const c12 = a01 * a20 - a00 * a21
  const c20 = a01 * a12 - a02 * a11
  const c21 = a02 * a10 - a00 * a12
  const c22 = a00 * a11 - a01 * a10
  const det = a00 * c00 + a01 * c01 + a02 * c02
  if (!Number.isFinite(det) || det === 0) fail(RangeError, 'Expected an invertible affine placement')

  const invDet = 1 / det
  return {
    m,
    mirrored: det < 0,
    n00: c00 * invDet,
    n10: c10 * invDet,
    n20: c20 * invDet,
    n01: c01 * invDet,
    n11: c11 * invDet,
    n21: c21 * invDet,
    n02: c02 * invDet,
    n12: c12 * invDet,
    n22: c22 * invDet,
  }
}

function readPart(part, index) {
  if (part == null || typeof part !== 'object') fail(TypeError, 'Expected part object at ' + index)
  if (typeof part.material !== 'string') fail(TypeError, 'Expected material string at part ' + index)

  const positions = requireFloats(part.positions, 3, 'positions')
  const vertexCount = positions.length / 3
  const normals = requireFloats(part.normals, 3, 'normals')
  if (normals.length !== positions.length) fail(RangeError, 'Normal count must match position count')

  const indices = requireIndices(part.indices, vertexCount)
  const hasUv = part.uv != null
  let uv = null
  if (hasUv) {
    uv = requireFloats(part.uv, 2, 'uv')
    if (uv.length !== vertexCount * 2) fail(RangeError, 'UV count must match vertex count')
  }

  return {
    material: part.material,
    positions,
    normals,
    indices,
    uv,
    hasUv,
    vertexCount,
    xform: readAffine(part.matrix),
  }
}

function transformPoint(m, x, y, z, ox, oy, oz, out, o) {
  out[o] = m[0] * x + m[4] * y + m[8] * z + m[12] - ox
  out[o + 1] = m[1] * x + m[5] * y + m[9] * z + m[13] - oy
  out[o + 2] = m[2] * x + m[6] * y + m[10] * z + m[14] - oz
}

function transformNormal(x, nx, ny, nz, out, o) {
  let tx = x.n00 * nx + x.n01 * ny + x.n02 * nz
  let ty = x.n10 * nx + x.n11 * ny + x.n12 * nz
  let tz = x.n20 * nx + x.n21 * ny + x.n22 * nz
  const len = Math.hypot(tx, ty, tz)
  if (len > 0) {
    tx /= len
    ty /= len
    tz /= len
  } else {
    tx = 0
    ty = 0
    tz = 0
  }
  out[o] = tx
  out[o + 1] = ty
  out[o + 2] = tz
}

/**
 * Merge opaque rigid triangle parts into HLOD proxy meshes.
 * Parts with the same material and the same UV presence share one mesh.
 *
 * @param {Array<{
 *   matrix: ArrayLike<number>,
 *   positions: Float32Array,
 *   normals: Float32Array,
 *   indices: Uint32Array,
 *   material: string,
 *   uv?: Float32Array
 * }>} parts
 * @param {ArrayLike<number>} [origin=[0,0,0]]
 * @returns {Array<{
 *   material: string,
 *   positions: Float32Array,
 *   normals: Float32Array,
 *   indices: Uint32Array,
 *   uv?: Float32Array
 * }>}
 */
export function mergeCluster(parts, origin = [0, 0, 0]) {
  if (!Array.isArray(parts)) fail(TypeError, 'Expected parts array')
  const [ox, oy, oz] = requireVec3(origin, 'origin')

  const groups = new Map()
  for (let i = 0; i < parts.length; i++) {
    const part = readPart(parts[i], i)
    const key = part.material + '\0' + (part.hasUv ? '1' : '0')
    let group = groups.get(key)
    if (!group) {
      group = {
        material: part.material,
        hasUv: part.hasUv,
        parts: [],
        vertexCount: 0,
        indexCount: 0,
      }
      groups.set(key, group)
    }
    const nextVerts = group.vertexCount + part.vertexCount
    if (nextVerts > 0x100000000) fail(RangeError, 'Merged vertex count exceeds Uint32 range')
    group.parts.push(part)
    group.vertexCount = nextVerts
    group.indexCount += part.indices.length
  }

  const out = []
  for (const group of groups.values()) {
    const positions = new Float32Array(group.vertexCount * 3)
    const normals = new Float32Array(group.vertexCount * 3)
    const indices = new Uint32Array(group.indexCount)
    const uv = group.hasUv ? new Float32Array(group.vertexCount * 2) : null

    let vOff = 0
    let iOff = 0
    for (const part of group.parts) {
      const m = part.xform.m
      const mirrored = part.xform.mirrored
      for (let v = 0; v < part.vertexCount; v++) {
        const src = v * 3
        const dst = (vOff + v) * 3
        transformPoint(
          m,
          part.positions[src],
          part.positions[src + 1],
          part.positions[src + 2],
          ox,
          oy,
          oz,
          positions,
          dst,
        )
        transformNormal(
          part.xform,
          part.normals[src],
          part.normals[src + 1],
          part.normals[src + 2],
          normals,
          dst,
        )
        if (uv) {
          const uSrc = v * 2
          const uDst = (vOff + v) * 2
          uv[uDst] = part.uv[uSrc]
          uv[uDst + 1] = part.uv[uSrc + 1]
        }
      }
      for (let t = 0; t < part.indices.length; t += 3) {
        const a = part.indices[t] + vOff
        const b = part.indices[t + 1] + vOff
        const c = part.indices[t + 2] + vOff
        indices[iOff++] = a
        if (mirrored) {
          indices[iOff++] = c
          indices[iOff++] = b
        } else {
          indices[iOff++] = b
          indices[iOff++] = c
        }
      }
      vOff += part.vertexCount
    }

    const mesh = {material: group.material, positions, normals, indices}
    if (uv) mesh.uv = uv
    out.push(mesh)
  }
  return out
}
