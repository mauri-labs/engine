import test from 'node:test'
import assert from 'node:assert/strict'
import {generateKeyPairSync, sign, verify, createHash} from 'node:crypto'
import {mkdtemp, mkdir, writeFile, readFile, readdir, lstat, rm, symlink, chmod} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join, dirname} from 'node:path'
import {fileURLToPath} from 'node:url'
import {spawnSync} from 'node:child_process'
import {validateCatalog, fileBlocks} from '../web/package-catalog.mjs'
import {
  buildPackage,
  verifyPackage,
  diffPackages,
  runCli,
} from './content-pack.mjs'

const CLI = fileURLToPath(new URL('./content-pack.mjs', import.meta.url))

function keys() {
  return generateKeyPairSync('ed25519')
}

async function scratch() {
  return mkdtemp(join(tmpdir(), 'content-pack-'))
}

async function writeTree(root, files) {
  for (const [rel, data] of Object.entries(files)) {
    const path = join(root, rel)
    await mkdir(dirname(path), {recursive: true})
    await writeFile(path, data)
  }
}

function recipe(over = {}) {
  return {
    format: 1,
    id: 'demo',
    version: '1.0.0',
    requires: [],
    packages: [
      {
        id: 'scene-base',
        kind: 'scene',
        quality: 'base',
        access: 'public',
        depends: [],
        files: ['scenes/main.json'],
      },
    ],
    ...over,
  }
}

async function listRel(dir, prefix = '') {
  const out = []
  let entries
  try {
    entries = await readdir(dir, {withFileTypes: true})
  } catch (error) {
    if (error.code === 'ENOENT') return out
    throw error
  }
  for (const entry of entries) {
    const rel = prefix ? prefix + '/' + entry.name : entry.name
    if (entry.isDirectory()) out.push(...(await listRel(join(dir, entry.name), rel)))
    else out.push(rel)
  }
  return out.sort()
}

async function withDirs(run) {
  const base = await scratch()
  const root = join(base, 'assets')
  const dest = join(base, 'pkg')
  await mkdir(root)
  try {
    await run({base, root, dest})
  } finally {
    await rm(base, {recursive: true, force: true})
  }
}

test('buildPackage writes a signed catalog, raw signature and content-addressed blocks', async () => {
  await withDirs(async ({root, dest}) => {
    await writeTree(root, {
      'scenes/main.json': '{"ok":true}',
      'phys/world.json': '{"g":9.8}',
      'tex/a.png': Buffer.from([1, 2, 3, 4]),
    })
    const {privateKey, publicKey} = keys()
    const input = recipe({
      requires: ['physics'],
      packages: [
        {
          id: 'tex',
          kind: 'texture',
          quality: 'base',
          access: 'public',
          depends: [],
          files: ['tex/a.png'],
        },
        {
          id: 'phys',
          kind: 'physics',
          quality: 'high',
          access: 'public',
          depends: ['tex'],
          files: ['phys/world.json'],
        },
        {
          id: 'scene-base',
          kind: 'scene',
          quality: 'base',
          access: 'public',
          depends: ['phys'],
          files: ['scenes/main.json'],
        },
      ],
    })
    const built = await buildPackage(input, root, dest, privateKey)
    const catalogBytes = await readFile(join(dest, 'catalog.json'))
    const signature = await readFile(join(dest, 'catalog.sig'))
    const parsed = JSON.parse(catalogBytes.toString('utf8'))
    const validated = validateCatalog(parsed, {features: ['physics']})
    const canonical = Buffer.from(JSON.stringify(validated), 'utf8')
    assert.equal(catalogBytes.equals(canonical), true)
    assert.equal(signature.byteLength, 64)
    assert.equal(verify(null, catalogBytes, publicKey, signature), true)
    assert.equal(built.id, 'demo')
    const names = await listRel(dest)
    assert.equal(names.includes('catalog.json'), true)
    assert.equal(names.includes('catalog.sig'), true)
    assert.equal(names.some((name) => name.includes('key') || name.endsWith('.pem')), false)
    for (const pack of validated.packages) {
      for (const file of pack.files) {
        const block = await readFile(join(dest, 'blocks', file.sha256))
        assert.equal(block.byteLength, file.bytes)
      }
    }
    const report = await verifyPackage(dest, publicKey)
    assert.equal(report.ok, true)
    assert.equal(report.packages, 3)
    assert.equal(report.files, 3)
    assert.equal(report.bytes, '{"ok":true}'.length + '{"g":9.8}'.length + 4)
    assert.equal(report.blocks, 3)
  })
})

