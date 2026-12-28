import test from 'node:test'
import assert from 'node:assert/strict'
import {generateKeyPairSync, createHash} from 'node:crypto'
import {mkdtemp, mkdir, writeFile, readFile, readdir, rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join, dirname} from 'node:path'
import {buildPackage, verifyPackage, diffPackages} from './content-pack.mjs'

const MATERIAL = '{"material":"oak","roughness":0.4}'
const MESH = '{"mesh":"crate"}'
const COLLIDER = '{"collider":"box","size":[1,1,1]}'
const WAYPOINT = '{"waypoint":[0,0,2]}'
const MATERIAL_NEXT = '{"material":"iron","roughness":0.2}'
const COLLIDER_NEXT = '{"collider":"box","size":[1,2,1]}'
const WAYPOINT_NEXT = '{"waypoint":[0,0,4]}'

function keys() {
  return generateKeyPairSync('ed25519')
}

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

function scenePack(files = ['scenes/material.json', 'scenes/mesh.json']) {
  return {
    id: 'scene-base',
    kind: 'scene',
    quality: 'base',
    access: 'public',
    depends: ['phys-world'],
    files,
  }
}

function physicsPack(files = ['phys/collider.json', 'phys/waypoint.json']) {
  return {
    id: 'phys-world',
    kind: 'physics',
    quality: 'base',
    access: 'public',
    depends: [],
    files,
  }
}

function recipe(over = {}) {
  return {
    format: 1,
    id: 'harbor',
    version: '1.0.0',
    requires: [],
    packages: [scenePack(), physicsPack()],
    ...over,
  }
}

function sourceFiles(over = {}) {
  return {
    'scenes/material.json': MATERIAL,
    'scenes/mesh.json': MESH,
    'phys/collider.json': COLLIDER,
    'phys/waypoint.json': WAYPOINT,
    ...over,
  }
}

async function writeTree(root, files) {
  for (const [rel, data] of Object.entries(files)) {
    const path = join(root, rel)
    await mkdir(dirname(path), {recursive: true})
    await writeFile(path, data)
  }
}

async function listRel(dir, prefix = '') {
  const out = []
  const entries = await readdir(dir, {withFileTypes: true})
  for (const entry of entries) {
    const rel = prefix ? prefix + '/' + entry.name : entry.name
    if (entry.isDirectory()) out.push(...(await listRel(join(dir, entry.name), rel)))
    else out.push(rel)
  }
  return out.sort()
}

async function snapshot(dir) {
  const names = await listRel(dir)
  const files = new Map()
  for (const name of names) files.set(name, await readFile(join(dir, name)))
  return {names, files}
}

function assertSameBytes(left, right) {
  assert.deepEqual(left.names, right.names)
  for (const name of left.names) {
    assert.equal(left.files.get(name).equals(right.files.get(name)), true, name)
  }
}

function recordsByPath(catalog) {
  const out = new Map()
  for (const pack of catalog.packages) {
    for (const file of pack.files) out.set(file.path, file)
  }
  return out
}

function changedIds(side) {
  return side.changed.map((row) => row.id)
}

async function withScratch(run) {
  const base = await mkdtemp(join(tmpdir(), 'content-change-'))
  const root = join(base, 'assets')
  await mkdir(root)
  try {
    await run({base, root})
  } finally {
    await rm(base, {recursive: true, force: true})
  }
}

