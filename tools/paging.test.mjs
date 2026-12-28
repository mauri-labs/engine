import test from 'node:test'
import assert from 'node:assert/strict'
import {tileImage} from './tile-image.mjs'
import {splitCells} from './split-cells.mjs'
import {pagePool} from '../web/geometry/page-pool.mjs'
import {rankPages} from '../web/geometry/rank-pages.mjs'
test('tiles clamp gutters to the image, never across atlas neighbors', () => {
  const data = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
  const r = tileImage(data, 3, 1, 2, 1)
  assert.equal(r.length, 2)
  assert.equal(r[0].length, 64)
  assert.deepEqual([r[0][0], r[0][4], r[0][8], r[0][12]], [1, 1, 5, 9])
  assert.equal(r[1][12], 9)
})
test('split preserves triangle indices with negative cells', () => {
  const xyz = new Float32Array([-2, 0, 0, -2, 1, 0, -1, 1, 0, 2, 0, 0, 3, 0, 0, 3, 1, 0])
  const parts = splitCells(xyz, Uint32Array.of(0, 1, 2, 3, 4, 5), 5)
  assert.equal(parts.length, 2)
  assert.deepEqual(parts.flatMap((c) => [...c.indices]).sort(), [0, 1, 2, 3, 4, 5])
})
test('pool handles duplicate priorities and eviction', async () => {
  const events = []
  const pool = pagePool({
    capacity: 1,
    concurrency: 1,
    load: async (k) => k,
    install: (k, val, slot) => events.push(['+', k, slot]),
    remove: (k, slot) => events.push(['-', k, slot]),
  })
  pool.update(['a', 'a', 'b'])
  await pool.idle()
  pool.update(['b'])
  await pool.idle()
  pool.dispose()
  assert.deepEqual(events, [
    ['+', 'a', 0],
    ['-', 'a', 0],
    ['+', 'b', 0],
    ['-', 'b', 0],
  ])
})
test('near pages rank before far pages', () => {
  const q = rankPages(
    [
      {id: 1, center: [0, 0, -60], radius: 1},
      {id: 2, center: [0, 0, -4], radius: 1},
    ],
    {eye: [0, 0, 0], target: [0, 0, -1], fov: 60},
    720,
    {minPixels: 1},
  )
  assert.deepEqual(q, [2, 1])
})