test('buildPackage is deterministic for the same recipe, assets and key', async () => {
  await withDirs(async ({base, root}) => {
    await writeTree(root, {'scenes/main.json': '{"ok":true}', 'copy.json': '{"ok":true}'})
    const {privateKey} = keys()
    const input = recipe({
      packages: [
        {
          id: 'scene-base',
          kind: 'scene',
          quality: 'base',
          access: 'public',
          depends: [],
          files: ['scenes/main.json', 'copy.json'],
        },
      ],
    })
    const left = join(base, 'left')
    const right = join(base, 'right')
    await buildPackage(input, root, left, privateKey)
    await buildPackage(input, root, right, privateKey)
    const leftNames = await listRel(left)
    const rightNames = await listRel(right)
    assert.deepEqual(leftNames, rightNames)
    assert.equal(leftNames.filter((name) => name.startsWith('blocks/')).length, 1)
    for (const name of leftNames) {
      const a = await readFile(join(left, name))
      const b = await readFile(join(right, name))
      assert.equal(a.equals(b), true)
    }
  })
})

test('verifyPackage rejects corrupted hashes, sizes, catalog and signature', async () => {
  await withDirs(async ({root, dest, base}) => {
    await writeTree(root, {'scenes/main.json': '{"ok":true}'})
    const {privateKey, publicKey} = keys()
    await buildPackage(recipe(), root, dest, privateKey)
    const catalog = JSON.parse(await readFile(join(dest, 'catalog.json'), 'utf8'))
    const hash = catalog.packages[0].files[0].sha256

    const badBlock = join(base, 'bad-block')
    await mkdir(badBlock)
    await buildPackage(recipe(), root, join(base, 'src-block'), privateKey)
    await writeTree(badBlock, {
      'catalog.json': await readFile(join(dest, 'catalog.json')),
      'catalog.sig': await readFile(join(dest, 'catalog.sig')),
      ['blocks/' + hash]: 'tampered!!!!',
    })
    await assert.rejects(() => verifyPackage(badBlock, publicKey))

    const badSize = join(base, 'bad-size')
    catalog.packages[0].files[0].bytes = 99
    await writeTree(badSize, {
      'catalog.json': JSON.stringify(validateCatalog(catalog, {features: []})),
      'catalog.sig': sign(null, Buffer.from(JSON.stringify(validateCatalog(catalog, {features: []})), 'utf8'), privateKey),
      ['blocks/' + hash]: await readFile(join(dest, 'blocks', hash)),
    })
    await assert.rejects(() => verifyPackage(badSize, publicKey))

    const badSig = join(base, 'bad-sig')
    await buildPackage(recipe(), root, badSig, privateKey)
    const sig = await readFile(join(badSig, 'catalog.sig'))
    sig[0] ^= 0xff
    await writeFile(join(badSig, 'catalog.sig'), sig)
    await assert.rejects(() => verifyPackage(badSig, publicKey))

    const other = keys()
    await assert.rejects(() => verifyPackage(dest, other.publicKey))

    const sameSize = join(base, 'same-size')
    await buildPackage(recipe(), root, sameSize, privateKey)
    const original = await readFile(join(sameSize, 'blocks', hash))
    const flipped = Buffer.from(original)
    flipped[0] ^= 0xff
    assert.equal(flipped.byteLength, original.byteLength)
    await writeFile(join(sameSize, 'blocks', hash), flipped)
    await assert.rejects(() => verifyPackage(sameSize, publicKey))

    const linked = join(base, 'linked')
    await buildPackage(recipe(), root, linked, privateKey)
    await rm(join(linked, 'catalog.json'))
    await symlink(join(dest, 'catalog.json'), join(linked, 'catalog.json'))
    await assert.rejects(() => verifyPackage(linked, publicKey))
  })
})

