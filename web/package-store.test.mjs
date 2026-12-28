import test from 'node:test'
import assert from 'node:assert/strict'
import {memoryPackageStore, openPackageStore} from './package-store.mjs'

const hash = (ch) => ch.repeat(64)
const bytes = (...values) => Uint8Array.from(values)

async function withStore(run) {
  const store = memoryPackageStore()
  await run(store)
}

async function withBackends(run) {
  await withStore(run)
  if (typeof indexedDB === 'undefined') return
  const store = await openPackageStore('package-store-test-' + Date.now() + '-' + Math.random())
  try {
    await run(store)
  } finally {
    store.close?.()
  }
}

test('read returns a copy and missing blocks stay undefined', async () => {
  await withStore(async (store) => {
    const key = hash('a')
    const data = bytes(1, 2, 3)
    assert.equal(await store.read('world', key), undefined)
    await store.put('world', key, data)
    data[0] = 9
    const stored = await store.read('world', key)
    assert.deepEqual(stored, bytes(1, 2, 3))
    stored[1] = 8
    assert.deepEqual(await store.read('world', key), bytes(1, 2, 3))
  })
})

test('activate is atomic and only points at a complete block set', async () => {
  await withStore(async (store) => {
    const a = hash('a'), b = hash('b'), c = hash('c')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2))
    await assert.rejects(store.activate('world', 'pack', 'v1', [a, b, c]))
    assert.equal(await store.current('world', 'pack'), undefined)
    await store.put('world', c, bytes(3))
    await store.activate('world', 'pack', 'v1', [a, b, c])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a, b, c]})

    await store.put('world', hash('d'), bytes(4))
    await assert.rejects(store.activate('world', 'pack', 'v2', [a, hash('d'), hash('e')]))
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a, b, c]})
  })
})

test('previous blocks stay pinned until confirm and stale rollback is rejected', async () => {
  await withStore(async (store) => {
    const oldHash = hash('1'), nextHash = hash('2'), extra = hash('3')
    await store.put('world', oldHash, bytes(1, 1))
    await store.put('world', nextHash, bytes(2, 2))
    await store.put('world', extra, bytes(3, 3, 3))
    await store.activate('world', 'pack', 'v1', [oldHash])
    await store.confirm('world', 'pack', 'v1', [oldHash])
    await store.activate('world', 'pack', 'v2', [nextHash])

    assert.deepEqual(await store.current('world', 'pack'), {version: 'v2', hashes: [nextHash]})
    assert.deepEqual(await store.read('world', oldHash), bytes(1, 1))
    await store.trim('world', 4)
    assert.deepEqual(await store.read('world', oldHash), bytes(1, 1))
    assert.deepEqual(await store.read('world', nextHash), bytes(2, 2))
    assert.equal(await store.read('world', extra), undefined)

    await assert.rejects(store.confirm('world', 'pack', 'v1', [oldHash]))
    await assert.rejects(store.rollback('world', 'pack', 'v1', [oldHash]))
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v2', hashes: [nextHash]})

    await store.rollback('world', 'pack', 'v2', [nextHash])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [oldHash]})
    await assert.rejects(store.rollback('world', 'pack', 'v2', [nextHash]))
    await store.confirm('world', 'pack', 'v1', [oldHash])
    await store.trim('world', 2)
    assert.equal(await store.read('world', nextHash), undefined)
    assert.deepEqual(await store.read('world', oldHash), bytes(1, 1))
  })
})

test('scopes isolate blocks, activations, trim and clear', async () => {
  await withStore(async (store) => {
    const shared = hash('a'), other = hash('b')
    await store.put('alpha', shared, bytes(1))
    await store.put('beta', shared, bytes(2))
    await store.put('beta', other, bytes(3, 3))
    await store.activate('alpha', 'pack', 'v1', [shared])
    await store.activate('beta', 'pack', 'v9', [shared, other])

    assert.deepEqual(await store.read('alpha', shared), bytes(1))
    assert.deepEqual(await store.read('beta', shared), bytes(2))
    assert.deepEqual(await store.current('alpha', 'pack'), {version: 'v1', hashes: [shared]})
    assert.deepEqual(await store.current('beta', 'pack'), {version: 'v9', hashes: [shared, other]})

    await store.trim('alpha', 0)
    assert.deepEqual(await store.read('alpha', shared), bytes(1))
    assert.deepEqual(await store.read('beta', other), bytes(3, 3))

    await store.clearScope('alpha')
    assert.equal(await store.read('alpha', shared), undefined)
    assert.equal(await store.current('alpha', 'pack'), undefined)
    assert.deepEqual(await store.read('beta', shared), bytes(2))
    assert.deepEqual(await store.current('beta', 'pack'), {version: 'v9', hashes: [shared, other]})
  })
})

