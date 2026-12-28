import {mkdir, writeFile} from 'node:fs/promises'
import {dirname} from 'node:path'
import {gzipSync} from 'node:zlib'
import {Logger, NodeIO} from '@gltf-transform/core'
import {KHRMaterialsClearcoat, KHRMaterialsUnlit} from '@gltf-transform/extensions'
import {prune} from '@gltf-transform/functions'
import {MeshoptSimplifier} from 'meshoptimizer'
import {proxyIndices} from './proxy-simplify.mjs'
import {splitCells} from './split-cells.mjs'
import {texturePages} from './texture-pages.mjs'

const MESH_PAGE_MAGIC = 0x3147504d
const MAX_PAGE_BYTES = 32 * 1024 * 1024
const MAX_PAGE_PRIMITIVES = 256
const VERTEX_FLOATS = 14
const VERTEX_STRIDE = VERTEX_FLOATS * 4
const GPU_VERTEX_BYTES = 80
const PROXY_RATIO = 0.26
const TINY_TRIANGLES = 12
const KIND_ORDER = {split: 0, object: 1, foliage: 2}
const TRIANGLES = 4

function transformPoint(m, x, y, z) {
  return [
    m[0] * x + m[4] * y + m[8] * z + m[12],
    m[1] * x + m[5] * y + m[9] * z + m[13],
    m[2] * x + m[6] * y + m[10] * z + m[14],
  ]
}

function normalMatrix(m) {
  const c0x = m[0],
    c0y = m[1],
    c0z = m[2]
  const c1x = m[4],
    c1y = m[5],
    c1z = m[6]
  const c2x = m[8],
    c2y = m[9],
    c2z = m[10]
  const n0x = c1y * c2z - c1z * c2y
  const n0y = c1z * c2x - c1x * c2z
  const n0z = c1x * c2y - c1y * c2x
  const n1x = c2y * c0z - c2z * c0y
  const n1y = c2z * c0x - c2x * c0z
  const n1z = c2x * c0y - c2y * c0x
  const n2x = c0y * c1z - c0z * c1y
  const n2y = c0z * c1x - c0x * c1z
  const n2z = c0x * c1y - c0y * c1x
  const det = c0x * n0x + c0y * n0y + c0z * n0z
  const sign = det < 0 ? -1 : 1
  return {
    det,
    cols: [
      n0x * sign,
      n0y * sign,
      n0z * sign,
      n1x * sign,
      n1y * sign,
      n1z * sign,
      n2x * sign,
      n2y * sign,
      n2z * sign,
    ],
  }
}

function transformNormal(nm, x, y, z) {
  let nx, ny, nz
  if (Math.abs(nm.det) > 1e-20) {
    const c = nm.cols
    nx = c[0] * x + c[3] * y + c[6] * z
    ny = c[1] * x + c[4] * y + c[7] * z
    nz = c[2] * x + c[5] * y + c[8] * z
  } else {
    nx = x
    ny = y
    nz = z
  }
  const len = Math.hypot(nx, ny, nz)
  return len > 0 ? [nx / len, ny / len, nz / len] : [0, 0, 0]
}