test('buildPackage refuses traversal, symlink escape, executables and unrelated overwrite', async () => {
  await withDirs(async ({base, root, dest}) => {
    await writeTree(root, {'scenes/main.json': '{"ok":true}'})
    await writeFile(join(base, 'outside.json'), '{"secret":true}')
    const {privateKey} = keys()

    await assert.rejects(() =>
      buildPackage(recipe({packages: [{...recipe().packages[0], files: ['../outside.json']}]}), root, dest, privateKey),
    )
    await assert.rejects(() =>
      buildPackage(recipe({packages: [{...recipe().packages[0], files: ['/tmp/outside.json']}]}), root, dest, privateKey),
    )

    await symlink(join(base, 'outside.json'), join(root, 'leak.json'))
    await assert.rejects(() =>
      buildPackage(recipe({packages: [{...recipe().packages[0], files: ['leak.json']}]}), root, dest, privateKey),
    )

    await writeFile(join(root, 'tool.mjs'), 'export default 1')
    await assert.rejects(() =>
      buildPackage(recipe({packages: [{...recipe().packages[0], files: ['tool.mjs']}]}), root, dest, privateKey),
    )

    await writeFile(join(root, 'run.json'), '{"ok":true}')
    await chmod(join(root, 'run.json'), 0o755)
    await assert.rejects(() =>
      buildPackage(recipe({packages: [{...recipe().packages[0], files: ['run.json']}]}), root, dest, privateKey),
    )

    await mkdir(dest)
    await writeFile(join(dest, 'notes.txt'), 'keep me')
    await assert.rejects(() => buildPackage(recipe(), root, dest, privateKey))
    assert.equal(await readFile(join(dest, 'notes.txt'), 'utf8'), 'keep me')
    const leftover = await lstat(join(dest, 'notes.txt'))
    assert.equal(leftover.isFile(), true)

    await assert.rejects(() =>
      buildPackage(
        recipe({
          packages: [
            {
              ...recipe().packages[0],
              files: [{path: 'scenes/main.json', bytes: 11, sha256: 'a'.repeat(64)}],
            },
          ],
        }),
        root,
        join(base, 'objects'),
        privateKey,
      ),
    )
    await assert.rejects(() =>
      buildPackage(recipe({extra: true}), root, join(base, 'extra'), privateKey),
    )
    await assert.rejects(() =>
      buildPackage(
        recipe({
          packages: [{...recipe().packages[0], url: 'https://example.test'}],
        }),
        root,
        join(base, 'url'),
        privateKey,
      ),
    )

    const nested = join(root, 'out-pkg')
    await assert.rejects(() => buildPackage(recipe(), root, nested, privateKey))
    await assert.rejects(() => lstat(nested))

    await symlink(root, join(base, 'alias'))
    await assert.rejects(() =>
      buildPackage(recipe(), root, join(base, 'alias', 'via-link'), privateKey),
    )
  })
})

test('diffPackages reports package and physics differences', async () => {
  await withDirs(async ({base, root}) => {
    await writeTree(root, {
      'scenes/main.json': '{"ok":true}',
      'phys/world.json': '{"g":9.8}',
      'phys/next.json': '{"g":9.81}',
      'ui/hud.json': '{"hud":1}',
    })
    const {privateKey, publicKey} = keys()
    const left = join(base, 'left')
    const right = join(base, 'right')
    await buildPackage(
      recipe({
        packages: [
          {
            id: 'phys',
            kind: 'physics',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['phys/world.json'],
          },
          {
            id: 'scene-base',
            kind: 'scene',
            quality: 'base',
            access: 'public',
            depends: ['phys'],
            files: ['scenes/main.json'],
          },
        ],
      }),
      root,
      left,
      privateKey,
    )
    await buildPackage(
      recipe({
        version: '1.0.1',
        packages: [
          {
            id: 'phys',
            kind: 'physics',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['phys/next.json'],
          },
          {
            id: 'ui',
            kind: 'ui',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['ui/hud.json'],
          },
        ],
      }),
      root,
      right,
      privateKey,
    )
    const diff = await diffPackages(left, right, publicKey)
    assert.deepEqual(diff.packages.added, ['ui'])
    assert.deepEqual(diff.packages.removed, ['scene-base'])
    assert.equal(diff.packages.changed.some((row) => row.id === 'phys'), true)
    assert.deepEqual(diff.physics.added, [])
    assert.deepEqual(diff.physics.removed, [])
    assert.equal(diff.physics.changed.some((row) => row.id === 'phys'), true)
    assert.equal(diff.physics.changed.some((row) => row.id === 'ui'), false)
  })
})