import {Document, NodeIO} from '@gltf-transform/core'
import {readFile, mkdtemp, rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import sharp from 'sharp'
import {packScene} from './virtual-scene.mjs'
import {virtualScene} from '../web/geometry/virtual.mjs'

test('switching camera during an outstanding page cancels and never installs stale data', async () => {
  const events = []
  let release
  const pool = pagePool({
    capacity: 1,
    concurrency: 1,
    load: (id, signal) =>
      id === 0
        ? new Promise((resolve) => {
            release = () => {
              assert.ok(signal.aborted)
              resolve(0)
            }
          })
        : id,
    install: (id) => events.push(id),
    remove: (id) => events.push('drop' + id),
  })
  pool.update([0])
  await Promise.resolve()
  pool.update([1])
  release()
  await pool.idle()
  pool.dispose()
  assert.deepEqual(events, [1, 'drop1'])
})

test('packed static scene can refine, evict and recover with a missing page', async (t) => {
  const dir = await mkdtemp(tmpdir() + '/scene-')
  t.after(() => rm(dir, {recursive: true, force: true}))
  const doc = new Document(),
    buffer = doc.createBuffer(),
    scene = doc.createScene()
  const attr = (type, data) => doc.createAccessor().setBuffer(buffer).setType(type).setArray(data)
  const pixels = await sharp({create: {width: 512, height: 64, channels: 3, background: '#e5edff'}})
    .png()
    .toBuffer()
  const material = doc
    .createMaterial()
    .setBaseColorTexture(doc.createTexture().setImage(pixels).setMimeType('image/png'))
  const points = [],
    uv = [],
    normals = [],
    indices = []
  for (let i = 0; i < 121; i++) {
    const x = i % 11,
      z = Math.floor(i / 11)
    points.push(x, 0, z)
    uv.push(x / 10, z / 10)
    normals.push(0, 1, 0)
    if (x < 10 && z < 10) indices.push(i, i + 11, i + 1, i + 1, i + 11, i + 12)
  }
  const prim = doc
    .createPrimitive()
    .setAttribute('POSITION', attr('VEC3', Float32Array.from(points)))
    .setAttribute('NORMAL', attr('VEC3', Float32Array.from(normals)))
    .setAttribute('TEXCOORD_0', attr('VEC2', Float32Array.from(uv)))
    .setIndices(attr('SCALAR', Uint16Array.from(indices)))
    .setMaterial(material)
  const mesh = doc.createMesh().addPrimitive(prim)
  scene.addChild(doc.createNode('floor').setMesh(mesh))
  scene.addChild(doc.createNode('slab').setMesh(mesh).setTranslation([-86, 1, 0]))
  const file = dir + '/sample'
  await new NodeIO().write(file + '.glb', doc)
  const m = await packScene(file + '.glb', file, {
    textureNode: 'floor',
    previewSize: 32,
    classify: (n) => (n.getName() === 'floor' ? 'keep' : 'object'),
  })
  assert.equal(m.geometry.length, 1)
  assert.ok(m.geometry[0].coarseTriangles < m.geometry[0].triangles)
  const fileBytes = await readFile(file + '.bin')
  let lost = true,
    whole = false,
    requests = 0
  t.mock.method(globalThis, 'fetch', async (url, opts) => {
    if (url.endsWith('.json')) return Response.json(m)
    requests++
    if (whole) return new Response(fileBytes)
    const [a, b] = opts.headers.Range.slice(6).split('-').map(Number)
    if (lost && a === m.geometry[0].offset) return new Response(null, {status: 503})
    return new Response(fileBytes.subarray(a, b + 1), {
      status: 206,
      headers: {'Content-Range': 'bytes ' + a + '-' + b + '/' + fileBytes.length},
    })
  })
  const calls = []
  const viewer = {
    install_virtual_scene(key, bytes, w, h, side, materials) {
      assert.equal(Buffer.from(bytes).toString('ascii', 0, 4), 'glTF')
      assert.deepEqual([w, h, side, ...materials], [512, 64, 1, 0])
    },
    install_geometry_page(key, first, n, data) {
      assert.equal(Buffer.from(data).readUInt32LE(0), 0x3147504d)
      calls.push(['mesh', first, n])
    },
    remove_geometry_page: () => calls.push('coarse'),
    write_texture_page(key, id, slot, rgba) {
      assert.equal(rgba.length, 260 * 260 * 4)
      calls.push(['tile', id, slot])
    },
    remove_texture_page: () => calls.push('tail'),
  }
  const camera = (x) => ({eye: [x, 10, 5], target: [x, 0, 5], ortho_height: 20})
  const open = () =>
    virtualScene(viewer, 'map', file + '.json', {side: 1, bounds: [-160, -10, 160, 10], onError: () => {}})
  const runtime = await open()
  const jump = async (x) => {
    runtime.update(camera(x), 720)
    await runtime.idle()
  }
  await jump(-80)
  assert.equal(runtime.stats().errors, 1)
  const count = requests
  await jump(-80)
  assert.equal(requests, count)
  assert.equal(runtime.stats().geometry, 0)
  await jump(80)
  lost = false
  await jump(-80)
  assert.equal(runtime.stats().geometry, 1)
  assert.deepEqual(
    calls.find((row) => row[0] === 'mesh'),
    ['mesh', 1, 1],
  )
  assert.deepEqual(
    calls.filter((row) => row[0] === 'tile'),
    [
      ['tile', 0, 0],
      ['tile', 1, 0],
      ['tile', 0, 0],
    ],
  )
  runtime.dispose()
  assert.ok(calls.includes('coarse'))
  whole = true
  const previous = requests
  const local = await open()
  local.update(camera(-80), 720)
  await local.idle()
  assert.equal(requests, previous + 1)
  assert.equal(local.stats().errors, 0)
  local.dispose()
})
