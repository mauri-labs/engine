import test from 'node:test'
import assert from 'node:assert/strict'
import {validateCatalog, resolvePackages, fileBlocks} from './package-catalog.mjs'

const SHA = 'a'.repeat(64)
const SHA_UPPER = 'A'.repeat(64)
const OPTS = {features: [], maxBytes: 1_000_000}

function file(path, bytes = 4, sha256 = SHA) {
  return {path, bytes, sha256}
}

function pack(over = {}) {
  return {
    id: 'scene-base',
    kind: 'scene',
    quality: 'base',
    access: 'public',
    depends: [],
    files: [file('scenes/main.json')],
    ...over,
  }
}

function catalog(over = {}) {
  return {
    format: 1,
    id: 'demo',
    version: '1.0.0',
    requires: [],
    packages: [pack()],
    ...over,
  }
}

test('validateCatalog returns a frozen normalized catalog', () => {
  const input = catalog({
    requires: ['audio'],
    packages: [
      pack({
        files: [file('scenes/main.json', 8, SHA_UPPER)],
      }),
    ],
  })
  const out = validateCatalog(input, {features: ['audio'], maxBytes: 100})
  assert.equal(out.format, 1)
  assert.equal(out.id, 'demo')
  assert.equal(out.version, '1.0.0')
  assert.deepEqual(out.requires, ['audio'])
  assert.equal(out.packages[0].files[0].sha256, SHA)
  assert.ok(Object.isFrozen(out))
  assert.ok(Object.isFrozen(out.requires))
  assert.ok(Object.isFrozen(out.packages))
  assert.ok(Object.isFrozen(out.packages[0]))
  assert.ok(Object.isFrozen(out.packages[0].depends))
  assert.ok(Object.isFrozen(out.packages[0].files))
  assert.ok(Object.isFrozen(out.packages[0].files[0]))
  input.packages[0].id = 'mutated'
  input.packages[0].files[0].path = 'changed.json'
  assert.equal(out.packages[0].id, 'scene-base')
  assert.equal(out.packages[0].files[0].path, 'scenes/main.json')
  assert.throws(() => {
    out.packages[0].id = 'nope'
  })
})

test('validateCatalog rejects invalid schema, enums and extra keys', () => {
  assert.throws(() => validateCatalog(null, OPTS))
  assert.throws(() => validateCatalog([], OPTS))
  assert.throws(() => validateCatalog(catalog({format: 2}), OPTS))
  assert.throws(() => validateCatalog(catalog({id: ''}), OPTS))
  assert.throws(() => validateCatalog({...catalog(), extra: true}, OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({kind: 'mesh'})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({quality: 'ultra'})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({access: 'secret'})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [{...pack(), url: 'https://x'}]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [{...file('a.json'), mime: 'x'}]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack(), pack({id: 'scene-base', files: [file('other.json')]})]}), OPTS))
})

test('validateCatalog enforces unique safe data paths, hex hashes and limits', () => {
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('../x.json')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('/abs.json')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('scenes\\main.json')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('scenes/./main.json')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('code.mjs')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('mod.js')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('mod.cjs')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('core.wasm')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('page.html')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('a//b.json')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('a.json/')]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('scenes/main.json', -1)]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('scenes/main.json', 1.5)]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('scenes/main.json', 1, 'a'.repeat(63))]})]}), OPTS))
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('scenes/main.json', 1, 'zz')]})]}), OPTS))
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({files: [file('a.json')]}),
          pack({id: 'ui-base', kind: 'ui', files: [file('a.json')]}),
        ],
      }),
      OPTS,
    ),
  )
  assert.throws(() => validateCatalog(catalog({packages: [pack({files: [file('a.json', 50)]})]}), {features: [], maxBytes: 10}))
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({files: [file('a.json', 6)]}),
          pack({id: 'ui-base', kind: 'ui', files: [file('b.json', 6)]}),
        ],
      }),
      {features: [], maxBytes: 10},
    ),
  )
  assert.throws(() => validateCatalog(catalog({requires: ['physics']}), {features: [], maxBytes: 100}))
  const featured = validateCatalog(catalog({requires: ['physics']}), {features: ['physics', 'physics'], maxBytes: 100})
  assert.deepEqual(featured.requires, ['physics'])
  const kinds = ['scene', 'physics', 'vehicle', 'audio', 'texture', 'rules', 'ui']
  const qualities = ['low', 'high', 'base']
  const ok = validateCatalog(
    catalog({
      packages: kinds.map((kind, i) =>
        pack({
          id: kind + '-' + i,
          kind,
          quality: qualities[i % 3],
          files: [file(kind + '/pack.json', 1)],
        }),
      ),
    }),
    OPTS,
  )
  assert.equal(ok.packages.length, kinds.length)
})

