import {test} from 'node:test'
import assert from 'node:assert/strict'
import {selectLevel, projectedPixels} from './selection.mjs'
import {geometryCache} from './cache.mjs'
import {groupHlod} from './hlod.mjs'
import {rangeBytes} from './range.mjs'
test('screen projection and stable selection', () => {
  assert.equal(projectedPixels({diameter: 4, height: 720, orthoHeight: 72}), 40)
  assert.equal(selectLevel({pixels: 40, thresholds: [220, 70], previous: 0}), 2)
  assert.equal(selectLevel({pixels: 69, thresholds: [220, 70], previous: 1, hysteresis: 0.1}), 1)
})
test('one work item per key and byte budget', async () => {
  const c = geometryCache({maxBytes: 8})
  let n = 0
  const make = async () => {
    n++
    return new Uint8Array(6)
  }
  await Promise.all([c.get('a', make), c.get('a', make)])
  assert.equal(n, 1)
  await c.get('b', make)
  await c.get('a', make)
  assert.equal(n, 3)
})
test('cluster grouping', () => {
  const g = groupHlod(
    [
      {id: 'a', center: [1, 0, 1], radius: 1},
      {id: 'b', center: [2, 0, 2], radius: 2},
    ],
    10,
  )
  assert.equal(g.length, 1)
  assert.deepEqual(g[0].ids, ['a', 'b'])
  assert.ok(g[0].radius >= 2)
})
test('whole response fallback', async () => {
  const b = await rangeBytes('fixture', 1, 3, {fetcher: async () => new Response(Uint8Array.of(1, 2, 3, 4))})
  assert.deepEqual([...b], [2, 3])
})
