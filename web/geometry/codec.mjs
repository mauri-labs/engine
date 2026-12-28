// Rigid GLB pages. All vertex attributes use the same per-primitive selection
// mask. A refinement carries only the missing rows and replacement topology.
const enc = new TextEncoder(),
  dec = new TextDecoder()
const check = (ok) => {
  if (!ok) throw Error('Invalid rigid mesh page')
}
export const primitives = (doc) => doc.meshes.flatMap((m) => m.primitives)
export const align = (n) => Math.ceil(n / 4) * 4
export function parseGlb(bytes) {
  const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const offset = 28 + v.getUint32(12, true)
  check(
    v.getUint32(0, true) === 0x46546c67 &&
      v.getUint32(4, true) === 2 &&
      v.getUint32(8, true) === bytes.length &&
      v.getUint32(16, true) === 0x4e4f534a &&
      v.getUint32(offset - 4, true) === 0x004e4942 &&
      v.getUint32(offset - 8, true) === bytes.length - offset,
  )
  const doc = JSON.parse(dec.decode(bytes.subarray(20, offset - 8)))
  check(doc.buffers.length === 1 && !doc.buffers[0].uri && !doc.skins?.length && !doc.animations?.length)
  return {doc, bin: bytes.subarray(offset)}
}
export function glbWriter(doc) {
  const parts = []
  let n = 0
  doc.bufferViews = []
  function add(bytes, target) {
    check(bytes.length > 0)
    const index = doc.bufferViews.push({buffer: 0, byteOffset: n, byteLength: bytes.byteLength, target}) - 1
    parts.push(bytes)
    n += align(bytes.byteLength)
    return index
  }
  function finish() {
    doc.buffers = [{byteLength: n}]
    const json = enc.encode(JSON.stringify(doc)),
      start = 28 + align(json.length)
    const result = new Uint8Array(start + n),
      v = new DataView(result.buffer)
    ;[0x46546c67, 2, result.length, start - 28, 0x4e4f534a].forEach((a, i) => v.setUint32(i * 4, a, true))
    result.fill(32, 20, start - 8)
    result.set(json, 20)
    v.setUint32(start - 8, n, true)
    v.setUint32(start - 4, 0x004e4942, true)
    parts.forEach((bytes, i) => result.set(bytes, start + doc.bufferViews[i].byteOffset))
    return result
  }
  return {add, finish}
}
export function viewBytes({doc, bin}, i) {
  const view = doc.bufferViews[i],
    start = view.byteOffset || 0
  check(view.buffer === 0 && start >= 0 && view.byteLength > 0 && start + view.byteLength <= bin.length)
  return bin.subarray(start, start + view.byteLength)
}
export function stride(a) {
  const n =
    {SCALAR: 1, VEC2: 2, VEC3: 3, VEC4: 4}[a.type] * {5121: 1, 5123: 2, 5125: 4, 5126: 4}[a.componentType]
  check(n > 0 && !a.sparse && a.count > 0)
  return n
}
export function rows(src, i) {
  const a = src.doc.accessors[i],
    view = src.doc.bufferViews[a.bufferView],
    raw = viewBytes(src, a.bufferView)
  const size = stride(a),
    step = view.byteStride || size,
    offset = a.byteOffset || 0
  check(offset >= 0 && step >= size && offset + (a.count - 1) * step + size <= raw.length)
  if (step === size) return raw.subarray(offset, offset + a.count * size)
  const out = new Uint8Array(a.count * size)
  for (let k = 0; k < a.count; k++) out.set(raw.subarray(offset + k * step, offset + k * step + size), k * size)
  return out
}
export function readTriangles(src, p) {
  check((p.mode ?? 4) === 4 && !p.targets && p.indices != null && p.attributes.POSITION != null)
  const type = src.doc.accessors[p.indices].componentType
  const C = {5121: Uint8Array, 5123: Uint16Array, 5125: Uint32Array}[type]
  const b = rows(src, p.indices)
  check(C && b.byteLength % (C.BYTES_PER_ELEMENT * 3) === 0)
  return Uint32Array.from(new C(b.buffer, b.byteOffset, b.byteLength / C.BYTES_PER_ELEMENT))
}
export function floatRows(src, i) {
  const b = rows(src, i)
  check(src.doc.accessors[i].componentType === 5126)
  return new Float32Array(b.buffer, b.byteOffset, b.byteLength / 4)
}
export function simplifyInputs(bytes, policy = {}) {
  const src = parseGlb(bytes)
  return primitives(src.doc).map((p) => {
    const positions = floatRows(src, p.attributes.POSITION),
      weights = [],
      inputs = []
    const mat = src.doc.materials?.[p.material] || {}
    const {priority = 1, protect = mat.alphaMode === 'BLEND'} = policy[mat.name] ?? {}
    for (const [name, w] of Object.entries({NORMAL: 0.5, TEXCOORD_0: 1, TEXCOORD_1: 0.65, COLOR_0: 0.25})) {
      const i = p.attributes[name]
      if (i == null) continue
      const ar = floatRows(src, i),
        n = stride(src.doc.accessors[i]) / 4
      check(ar.length === (positions.length / 3) * n)
      inputs.push([ar, n])
      for (let j = 0; j < n; j++) weights.push(w)
    }
    const attributes = new Float32Array((positions.length / 3) * weights.length)
    for (let v = 0, j = 0; v < positions.length / 3; v++)
      for (const [ar, n] of inputs) for (let k = 0; k < n; k++) attributes[j++] = ar[v * n + k]
    return {positions, indices: readTriangles(src, p), attributes, weights, protect, priority}
  })
}
export function concat(parts) {
  const out = new Uint8Array(parts.reduce((s, b) => s + b.byteLength, 0))
  let offset = 0
  for (const b of parts) {
    out.set(b, offset)
    offset += b.byteLength
  }
  return out
}
export function page(meta, parts) {
  const json = enc.encode(JSON.stringify(meta)),
    len = new Uint8Array(4)
  new DataView(len.buffer).setUint32(0, json.length, true)
  return concat([len, json, ...parts])
}
function reader(bytes) {
  let pos = 0
  function take(n) {
    check(Number.isSafeInteger(n) && n >= 0 && pos + n <= bytes.length)
    const offset = pos
    pos += n
    return bytes.subarray(offset, pos)
  }
  const size = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0, true)
  take(4)
  return {meta: JSON.parse(dec.decode(take(size))), take, done: () => check(pos === bytes.length)}
}
export function refine(base, geometry, textures) {
  if (!geometry) return base
  const src = parseGlb(base),
    g = reader(geometry),
    t = textures ? reader(textures) : null
  const doc = g.meta,
    writer = glbWriter(doc)
  for (const p of primitives(doc)) {
    const n = doc.accessors[p.attributes.POSITION].count
    const mask = g.take(Math.ceil(n / 8))
    for (const i of Object.values(p.attributes)) {
      const a = doc.accessors[i],
        w = stride(a),
        lo = rows(src, i)
      check(a.count === n && lo.length % w === 0)
      const more = g.take(n * w - lo.length),
        out = new Uint8Array(n * w)
      let j = 0,
        k = 0
      for (let r = 0; r < n; r++) {
        const used = mask[r >> 3] & (1 << (r & 7)),
          arr = used ? lo : more
        if (used) for (let c = 0; c < w; c++) out[r * w + c] = arr[j++]
        else for (let c = 0; c < w; c++) out[r * w + c] = arr[k++]
      }
      check(j === lo.length && k === more.length)
      a.bufferView = writer.add(out, 34962)
    }
    const a = doc.accessors[p.indices]
    a.bufferView = writer.add(g.take(a.count * stride(a)), 34963)
  }
  for (const [i, image] of (doc.images || []).entries()) {
    const small = src.doc.images[i],
      full = t?.meta[i]
    if (!full) image.mimeType = small.mimeType
    image.bufferView = writer.add(full ? t.take(full) : viewBytes(src, small.bufferView))
  }
  g.done()
  t?.done()
  return writer.finish()
}