function extractPrimitive(prim, world) {
  if (prim.getMode() !== TRIANGLES) throw Error('Expected triangle primitives')
  if (prim.listTargets().length) throw Error('Morph targets are not supported in static grouping')

  const posAcc = prim.getAttribute('POSITION')
  if (!posAcc) throw Error('Primitive missing POSITION attribute')
  const rawCount = posAcc.getCount()
  const idxAcc = prim.getIndices()
  const srcIndices = idxAcc
    ? Uint32Array.from(idxAcc.getArray())
    : Uint32Array.from({length: rawCount}, (_, i) => i)
  if (!srcIndices.length || srcIndices.length % 3 !== 0) throw Error('Invalid triangle index count')
  for (let i = 0; i < srcIndices.length; i++) {
    if (srcIndices[i] >= rawCount) throw RangeError('Primitive index out of range')
  }

  const normAcc = prim.getAttribute('NORMAL')
  const uv0Acc = prim.getAttribute('TEXCOORD_0')
  const colorAcc = prim.getAttribute('COLOR_0')
  const uv1Acc = prim.getAttribute('TEXCOORD_1')
  const colorSize = colorAcc ? colorAcc.getElementSize() : 0
  const nm = normalMatrix(world)
  const flipWinding = nm.det < 0

  if (flipWinding) {
    for (let i = 0; i < srcIndices.length; i += 3) {
      const tmp = srcIndices[i + 1]
      srcIndices[i + 1] = srcIndices[i + 2]
      srcIndices[i + 2] = tmp
    }
  }

  const tmp2 = [0, 0]
  const tmp3 = [0, 0, 0]
  const tmp4 = [1, 1, 1, 1]

  let vCount
  let positions
  let vertices
  let indices

  if (normAcc) {
    vCount = rawCount
    positions = new Float32Array(vCount * 3)
    vertices = new Float32Array(vCount * VERTEX_FLOATS)
    indices = srcIndices
    for (let i = 0; i < vCount; i++) {
      const o = i * VERTEX_FLOATS
      posAcc.getElement(i, tmp3)
      const p = transformPoint(world, tmp3[0], tmp3[1], tmp3[2])
      positions[i * 3] = p[0]
      positions[i * 3 + 1] = p[1]
      positions[i * 3 + 2] = p[2]
      vertices[o] = p[0]
      vertices[o + 1] = p[1]
      vertices[o + 2] = p[2]

      normAcc.getElement(i, tmp3)
      const n = transformNormal(nm, tmp3[0], tmp3[1], tmp3[2])
      vertices[o + 3] = n[0]
      vertices[o + 4] = n[1]
      vertices[o + 5] = n[2]

      if (uv0Acc) {
        uv0Acc.getElement(i, tmp2)
        vertices[o + 6] = tmp2[0]
        vertices[o + 7] = tmp2[1]
      }

      if (colorAcc) {
        tmp4[3] = 1
        colorAcc.getElement(i, tmp4)
        vertices[o + 8] = tmp4[0]
        vertices[o + 9] = tmp4[1]
        vertices[o + 10] = tmp4[2]
        vertices[o + 11] = colorSize >= 4 ? tmp4[3] : 1
      } else {
        vertices[o + 8] = 1
        vertices[o + 9] = 1
        vertices[o + 10] = 1
        vertices[o + 11] = 1
      }

      if (uv1Acc) {
        uv1Acc.getElement(i, tmp2)
        vertices[o + 12] = tmp2[0]
        vertices[o + 13] = tmp2[1]
      } else {
        vertices[o + 12] = -1
        vertices[o + 13] = -1
      }
    }
  } else {
    // glTF default for missing NORMAL is flat face normals per triangle.
    vCount = srcIndices.length
    positions = new Float32Array(vCount * 3)
    vertices = new Float32Array(vCount * VERTEX_FLOATS)
    indices = Uint32Array.from({length: vCount}, (_, i) => i)
    const corners = [
      [0, 0, 0],
      [0, 0, 0],
      [0, 0, 0],
    ]
    for (let t = 0; t < srcIndices.length; t += 3) {
      for (let k = 0; k < 3; k++) {
        posAcc.getElement(srcIndices[t + k], tmp3)
        corners[k] = transformPoint(world, tmp3[0], tmp3[1], tmp3[2])
      }
      const ex = corners[1][0] - corners[0][0]
      const ey = corners[1][1] - corners[0][1]
      const ez = corners[1][2] - corners[0][2]
      const fx = corners[2][0] - corners[0][0]
      const fy = corners[2][1] - corners[0][1]
      const fz = corners[2][2] - corners[0][2]
      const cx = ey * fz - ez * fy
      const cy = ez * fx - ex * fz
      const cz = ex * fy - ey * fx
      const len = Math.hypot(cx, cy, cz)
      const nx = len > 0 ? cx / len : 0
      const ny = len > 0 ? cy / len : 0
      const nz = len > 0 ? cz / len : 0

      for (let k = 0; k < 3; k++) {
        const src = srcIndices[t + k]
        const dst = t + k
        const o = dst * VERTEX_FLOATS
        const p = corners[k]
        positions[dst * 3] = p[0]
        positions[dst * 3 + 1] = p[1]
        positions[dst * 3 + 2] = p[2]
        vertices[o] = p[0]
        vertices[o + 1] = p[1]
        vertices[o + 2] = p[2]
        vertices[o + 3] = nx
        vertices[o + 4] = ny
        vertices[o + 5] = nz

        if (uv0Acc) {
          uv0Acc.getElement(src, tmp2)
          vertices[o + 6] = tmp2[0]
          vertices[o + 7] = tmp2[1]
        }

        if (colorAcc) {
          tmp4[3] = 1
          colorAcc.getElement(src, tmp4)
          vertices[o + 8] = tmp4[0]
          vertices[o + 9] = tmp4[1]
          vertices[o + 10] = tmp4[2]
          vertices[o + 11] = colorSize >= 4 ? tmp4[3] : 1
        } else {
          vertices[o + 8] = 1
          vertices[o + 9] = 1
          vertices[o + 10] = 1
          vertices[o + 11] = 1
        }

        if (uv1Acc) {
          uv1Acc.getElement(src, tmp2)
          vertices[o + 12] = tmp2[0]
          vertices[o + 13] = tmp2[1]
        } else {
          vertices[o + 12] = -1
          vertices[o + 13] = -1
        }
      }
    }
  }

  return {
    material: prim.getMaterial(),
    positions,
    vertices,
    indices,
    hasUv0: Boolean(uv0Acc),
    hasColor: Boolean(colorAcc),
    hasUv1: Boolean(uv1Acc),
  }
}