test('buildPackage emits reproducible bytes for scene material and physics blocks', async () => {
  await withScratch(async ({base, root}) => {
    await writeTree(root, sourceFiles())
    const {privateKey, publicKey} = keys()
    const input = recipe()
    const left = join(base, 'left')
    const right = join(base, 'right')
    const first = await buildPackage(input, root, left, privateKey)
    const second = await buildPackage(input, root, right, privateKey)
    const leftSnap = await snapshot(left)
    const rightSnap = await snapshot(right)
    assertSameBytes(leftSnap, rightSnap)

    const reversedRoot = join(base, 'assets-rev')
    await mkdir(reversedRoot)
    const reversed = {}
    for (const key of Object.keys(sourceFiles()).reverse()) reversed[key] = sourceFiles()[key]
    await writeTree(reversedRoot, reversed)
    const third = join(base, 'third')
    await buildPackage(input, reversedRoot, third, privateKey)
    assertSameBytes(leftSnap, await snapshot(third))

    const files = recordsByPath(first)
    const hashes = [
      files.get('scenes/material.json').sha256,
      files.get('scenes/mesh.json').sha256,
      files.get('phys/collider.json').sha256,
      files.get('phys/waypoint.json').sha256,
    ]
    assert.equal(new Set(hashes).size, 4)
    assert.equal(files.get('scenes/material.json').sha256, sha256(MATERIAL))
    assert.equal(files.get('phys/collider.json').sha256, sha256(COLLIDER))
    assert.equal(files.get('phys/waypoint.json').sha256, sha256(WAYPOINT))
    assert.deepEqual(recordsByPath(second), files)
    const blockNames = leftSnap.names.filter((name) => name.startsWith('blocks/'))
    assert.deepEqual(blockNames, hashes.slice().sort().map((hash) => 'blocks/' + hash))
    const report = await verifyPackage(left, publicKey)
    assert.equal(report.ok, true)
    assert.equal(report.files, 4)
    assert.equal(report.blocks, 4)
  })
})

test('scene material change reuses collider and waypoint blocks and leaves physics diff empty', async () => {
  await withScratch(async ({base, root}) => {
    await writeTree(root, sourceFiles())
    const {privateKey, publicKey} = keys()
    const input = recipe()
    const left = join(base, 'left')
    const right = join(base, 'right')
    const before = await buildPackage(input, root, left, privateKey)
    await writeTree(root, {'scenes/material.json': MATERIAL_NEXT})
    const after = await buildPackage(input, root, right, privateKey)
    const prev = recordsByPath(before)
    const next = recordsByPath(after)

    assert.notEqual(next.get('scenes/material.json').sha256, prev.get('scenes/material.json').sha256)
    for (const path of ['scenes/mesh.json', 'phys/collider.json', 'phys/waypoint.json']) {
      assert.equal(next.get(path).sha256, prev.get(path).sha256)
      const reused = await readFile(join(right, 'blocks', prev.get(path).sha256))
      const original = await readFile(join(left, 'blocks', prev.get(path).sha256))
      assert.equal(reused.equals(original), true)
    }
    const dropped = await listRel(right)
    assert.equal(dropped.includes('blocks/' + prev.get('scenes/material.json').sha256), false)
    assert.equal(
      (await readFile(join(right, 'blocks', next.get('scenes/material.json').sha256))).equals(
        Buffer.from(MATERIAL_NEXT),
      ),
      true,
    )

    const diff = await diffPackages(left, right, publicKey)
    assert.deepEqual(diff.packages.added, [])
    assert.deepEqual(diff.packages.removed, [])
    assert.deepEqual(changedIds(diff.packages), ['scene-base'])
    assert.deepEqual(diff.physics.added, [])
    assert.deepEqual(diff.physics.removed, [])
    assert.deepEqual(diff.physics.changed, [])
    assert.equal(diff.left.blocks, 4)
    assert.equal(diff.right.blocks, 4)
  })
})