test('quota error preserves the previous block and activation', async () => {
  const store = memoryPackageStore({quotaBytes: 4})
  const keep = hash('a'), extra = hash('b')
  await store.put('world', keep, bytes(1, 2, 3, 4))
  await store.activate('world', 'pack', 'v1', [keep])
  await store.confirm('world', 'pack', 'v1', [keep])
  await assert.rejects(store.put('world', extra, bytes(5, 6, 7, 8)), {name: 'QuotaExceededError'})
  assert.deepEqual(await store.read('world', keep), bytes(1, 2, 3, 4))
  assert.equal(await store.read('world', extra), undefined)
  assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [keep]})
})

test('confirm drops only the previous generation', async () => {
  await withStore(async (store) => {
    const first = hash('a'), second = hash('b')
    await store.put('world', first, bytes(1))
    await store.put('world', second, bytes(2))
    await store.activate('world', 'pack', 'v1', [first])
    await store.activate('world', 'pack', 'v2', [second])
    await store.confirm('world', 'pack', 'v2', [second])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v2', hashes: [second]})
    await assert.rejects(store.rollback('world', 'pack', 'v2', [second]))
    await store.trim('world', 1)
    assert.equal(await store.read('world', first), undefined)
    assert.deepEqual(await store.read('world', second), bytes(2))
  })
})

test('activate CAS uses null or the previous current() snapshot and rejects conflicts', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b'), c = hash('c')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2))
    await store.put('world', c, bytes(3))

    await assert.rejects(store.activate('world', 'pack', 'v1', [a], {version: 'v0', hashes: [a]}))
    assert.equal(await store.current('world', 'pack'), undefined)

    await store.activate('world', 'pack', 'v1', [a], null)
    const first = await store.current('world', 'pack')
    assert.deepEqual(first, {version: 'v1', hashes: [a]})

    await store.activate('world', 'pack', 'v1', [a], null)
    await store.activate('world', 'pack', 'v1', [a], first)
    assert.deepEqual(await store.current('world', 'pack'), first)

    await assert.rejects(store.activate('world', 'pack', 'v2', [b], null))
    assert.deepEqual(await store.current('world', 'pack'), first)

    await store.activate('world', 'pack', 'v2', [b], first)
    const second = await store.current('world', 'pack')
    assert.deepEqual(second, {version: 'v2', hashes: [b]})

    await store.activate('world', 'pack', 'v2', [b], first)
    assert.deepEqual(await store.current('world', 'pack'), second)

    await assert.rejects(store.activate('world', 'pack', 'v3', [c], first))
    assert.deepEqual(await store.current('world', 'pack'), second)

    await store.put('other', a, bytes(9))
    await store.activate('other', 'pack', 'v1', [a])
    await store.activate('world', 'pack', 'v3', [c], second)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v3', hashes: [c]})
    assert.deepEqual(await store.current('other', 'pack'), {version: 'v1', hashes: [a]})
  })
})

test('unconfirmed installs keep the last confirmed generation across replacements', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b'), c = hash('c'), extra = hash('d')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2, 2))
    await store.put('world', c, bytes(3, 3, 3))
    await store.put('world', extra, bytes(4, 4, 4, 4))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.confirm('world', 'pack', 'v1', [a])
    const confirmed = await store.current('world', 'pack')

    await store.activate('world', 'pack', 'v2', [b], confirmed)
    await store.activate('world', 'pack', 'v3', [c], await store.current('world', 'pack'))
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v3', hashes: [c]})

    await store.trim('world', 4)
    assert.deepEqual(await store.read('world', a), bytes(1))
    assert.deepEqual(await store.read('world', c), bytes(3, 3, 3))
    assert.equal(await store.read('world', extra), undefined)

    await store.rollback('world', 'pack', 'v3', [c])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
    await assert.rejects(store.rollback('world', 'pack', 'v3', [c]))
    await store.trim('world', 1)
    assert.deepEqual(await store.read('world', a), bytes(1))
    assert.equal(await store.read('world', b), undefined)
    assert.equal(await store.read('world', c), undefined)
  })
})

test('first unconfirmed rollback removes the active package', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b')
    await store.put('world', a, bytes(1, 1))
    await store.put('world', b, bytes(2, 2))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.activate('world', 'pack', 'v2', [b])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v2', hashes: [b]})

    await store.rollback('world', 'pack', 'v2', [b])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})

    await store.rollback('world', 'pack', 'v1', [a])
    assert.equal(await store.current('world', 'pack'), undefined)
    await assert.rejects(store.rollback('world', 'pack', 'v1', [a]))
    await store.trim('world', 0)
    assert.equal(await store.read('world', a), undefined)
    assert.equal(await store.read('world', b), undefined)

    await store.put('world', a, bytes(1, 1))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.confirm('world', 'pack', 'v1', [a])
    await assert.rejects(store.rollback('world', 'pack', 'v1', [a]))
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
  })
})

