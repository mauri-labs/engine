// Chrome smoke: exported relay dist (MAURI_INDEXEDDB=1) with real player.js and IndexedDB slots.
// Usage: bun qa/slot-player.mjs <exported-relay-dist>
// Build the relay fixture with MAURI_INDEXEDDB=1 before running.
// Loopback-only via qa/http.mjs; skips if Chrome is unavailable.
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import {serveRoots} from './http.mjs'

const gameArg = process.argv[2]
if (!gameArg) {
  console.error('Usage: bun qa/slot-player.mjs <exported-relay-dist>')
  process.exit(2)
}

const gameDir = resolve(gameArg)
const {chromium} = createRequire(new URL('../tools/package.json', import.meta.url))(
  'playwright-core',
)

/** Shared in both page.evaluate runs (Playwright-serialized string). */
const relaySnapshotSource = String.raw`
globalThis.snapRelay = function(player) {
  const st = player.state()
  const ent = st.entities.find((e) => e.id === 'player')
  const tile = ent?.position
    ? [Math.round(ent.position[0]), Math.round(ent.position[2])]
    : null
  return {
    tick: st.tick,
    tile,
    score: st.hud?.score ?? 0,
    count: Number(st.hud?.values?.count ?? 0),
  }
}
`

const SCENE = './scene.json'
const SAVE_GAME = 'relay-game'

function emit(payload) {
  console.log(JSON.stringify(payload))
}

let browser
try {
  browser = await chromium.launch({channel: 'chrome', headless: true})
} catch (err) {
  emit({
    ok: false,
    skipped: true,
    reason: 'Chrome unavailable: ' + String(err?.message || err),
  })
  process.exit(0)
}

const html =
  '<!doctype html><meta charset="utf-8"><title>slot-player</title><style>html,body{margin:0;width:100%;height:100%}</style>'

const {server, port} = await serveRoots({game: gameDir}, '127.0.0.1', async (_req, res, url) => {
  if (url.pathname === '/game/slot-test.html') {
    res.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
    }).end(html)
    return true
  }
  return false
})

const origin = 'http://127.0.0.1:' + port
const testUrl = origin + '/game/slot-test.html'
let exitCode = 0