test('collider and waypoint changes stay in separate physics blocks', async () => {
  await withScratch(async ({base, root}) => {
    await writeTree(root, sourceFiles())
    const {privateKey, publicKey} = keys()
    const input = recipe()
    const origin = join(base, 'origin')
    const colliderDest = join(base, 'collider')
    const waypointDest = join(base, 'waypoint')
    const before = await buildPackage(input, root, origin, privateKey)
    const prev = recordsByPath(before)

    await writeTree(root, {'phys/collider.json': COLLIDER_NEXT})
    const colliderBuilt = await buildPackage(input, root, colliderDest, privateKey)
    const colliderNext = recordsByPath(colliderBuilt)
    assert.notEqual(colliderNext.get('phys/collider.json').sha256, prev.get('phys/collider.json').sha256)
    assert.equal(colliderNext.get('phys/waypoint.json').sha256, prev.get('phys/waypoint.json').sha256)
    assert.equal(colliderNext.get('scenes/material.json').sha256, prev.get('scenes/material.json').sha256)
    assert.equal(
      (await readFile(join(colliderDest, 'blocks', prev.get('phys/waypoint.json').sha256))).equals(
        await readFile(join(origin, 'blocks', prev.get('phys/waypoint.json').sha256)),
      ),
      true,
    )
    const colliderDiff = await diffPackages(origin, colliderDest, publicKey)
    assert.deepEqual(changedIds(colliderDiff.packages), ['phys-world'])
    assert.deepEqual(changedIds(colliderDiff.physics), ['phys-world'])
    assert.deepEqual(colliderDiff.physics.added, [])
    assert.deepEqual(colliderDiff.physics.removed, [])

    await writeTree(root, sourceFiles({'phys/waypoint.json': WAYPOINT_NEXT}))
    const waypointBuilt = await buildPackage(input, root, waypointDest, privateKey)
    const waypointNext = recordsByPath(waypointBuilt)
    assert.equal(waypointNext.get('phys/collider.json').sha256, prev.get('phys/collider.json').sha256)
    assert.notEqual(waypointNext.get('phys/waypoint.json').sha256, prev.get('phys/waypoint.json').sha256)
    assert.equal(waypointNext.get('scenes/material.json').sha256, prev.get('scenes/material.json').sha256)
    const waypointDiff = await diffPackages(origin, waypointDest, publicKey)
    assert.deepEqual(changedIds(waypointDiff.packages), ['phys-world'])
    assert.deepEqual(changedIds(waypointDiff.physics), ['phys-world'])
  })
})

test('physics diff stays the same when package and file input order changes', async () => {
  await withScratch(async ({base, root}) => {
    await writeTree(root, sourceFiles())
    const {privateKey, publicKey} = keys()
    const left = join(base, 'left')
    const right = join(base, 'right')
    const swapped = join(base, 'swapped')
    await buildPackage(recipe(), root, left, privateKey)
    await writeTree(root, {'phys/collider.json': COLLIDER_NEXT})
    await buildPackage(recipe({version: '1.0.1'}), root, right, privateKey)
    await buildPackage(
      recipe({
        version: '1.0.1',
        packages: [
          physicsPack(['phys/waypoint.json', 'phys/collider.json']),
          scenePack(['scenes/mesh.json', 'scenes/material.json']),
        ],
      }),
      root,
      swapped,
      privateKey,
    )

    const forward = await diffPackages(left, right, publicKey)
    const reordered = await diffPackages(left, swapped, publicKey)
    assert.deepEqual(reordered.physics, forward.physics)
    assert.deepEqual(changedIds(forward.physics), ['phys-world'])
    assert.deepEqual(forward.physics.added, [])
    assert.deepEqual(forward.physics.removed, [])

    const reverse = await diffPackages(swapped, left, publicKey)
    assert.deepEqual(reverse.physics.added, [])
    assert.deepEqual(reverse.physics.removed, [])
    assert.deepEqual(changedIds(reverse.physics), ['phys-world'])
    assert.deepEqual(reverse.physics, reordered.physics)

    await writeTree(root, sourceFiles())
    const sameA = join(base, 'same-a')
    const sameB = join(base, 'same-b')
    await buildPackage(recipe({packages: [scenePack(), physicsPack()]}), root, sameA, privateKey)
    await buildPackage(
      recipe({
        packages: [
          physicsPack(['phys/waypoint.json', 'phys/collider.json']),
          scenePack(['scenes/mesh.json', 'scenes/material.json']),
        ],
      }),
      root,
      sameB,
      privateKey,
    )
    const orderOnly = await diffPackages(sameA, sameB, publicKey)
    assert.deepEqual(orderOnly.physics.added, [])
    assert.deepEqual(orderOnly.physics.removed, [])
    assert.deepEqual(orderOnly.physics.changed, [])
    const sameFiles = recordsByPath(JSON.parse(await readFile(join(sameA, 'catalog.json'), 'utf8')))
    const swappedFiles = recordsByPath(JSON.parse(await readFile(join(sameB, 'catalog.json'), 'utf8')))
    for (const path of ['phys/collider.json', 'phys/waypoint.json']) {
      assert.equal(sameFiles.get(path).sha256, swappedFiles.get(path).sha256)
      assert.equal(
        (await readFile(join(sameA, 'blocks', sameFiles.get(path).sha256))).equals(
          await readFile(join(sameB, 'blocks', swappedFiles.get(path).sha256)),
        ),
        true,
      )
    }
  })
})