test('CLI create, verify and diff print reports and never write the key', async () => {
  await withDirs(async ({base, root, dest}) => {
    await writeTree(root, {'scenes/main.json': '{"ok":true}', 'phys/world.json': '{"g":1}'})
    const {privateKey, publicKey} = keys()
    const privPath = join(base, 'private.pem')
    const pubPath = join(base, 'public.pem')
    await writeFile(privPath, privateKey.export({type: 'pkcs8', format: 'pem'}))
    await writeFile(pubPath, publicKey.export({type: 'spki', format: 'pem'}))
    const recipePath = join(base, 'recipe.json')
    await writeFile(recipePath, JSON.stringify(recipe()))

    const created = spawnSync(process.execPath, [
      CLI,
      'create',
      '--recipe',
      recipePath,
      '--root',
      root,
      '--out',
      dest,
      '--key',
      privPath,
    ], {encoding: 'utf8'})
    assert.equal(created.status, 0, created.stderr)
    const names = await listRel(dest)
    assert.equal(names.includes('private.pem'), false)
    assert.equal(names.includes('public.pem'), false)

    const verified = await runCli(['verify', '--package', dest, '--key', pubPath])
    assert.equal(verified.ok, true)
    assert.equal(verified.files, 1)

    const other = join(base, 'other')
    await writeFile(
      recipePath,
      JSON.stringify(
        recipe({
          packages: [
            {
              id: 'phys',
              kind: 'physics',
              quality: 'base',
              access: 'public',
              depends: [],
              files: ['phys/world.json'],
            },
          ],
        }),
      ),
    )
    const createdOther = await runCli([
      'create',
      '--recipe',
      recipePath,
      '--root',
      root,
      '--out',
      other,
      '--key',
      privPath,
    ])
    assert.equal(createdOther.id, 'demo')
    const diffed = spawnSync(process.execPath, [CLI, 'diff', dest, other, '--key', pubPath], {encoding: 'utf8'})
    assert.equal(diffed.status, 0, diffed.stderr)
    const report = JSON.parse(diffed.stdout)
    assert.deepEqual(report.packages.added, ['phys'])
    assert.deepEqual(report.physics.added, ['phys'])
    assert.equal(publicKey.asymmetricKeyType, 'ed25519')
  })
})

const CHUNK = 1048576

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

function patterned(size, seed) {
  const out = Buffer.alloc(size)
  for (let i = 0; i < size; i++) out[i] = (seed + i) & 0xff
  return out
}

