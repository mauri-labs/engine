import test from 'node:test'
import assert from 'node:assert/strict'
import {memoryPackageStore} from './package-store.mjs'

const hash = (ch) => ch.repeat(64)
const bytes = (...values) => Uint8Array.from(values)

test('two unconfirmed upgrades then rollback retain the last confirmed version', async () => {
  const store = memoryPackageStore()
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

  await assert.rejects(store.rollback('world', 'pack', 'v2', [b]))
  await store.rollback('world', 'pack', 'v3', [c])
  assert.deepEqual(await store.current('world', 'pack'), {version: 'v1', hashes: [a]})
  assert.deepEqual(await store.read('world', a), bytes(1))
  await assert.rejects(store.rollback('world', 'pack', 'v3', [c]))
  await assert.rejects(store.rollback('world', 'pack', 'v2', [b]))
  await store.trim('world', 1)
  assert.deepEqual(await store.read('world', a), bytes(1))
  assert.equal(await store.read('world', b), undefined)
  assert.equal(await store.read('world', c), undefined)
})

test('stale activation is rejected while confirm is in flight', async () => {
  const store = memoryPackageStore()
  const a = hash('a'), b = hash('b'), c = hash('c')
  await store.put('world', a, bytes(1))
  await store.put('world', b, bytes(2))
  await store.put('world', c, bytes(3))
  await store.activate('world', 'pack', 'v1', [a], null)
  await store.confirm('world', 'pack', 'v1', [a])
  const confirmed = await store.current('world', 'pack')
  await store.activate('world', 'pack', 'v2', [b], confirmed)
  const live = await store.current('world', 'pack')

  const confirming = store.confirm('world', 'pack', 'v2', [b])
  const stale = store.activate('world', 'pack', 'v3', [c], confirmed)
  await assert.rejects(stale)
  await confirming
  assert.deepEqual(await store.current('world', 'pack'), live)
  await assert.rejects(store.confirm('world', 'pack', 'v1', [a]))
  await assert.rejects(store.rollback('world', 'pack', 'v2', [b]))
  await store.trim('world', 1)
  assert.equal(await store.read('world', a), undefined)
  assert.deepEqual(await store.read('world', b), bytes(2))
  assert.equal(await store.read('world', c), undefined)
})

test('concurrent trim keeps the live set', async () => {
  const store = memoryPackageStore()
  const live = hash('a'), next = hash('b'), extra = hash('c')
  await store.put('world', live, bytes(1, 1))
  await store.put('world', next, bytes(2, 2))
  await store.put('world', extra, bytes(3, 3, 3))
  await store.activate('world', 'pack', 'v1', [live], null)
  await store.confirm('world', 'pack', 'v1', [live])
  await store.activate('world', 'pack', 'v2', [next], await store.current('world', 'pack'))

  const trimmed = store.trim('world', 0)
  const readingLive = store.read('world', live)
  const readingNext = store.read('world', next)
  const current = store.current('world', 'pack')
  await trimmed
  assert.deepEqual(await readingLive, bytes(1, 1))
  assert.deepEqual(await readingNext, bytes(2, 2))
  assert.deepEqual(await current, {version: 'v2', hashes: [next]})
  assert.equal(await store.read('world', extra), undefined)
})

test('concurrent trim of an uncommitted set makes activation fail', async () => {
  const store = memoryPackageStore()
  const staged = hash('a')
  await store.put('world', staged, bytes(9, 9))

  const trimmed = store.trim('world', 0)
  const activated = store.activate('world', 'pack', 'v1', [staged], null)
  await trimmed
  await assert.rejects(activated)
  assert.equal(await store.current('world', 'pack'), undefined)
  assert.equal(await store.read('world', staged), undefined)
})