test('validateCatalog rejects cycles, missing deps and public-to-private edges', () => {
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({id: 'a', depends: ['b'], files: [file('a.json')]}),
          pack({id: 'b', depends: ['a'], files: [file('b.json')]}),
        ],
      }),
      OPTS,
    ),
  )
  assert.throws(() =>
    validateCatalog(catalog({packages: [pack({depends: ['missing']})]}), OPTS),
  )
  assert.throws(() =>
    validateCatalog(catalog({packages: [pack({depends: ['scene-base']})]}), OPTS),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({id: 'pub', access: 'public', depends: ['priv'], files: [file('pub.json')]}),
          pack({id: 'priv', access: 'private', files: [file('priv.json')]}),
        ],
      }),
      OPTS,
    ),
  )
  const nested = validateCatalog(
    catalog({
      packages: [
        pack({id: 'priv', access: 'private', depends: ['pub'], files: [file('priv.json')]}),
        pack({id: 'pub', access: 'public', files: [file('pub.json')]}),
      ],
    }),
    OPTS,
  )
  assert.equal(nested.packages.length, 2)
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({id: 'a', depends: ['b'], files: [file('a.json')]}),
          pack({id: 'b', depends: ['c'], files: [file('b.json')]}),
          pack({id: 'c', depends: ['a'], files: [file('c.json')]}),
        ],
      }),
      OPTS,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({id: 'tex', kind: 'texture', files: [file('tex/a.png')]}),
          pack({depends: ['tex', 'tex']}),
        ],
      }),
      OPTS,
    ),
  )
})

test('resolvePackages returns dependency-first packages including transitive deps', () => {
  const validated = validateCatalog(
    catalog({
      packages: [
        pack({id: 'tex', kind: 'texture', files: [file('tex/a.png')]}),
        pack({id: 'phys', kind: 'physics', depends: ['tex'], files: [file('phys/world.json')]}),
        pack({id: 'scene', kind: 'scene', depends: ['phys'], files: [file('scenes/main.json')]}),
        pack({id: 'ui', kind: 'ui', files: [file('ui/hud.json')]}),
      ],
    }),
    OPTS,
  )
  const resolved = resolvePackages(validated, ['scene', 'ui'])
  assert.deepEqual(
    resolved.map((p) => p.id),
    ['tex', 'phys', 'scene', 'ui'],
  )
  assert.equal(resolved[0], validated.packages[0])
  assert.ok(Object.isFrozen(resolved))
  assert.deepEqual(resolvePackages(validated, []).map((p) => p.id), [])
  assert.throws(() => resolvePackages(validated, ['missing']))
  assert.throws(() => resolvePackages(validated, 'scene'))
})

test('resolvePackages keeps a shared dependency once and orders against catalog layout', () => {
  const validated = validateCatalog(
    catalog({
      packages: [
        pack({id: 'scene', kind: 'scene', depends: ['phys'], files: [file('scenes/main.json')]}),
        pack({id: 'ui', kind: 'ui', depends: ['tex'], files: [file('ui/hud.json')]}),
        pack({id: 'phys', kind: 'physics', depends: ['tex'], files: [file('phys/world.json')]}),
        pack({id: 'tex', kind: 'texture', files: [file('tex/a.png')]}),
      ],
    }),
    OPTS,
  )
  assert.deepEqual(
    resolvePackages(validated, ['scene', 'ui']).map((p) => p.id),
    ['tex', 'phys', 'scene', 'ui'],
  )
  assert.deepEqual(
    resolvePackages(validated, ['ui', 'scene']).map((p) => p.id),
    ['tex', 'ui', 'phys', 'scene'],
  )
  assert.deepEqual(
    resolvePackages(validated, ['scene', 'scene']).map((p) => p.id),
    ['tex', 'phys', 'scene'],
  )
})

test('validateCatalog accepts data binaries and leaves the input mutable', () => {
  const input = catalog({
    packages: [
      pack({
        files: [file('mesh/body.glb', 8), file('mesh/body.bin', 8), file('audio/clip.ogg', 8)],
      }),
    ],
  })
  const out = validateCatalog(input, OPTS)
  assert.equal(out.packages[0].files.length, 3)
  assert.equal(Object.isFrozen(input), false)
  input.id = 'changed'
  assert.equal(out.id, 'demo')
})

const CHUNK = 1048576
const SHA_B = 'b'.repeat(64)
const SHA_C = 'c'.repeat(64)

function chunksFor(bytes, hashes) {
  const out = []
  let left = bytes
  for (let i = 0; i < hashes.length; i++) {
    const size = Math.min(CHUNK, left)
    out.push({bytes: size, sha256: hashes[i]})
    left -= size
  }
  return out
}

function largeFile(path, bytes, sha256, hashes) {
  return {path, bytes, sha256, chunks: chunksFor(bytes, hashes)}
}

