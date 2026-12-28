// Executable acceptance: SQLite district store — restart, offline workshops, CAS.
// Usage: bun qa/district-store.mjs
// Isolated mkdtemp under OS temp only. Worker: --cas DB_PATH OWNER REVISION
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createDistrictStore as openSimulation } from '../web/gameplay/district-store.mjs'
import { createSqliteWorldStore } from '../tools/district-sqlite.mjs'
import { createMemoryWorldStore } from '../web/gameplay/district-world.mjs'

function createDistrictStore({path}) {
  const store = createSqliteWorldStore(path)
  return {...openSimulation({store}), close: () => store.close()}
}

// A failed second operation must preserve the last committed state in memory.
const backend = createMemoryWorldStore()
const left = openSimulation({store: backend})
left.spawn({id:'guard',region:'dock',owner:'a',stock:{}})
const second = openSimulation({store: backend})
left.handoff('guard',{revision:0,owner:'b'})
assert.throws(() => second.handoff('guard',{revision:0,owner:'c'}), /stale revision/i)
assert.equal(second.get('guard').owner, 'b')
assert.equal(second.revision(), 2)
backend.close()


const self = fileURLToPath(import.meta.url)
const repo = fileURLToPath(new URL('..', import.meta.url))
const DAY = 1440
const PATROL = {
  initial: 'idle',
  transitions: [
    { from: 'idle', event: 'patrol', to: 'walk' },
    { from: 'walk', event: 'alert', to: 'aim' },
    { from: 'aim', event: 'clear', to: 'idle' },
  ],
}