test('same-version hash changes make confirm and rollback stale until hashes match', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2, 2))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.confirm('world', 'pack', 'v1', [a])
    await store.activate('world', 'pack', 'v1', [a, b], await store.current('world', 'pack'))
    const current = await store.current('world', 'pack')
    assert.deepEqual(current, {version: 'v1', hashes: [a, b]})

    await assert.rejects(store.confirm('world', 'pack', 'v1'))
    await assert.rejects(store.rollback('world', 'pack', 'v1'))
    await assert.rejects(store.confirm('world', 'pack', 'v1', [a]))
    await assert.rejects(store.rollback('world', 'pack', 'v1', [a]))
    assert.deepEqual(await store.current('world', 'pack'), current)
    await store.trim('world', 3)
    assert.deepEqual(await store.read('world', a), bytes(1))
    assert.deepEqual(await store.read('world', b), bytes(2, 2))

    await store.rollback('world', 'pack', 'v1', [a, b])
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
  })
})

test('restorePending rolls an interrupted update back to the confirmed version', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b'), c = hash('c')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2))
    await store.put('world', c, bytes(3))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.confirm('world', 'pack', 'v1', [a])
    await store.activate('world', 'pack', 'v2', [b])
    await store.activate('world', 'pack', 'v3', [c])

    assert.equal(await store.restorePending('world', 'pack'), true)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
    assert.equal(await store.restorePending('world', 'pack'), false)
    await assert.rejects(store.rollback('world', 'pack', 'v1', [a]), /Stale rollback/)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
  })
})

test('restorePending requires a confirmed previous and keeps confirmed records', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.activate('world', 'pack', 'v2', [b])

    assert.equal(await store.restorePending('world', 'pack'), false)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v2', hashes: [b]})

    await store.confirm('world', 'pack', 'v2', [b])
    assert.equal(await store.restorePending('world', 'pack'), false)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v2', hashes: [b]})
  })
})

test('restorePending leaves missing packages and first installs alone', async () => {
  await withBackends(async (store) => {
    const a = hash('a')
    assert.equal(await store.restorePending('world', 'pack'), false)
    assert.equal(await store.current('world', 'pack'), undefined)

    await store.put('world', a, bytes(1))
    await store.activate('world', 'pack', 'v1', [a], null)
    assert.equal(await store.restorePending('world', 'pack'), false)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})

    await assert.rejects(store.restorePending('', 'pack'), TypeError)
    await assert.rejects(store.restorePending('world', ''), TypeError)
  })
})

test('restorePending only touches the requested scope and id', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b')
    for (const scope of ['alpha', 'beta']) {
      await store.put(scope, a, bytes(1))
      await store.put(scope, b, bytes(2))
    }
    for (const [scope, id] of [['alpha', 'pack'], ['alpha', 'other'], ['beta', 'pack']]) {
      await store.activate(scope, id, 'v1', [a], null)
      await store.confirm(scope, id, 'v1', [a])
      await store.activate(scope, id, 'v2', [b])
    }

    assert.equal(await store.restorePending('gamma', 'pack'), false)
    assert.equal(await store.restorePending('alpha', 'pack'), true)
    assert.deepEqual(await store.current('alpha', 'pack'), {version: 'v1', hashes: [a]})
    assert.deepEqual(await store.current('alpha', 'other'), {version: 'v2', hashes: [b]})
    assert.deepEqual(await store.current('beta', 'pack'), {version: 'v2', hashes: [b]})
  })
})

test('restorePending reverts a same-version extension', async () => {
  await withBackends(async (store) => {
    const a = hash('a'), b = hash('b')
    await store.put('world', a, bytes(1))
    await store.put('world', b, bytes(2))
    await store.activate('world', 'pack', 'v1', [a], null)
    await store.confirm('world', 'pack', 'v1', [a])
    await store.activate('world', 'pack', 'v1', [a, b], await store.current('world', 'pack'))

    assert.equal(await store.restorePending('world', 'pack'), true)
    assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
  })
})

test('openPackageStore exposes the same contract when IndexedDB is present', {
  skip: typeof indexedDB === 'undefined'
}, async () => {
  const name = 'package-store-test-' + Date.now()
  const store = await openPackageStore(name)
  const key = hash('c')
  await store.put('world', key, bytes(7, 8))
  await store.activate('world', 'pack', 'v1', [key])
  assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [key]})
  assert.deepEqual(await store.read('world', key), bytes(7, 8))
  await store.confirm('world', 'pack', 'v1', [key])
  await store.clearScope('world')
  assert.equal(await store.current('world', 'pack'), undefined)
  store.close?.()
})