test('buildPackage stores 1MiB chunk blocks for a 3MiB file and diff sees one changed block', async () => {
  await withDirs(async ({base, root}) => {
    const original = patterned(CHUNK * 3, 1)
    original[CHUNK] ^= 1
    original[CHUNK * 2] ^= 2
    const changed = Buffer.from(original)
    changed[CHUNK + 17] ^= 0xff
    await writeTree(root, {'mesh/body.bin': original, 'scenes/main.json': '{"ok":true}'})
    const {privateKey, publicKey} = keys()
    const input = recipe({
      packages: [
        {
          id: 'scene-base',
          kind: 'scene',
          quality: 'base',
          access: 'public',
          depends: [],
          files: ['mesh/body.bin'],
        },
      ],
    })
    const left = join(base, 'left')
    const built = await buildPackage(input, root, left, privateKey)
    const file = built.packages[0].files[0]
    assert.equal(file.bytes, CHUNK * 3)
    assert.equal(file.sha256, sha256(original))
    assert.equal(file.chunks.length, 3)
    assert.deepEqual(fileBlocks(file), file.chunks)
    const names = await listRel(left)
    const blockNames = names.filter((name) => name.startsWith('blocks/')).map((name) => name.slice(7))
    assert.equal(blockNames.includes(file.sha256), false)
    assert.deepEqual(blockNames.slice().sort(), file.chunks.map((chunk) => chunk.sha256).slice().sort())
    for (let i = 0; i < 3; i++) {
      const slice = original.subarray(i * CHUNK, (i + 1) * CHUNK)
      assert.equal(file.chunks[i].bytes, CHUNK)
      assert.equal(file.chunks[i].sha256, sha256(slice))
      const block = await readFile(join(left, 'blocks', file.chunks[i].sha256))
      assert.equal(block.equals(slice), true)
    }
    const report = await verifyPackage(left, publicKey)
    assert.equal(report.ok, true)
    assert.equal(report.files, 1)
    assert.equal(report.bytes, CHUNK * 3)
    assert.equal(report.blocks, 3)

    await writeTree(root, {'mesh/body.bin': changed})
    const right = join(base, 'right')
    const rebuilt = await buildPackage(input, root, right, privateKey)
    const next = rebuilt.packages[0].files[0]
    assert.equal(next.sha256, sha256(changed))
    assert.notEqual(next.sha256, file.sha256)
    assert.equal(next.chunks[0].sha256, file.chunks[0].sha256)
    assert.notEqual(next.chunks[1].sha256, file.chunks[1].sha256)
    assert.equal(next.chunks[2].sha256, file.chunks[2].sha256)
    const diff = await diffPackages(left, right, publicKey)
    assert.equal(diff.packages.changed.some((row) => row.id === 'scene-base'), true)
    assert.equal(diff.left.blocks, 3)
    assert.equal(diff.right.blocks, 3)
    const leftBlocks = new Set(file.chunks.map((chunk) => chunk.sha256))
    const rightBlocks = new Set(next.chunks.map((chunk) => chunk.sha256))
    const shared = [...leftBlocks].filter((hash) => rightBlocks.has(hash))
    assert.equal(shared.length, 2)

    const missing = join(base, 'missing-chunk')
    await mkdir(join(missing, 'blocks'), {recursive: true})
    await writeTree(missing, {
      'catalog.json': await readFile(join(left, 'catalog.json')),
      'catalog.sig': await readFile(join(left, 'catalog.sig')),
    })
    for (const chunk of file.chunks.slice(0, 2)) {
      await writeFile(join(missing, 'blocks', chunk.sha256), await readFile(join(left, 'blocks', chunk.sha256)))
    }
    await assert.rejects(() => verifyPackage(missing, publicKey))

    const whole = join(base, 'whole-file')
    await mkdir(join(whole, 'blocks'), {recursive: true})
    await writeTree(whole, {
      'catalog.json': await readFile(join(left, 'catalog.json')),
      'catalog.sig': await readFile(join(left, 'catalog.sig')),
      ['blocks/' + file.sha256]: original,
    })
    await assert.rejects(() => verifyPackage(whole, publicKey))
  })
})

test('verifyPackage rejects a signed catalog with malformed chunks', async () => {
  await withDirs(async ({root, dest, base}) => {
    await writeTree(root, {'scenes/main.json': '{"ok":true}'})
    const {privateKey, publicKey} = keys()
    await buildPackage(recipe(), root, dest, privateKey)
    const catalog = JSON.parse(await readFile(join(dest, 'catalog.json'), 'utf8'))
    catalog.packages[0].files[0].chunks = [{bytes: 11, sha256: catalog.packages[0].files[0].sha256}]
    const body = Buffer.from(JSON.stringify(catalog), 'utf8')
    const bad = join(base, 'malformed-chunks')
    await writeTree(bad, {
      'catalog.json': body,
      'catalog.sig': sign(null, body, privateKey),
      ['blocks/' + catalog.packages[0].files[0].sha256]: await readFile(
        join(dest, 'blocks', catalog.packages[0].files[0].sha256),
      ),
    })
    await assert.rejects(() => verifyPackage(bad, publicKey))
  })
})

function physicsPack(over = {}) {
  return {
    id: 'phys',
    kind: 'physics',
    quality: 'base',
    access: 'public',
    depends: [],
    files: ['phys/world.json'],
    ...over,
  }
}

function encodePhysicsFingerprint(files) {
  const ordered = files.slice().sort((left, right) =>
    Buffer.compare(Buffer.from(left.path, 'utf8'), Buffer.from(right.path, 'utf8')),
  )
  const parts = []
  for (const file of ordered) {
    const path = Buffer.from(file.path, 'utf8')
    const length = Buffer.alloc(4)
    length.writeUInt32BE(path.byteLength)
    parts.push(length, path, Buffer.from(file.sha256, 'ascii'))
  }
  return createHash('sha256').update(Buffer.concat(parts)).digest('hex')
}