function compactIndexed(vertices14, indices) {
  const vCount = vertices14.length / VERTEX_FLOATS
  const remap = new Int32Array(vCount).fill(-1)
  let next = 0
  const outIdx = new Uint32Array(indices.length)
  for (let i = 0; i < indices.length; i++) {
    const old = indices[i]
    let mapped = remap[old]
    if (mapped === -1) {
      mapped = next++
      remap[old] = mapped
    }
    outIdx[i] = mapped
  }
  const outVerts = new Float32Array(next * VERTEX_FLOATS)
  for (let old = 0; old < vCount; old++) {
    const dst = remap[old]
    if (dst === -1) continue
    const so = old * VERTEX_FLOATS
    outVerts.set(vertices14.subarray(so, so + VERTEX_FLOATS), dst * VERTEX_FLOATS)
  }
  return {vertices: outVerts, indices: outIdx, vertexCount: next}
}

function mergeChunks(chunks) {
  if (chunks.length === 1) return chunks[0]
  let totalVerts = 0
  let totalIdx = 0
  for (const chunk of chunks) {
    totalVerts += chunk.vertexCount
    totalIdx += chunk.indices.length
  }
  const vertices = new Float32Array(totalVerts * VERTEX_FLOATS)
  const indices = new Uint32Array(totalIdx)
  let vOffset = 0
  let iOffset = 0
  for (const chunk of chunks) {
    vertices.set(chunk.vertices, vOffset * VERTEX_FLOATS)
    for (let i = 0; i < chunk.indices.length; i++) {
      indices[iOffset + i] = chunk.indices[i] + vOffset
    }
    vOffset += chunk.vertexCount
    iOffset += chunk.indices.length
  }
  return {vertices, indices, vertexCount: totalVerts}
}

function extractColumn(vertices, vertexCount, offset, stride) {
  const out = new Float32Array(vertexCount * stride)
  for (let i = 0; i < vertexCount; i++) {
    const src = i * VERTEX_FLOATS + offset
    const dst = i * stride
    for (let k = 0; k < stride; k++) out[dst + k] = vertices[src + k]
  }
  return out
}

function createCoarsePrimitive(doc, buffer, compact, bucket) {
  const prim = doc.createPrimitive().setMode(TRIANGLES)
  if (bucket.material) prim.setMaterial(bucket.material)
  prim.setAttribute(
    'POSITION',
    doc
      .createAccessor()
      .setBuffer(buffer)
      .setType('VEC3')
      .setArray(extractColumn(compact.vertices, compact.vertexCount, 0, 3)),
  )
  prim.setAttribute(
    'NORMAL',
    doc
      .createAccessor()
      .setBuffer(buffer)
      .setType('VEC3')
      .setArray(extractColumn(compact.vertices, compact.vertexCount, 3, 3)),
  )
  if (bucket.hasUv0) {
    prim.setAttribute(
      'TEXCOORD_0',
      doc
        .createAccessor()
        .setBuffer(buffer)
        .setType('VEC2')
        .setArray(extractColumn(compact.vertices, compact.vertexCount, 6, 2)),
    )
  }
  if (bucket.hasColor) {
    prim.setAttribute(
      'COLOR_0',
      doc
        .createAccessor()
        .setBuffer(buffer)
        .setType('VEC4')
        .setArray(extractColumn(compact.vertices, compact.vertexCount, 8, 4)),
    )
  }
  if (bucket.hasUv1) {
    prim.setAttribute(
      'TEXCOORD_1',
      doc
        .createAccessor()
        .setBuffer(buffer)
        .setType('VEC2')
        .setArray(extractColumn(compact.vertices, compact.vertexCount, 12, 2)),
    )
  }
  const indexArray = compact.vertexCount <= 65535 ? Uint16Array.from(compact.indices) : compact.indices
  prim.setIndices(doc.createAccessor().setBuffer(buffer).setType('SCALAR').setArray(indexArray))
  return prim
}