test('rollback rebuild restores original bytes and inverts the selective diff', async () => {
  await withScratch(async ({base, root}) => {
    await writeTree(root, sourceFiles())
    const {privateKey, publicKey} = keys()
    const input = recipe()
    const v1 = join(base, 'v1')
    const v2 = join(base, 'v2')
    const rolled = join(base, 'rolled')
    await buildPackage(input, root, v1, privateKey)
    await writeTree(root, {
      'scenes/material.json': MATERIAL_NEXT,
      'phys/collider.json': COLLIDER_NEXT,
    })
    await buildPackage(recipe({version: '1.0.1'}), root, v2, privateKey)
    await writeTree(root, sourceFiles())
    await buildPackage(input, root, rolled, privateKey)

    assertSameBytes(await snapshot(v1), await snapshot(rolled))
    const forward = await diffPackages(v1, v2, publicKey)
    const back = await diffPackages(v2, rolled, publicKey)
    const restored = await diffPackages(v1, rolled, publicKey)
    assert.deepEqual(changedIds(forward.packages).sort(), ['phys-world', 'scene-base'])
    assert.deepEqual(changedIds(forward.physics), ['phys-world'])
    assert.deepEqual(back.packages, forward.packages)
    assert.deepEqual(back.physics, forward.physics)
    assert.deepEqual(restored.packages, {added: [], removed: [], changed: []})
    assert.deepEqual(restored.physics, {added: [], removed: [], changed: []})
  })
})

test('diffPackages rejects a corrupted package before comparing', async () => {
  await withScratch(async ({base, root}) => {
    await writeTree(root, sourceFiles())
    const {privateKey, publicKey} = keys()
    const left = join(base, 'left')
    const right = join(base, 'right')
    const built = await buildPackage(recipe(), root, left, privateKey)
    await writeTree(root, {'phys/collider.json': COLLIDER_NEXT})
    await buildPackage(recipe({version: '1.0.1'}), root, right, privateKey)

    const colliderHash = recordsByPath(built).get('phys/collider.json').sha256
    const badBlock = join(base, 'bad-block')
    await mkdir(join(badBlock, 'blocks'), {recursive: true})
    for (const name of await listRel(left)) {
      await mkdir(dirname(join(badBlock, name)), {recursive: true})
      await writeFile(join(badBlock, name), await readFile(join(left, name)))
    }
    const original = await readFile(join(badBlock, 'blocks', colliderHash))
    const flipped = Buffer.from(original)
    flipped[0] ^= 0xff
    await writeFile(join(badBlock, 'blocks', colliderHash), flipped)
    await assert.rejects(() => diffPackages(badBlock, right, publicKey))
    await assert.rejects(() => diffPackages(left, badBlock, publicKey))

    const badSig = join(base, 'bad-sig')
    await mkdir(join(badSig, 'blocks'), {recursive: true})
    for (const name of await listRel(right)) {
      await mkdir(dirname(join(badSig, name)), {recursive: true})
      await writeFile(join(badSig, name), await readFile(join(right, name)))
    }
    const sig = await readFile(join(badSig, 'catalog.sig'))
    sig[0] ^= 0xff
    await writeFile(join(badSig, 'catalog.sig'), sig)
    await assert.rejects(() => diffPackages(left, badSig, publicKey))

    const extra = join(base, 'extra')
    await mkdir(join(extra, 'blocks'), {recursive: true})
    for (const name of await listRel(right)) {
      await mkdir(dirname(join(extra, name)), {recursive: true})
      await writeFile(join(extra, name), await readFile(join(right, name)))
    }
    await writeFile(join(extra, 'notes.txt'), 'unrelated')
    await assert.rejects(() => diffPackages(left, extra, publicKey))
  })
})