// Merge only compatible opaque primitives within one rigid node. Keep the
// progressive pages untouched so original accessors can still be reconstructed.
export function batchPreview(bytes) {
  const src = parseGlb(bytes),
    doc = structuredClone(src.doc)
  const batches = src.doc.meshes.map((mesh) => {
    const groups = new Map()
    for (const p of mesh.primitives) {
      const names = Object.keys(p.attributes).sort()
      const key =
        p.extensions || p.extras || src.doc.materials?.[p.material]?.alphaMode === 'BLEND'
          ? p
          : JSON.stringify([p.material, names])
      if (!groups.has(key)) groups.set(key, [])
      groups.get(key).push(p)
    }
    return Array.from(groups.values())
  })
  if (!batches.some((list) => list.some((group) => group.length > 1))) return bytes
  const writer = glbWriter(doc)
  doc.accessors = []
  for (const [i, list] of batches.entries()) {
    doc.meshes[i].primitives = list.map((group) => {
      const head = group[0],
        attributes = {}
      let count = 0
      const indices = []
      for (const p of group) {
        const idx = readTriangles(src, p)
        for (const k of idx) indices.push(count + k)
        count += src.doc.accessors[p.attributes.POSITION].count
      }
      for (const name of Object.keys(head.attributes)) {
        const a = {...src.doc.accessors[head.attributes[name]], count}
        const data = concat(group.map((p) => rows(src, p.attributes[name])))
        a.bufferView = writer.add(data, 34962)
        if (name === 'POSITION') {
          for (const bound of ['min', 'max']) {
            const op = bound === 'min' ? Math.min : Math.max
            a[bound] = a[bound].map((_, k) =>
              op(...group.map((p) => src.doc.accessors[p.attributes[name]][bound][k])),
            )
          }
        } else {
          delete a.min
          delete a.max
        }
        attributes[name] = doc.accessors.push(a) - 1
      }
      const idx = count > 65535 ? Uint32Array.from(indices) : Uint16Array.from(indices)
      const index =
        doc.accessors.push({
          type: 'SCALAR',
          componentType: count > 65535 ? 5125 : 5123,
          count: idx.length,
          bufferView: writer.add(new Uint8Array(idx.buffer), 34963),
        }) - 1
      return {...head, attributes, indices: index}
    })
  }
  for (const image of doc.images || []) image.bufferView = writer.add(viewBytes(src, image.bufferView))
  return writer.finish()
}