function encodeMeshPage(prims) {
  if (!prims.length || prims.length > MAX_PAGE_PRIMITIVES)
    throw RangeError(`Mesh page primitive count ${prims.length} out of range 1..${MAX_PAGE_PRIMITIVES}`)
  let total = 8
  for (const p of prims) {
    if (p.vertexCount === 0 || p.indices.length === 0 || p.indices.length % 3 !== 0)
      throw RangeError('Invalid mesh page primitive counts')
    total += 8 + p.vertexCount * VERTEX_STRIDE + p.indices.length * 4
  }
  if (total > MAX_PAGE_BYTES) throw RangeError(`Mesh page exceeds 32 MiB (${total} bytes)`)

  const out = Buffer.allocUnsafe(total)
  let o = 0
  out.writeUInt32LE(MESH_PAGE_MAGIC, o)
  o += 4
  out.writeUInt32LE(prims.length, o)
  o += 4
  for (const p of prims) {
    out.writeUInt32LE(p.vertexCount, o)
    o += 4
    out.writeUInt32LE(p.indices.length, o)
    o += 4
    const vLen = p.vertexCount * VERTEX_FLOATS
    for (let i = 0; i < vLen; i++) {
      const val = p.vertices[i]
      if (!Number.isFinite(val)) throw RangeError('Mesh page contains non-finite vertex attribute')
      out.writeFloatLE(val, o)
      o += 4
    }
    for (let i = 0; i < p.indices.length; i++) {
      const idx = p.indices[i]
      if (idx >= p.vertexCount) throw RangeError('Mesh page index out of range')
      out.writeUInt32LE(idx, o)
      o += 4
    }
  }
  return out
}

function parseGlbChunks(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  if (bytes.byteLength < 20 || view.getUint32(0, true) !== 0x46546c67 || view.getUint32(4, true) !== 2)
    throw Error('Invalid GLB header')
  const jsonLen = view.getUint32(12, true)
  if (view.getUint32(16, true) !== 0x4e4f534a || 20 + jsonLen > bytes.byteLength)
    throw Error('Invalid GLB JSON chunk')
  const json = JSON.parse(bytes.subarray(20, 20 + jsonLen).toString('utf8'))
  const binHeader = 20 + jsonLen
  let bin = Buffer.alloc(0)
  if (binHeader + 8 <= bytes.byteLength) {
    const binLen = view.getUint32(binHeader, true)
    const binType = view.getUint32(binHeader + 4, true)
    if (binType !== 0x004e4942 || binHeader + 8 + binLen > bytes.byteLength)
      throw Error('Invalid GLB BIN chunk')
    bin = bytes.subarray(binHeader + 8, binHeader + 8 + binLen)
  }
  return {json, bin}
}

function stripHlodExtras(node) {
  const extras = node.getExtras()
  if (extras && Object.prototype.hasOwnProperty.call(extras, 'mauriHlod')) {
    const next = {...extras}
    delete next.mauriHlod
    node.setExtras(next)
  }
}

function computeBounds(highPrims) {
  let minX = Infinity,
    minY = Infinity,
    minZ = Infinity
  let maxX = -Infinity,
    maxY = -Infinity,
    maxZ = -Infinity
  for (const p of highPrims) {
    const v = p.vertices
    for (let i = 0; i < v.length; i += VERTEX_FLOATS) {
      const x = v[i],
        y = v[i + 1],
        z = v[i + 2]
      if (x < minX) minX = x
      if (y < minY) minY = y
      if (z < minZ) minZ = z
      if (x > maxX) maxX = x
      if (y > maxY) maxY = y
      if (z > maxZ) maxZ = z
    }
  }
  return {
    center: [(minX + maxX) * 0.5, (minY + maxY) * 0.5, (minZ + maxZ) * 0.5],
    radius: Math.hypot(maxX - minX, maxY - minY, maxZ - minZ) * 0.5,
  }
}

function normalizeMergeSmall(option) {
  if (option === undefined || option === null || option === false) return null
  if (option === true) return {maxTriangles: 1500, span: 3}
  if (typeof option !== 'object' || Array.isArray(option)) {
    throw TypeError('Expected mergeSmall boolean or options object')
  }
  const maxTriangles = option.maxTriangles ?? 1500
  const span = option.span ?? 3
  if (!Number.isSafeInteger(maxTriangles) || maxTriangles < 0) {
    throw RangeError('Expected a non-negative safe integer mergeSmall.maxTriangles')
  }
  if (!Number.isSafeInteger(span) || span < 1) {
    throw RangeError('Expected a positive safe integer mergeSmall.span')
  }
  if (maxTriangles === 0 || span === 1) return null
  return {maxTriangles, span}
}