try {
  const page = await browser.newPage({viewport: {width: 640, height: 360}})
  const pageErrors = []
  page.on('pageerror', err => pageErrors.push(String(err?.message || err)))

  await page.addInitScript({content: relaySnapshotSource})
  await page.goto(testUrl, {waitUntil: 'domcontentloaded'})

  const beforeReload = await page.evaluate(
    async ({scene, saveGame}) => {

      const {startGame} = await import('/game/player.js')
      const {createMemorySlots, slotsNamespace} = await import('/game/save-slots.js')
      const {openIndexedDBSlots} = await import('/game/indexeddb-slots.mjs')

      localStorage.clear()

      let stage
      function makeCanvas() {
        stage?.remove()
        stage = document.createElement('div')
        stage.style.cssText = 'position:relative;width:640px;height:360px'
        const canvas = document.createElement('canvas')
        canvas.style.cssText = 'display:block;width:640px;height:360px'
        stage.append(canvas)
        document.body.append(stage)
        return canvas
      }

      function stepTicks(player, count, input = {}) {
        for (let i = 0; i < count; i++) {
          player.step(1 / 60, i === 0 ? input : {...input, interact: false})
        }
      }

      function localSlotCount(gameKey) {
        const prefix = slotsNamespace(gameKey)
        let count = 0
        for (let i = 0; i < localStorage.length; i++) {
          if (localStorage.key(i)?.startsWith(prefix)) count++
        }
        return count
      }

      async function rejectsWith(promise, check) {
        try {
          await promise
          return false
        } catch (err) {
          return check(err)
        }
      }

      const baseOpts = {paused: true, ui: false, saveKey: saveGame}

      const validation = {
        nullAdapter: await rejectsWith(
          startGame(makeCanvas(), scene, {...baseOpts, saveSlots: null}),
          err => err instanceof TypeError,
        ),
        missingMethod: await rejectsWith(
          startGame(makeCanvas(), scene, {
            ...baseOpts,
            saveSlots: {read() {}, write() {}, list() {}},
          }),
          err => err instanceof TypeError,
        ),
        unawaitedPromise: await rejectsWith(
          startGame(makeCanvas(), scene, {
            ...baseOpts,
            saveSlots: Promise.resolve(createMemorySlots('slot-invalid-promise')),
          }),
          err => err instanceof TypeError,
        ),
      }

      const memKey = 'slot-player-memory'
      const mem = createMemorySlots(memKey)
      const memPlayer = await startGame(makeCanvas(), scene, {...baseOpts, saveKey: memKey, saveSlots: mem})
      const memListIsSync = Array.isArray(memPlayer.listSaves())
      stepTicks(memPlayer, 24, {x: 1, z: 0})
      const memSaved = snapRelay(memPlayer)
      const memSaveIsSync = memPlayer.save('quick') === undefined
      const memListAfterSave = memPlayer.listSaves()

      memPlayer.setMuted(true)
      memPlayer.setBinding('restart', 'keyboard', ['KeyT'])
      const memBindingsIndependent =
        memPlayer.getBindings().restart.keyboard.join(',') === 'KeyT' &&
        localStorage.getItem('engine-sdk.input.v1.' + memKey) !== null &&
        mem.list().join(',') === 'quick'

      stepTicks(memPlayer, 24, {x: -1, z: 0})
      const memDiverged = snapRelay(memPlayer)
      await memPlayer.load('quick')
      const memRestored = snapRelay(memPlayer)
      const memDeleteIsSync = memPlayer.deleteSave('quick') === undefined
      const memListAfterDelete = memPlayer.listSaves()
      memPlayer.dispose()

      const failKey = 'slot-player-fail'
      const failPlayer = await startGame(makeCanvas(), scene, {
        ...baseOpts,
        saveKey: failKey,
        saveSlots: {
          async read() {
            throw Error('idb-read-failed')
          },
          async write() {
            throw Error('idb-write-failed')
          },
          async list() {
            return []
          },
          async remove() {},
        },
      })
      const failWrite = await rejectsWith(
        failPlayer.save('quick'),
        err => /idb-write-failed/.test(err.message),
      )
      const failRead = await rejectsWith(
        failPlayer.load('quick'),
        err => /idb-read-failed/.test(err.message),
      )
      const failLocalSlots = localSlotCount(failKey)
      failPlayer.dispose()

      const idbKey = saveGame
      const idb = await openIndexedDBSlots(idbKey)
      for (const name of await idb.list()) await idb.remove(name)

      const idbPlayer = await startGame(makeCanvas(), scene, {...baseOpts, saveKey: idbKey, saveSlots: idb})
      stepTicks(idbPlayer, 30, {x: 1, z: 0})
      const idbCheckpoint = snapRelay(idbPlayer)
      const idbSavePromise = idbPlayer.save('checkpoint')
      const idbSaveIsPromise = typeof idbSavePromise?.then === 'function'
      await idbSavePromise

      stepTicks(idbPlayer, 20, {x: 0, z: -1})
      const idbQuick = snapRelay(idbPlayer)
      await idbPlayer.save('quick')
      const idbList = await idbPlayer.listSaves()
      const idbLocalSlots = localSlotCount(idbKey)
      idbPlayer.dispose()

      let releaseGate
      let gate = new Promise(resolve => {
        releaseGate = resolve
      })
      const gatedSlots = {
        write: (slot, text) => idb.write(slot, text),
        list: () => idb.list(),
        remove: slot => idb.remove(slot),
        async read(slot) {
          if (slot === 'checkpoint') await gate
          return idb.read(slot)
        },
      }
      const racePlayer = await startGame(makeCanvas(), scene, {...baseOpts, saveKey: idbKey, saveSlots: gatedSlots})
      const staleLoad = racePlayer.load('checkpoint')
      const newerLoad = racePlayer.load('quick')
      await newerLoad
      releaseGate()
      const staleAborted = await rejectsWith(staleLoad, err => err?.name === 'AbortError')
      const afterRace = snapRelay(racePlayer)

      gate = new Promise(resolve => {
        releaseGate = resolve
      })
      const disposedLoad = racePlayer.load('checkpoint')
      racePlayer.dispose()
      releaseGate()
      const disposedAborted = await rejectsWith(
        disposedLoad,
        err => err?.name === 'AbortError' || /closed/i.test(String(err?.message)),
      )
      idb.close()

      return {
        validation,
        memory: {
          memListIsSync,
          memSaveIsSync,
          memDeleteIsSync,
          memListAfterSave,
          memListAfterDelete,
          memLocalSlots: localSlotCount(memKey),
          memBindingsIndependent,
          memSaved,
          memDiverged,
          memRestored,
        },
        failure: {failWrite, failRead, failLocalSlots},
        idb: {
          idbKey,
          idbSaveIsPromise,
          idbList,
          idbLocalSlots,
          idbCheckpoint,
          idbQuick,
          staleAborted,
          afterRace,
          disposedAborted,
        },
      }
    },
    {scene: SCENE, saveGame: SAVE_GAME},
  )

  await page.reload({waitUntil: 'domcontentloaded'})

  const afterReload = await page.evaluate(
    async ({scene, saveGame, idbKey}) => {

      const {startGame} = await import('/game/player.js')
      const {openIndexedDBSlots} = await import('/game/indexeddb-slots.mjs')

      const stage = document.createElement('div')
      stage.style.cssText = 'position:relative;width:640px;height:360px'
      const canvas = document.createElement('canvas')
      canvas.style.cssText = 'display:block;width:640px;height:360px'
      stage.append(canvas)
      document.body.append(stage)

      const idb = await openIndexedDBSlots(idbKey)
      const player = await startGame(canvas, scene, {
        paused: true,
        ui: false,
        saveKey: saveGame,
        saveSlots: idb,
      })
      const fresh = snapRelay(player)
      const listBeforeDelete = await player.listSaves()
      await player.load('checkpoint')
      const restored = snapRelay(player)
      await player.deleteSave('quick')
      const listAfterDelete = await player.listSaves()
      await player.deleteSave('checkpoint')
      const listFinal = await player.listSaves()
      player.dispose()
      idb.close()

      return {fresh, listBeforeDelete, restored, listAfterDelete, listFinal}
    },
    {scene: SCENE, saveGame: SAVE_GAME, idbKey: beforeReload.idb.idbKey},
  )

  if (pageErrors.length) throw new Error('page errors: ' + pageErrors.join('; '))

  assert.equal(beforeReload.validation.nullAdapter, true)
  assert.equal(beforeReload.validation.missingMethod, true)
  assert.equal(beforeReload.validation.unawaitedPromise, true)

  const mem = beforeReload.memory
  assert.equal(mem.memListIsSync, true)
  assert.equal(mem.memSaveIsSync, true)
  assert.equal(mem.memDeleteIsSync, true)
  assert.deepEqual(mem.memListAfterSave, ['quick'])
  assert.deepEqual(mem.memListAfterDelete, [])
  assert.equal(mem.memLocalSlots, 0)
  assert.equal(mem.memBindingsIndependent, true)
  assert.ok(mem.memSaved.tick > 0)
  assert.notEqual(mem.memDiverged.tick, mem.memSaved.tick)
  assert.deepEqual(mem.memRestored, mem.memSaved)

  assert.equal(beforeReload.failure.failWrite, true)
  assert.equal(beforeReload.failure.failRead, true)
  assert.equal(beforeReload.failure.failLocalSlots, 0)

  const idb = beforeReload.idb
  assert.equal(idb.idbSaveIsPromise, true)
  assert.deepEqual(idb.idbList, ['checkpoint', 'quick'])
  assert.equal(idb.idbLocalSlots, 0)
  assert.ok(idb.idbCheckpoint.tick > 0)
  assert.notEqual(idb.idbQuick.tick, idb.idbCheckpoint.tick)
  assert.equal(idb.staleAborted, true)
  assert.deepEqual(idb.afterRace, idb.idbQuick)
  assert.equal(idb.disposedAborted, true)

  assert.equal(afterReload.fresh.tick, 0)
  assert.deepEqual(afterReload.listBeforeDelete, ['checkpoint', 'quick'])
  assert.deepEqual(afterReload.restored, idb.idbCheckpoint)
  assert.deepEqual(afterReload.listAfterDelete, ['checkpoint'])
  assert.deepEqual(afterReload.listFinal, [])

  emit({
    ok: true,
    skipped: false,
    chrome: browser.version(),
    port,
    origin,
    result: {beforeReload, afterReload},
  })
} catch (err) {
  exitCode = 1
  emit({
    ok: false,
    skipped: false,
    chrome: browser.version(),
    port,
    error: String(err?.message || err),
  })
} finally {
  await browser.close()
  await new Promise(resolve => server.close(resolve))
}

process.exit(exitCode)