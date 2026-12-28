// One progressive file, three independently compressed byte ranges. No second
// copy of a preview vertex or unchanged texture is stored in a refinement.
import {gzipSync} from 'node:zlib'
import {createHash} from 'node:crypto'
import sharp from 'sharp'
import {MeshoptSimplifier as opt} from 'meshoptimizer'
import {
  parseGlb,
  glbWriter,
  primitives,
  rows,
  viewBytes,
  stride,
  concat,
  page,
  simplifyInputs,
} from '../web/geometry/codec.mjs'

function previewIndices(p, target) {
  const {positions, indices, attributes, weights} = p
  if (p.protect || target >= indices.length) return indices
  const [result] = weights.length
    ? opt.simplifyWithAttributes(
        indices,
        positions,
        3,
        attributes,
        weights.length,
        weights,
        null,
        target,
        0.1,
        ['Permissive'],
      )
    : opt.simplify(indices, positions, 3, target, 0.1)
  return result.length ? result : indices
}

export async function packGeometry(bytes, {budget, policy = {}, textureSize = 64, extras = {}} = {}) {
  if (!Number.isSafeInteger(budget) || budget <= 0 || !Number.isSafeInteger(textureSize) || textureSize < 1)
    throw Error('Invalid preview budget')
  await opt.ready
  const src = parseGlb(bytes),
    data = simplifyInputs(bytes, policy)
  const full = structuredClone(src.doc)
  full.extras = {...full.extras, ...extras}
  delete full.bufferViews
  for (const a of full.accessors) {
    delete a.byteOffset
    delete a.bufferView
  }
  const base = structuredClone(full),
    writer = glbWriter(base)
  const delta = [],
    images = [],
    sizes = [],
    seen = new Set()
  const weight = (p) => p.indices.length * p.priority
  const reserve = data.reduce((sum, p) => sum + (p.protect ? p.indices.length / 3 : 0), 0)
  const total = data.reduce((sum, p) => sum + (p.protect ? 0 : weight(p)), 0)
  const low = primitives(base)
  for (const [id, p] of primitives(full).entries()) {
    const input = data[id],
      n = input.positions.length / 3
    const target = Math.max(1, Math.round(((budget - reserve) * weight(input)) / (total || 1))) * 3
    const triangles = previewIndices(input, target)
    const mask = new Uint8Array(Math.ceil(n / 8)),
      map = new Uint32Array(n)
    for (const i of triangles) {
      if (i >= n) throw Error('Invalid triangle index')
      mask[i >> 3] |= 1 << (i & 7)
    }
    delta.push(mask)
    let count = 0
    for (let i = 0; i < n; i++) if (mask[i >> 3] & (1 << (i & 7))) map[i] = count++
    for (const i of [...Object.values(p.attributes), p.indices]) {
      if (seen.has(i)) throw Error('Expand shared accessors before packing')
      seen.add(i)
    }
    for (const i of Object.values(p.attributes)) {
      const a = base.accessors[i],
        w = stride(a),
        raw = rows(src, i)
      if (a.count !== n) throw Error('Mismatched attributes')
      const reduced = new Uint8Array(count * w),
        extra = new Uint8Array((n - count) * w)
      let u = 0,
        v = 0
      for (let k = 0; k < n; k++) {
        if (mask[k >> 3] & (1 << (k & 7))) for (let j = 0; j < w; j++) reduced[u++] = raw[k * w + j]
        else for (let j = 0; j < w; j++) extra[v++] = raw[k * w + j]
      }
      delta.push(extra)
      a.count = count
      a.bufferView = writer.add(reduced, 34962)
      if (i === p.attributes.POSITION) {
        a.min = [Infinity, Infinity, Infinity]
        a.max = [-Infinity, -Infinity, -Infinity]
        const xyz = new Float32Array(reduced.buffer)
        for (let j = 0; j < xyz.length; j++) {
          const k = j % 3
          a.min[k] = Math.min(a.min[k], xyz[j])
          a.max[k] = Math.max(a.max[k], xyz[j])
        }
      } else {
        delete a.min
        delete a.max
      }
    }
    const a = base.accessors[low[id].indices],
      I = count > 65535 ? Uint32Array : Uint16Array
    const indices = I.from(triangles, (i) => map[i])
    a.componentType = I === Uint32Array ? 5125 : 5123
    a.count = indices.length
    delete a.min
    delete a.max
    a.bufferView = writer.add(new Uint8Array(indices.buffer), 34963)
    delta.push(rows(src, p.indices))
  }
  if (seen.size !== full.accessors.length) throw Error('Unreferenced accessor in rigid mesh')
  for (const image of base.images || []) {
    const original = viewBytes(src, image.bufferView)
    let preview = original
    const input = sharp(original)
    const {width, height} = await input.metadata()
    if (Math.max(width, height) > textureSize) {
      const small = await input.resize(textureSize, textureSize, {fit: 'inside'}).png().toBuffer()
      if (small.length < original.length) {
        preview = small
        image.mimeType = 'image/png'
        images.push(original)
      }
    }
    sizes.push(preview === original ? 0 : original.length)
    image.bufferView = writer.add(preview)
  }
  const raw = [writer.finish(), page(full, delta)]
  if (images.length) raw.push(page(sizes, images))
  const pages = raw.map((b) => gzipSync(b, {level: 5}))
  const dataBytes = concat(pages)
  const hash = createHash('sha256').update(dataBytes).digest('hex')
  return {data: dataBytes, descriptor: {hash, sizes: pages.map((b) => b.length), raw: raw.map((b) => b.length)}}
}