function bucketAttrSignature(bucket) {
  return (bucket.hasUv0 ? 1 : 0) | (bucket.hasColor ? 2 : 0) | (bucket.hasUv1 ? 4 : 0)
}

function isBlendedMaterial(material) {
  return Boolean(material && material.getAlphaMode?.() === 'BLEND')
}

function bucketStats(bucket) {
  let vertexCount = 0
  let indexCount = 0
  for (const chunk of bucket.chunks) {
    vertexCount += chunk.vertexCount
    indexCount += chunk.indices.length
  }
  return {
    vertexCount,
    indexCount,
    triangles: indexCount / 3,
  }
}

function groupName(group) {
  return group.merged
    ? `${group.kind}_s${group.span}_${group.cx}_${group.cz}`
    : `${group.kind}_${group.cx}_${group.cz}`
}

function consolidateSmallBuckets(groups, matOrder, {maxTriangles, span}) {
  const matRank = (material) => matOrder.get(material) ?? Number.MAX_SAFE_INTEGER
  const superCells = new Map()
  for (const group of groups.values()) {
    const sx = Math.floor(group.cx / span) || 0
    const sz = Math.floor(group.cz / span) || 0
    const key = `${group.kind}:${group.span}:${sx},${sz}`
    let entry = superCells.get(key)
    if (!entry) {
      entry = {kind: group.kind, span: group.span, sx, sz, groups: []}
      superCells.set(key, entry)
    }
    entry.groups.push(group)
  }

  const orderedSupers = [...superCells.values()].sort(
    (a, b) => KIND_ORDER[a.kind] - KIND_ORDER[b.kind] || a.span - b.span || a.sx - b.sx || a.sz - b.sz,
  )

  const outGroups = []
  for (const cell of orderedSupers) {
    cell.groups.sort((a, b) => a.cx - b.cx || a.cz - b.cz)
    if (cell.groups.length < 2) {
      outGroups.push(...cell.groups)
      continue
    }

    const clusters = new Map()
    for (const group of cell.groups) {
      for (const [bucketKey, bucket] of group.buckets) {
        if (isBlendedMaterial(bucket.material)) continue
        const stats = bucketStats(bucket)
        if (stats.triangles > maxTriangles) continue
        const sig = bucketAttrSignature(bucket)
        let byMat = clusters.get(bucket.material)
        if (!byMat) {
          byMat = new Map()
          clusters.set(bucket.material, byMat)
        }
        let list = byMat.get(sig)
        if (!list) {
          list = []
          byMat.set(sig, list)
        }
        list.push({group, bucketKey, bucket, ...stats})
      }
    }

    const orderedMaterials = [...clusters.keys()].sort((a, b) => matRank(a) - matRank(b))
    const superBuckets = new Map()
    let superBytes = 8
    let superPrims = 0

    for (const material of orderedMaterials) {
      const byMat = clusters.get(material)
      const orderedSigs = [...byMat.keys()].sort((a, b) => a - b)
      for (const sig of orderedSigs) {
        const candidates = byMat.get(sig)
        if (candidates.length < 2) continue
        if (superPrims >= MAX_PAGE_PRIMITIVES) continue

        let dataBytes = 0
        const chosen = []
        for (const cand of candidates) {
          const candBytes = cand.vertexCount * VERTEX_STRIDE + cand.indexCount * 4
          if (superBytes + 8 + dataBytes + candBytes > MAX_PAGE_BYTES) continue
          dataBytes += candBytes
          chosen.push(cand)
        }
        if (chosen.length < 2) continue

        const merged = {
          material,
          hasUv0: Boolean(sig & 1),
          hasColor: Boolean(sig & 2),
          hasUv1: Boolean(sig & 4),
          chunks: [],
        }
        for (const cand of chosen) {
          cand.group.buckets.delete(cand.bucketKey)
          merged.chunks.push(...cand.bucket.chunks)
        }
        superBuckets.set(superPrims, merged)
        superBytes += 8 + dataBytes
        superPrims++
      }
    }

    for (const group of cell.groups) {
      if (group.buckets.size > 0) outGroups.push(group)
    }
    if (superBuckets.size > 0) {
      outGroups.push({
        kind: cell.kind,
        span: cell.span * span,
        cx: cell.sx,
        cz: cell.sz,
        merged: true,
        buckets: superBuckets,
      })
    }
  }

  return outGroups
}

