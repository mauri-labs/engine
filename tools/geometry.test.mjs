import {test} from 'node:test'
import assert from 'node:assert/strict'
import {Document, NodeIO} from '@gltf-transform/core'
import {MeshoptSimplifier as opt} from 'meshoptimizer'
import {packGeometry} from './geometry-pack.mjs'
import {buildHierarchy} from '../web/geometry/hierarchy.mjs'
import {buildLevels, unpackLevels} from '../web/geometry/levels.mjs'
import {parseGlb, rows, viewBytes} from '../web/geometry/codec.mjs'
import {decodePages} from '../web/geometry/decode.mjs'
import {rangeBytes} from '../web/geometry/range.mjs'
import {geometryRuntime} from '../web/geometry/runtime.mjs'
import {geometryCache} from '../web/geometry/cache.mjs'
import {persistentGeometry} from '../web/geometry/persistent.mjs'
import sharp from 'sharp'
const matrix = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]
const part = {
  matrix,
  material: 'stone',
  indices: Uint32Array.of(0, 1, 2),
  positions: Float32Array.of(0, 0, 0, 1, 0, 0, 0, 1, 0),
  normals: Float32Array.of(0, 0, 1, 0, 0, 1, 0, 0, 1),
}
test('static cluster keeps material, reflected winding, dynamic objects and exclusivity', () => {
  const items = [
    {id: 'A', center: [1, 0, 1], radius: 2, parts: [part]},
    {id: 'B', center: [2, 0, 1], radius: 2, parts: [{...part, matrix: [-1, ...matrix.slice(1)]}]},
    {id: 'C', dynamic: true},
  ]
  const h = buildHierarchy(items, {cellSize: 10})
  const near = h.select({eye: [2, 0, 3], height: 720, fovY: 1})
  assert.deepEqual(near.ids, ['A', 'B', 'C'])
  assert.equal(near.proxies.length, 0)
  const far = h.select({eye: [0, 2, 250], height: 720, fovY: 1})
  assert.deepEqual(far.ids, ['C'])
  assert.equal(far.proxies.length, 1)
  assert.deepEqual([...far.proxies[0].parts[0].indices], [0, 1, 2, 3, 5, 4])
  assert.throws(() => buildHierarchy([...items, items[0]], {cellSize: 10}))
})
test('206 validates total, range, body length, 200 never admits an oversized file', async () => {
  for (const [range, b] of [
    ['bytes 1-2/2', [1, 2]],
    ['bytes 0-1/3', [1, 2]],
    ['bytes 1-2/3', [1]],
    ['bytes 1-2/3', [1, 2, 3]],
  ]) {
    const fetcher = async () =>
      new Response(Uint8Array.from(b), {status: 206, headers: {'Content-Range': range}})
    await assert.rejects(rangeBytes('a', 1, 3, {fetcher}))
  }
  await assert.rejects(rangeBytes('a', 1, 3, {total: 3, fetcher: async () => new Response(new Uint8Array(4))}))
})
test('invalidated and failed requests cannot replace the current cache entry', async () => {
  const mem = geometryCache({maxBytes: 6})
  const delayed = Promise.withResolvers()
  const first = mem.get('a', () => delayed.promise)
  mem.delete('a')
  await mem.get('a', async () => Uint8Array.of(2))
  delayed.resolve(Uint8Array.of(1))
  await first
  assert.deepEqual([...(await mem.get('a', () => assert.fail()))], [2])
  await assert.rejects(
    mem.get('b', async () => {
      throw Error('offline')
    }),
  )
  assert.equal((await mem.get('b', async () => new Uint8Array(8))).length, 8)
  assert.equal(mem.bytes, 1)
  const cache = persistentGeometry({indexedDB: null, maxBytes: 1})
  await cache.write('k', Uint8Array.of(42))
  assert.equal(await cache.read('k'), null)
})
async function fixture() {
  const doc = new Document(),
    buf = doc.createBuffer()
  const positions = [],
    normals = [],
    indices = []
  for (let y = 0; y <= 10; y++)
    for (let x = 0; x <= 10; x++) {
      positions.push(x, y, 0)
      normals.push(0, 0, 1)
      if (x < 10 && y < 10) {
        const k = y * 11 + x
        indices.push(k, k + 1, k + 11, k + 11, k + 1, k + 12)
      }
    }
  const attr = (ar, type) => doc.createAccessor().setType(type).setArray(ar).setBuffer(buf)
  const image = await sharp({create: {width: 128, height: 128, channels: 3, background: 'red'}})
    .png()
    .toBuffer()
  const tex = doc.createTexture().setImage(image).setMimeType('image/png')
  const prim = doc
    .createPrimitive()
    .setAttribute('POSITION', attr(new Float32Array(positions), 'VEC3'))
    .setAttribute('NORMAL', attr(new Float32Array(normals), 'VEC3'))
    .setAttribute('TEXCOORD_0', attr(new Float32Array(242), 'VEC2'))
    .setIndices(attr(new Uint16Array(indices), 'SCALAR'))
    .setMaterial(doc.createMaterial('solid').setBaseColorTexture(tex))
  doc.createScene().addChild(doc.createNode().setMesh(doc.createMesh().addPrimitive(prim)))
  return new NodeIO().writeBinary(doc)
}
test('preview + geometry + texture pages recover every row and only request missing ranges', async () => {
  const input = await fixture(),
    {data, descriptor} = await packGeometry(input, {budget: 40, textureSize: 8})
  assert.equal(descriptor.sizes.length, 3)
  const ranges = []
  const fetcher = async (url, {headers}) => {
    const [, a, b] = headers.Range.match(/bytes=(\d+)-(\d+)/).map(Number)
    ranges.push([a, b])
    return new Response(data.slice(a, b + 1), {
      status: 206,
      headers: {'Content-Range': 'bytes ' + a + '-' + b + '/' + data.length},
    })
  }
  const rt = geometryRuntime({}, {fetcher})
  const lo = parseGlb(await rt.read('file', descriptor, 0))
  const mid = parseGlb(await rt.read('file', descriptor, 1))
  const full = parseGlb(await rt.read('file', descriptor, 2))
  assert.equal(ranges.length, 3)
  assert.equal(rt.stats().bytes, data.length)
  const source = parseGlb(input)
  for (const i of source.doc.accessors.keys()) assert.deepEqual(rows(full, i), rows(source, i))
  const texture = (src) => viewBytes(src, src.doc.images[0].bufferView)
  assert.deepEqual(texture(lo), texture(mid))
  assert.deepEqual(texture(source), texture(full))
  const pos = lo.doc.meshes[0].primitives[0].attributes.POSITION
  assert.ok(rows(lo, pos).length < rows(mid, pos).length)
  await assert.rejects(decodePages([data.subarray(0, descriptor.sizes[0])], [1]))
  rt.close()
})
test('real simplification chain preserves locked parts and reusable original indices', async () => {
  const input = await fixture()
  await opt.ready
  const [a, b] = unpackLevels(buildLevels(opt, input, [100, 25], {}), 2)
  assert.ok(a[0] < 600 && b[0] < a[0] && b[0] > 0)
  assert.ok([...a.subarray(1)].every((i) => i < 121))
  const [c] = unpackLevels(buildLevels(opt, input, [1], {solid: {protect: true}}), 1)
  assert.deepEqual([...c], [0])
  assert.throws(() => unpackLevels(new Uint8Array(4), 1))
})
test('released jobs do not install after another active key takes their place', async () => {
  const {data, descriptor} = await packGeometry(await fixture(), {budget: 45})
  const viewer = {
    install_index_lod() {
      assert.fail('stale installation')
    },
  }
  let downloads = 0
  const rt = geometryRuntime(viewer, {
    fetcher: async () => {
      downloads++
      return new Response(data)
    },
  })
  const [a, b] = await Promise.all([rt.read('m', descriptor, 0), rt.read('m', descriptor, 0)])
  assert.equal(downloads, 1)
  assert.deepEqual(a, b)
  const pending = rt.prepare('a', a, {hash: 'local', budgets: [8]})
  rt.release('a')
  assert.equal(await pending, false)
  assert.deepEqual(rt.stats().levels, {})
  rt.close()
})
