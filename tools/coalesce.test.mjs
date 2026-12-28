import test from 'node:test'
import assert from 'node:assert/strict'
import {Document, NodeIO} from '@gltf-transform/core'
import {readFile, mkdtemp, rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {gunzipSync} from 'node:zlib'
import sharp from 'sharp'
import {packScene} from './virtual-scene.mjs'

const MESH_PAGE_MAGIC = 0x3147504d
const VERTEX_FLOATS = 14
const CELL = 4
const PEBBLE = [0.55, 0.42, 0.28, 1]
const ACCENT = [0.15, 0.35, 0.75, 1]

function attr(doc, buffer, type, data) {
  return doc.createAccessor().setBuffer(buffer).setType(type).setArray(data)
}

function addGrid(doc, buffer, scene, {name, material, segs, size, translation}) {
  const points = [],
    uv = [],
    normals = [],
    indices = []
  const n = segs + 1
  for (let i = 0; i < n * n; i++) {
    const x = ((i % n) / segs) * size
    const z = (Math.floor(i / n) / segs) * size
    points.push(x, 0, z)
    uv.push(x / size, z / size)
    normals.push(0, 1, 0)
    const ix = i % n,
      iz = Math.floor(i / n)
    if (ix < segs && iz < segs) indices.push(i, i + n, i + 1, i + 1, i + n, i + n + 1)
  }
  const prim = doc
    .createPrimitive()
    .setAttribute('POSITION', attr(doc, buffer, 'VEC3', Float32Array.from(points)))
    .setAttribute('NORMAL', attr(doc, buffer, 'VEC3', Float32Array.from(normals)))
    .setAttribute('TEXCOORD_0', attr(doc, buffer, 'VEC2', Float32Array.from(uv)))
    .setIndices(attr(doc, buffer, 'SCALAR', Uint16Array.from(indices)))
    .setMaterial(material)
  scene.addChild(doc.createNode(name).setMesh(doc.createMesh(name).addPrimitive(prim)).setTranslation(translation))
  return segs * segs * 2
}

function matKey(material) {
  if (!material) return 'none'
  if (material.getBaseColorTexture()) return 'floor'
  return material
    .getBaseColorFactor()
    .map((v) => v.toFixed(3))
    .join(',')
}

function flattenPrims(doc) {
  const prims = []
  for (const mesh of doc.getRoot().listMeshes()) {
    for (const prim of mesh.listPrimitives()) prims.push(prim)
  }
  return prims
}

function parseMeshPage(raw) {
  assert.ok(raw.byteLength >= 8)
  assert.equal(raw.readUInt32LE(0), MESH_PAGE_MAGIC)
  const count = raw.readUInt32LE(4)
  assert.ok(count >= 1 && count <= 256)
  const prims = []
  let o = 8
  let triangles = 0
  for (let i = 0; i < count; i++) {
    assert.ok(o + 8 <= raw.byteLength)
    const vertexCount = raw.readUInt32LE(o)
    const indexCount = raw.readUInt32LE(o + 4)
    o += 8
    assert.ok(vertexCount > 0 && indexCount >= 3 && indexCount % 3 === 0)
    const vBytes = vertexCount * VERTEX_FLOATS * 4
    const iBytes = indexCount * 4
    assert.ok(o + vBytes + iBytes <= raw.byteLength)
    for (let k = 0; k < vertexCount * VERTEX_FLOATS; k++) {
      assert.ok(Number.isFinite(raw.readFloatLE(o + k * 4)))
    }
    o += vBytes
    for (let k = 0; k < indexCount; k++) {
      assert.ok(raw.readUInt32LE(o + k * 4) < vertexCount)
    }
    o += iBytes
    const tris = indexCount / 3
    prims.push({vertexCount, indexCount, triangles: tris})
    triangles += tris
  }
  assert.equal(o, raw.byteLength)
  return {prims, triangles}
}

function rangeOk(entry, total) {
  assert.ok(Number.isSafeInteger(entry.offset) && entry.offset >= 0)
  assert.ok(Number.isSafeInteger(entry.length) && entry.length > 0)
  assert.ok(entry.offset + entry.length <= total)
}

async function inspectPack(stem) {
  const packed = await readFile(stem + '.bin')
  const manifest = JSON.parse(await readFile(stem + '.json', 'utf8'))
  assert.equal(manifest.version, 1)
  assert.equal(packed.byteLength, manifest.bytes)
  rangeOk(manifest.root, manifest.bytes)
  const root = gunzipSync(packed.subarray(manifest.root.offset, manifest.root.offset + manifest.root.length))
  assert.equal(root.byteLength, manifest.root.rawSize)
  assert.equal(root.toString('ascii', 0, 4), 'glTF')
  const doc = await new NodeIO().readBinary(root)
  const prims = flattenPrims(doc)
  let coarseTriangles = 0
  const materials = new Set()
  for (const prim of prims) {
    const indices = prim.getIndices()
    assert.ok(indices && indices.getCount() % 3 === 0)
    coarseTriangles += indices.getCount() / 3
    const material = prim.getMaterial()
    assert.equal(material.getAlphaMode(), 'OPAQUE')
    materials.add(matKey(material))
  }

  const pages = []
  let cursor = manifest.root.offset + manifest.root.length
  const seen = new Set()
  for (const [id, page] of manifest.geometry.entries()) {
    assert.equal(page.id, id)
    assert.ok(!seen.has(page.id))
    seen.add(page.id)
    rangeOk(page, manifest.bytes)
    assert.equal(page.offset, cursor)
    cursor += page.length
    assert.ok(Array.isArray(page.center) && page.center.length === 3 && page.center.every(Number.isFinite))
    assert.ok(Number.isFinite(page.radius) && page.radius > 0)
    assert.ok(Number.isSafeInteger(page.first) && page.first >= 0)
    assert.ok(Number.isSafeInteger(page.count) && page.count > 0)
    assert.ok(page.first + page.count <= prims.length)
    const raw = gunzipSync(packed.subarray(page.offset, page.offset + page.length))
    assert.equal(raw.byteLength, page.rawSize)
    const decoded = parseMeshPage(raw)
    assert.equal(decoded.prims.length, page.count)
    assert.equal(decoded.triangles, page.triangles)
    let pageCoarse = 0
    for (let i = 0; i < page.count; i++) {
      pageCoarse += prims[page.first + i].getIndices().getCount() / 3
    }
    assert.equal(pageCoarse, page.coarseTriangles)
    assert.ok(page.coarseTriangles < page.triangles)
    pages.push(decoded)
  }

  assert.equal(manifest.texture.pages.length > 0, true)
  const cols = Math.ceil(manifest.texture.width / 256)
  const rows = Math.ceil(manifest.texture.height / 256)
  assert.ok(cols * rows >= manifest.texture.pages.length)
  for (const [id, page] of manifest.texture.pages.entries()) {
    assert.equal(page.id, id)
    rangeOk(page, manifest.bytes)
    assert.equal(page.offset, cursor)
    cursor += page.length
    assert.equal(page.rawSize, 260 * 260 * 4)
    const raw = gunzipSync(packed.subarray(page.offset, page.offset + page.length))
    assert.equal(raw.byteLength, page.rawSize)
  }
  assert.equal(cursor, manifest.bytes)

  const paged = new Set()
  const fullByMaterial = new Map()
  const add = (key, tris) => fullByMaterial.set(key, (fullByMaterial.get(key) ?? 0) + tris)
  for (const [id, page] of manifest.geometry.entries()) {
    for (let i = 0; i < page.count; i++) {
      const index = page.first + i
      assert.ok(!paged.has(index))
      paged.add(index)
      add(matKey(prims[index].getMaterial()), pages[id].prims[i].triangles)
    }
  }
  for (let i = 0; i < prims.length; i++) {
    if (paged.has(i)) continue
    add(matKey(prims[i].getMaterial()), prims[i].getIndices().getCount() / 3)
  }

  const fullTriangles =
    coarseTriangles + manifest.geometry.reduce((sum, page) => sum + page.triangles - page.coarseTriangles, 0)
  return {
    manifest,
    primitives: prims.length,
    coarseTriangles,
    fullTriangles,
    materials,
    fullByMaterial,
  }
}

test('mergeSmall packs fewer primitives while keeping triangles, materials and pages', async (t) => {
  const dir = await mkdtemp(tmpdir() + '/coalesce-')
  t.after(() => rm(dir, {recursive: true, force: true}))
  const doc = new Document(),
    buffer = doc.createBuffer(),
    scene = doc.createScene()
  const pixels = await sharp({create: {width: 64, height: 64, channels: 3, background: '#e5edff'}})
    .png()
    .toBuffer()
  const floorMat = doc
    .createMaterial('floor')
    .setBaseColorTexture(doc.createTexture().setImage(pixels).setMimeType('image/png'))
    .setAlphaMode('OPAQUE')
  const pebbleMat = doc.createMaterial('pebble').setBaseColorFactor(PEBBLE).setAlphaMode('OPAQUE')
  const accentMat = doc.createMaterial('accent').setBaseColorFactor(ACCENT).setAlphaMode('OPAQUE')
  const source = new Map([
    ['floor', 0],
    [PEBBLE.map((v) => v.toFixed(3)).join(','), 0],
    [ACCENT.map((v) => v.toFixed(3)).join(','), 0],
  ])
  const bump = (key, n) => source.set(key, source.get(key) + n)
  bump(
    'floor',
    addGrid(doc, buffer, scene, {
      name: 'floor',
      material: floorMat,
      segs: 8,
      size: 24,
      translation: [0, 0, 0],
    }),
  )
  for (let z = 0; z < 3; z++) {
    for (let x = 0; x < 6; x++) {
      bump(
        PEBBLE.map((v) => v.toFixed(3)).join(','),
        addGrid(doc, buffer, scene, {
          name: `pebble-${x}-${z}`,
          material: pebbleMat,
          segs: 4,
          size: 0.6,
          translation: [x * CELL + 1.7, 1, z * CELL + 1.7],
        }),
      )
    }
  }
  bump(
    ACCENT.map((v) => v.toFixed(3)).join(','),
    addGrid(doc, buffer, scene, {
      name: 'accent-same-cell',
      material: accentMat,
      segs: 4,
      size: 0.6,
      translation: [0.4, 1, 0.4],
    }),
  )
  for (let x = 0; x < 3; x++) {
    bump(
      ACCENT.map((v) => v.toFixed(3)).join(','),
      addGrid(doc, buffer, scene, {
        name: `accent-${x}`,
        material: accentMat,
        segs: 4,
        size: 0.6,
        translation: [x * CELL + 1.7, 1, 4 * CELL + 1.7],
      }),
    )
  }
  const sourceTriangles = [...source.values()].reduce((a, b) => a + b, 0)
  const file = dir + '/sample'
  await new NodeIO().write(file + '.glb', doc)
  const opts = {
    textureNode: 'floor',
    previewSize: 32,
    cellSize: CELL,
    classify: (n) => (n.getName() === 'floor' ? 'keep' : 'object'),
  }
  const baselineManifest = await packScene(file + '.glb', dir + '/base', opts)
  const mergedManifest = await packScene(file + '.glb', dir + '/merged', {
    ...opts,
    mergeSmall: {maxTriangles: 1500, span: 3},
  })
  const baseline = await inspectPack(dir + '/base')
  const merged = await inspectPack(dir + '/merged')
  assert.deepEqual(baseline.manifest, baselineManifest)
  assert.deepEqual(merged.manifest, mergedManifest)
  assert.ok(merged.primitives < baseline.primitives)
  assert.equal(baseline.fullTriangles, sourceTriangles)
  assert.equal(merged.fullTriangles, sourceTriangles)
  assert.deepEqual([...baseline.materials].sort(), ['floor', ...[PEBBLE, ACCENT].map((c) => c.map((v) => v.toFixed(3)).join(','))].sort())
  assert.deepEqual([...merged.materials].sort(), [...baseline.materials].sort())
  for (const [key, tris] of source) {
    assert.equal(baseline.fullByMaterial.get(key), tris)
    assert.equal(merged.fullByMaterial.get(key), tris)
  }
  assert.ok(baseline.manifest.geometry.length > 0)
  assert.ok(merged.manifest.geometry.length > 0)
})