test('validateCatalog requires 1MiB chunks for files larger than 1MiB and fileBlocks lists them', () => {
  const small = validateCatalog(
    catalog({packages: [pack({files: [file('mesh/body.bin', CHUNK)]})]}),
    {features: [], maxBytes: CHUNK},
  )
  assert.equal(small.packages[0].files[0].chunks, undefined)
  assert.deepEqual(fileBlocks(small.packages[0].files[0]), [small.packages[0].files[0]])

  const bytes = CHUNK * 3
  const input = catalog({
    packages: [pack({files: [largeFile('mesh/body.bin', bytes, SHA, [SHA, SHA_B, SHA_C])]})],
  })
  const out = validateCatalog(input, {features: [], maxBytes: bytes})
  const stored = out.packages[0].files[0]
  assert.equal(stored.sha256, SHA)
  assert.equal(stored.bytes, bytes)
  assert.equal(stored.chunks.length, 3)
  assert.deepEqual(
    stored.chunks.map((chunk) => chunk.bytes),
    [CHUNK, CHUNK, CHUNK],
  )
  assert.equal(fileBlocks(stored), stored.chunks)
  assert.ok(Object.isFrozen(stored))
  assert.ok(Object.isFrozen(stored.chunks))
  assert.ok(Object.isFrozen(stored.chunks[0]))
  input.packages[0].files[0].chunks[0].bytes = 1
  assert.equal(out.packages[0].files[0].chunks[0].bytes, CHUNK)

  const tailBytes = CHUNK * 2 + 7
  const tail = validateCatalog(
    catalog({
      packages: [pack({files: [largeFile('mesh/body.bin', tailBytes, SHA, [SHA, SHA_B, SHA_C])]})],
    }),
    {features: [], maxBytes: tailBytes},
  )
  assert.deepEqual(
    tail.packages[0].files[0].chunks.map((chunk) => chunk.bytes),
    [CHUNK, CHUNK, 7],
  )
  assert.equal(
    tail.packages[0].files[0].chunks.reduce((sum, chunk) => sum + chunk.bytes, 0),
    tailBytes,
  )

  const maxFile = CHUNK * 64
  const hashes = Array.from({length: 64}, (_, i) => i.toString(16).padStart(64, '0'))
  const capped = validateCatalog(
    catalog({packages: [pack({files: [largeFile('mesh/body.bin', maxFile, SHA, hashes)]})]}),
    {features: [], maxBytes: maxFile},
  )
  assert.equal(capped.packages[0].files[0].chunks.length, 64)
  assert.throws(() =>
    validateCatalog(
      catalog({packages: [pack({files: [file('mesh/body.bin', maxFile + 1)]})]}),
      {features: [], maxBytes: maxFile + 1},
    ),
  )
})

test('validateCatalog rejects malformed chunks', () => {
  const bytes = CHUNK + 3
  const ok = largeFile('mesh/body.bin', bytes, SHA, [SHA, SHA_B])
  const opts = {features: [], maxBytes: bytes + 10}
  assert.ok(validateCatalog(catalog({packages: [pack({files: [ok]})]}), opts))

  assert.throws(() =>
    validateCatalog(catalog({packages: [pack({files: [file('mesh/body.bin', bytes)]})]}), opts),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [pack({files: [{...file('mesh/body.bin', 8), chunks: [{bytes: 8, sha256: SHA}]}]})],
      }),
      OPTS,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [{...file('mesh/body.bin', CHUNK), chunks: [{bytes: CHUNK, sha256: SHA}]}],
          }),
        ],
      }),
      {features: [], maxBytes: CHUNK},
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({packages: [pack({files: [{...ok, chunks: 'nope'}]})]}),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [pack({files: [{...ok, chunks: [{bytes: CHUNK, sha256: SHA}]}]})],
      }),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [
              {
                ...ok,
                chunks: [
                  {bytes: CHUNK, sha256: SHA},
                  {bytes: CHUNK, sha256: SHA_B},
                ],
              },
            ],
          }),
        ],
      }),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [
              {
                ...ok,
                chunks: [
                  {bytes: CHUNK - 1, sha256: SHA},
                  {bytes: 4, sha256: SHA_B},
                ],
              },
            ],
          }),
        ],
      }),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [
              {
                ...ok,
                chunks: [
                  {bytes: CHUNK, sha256: SHA},
                  {bytes: 0, sha256: SHA_B},
                ],
              },
            ],
          }),
        ],
      }),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [
              {
                ...ok,
                chunks: [
                  {bytes: CHUNK, sha256: SHA, extra: true},
                  {bytes: 3, sha256: SHA_B},
                ],
              },
            ],
          }),
        ],
      }),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [
              {
                ...ok,
                chunks: [
                  {bytes: CHUNK, sha256: 'zz'},
                  {bytes: 3, sha256: SHA_B},
                ],
              },
            ],
          }),
        ],
      }),
      opts,
    ),
  )
  assert.throws(() =>
    validateCatalog(
      catalog({
        packages: [
          pack({
            files: [
              {
                path: 'mesh/body.bin',
                bytes,
                sha256: SHA,
                chunks: [
                  {bytes: CHUNK, sha256: SHA},
                  {bytes: 2, sha256: SHA_B},
                ],
              },
            ],
          }),
        ],
      }),
      opts,
    ),
  )
})