export async function packScene(
  inputPath,
  outputStem,
  {cellSize = 40, classify, textureNode = 'road', previewSize = 1024, mergeSmall = false} = {},
) {
  if (typeof inputPath !== 'string' || !inputPath) throw TypeError('Expected inputPath')
  if (typeof outputStem !== 'string' || !outputStem) throw TypeError('Expected outputStem')
  if (typeof cellSize !== 'function' && !(Number.isFinite(cellSize) && cellSize > 0))
    throw RangeError('Expected a finite positive cellSize')
  if (typeof classify !== 'function') throw TypeError('Expected classify function')
  if (typeof textureNode !== 'string' || !textureNode) throw TypeError('Expected textureNode name')
  if (!Number.isSafeInteger(previewSize) || previewSize < 1)
    throw RangeError('Expected a positive safe integer previewSize')
  const mergeConfig = normalizeMergeSmall(mergeSmall)

  await MeshoptSimplifier.ready

  const io = new NodeIO()
    .registerExtensions([KHRMaterialsUnlit, KHRMaterialsClearcoat])
    .setLogger(new Logger(Logger.Verbosity.SILENT))
  const doc = await io.read(inputPath)
  doc.setLogger(new Logger(Logger.Verbosity.SILENT))

  const root = doc.getRoot()
  const scene = root.getDefaultScene() ?? root.listScenes()[0]
  if (!scene) throw Error('GLB has no scene')

  const buffer = root.listBuffers()[0] ?? doc.createBuffer()
  const matOrder = new Map(root.listMaterials().map((m, i) => [m, i]))
  const sceneNodes = scene.listChildren()
  const decisions = sceneNodes.map((node) => {
    const kind = classify(node)
    if (kind !== 'keep' && kind !== 'drop' && node.listChildren().length)
      throw Error('Flatten nested geometry before grouping')
    if (!['keep', 'drop', 'split', 'object', 'foliage'].includes(kind))
      throw Error(`Unknown node classification "${kind}" for node "${node.getName()}"`)
    return {node, kind}
  })

  // Replace the target texture in-place before removing grouped nodes so all
  // surviving materials referencing it reuse the preview image.
  const texMatch =
    decisions.find((d) => d.kind !== 'drop' && d.node.getName() === textureNode) ??
    decisions.find((d) => d.node.getName() === textureNode)
  if (!texMatch) throw Error(`Texture node "${textureNode}" not found`)
  const texFirstPrim = texMatch.node.getMesh()?.listPrimitives()[0]
  const texTarget = texFirstPrim?.getMaterial()?.getBaseColorTexture()
  if (!texTarget) throw Error(`Texture node "${textureNode}" first primitive has no baseColorTexture`)
  const origImage = texTarget.getImage()
  if (!origImage || !origImage.byteLength) throw Error(`Texture on "${textureNode}" has no image bytes`)
  const texPacked = await texturePages(origImage, {previewSize})
  texTarget.setImage(texPacked.preview).setMimeType('image/png')

  const groups = new Map()
  const addToGroup = (kind, cx, cz, extracted, indices, span) => {
    const key = `${kind}:${span}:${cx},${cz}`
    let group = groups.get(key)
    if (!group) {
      group = {kind, span, cx, cz, merged: false, buckets: new Map()}
      groups.set(key, group)
    }
    let bucket = group.buckets.get(extracted.material)
    if (!bucket) {
      bucket = {
        material: extracted.material,
        hasUv0: false,
        hasColor: false,
        hasUv1: false,
        chunks: [],
      }
      group.buckets.set(extracted.material, bucket)
    }
    bucket.hasUv0 ||= extracted.hasUv0
    bucket.hasColor ||= extracted.hasColor
    bucket.hasUv1 ||= extracted.hasUv1
    bucket.chunks.push(compactIndexed(extracted.vertices, indices))
  }

  for (const {node, kind} of decisions) {
    if (kind === 'keep') continue
    if (kind === 'drop') {
      stripHlodExtras(node)
      node.dispose()
      continue
    }
    const mesh = node.getMesh()
    if (!mesh) continue
    if (node.getSkin()) throw Error(`Skinned node "${node.getName()}" cannot be grouped`)
    const span = typeof cellSize === 'function' ? cellSize(node) : cellSize
    if (!Number.isFinite(span) || span <= 0) throw RangeError('Invalid group span')
    const world = node.getWorldMatrix()
    const extractedPrims = mesh.listPrimitives().map((p) => extractPrimitive(p, world))
    if (!extractedPrims.length) {
      stripHlodExtras(node)
      node.dispose()
      continue
    }

    if (kind === 'split') {
      for (const ext of extractedPrims) {
        for (const cell of splitCells(ext.positions, ext.indices, span)) {
          addToGroup('split', cell.x, cell.z, ext, cell.indices, span)
        }
      }
    } else {
      let minX = Infinity,
        minZ = Infinity
      let maxX = -Infinity,
        maxZ = -Infinity
      for (const ext of extractedPrims) {
        const p = ext.positions
        for (let i = 0; i < p.length; i += 3) {
          const x = p[i],
            z = p[i + 2]
          if (x < minX) minX = x
          if (z < minZ) minZ = z
          if (x > maxX) maxX = x
          if (z > maxZ) maxZ = z
        }
      }
      const cx = Math.floor(((minX + maxX) * 0.5) / span)
      const cz = Math.floor(((minZ + maxZ) * 0.5) / span)
      for (const ext of extractedPrims) {
        addToGroup(kind, cx, cz, ext, ext.indices, span)
      }
    }

    stripHlodExtras(node)
    node.dispose()
  }

  const grouped = mergeConfig ? consolidateSmallBuckets(groups, matOrder, mergeConfig) : [...groups.values()]
  const orderedGroups = grouped.sort(
    (a, b) =>
      KIND_ORDER[a.kind] - KIND_ORDER[b.kind] ||
      (a.merged ? 1 : 0) - (b.merged ? 1 : 0) ||
      a.span - b.span ||
      a.cx - b.cx ||
      a.cz - b.cz,
  )

  const matRank = (material) => matOrder.get(material) ?? Number.MAX_SAFE_INTEGER
  const usedNames = new Set()
  const uniqueName = (base) => {
    if (!usedNames.has(base)) {
      usedNames.add(base)
      return base
    }
    let n = 1
    while (usedNames.has(`${base}_${n}`)) n++
    const name = `${base}_${n}`
    usedNames.add(name)
    return name
  }

  const pendingGeometry = []
  for (const group of orderedGroups) {
    const bucketList = [...group.buckets.values()].sort(
      (a, b) =>
        matRank(a.material) - matRank(b.material) || bucketAttrSignature(a) - bucketAttrSignature(b),
    )
    const name = uniqueName(groupName(group))
    const mesh = doc.createMesh(name)
    const highPrims = []
    let triangles = 0
    let coarseTriangles = 0
    let gpuBytes = 0, depthBytes = 0, depthParts = 0

    for (const bucket of bucketList) {
      const high = mergeChunks(bucket.chunks)
      const triCount = high.indices.length / 3
      const coarseIdx =
        triCount <= TINY_TRIANGLES
          ? high.indices
          : proxyIndices(MeshoptSimplifier, high.vertices, high.indices, PROXY_RATIO, {
              foliage: group.kind === 'foliage',
            })
      const validCoarseIdx =
        coarseIdx instanceof Uint32Array &&
        coarseIdx.length >= 3 &&
        coarseIdx.length % 3 === 0 &&
        coarseIdx.length <= high.indices.length * 0.9
          ? coarseIdx
          : high.indices
      const coarse = validCoarseIdx === high.indices ? high : compactIndexed(high.vertices, validCoarseIdx)

      mesh.addPrimitive(createCoarsePrimitive(doc, buffer, coarse, bucket))
      highPrims.push(high)
      triangles += triCount
      coarseTriangles += coarse.indices.length / 3
      gpuBytes += high.vertexCount * GPU_VERTEX_BYTES + 4 * high.indices.length
      // A primitive without a material uses the glTF opaque default.
      if ((bucket.material?.getAlphaMode() ?? 'OPAQUE') === 'OPAQUE' &&
          bucket.material?.getExtras().contactCutout !== true) {
        depthBytes += high.vertexCount * 12 + 4 * high.indices.length
        depthParts++
      }
    }

    // Upper bound including the optional compact depth draw in the renderer.
    if (depthParts >= 2) gpuBytes += depthBytes
    scene.addChild(doc.createNode(name).setMesh(mesh))

    // A coarse mesh must always be refinable to its original triangles.
    if (coarseTriangles < triangles) {
      const rawPage = encodeMeshPage(highPrims)
      const gzPage = gzipSync(rawPage)
      const bounds = computeBounds(highPrims)
      pendingGeometry.push({
        mesh,
        bucketList,
        center: bounds.center,
        radius: bounds.radius,
        rawSize: rawPage.byteLength,
        gzPage,
        triangles,
        coarseTriangles,
        gpuBytes,
      })
    }
  }

  await doc.transform(
    prune({
      keepAttributes: true,
      keepSolidTextures: true,
      keepExtras: true,
      keepLeaves: true,
    }),
  )

  const rootBytes = Buffer.from(await io.writeBinary(doc))
  const {json: finalJson, bin: finalBin} = parseGlbChunks(rootBytes)

  const finalMeshes = root.listMeshes()
  const meshFirst = []
  let primOffset = 0
  for (const m of finalJson.meshes ?? []) {
    meshFirst.push(primOffset)
    primOffset += m.primitives?.length ?? 0
  }

  const finalMaterials = root.listMaterials()
  const finalMatIndex = new Map(finalMaterials.map((m, i) => [m, i]))
  const finalMeshIndex = new Map(finalMeshes.map((m, i) => [m, i]))

  const previewBuf = Buffer.from(
    texPacked.preview.buffer,
    texPacked.preview.byteOffset,
    texPacked.preview.byteLength,
  )
  const previewImageIndices = new Set()
  for (let i = 0; i < (finalJson.images?.length ?? 0); i++) {
    const bvIdx = finalJson.images[i].bufferView
    if (bvIdx === undefined) continue
    const bv = finalJson.bufferViews?.[bvIdx]
    if (!bv) continue
    const start = bv.byteOffset ?? 0
    const slice = finalBin.subarray(start, start + bv.byteLength)
    if (slice.length === previewBuf.length && slice.equals(previewBuf)) {
      previewImageIndices.add(i)
    }
  }
  if (!previewImageIndices.size) throw Error('Preview image not found in final GLB')

  const textures = finalJson.textures ?? []
  const textureMaterials = []
  for (let i = 0; i < (finalJson.materials?.length ?? 0); i++) {
    const base = finalJson.materials[i].pbrMetallicRoughness?.baseColorTexture
    if (base && previewImageIndices.has(textures[base.index]?.source)) {
      textureMaterials.push(i)
    }
  }

  if (rootBytes.byteLength > 64 * 1024 * 1024) throw Error('Virtual scene root exceeds 64 MiB')
  const chunks = [gzipSync(rootBytes)]
  let cursor = chunks[0].byteLength

  const geometry = pendingGeometry.map((entry, id) => {
    const meshIdx = finalMeshIndex.get(entry.mesh)
    if (meshIdx === undefined) throw Error('Grouped mesh missing from final GLB')
    const jsonMesh = finalJson.meshes?.[meshIdx]
    if (!jsonMesh || jsonMesh.primitives.length !== entry.bucketList.length)
      throw Error('Grouped mesh primitive count mismatch in final GLB')
    for (let k = 0; k < entry.bucketList.length; k++) {
      const mat = entry.bucketList[k].material
      if (mat && jsonMesh.primitives[k].material !== finalMatIndex.get(mat))
        throw Error('Grouped mesh material order mismatch in final GLB')
    }
    const offset = cursor
    const length = entry.gzPage.byteLength
    chunks.push(entry.gzPage)
    cursor += length
    return {
      id,
      center: entry.center,
      radius: entry.radius,
      first: meshFirst[meshIdx],
      count: entry.bucketList.length,
      offset,
      length,
      rawSize: entry.rawSize,
      triangles: entry.triangles,
      coarseTriangles: entry.coarseTriangles,
      gpuBytes: entry.gpuBytes,
    }
  })

  const texturePageEntries = texPacked.pages.map((page, id) => {
    const buf = Buffer.isBuffer(page) ? page : Buffer.from(page.buffer, page.byteOffset, page.byteLength)
    const offset = cursor
    const length = buf.byteLength
    const rawSize = 260 * 260 * 4
    chunks.push(buf)
    cursor += length
    return {id, offset, length, rawSize}
  })

  if (geometry.length > 256) throw Error('Scene exceeds 256 geometry pages, increase cell size')
  const manifest = {
    version: 1,
    bytes: cursor,
    root: {offset: 0, length: chunks[0].byteLength, rawSize: rootBytes.length},
    geometry,
    texture: {
      width: texPacked.width,
      height: texPacked.height,
      materials: textureMaterials,
      pages: texturePageEntries,
    },
  }

  await mkdir(dirname(outputStem), {recursive: true})
  await writeFile(outputStem + '.bin', Buffer.concat(chunks))
  await writeFile(outputStem + '.json', JSON.stringify(manifest, null, 2) + '\n')
  return manifest
}
