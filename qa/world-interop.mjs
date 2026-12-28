// JS ↔ Rust SQLite world snapshot+receipt interop.
// Usage: bun qa/world-interop.mjs <seed|confirm> <db-path>
// Driven by crates/persistence/tests/world_interop.rs (tempdir DB owned by Rust).

import assert from 'node:assert/strict'
import { fileURLToPath } from 'node:url'
import { createSqliteWorldStore } from '../tools/district-sqlite.mjs'

/** Shared with crates/persistence/tests/world_interop.rs */
export const fixture = {
  world: 'harbor',
  bootRequest: 'boot',
  shiftRequest: 'shift',
  bootBody: '{"districts":["pier"],"owners":{"a":1}}',
  shiftBody: '{"districts":["pier","yard"],"owners":{"a":1}}',
}

/**
 * JS creates the first world snapshot+receipt in the shared SQLite file.
 * @param {string} path
 */
export function seed(path) {
  const store = createSqliteWorldStore(path)
  try {
    assert.equal(store.load(fixture.world), null)
    assert.equal(
      store.commit(fixture.world, 0, fixture.bootRequest, fixture.bootBody),
      1,
    )
    assert.deepEqual(store.load(fixture.world), {
      revision: 1,
      body: fixture.bootBody,
    })
  } finally {
    store.close()
  }
}

/**
 * After Rust's second commit: load current snapshot and exact-replay both receipts.
 * @param {string} path
 */
export function confirm(path) {
  const store = createSqliteWorldStore(path)
  try {
    assert.deepEqual(store.load(fixture.world), {
      revision: 2,
      body: fixture.shiftBody,
    })
    assert.equal(
      store.commit(fixture.world, 0, fixture.bootRequest, fixture.bootBody),
      1,
    )
    assert.equal(
      store.load(fixture.world).revision,
      2,
      'exact replay must not rewrite the world',
    )
    assert.equal(
      store.commit(fixture.world, 1, fixture.shiftRequest, fixture.shiftBody),
      2,
    )
    assert.deepEqual(store.load(fixture.world), {
      revision: 2,
      body: fixture.shiftBody,
    })
  } finally {
    store.close()
  }
}

const invoked =
  process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]

if (invoked) {
  const phase = process.argv[2]
  const dbPath = process.argv[3]
  if ((phase !== 'seed' && phase !== 'confirm') || typeof dbPath !== 'string' || dbPath === '') {
    console.error('Usage: bun qa/world-interop.mjs <seed|confirm> <db-path>')
    process.exit(2)
  }
  if (phase === 'seed') {
    seed(dbPath)
  } else {
    confirm(dbPath)
  }
  console.log(JSON.stringify({ ok: true, phase, dbPath }))
}