test('verifyPackage and diffPackages report physicsFingerprint over kind=physics files only', async () => {
  await withDirs(async ({base, root}) => {
    await writeTree(root, {
      'scenes/main.json': '{"ok":true}',
      'scenes/next.json': '{"ok":false}',
      'phys/world.json': '{"g":9.8}',
      'phys/next.json': '{"g":9.81}',
      'phys/moved.json': '{"g":9.8}',
      'ui/hud.json': '{"hud":1}',
      'rules/play.json': '{"rule":1}',
      'tex/a.png': Buffer.from([1, 2, 3, 4]),
    })
    const {privateKey, publicKey} = keys()
    const empty = join(base, 'empty')
    const emptyOther = join(base, 'empty-other')
    const baseline = join(base, 'baseline')
    const material = join(base, 'material')
    const pathChanged = join(base, 'path-changed')
    const bytesChanged = join(base, 'bytes-changed')
    const reordered = join(base, 'reordered')
    const versioned = join(base, 'versioned')

    await buildPackage(recipe(), root, empty, privateKey)
    await buildPackage(
      recipe({
        packages: [
          recipe().packages[0],
          {
            id: 'ui',
            kind: 'ui',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['ui/hud.json'],
          },
          {
            id: 'rules',
            kind: 'rules',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['rules/play.json'],
          },
        ],
      }),
      root,
      emptyOther,
      privateKey,
    )
    const emptyReport = await verifyPackage(empty, publicKey)
    const emptyOtherReport = await verifyPackage(emptyOther, publicKey)
    assert.equal(emptyReport.physicsFingerprint, null)
    assert.equal(emptyOtherReport.physicsFingerprint, null)
    const emptyDiff = await diffPackages(empty, emptyOther, publicKey)
    assert.equal(emptyDiff.left.physicsFingerprint, null)
    assert.equal(emptyDiff.right.physicsFingerprint, null)

    const worldSha = sha256('{"g":9.8}')
    const nextSha = sha256('{"g":9.81}')
    const vector = encodePhysicsFingerprint([{path: 'phys/world.json', sha256: worldSha}])
    const payload = Buffer.concat([
      Buffer.from([0, 0, 0, 15]),
      Buffer.from('phys/world.json', 'utf8'),
      Buffer.from(worldSha, 'ascii'),
    ])
    assert.equal(payload.byteLength, 4 + 15 + 64)
    assert.equal(vector, createHash('sha256').update(payload).digest('hex'))
    assert.match(vector, /^[0-9a-f]{64}$/)

    await buildPackage(
      recipe({
        packages: [physicsPack(), recipe().packages[0]],
      }),
      root,
      baseline,
      privateKey,
    )
    const baselineReport = await verifyPackage(baseline, publicKey)
    assert.equal(baselineReport.physicsFingerprint, vector)
    assert.equal(Object.hasOwn(baselineReport, 'physicsFingerprint'), true)

    await buildPackage(
      recipe({
        packages: [
          physicsPack(),
          {
            ...recipe().packages[0],
            files: ['scenes/next.json'],
          },
        ],
      }),
      root,
      material,
      privateKey,
    )
    const materialReport = await verifyPackage(material, publicKey)
    assert.equal(materialReport.physicsFingerprint, vector)
    const materialDiff = await diffPackages(baseline, material, publicKey)
    assert.equal(materialDiff.left.physicsFingerprint, vector)
    assert.equal(materialDiff.right.physicsFingerprint, vector)
    assert.equal(materialDiff.packages.changed.some((row) => row.id === 'scene-base'), true)
    assert.deepEqual(materialDiff.physics.changed, [])

    await buildPackage(
      recipe({
        packages: [physicsPack({files: ['phys/moved.json']}), recipe().packages[0]],
      }),
      root,
      pathChanged,
      privateKey,
    )
    const pathReport = await verifyPackage(pathChanged, publicKey)
    const movedVector = encodePhysicsFingerprint([{path: 'phys/moved.json', sha256: worldSha}])
    assert.equal(pathReport.physicsFingerprint, movedVector)
    assert.notEqual(pathReport.physicsFingerprint, vector)
    const pathDiff = await diffPackages(baseline, pathChanged, publicKey)
    assert.equal(pathDiff.left.physicsFingerprint, vector)
    assert.equal(pathDiff.right.physicsFingerprint, movedVector)

    await buildPackage(
      recipe({
        packages: [physicsPack({files: ['phys/next.json']}), recipe().packages[0]],
      }),
      root,
      bytesChanged,
      privateKey,
    )
    const bytesReport = await verifyPackage(bytesChanged, publicKey)
    const nextVector = encodePhysicsFingerprint([{path: 'phys/next.json', sha256: nextSha}])
    assert.equal(bytesReport.physicsFingerprint, nextVector)
    assert.notEqual(bytesReport.physicsFingerprint, vector)
    const bytesDiff = await diffPackages(baseline, bytesChanged, publicKey)
    assert.equal(bytesDiff.left.physicsFingerprint, vector)
    assert.equal(bytesDiff.right.physicsFingerprint, nextVector)

    const pairShaA = sha256('{"g":1}')
    const pairShaB = sha256('{"g":2}')
    await writeTree(root, {'phys/a.json': '{"g":1}', 'phys/b.json': '{"g":2}'})
    const orderedFiles = [
      {path: 'phys/a.json', sha256: pairShaA},
      {path: 'phys/b.json', sha256: pairShaB},
    ]
    const orderedVector = encodePhysicsFingerprint(orderedFiles)
    await buildPackage(
      recipe({
        packages: [
          {
            id: 'phys-b',
            kind: 'physics',
            quality: 'high',
            access: 'public',
            depends: [],
            files: ['phys/b.json'],
          },
          recipe().packages[0],
          {
            id: 'phys-a',
            kind: 'physics',
            quality: 'low',
            access: 'public',
            depends: [],
            files: ['phys/a.json'],
          },
          {
            id: 'tex',
            kind: 'texture',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['tex/a.png'],
          },
          {
            id: 'rules',
            kind: 'rules',
            quality: 'base',
            access: 'public',
            depends: [],
            files: ['rules/play.json'],
          },
        ],
      }),
      root,
      reordered,
      privateKey,
    )
    await buildPackage(
      recipe({
        version: '2.0.0',
        packages: [
          physicsPack({files: ['phys/a.json', 'phys/b.json']}),
          recipe().packages[0],
        ],
      }),
      root,
      versioned,
      privateKey,
    )
    const reorderedReport = await verifyPackage(reordered, publicKey)
    const versionedReport = await verifyPackage(versioned, publicKey)
    assert.equal(reorderedReport.physicsFingerprint, orderedVector)
    assert.equal(versionedReport.physicsFingerprint, orderedVector)
    const orderDiff = await diffPackages(reordered, versioned, publicKey)
    assert.equal(orderDiff.left.physicsFingerprint, orderedVector)
    assert.equal(orderDiff.right.physicsFingerprint, orderedVector)
  })
})