if (process.argv[2] === '--cas') {
  const dbPath = process.argv[3]
  const owner = process.argv[4]
  const revision = Number(process.argv[5])
  const store = createDistrictStore({ path: dbPath })
  try {
    const view = store.handoff('crate', { revision, owner, region: 'yard' })
    process.stdout.write(JSON.stringify({ ok: true, owner: view.owner, revision: view.revision }) + '\n')
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, error: String(err.message || err) }) + '\n')
    process.exitCode = 2
  } finally {
    store.close()
  }
} else {
  const root = await mkdtemp(join(tmpdir(), 'district-store-'))
  const dbPath = join(root, 'world.db')
  try {
    // --- seed workshop + NPC knowledge + deferred reward ---
    {
      const store = createDistrictStore({ path: dbPath })
      store.spawn({ id: 'forge', region: 'dock', owner: 'ada', stock: { ore: 5, wood: 2 } })
      store.spawn({ id: 'crate', region: 'dock', owner: 'city', stock: { gem: 1 } })
      store.schedule({ id: 'smelt', entity: 'forge', from: 'ore', to: 'bar', rate: 1, total: 5 })
      store.spawn({id:'guard',region:'dock',owner:'watch',stock:{}})
      store.putNpc({
        id: 'guard',
        mind: {
          id: 'guard',
          context: { clue: 'dock-east', threat: 2 },
          fsm: PATROL,
          historyLimit: 16,
        },
        memory: { ttl: 10_000 },
        observe: {
          tick: 0,
          hits: [{ id: 'thief', kind: 'sight', position: [3, 0, 1], confidence: 0.9 }],
        },
      })
      store.scheduleEvent({
        id: 'quest-pay',
        at: 3 * DAY,
        actor: 'quest',
        payload: { reward: { entity: 'forge', item: 'coin', n: 1 } },
      })
      store.enter('plaza')
      const seeded = store.snapshot()
      assert.equal(seeded.district.active, 'plaza')
      assert.deepEqual(seeded.npcs[0].knowledge, { clue: 'dock-east', threat: 2 })
      assert.equal(seeded.npcs[0].recall.length, 1)
      assert.equal(JSON.stringify(seeded), JSON.stringify(JSON.parse(JSON.stringify(seeded))))
      store.close()
    }

    // --- restart after process exit: offline multi-day stock + reward once ---
    {
      const store = createDistrictStore({ path: dbPath })
      const before = store.snapshot()
      assert.equal(before.district.time, 0)
      assert.equal(before.district.jobs[0].done, 0)
      assert.deepEqual(before.npcs[0].knowledge, { clue: 'dock-east', threat: 2 })
      assert.equal(before.npcs[0].recall[0].id, 'thief')

      const advanced = store.advanceTo(3 * DAY)
      assert.equal(advanced.events.length, 1)
      assert.equal(advanced.events[0].id, 'quest-pay')
      const mid = store.snapshot()
      assert.equal(mid.district.time, 3 * DAY)
      assert.equal(mid.district.jobs[0].done, 5)
      assert.deepEqual(store.get('forge').stock, { bar: 5, coin: 1, wood: 2 })
      assert.deepEqual(mid.matter, { bar: 5, coin: 1, gem: 1, wood: 2 })

      const again = store.advanceTo(3 * DAY)
      assert.deepEqual(again.events, [])
      assert.deepEqual(store.get('forge').stock, { bar: 5, coin: 1, wood: 2 })
      assert.deepEqual(store.matter(), mid.matter)
      store.close()
    }

    // --- reopen: state intact, still no duplicate; living entity handoff ---
    {
      const store = createDistrictStore({ path: dbPath })
      const snap = store.snapshot()
      assert.equal(snap.district.time, 3 * DAY)
      assert.deepEqual(store.get('forge').stock, { bar: 5, coin: 1, wood: 2 })
      assert.deepEqual(snap.npcs[0].knowledge, { clue: 'dock-east', threat: 2 })
      assert.equal(
        JSON.stringify(snap.npcs[0].knowledge),
        JSON.stringify(JSON.parse(JSON.stringify(snap.npcs[0].knowledge))),
      )
      const dup = store.advanceTo(3 * DAY)
      assert.deepEqual(dup.events, [])
      assert.deepEqual(store.get('forge').stock, { bar: 5, coin: 1, wood: 2 })
      const writer = createDistrictStore({ path:dbPath })
      store.handoff('guard',{revision:0,region:'east',owner:'watch2'})
      writer.enter('yard')
      assert.equal(writer.npc('guard').entity.region,'east')
      assert.equal(writer.npc('guard').recall[0].id,'thief')
      writer.close()
      const moved = store.handoff('crate', { revision: 0, region: 'pier', owner: 'ada' })
      assert.deepEqual(moved, {
        id: 'crate',
        region: 'pier',
        owner: 'ada',
        revision: 1,
        stock: { gem: 1 },
      })
      store.close()
    }

    // --- two real Node processes: exactly one CAS winner ---
    {
      const store = createDistrictStore({ path: dbPath })
      const rev = store.get('crate').revision
      assert.equal(rev, 1)
      store.close()

      function cas(owner) {
        return new Promise((resolve, reject) => {
          const child = spawn(process.execPath, [self, '--cas', dbPath, owner, String(rev)], {
            cwd: repo,
          })
          let out = ''
          let err = ''
          child.stdout.setEncoding('utf8')
          child.stderr.setEncoding('utf8')
          child.stdout.on('data', (c) => {
            out += c
          })
          child.stderr.on('data', (c) => {
            err += c
          })
          child.on('error', reject)
          child.on('close', (code) => {
            let body
            try {
              body = JSON.parse(out.trim().split('\n').pop())
            } catch {
              body = { ok: false, error: out || err || 'no output' }
            }
            resolve({ code, body, err, owner })
          })
        })
      }

      const results = await Promise.all([cas('alice'), cas('bob')])
      const wins = results.filter((r) => r.body.ok === true)
      const losses = results.filter((r) => r.body.ok === false)
      assert.equal(wins.length, 1, JSON.stringify(results))
      assert.equal(losses.length, 1, JSON.stringify(results))
      assert.match(losses[0].body.error, /Stale revision/)
      assert.equal(wins[0].body.revision, rev + 1)

      const after = createDistrictStore({ path: dbPath })
      const crate = after.get('crate')
      assert.equal(crate.revision, rev + 1)
      assert.equal(crate.owner, wins[0].body.owner)
      assert.equal(crate.region, 'yard')
      assert.deepEqual(crate.stock, { gem: 1 })
      assert.deepEqual(after.npc('guard').knowledge, { clue: 'dock-east', threat: 2 })
      assert.equal(after.npc('guard').entity.owner,'watch2')
      after.advanceTo(10001)
      assert.deepEqual(after.npc('guard').recall,[])
      assert.equal(after.npc('guard').knowledge.clue,'dock-east')
      after.close()
    }

    console.log(
      JSON.stringify({
        ok: true,
        root,
        checks: [
          'restart-after-exit',
          'multi-day-offline-stock',
          'no-duplicate-reward-or-production',
          'json-safe-npc-knowledge',
          'cas-two-processes-one-winner',
        ],
      }),
    )
  } finally {
    await rm(root, { recursive: true, force: true })
  }
}
