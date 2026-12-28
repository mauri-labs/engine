// Shared conformance for memory and SQLite world storage adapters.
// Usage: bun qa/district-adapters.mjs

import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createMemoryWorldStore, isWorldStoreError, validate, validateWorld } from '../web/gameplay/district-world.mjs'
import { createSqliteWorldStore } from '../tools/district-sqlite.mjs'

const MAX_REVISION = Number.MAX_SAFE_INTEGER

/**
 * @param {() => { load: Function, commit: Function, close: Function }} createStore
 * @param {{ label: string, restart?: () => Promise<{ load: Function, commit: Function, close: Function }> }} options
 */
export async function runWorldStoreConformance(createStore, options = { label: 'store' }) {
  const { label } = options

  function open() {
    return createStore()
  }

  // missing_loads_none_and_commits_from_zero
  {
    const store = open()
    try {
      assert.equal(store.load('harbor'), null)
      const rev = store.commit('harbor', 0, 'boot', '{"districts":[],"owners":{}}')
      assert.equal(rev, 1)
      assert.deepEqual(store.load('harbor'), {
        body: '{"districts":[],"owners":{}}',
        revision: 1,
      })
    } finally {
      store.close()
    }
  }

  // assert_conformance (postgres adapter parity)
  {
    const store = open()
    try {
      assert.equal(store.load('harbor'), null)

      const body = '{"districts":{"pier":{"owners":["a"]}}}'
      assert.equal(store.commit('harbor', 0, 'req-1', body), 1)
      const snap = store.load('harbor')
      assert.equal(snap.revision, 1)
      assert.equal(snap.body, body)

      assert.equal(store.commit('harbor', 0, 'req-1', body), 1)
      assert.equal(store.load('harbor').revision, 1)

      assert.throws(
        () => store.commit('harbor', 0, 'req-1', '{"districts":{}}'),
        (e) => isWorldStoreError(e, 'AlreadyExists'),
      )
      assert.throws(
        () => store.commit('harbor', 1, 'req-1', body),
        (e) => isWorldStoreError(e, 'AlreadyExists'),
      )
      assert.throws(
        () => store.commit('harbor', 0, 'req-2', body),
        (e) => isWorldStoreError(e, 'WouldBlock'),
      )

      const next = '{"districts":{"pier":{"owners":["a","b"]}}}'
      assert.equal(store.commit('harbor', 1, 'req-2', next), 2)
      assert.equal(store.load('harbor').body, next)
      assert.equal(store.commit('harbor', 0, 'req-1', body), 1)

      for (const bad of ['', 'a'.repeat(129)]) {
        assert.throws(() => validateWorld(bad), (e) => isWorldStoreError(e, 'InvalidInput'), bad)
        assert.throws(() => store.load(bad), (e) => isWorldStoreError(e, 'InvalidInput'), bad)
        assert.throws(() => store.commit(bad, 0, 'r', '{}'), (e) => isWorldStoreError(e, 'InvalidInput'), bad)
      }
      assert.throws(() => validate('harbor', 0, '', '{}'), (e) => isWorldStoreError(e, 'InvalidInput'))
      assert.throws(() => validate('harbor', 0, 'r', 'not-json'), (e) => isWorldStoreError(e, 'InvalidInput'))
      assert.throws(() => validate('harbor', MAX_REVISION, 'r', '{}'), (e) => isWorldStoreError(e, 'InvalidInput'))
      assert.throws(() => store.commit('harbor', 0, '', '{}'), (e) => isWorldStoreError(e, 'InvalidInput'))
      assert.throws(() => store.commit('harbor', 2, 'r', 'not-json'), (e) => isWorldStoreError(e, 'InvalidInput'))
    } finally {
      store.close()
    }
  }

  // exact_replay_returns_original_revision_without_writes (memory semantics)
  {
    const store = open()
    try {
      const body = '{"a":1}'
      assert.equal(store.commit('w', 0, 'req-1', body), 1)
      assert.equal(store.commit('w', 1, 'req-2', '{"a":2,"owners":{"n":1}}'), 2)
      assert.equal(store.commit('w', 0, 'req-1', body), 1)
      assert.deepEqual(store.load('w'), {
        revision: 2,
        body: '{"a":2,"owners":{"n":1}}',
      })
    } finally {
      store.close()
    }
  }

  // conflicting_receipt_is_already_exists
  {
    const store = open()
    try {
      store.commit('w', 0, 'once', '{"v":1}')
      assert.throws(
        () => store.commit('w', 0, 'once', '{"v":2}'),
        (e) => isWorldStoreError(e, 'AlreadyExists'),
      )
      assert.throws(
        () => store.commit('w', 1, 'once', '{"v":1}'),
        (e) => isWorldStoreError(e, 'AlreadyExists'),
      )
    } finally {
      store.close()
    }
  }

  // stale_expected_is_would_block
  {
    const store = open()
    try {
      store.commit('w', 0, 'a', '{}')
      assert.throws(
        () => store.commit('w', 0, 'b', '{"x":1}'),
        (e) => isWorldStoreError(e, 'WouldBlock'),
      )
    } finally {
      store.close()
    }
  }

  // validate_rejects_expected_bound
  {
    assert.throws(() => validate('ok', MAX_REVISION, 'r', '{}'), (e) => isWorldStoreError(e, 'InvalidInput'))
    validate('ok', MAX_REVISION - 1, 'r', '{}')
    assert.equal(validateWorld('x'.repeat(128)), undefined)
  }

  if (options.restart) {
    const body = '{"districts":["pier"],"owners":{"a":1}}'
    const advanced = '{"districts":["pier","yard"],"owners":{"a":1}}'
    let store = open()
    try {
      assert.equal(store.commit('harbor', 0, 'boot', body), 1)
      assert.equal(store.commit('harbor', 1, 'shift', advanced), 2)
    } finally {
      store.close()
    }

    store = await options.restart()
    try {
      assert.deepEqual(store.load('harbor'), { body: advanced, revision: 2 })
      assert.equal(store.commit('harbor', 0, 'boot', body), 1)
      assert.equal(
        store.load('harbor').revision,
        2,
        `${label}: replay must not rewrite the world`,
      )
    } finally {
      store.close()
    }

    // two_handles_cas_race
    const racePath = options.racePath
    if (racePath) {
      const a = createSqliteWorldStore(racePath)
      const b = createSqliteWorldStore(racePath)
      const raceBody = '{"owners":{"a":1,"b":2}}'
      const left = (() => {
        try {
          return { ok: true, rev: a.commit('race', 0, 'left', raceBody) }
        } catch (err) {
          return { ok: false, code: err instanceof Error && 'code' in err ? err.code : null }
        }
      })()
      const right = (() => {
        try {
          return { ok: true, rev: b.commit('race', 0, 'right', raceBody) }
        } catch (err) {
          return { ok: false, code: err instanceof Error && 'code' in err ? err.code : null }
        }
      })()
      let winners = 0
      let blocked = 0
      for (const result of [left, right]) {
        if (result.ok) {
          assert.equal(result.rev, 1)
          winners += 1
        } else if (result.code === 'WouldBlock') {
          blocked += 1
        } else {
          throw new Error(`unexpected race result: ${JSON.stringify(result)}`)
        }
      }
      assert.equal(winners, 1)
      assert.equal(blocked, 1)
      assert.equal(a.load('race').revision, 1)
      assert.equal(b.load('race').revision, 1)
      a.close()
      b.close()
    }

    // two_handles_exact_replay_shares_revision
    if (racePath) {
      const replayPath = racePath.replace(/world\.db$/, 'replay.db')
      const a = createSqliteWorldStore(replayPath)
      const b = createSqliteWorldStore(replayPath)
      const idemBody = '{"k":true}'
      assert.equal(a.commit('idem', 0, 'same', idemBody), 1)
      assert.equal(b.commit('idem', 0, 'same', idemBody), 1)
      assert.equal(b.load('idem').revision, 1)
      a.close()
      b.close()
    }
  }
}

const invoked = process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]

if (invoked) {
  await runWorldStoreConformance(() => createMemoryWorldStore(), { label: 'memory' })

  const root = await mkdtemp(join(tmpdir(), 'district-adapters-'))
  const replayBase = join(root, 'world.db')
  try {
    let pathRef, sequence=0
    await runWorldStoreConformance(
      () => createSqliteWorldStore(pathRef=join(root, `suite-${sequence++}.db`)),
      {
        label: 'sqlite',
        racePath: replayBase,
        restart: async () => {
          return createSqliteWorldStore(pathRef)
        },
      },
    )
  } finally {
    await rm(root, { recursive: true, force: true })
  }

  console.log('district-adapters: ok')
}