test('physicsFingerprint uses whole-file sha256 and ignores transport chunks', async () => {
  await withDirs(async ({base, root}) => {
    const original = patterned(CHUNK * 3, 7)
    const changed = Buffer.from(original)
    changed[0] ^= 0xff
    await writeTree(root, {'phys/body.bin': original})
    const {privateKey, publicKey} = keys()
    const input = recipe({
      packages: [physicsPack({files: ['phys/body.bin']})],
    })
    const left = join(base, 'left')
    const right = join(base, 'right')
    const built = await buildPackage(input, root, left, privateKey)
    const file = built.packages[0].files[0]
    assert.equal(file.sha256, sha256(original))
    assert.equal(file.chunks.length, 3)
    const vector = encodePhysicsFingerprint([{path: 'phys/body.bin', sha256: file.sha256}])
    assert.equal((await verifyPackage(left, publicKey)).physicsFingerprint, vector)
    assert.notEqual(
      vector,
      encodePhysicsFingerprint([{path: 'phys/body.bin', sha256: file.chunks[0].sha256}]),
    )

    await writeTree(root, {'phys/body.bin': changed})
    const rebuilt = await buildPackage(input, root, right, privateKey)
    const next = rebuilt.packages[0].files[0]
    const nextVector = encodePhysicsFingerprint([{path: 'phys/body.bin', sha256: next.sha256}])
    const diff = await diffPackages(left, right, publicKey)
    assert.equal(diff.left.physicsFingerprint, vector)
    assert.equal(diff.right.physicsFingerprint, nextVector)
    assert.notEqual(diff.left.physicsFingerprint, diff.right.physicsFingerprint)
  })
})
