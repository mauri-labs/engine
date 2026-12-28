// Node QA: web/2d/trace.mjs + breakwater rules, replay parity, wasm field, owner lifetime.
// Usage: bun qa/trace-2d.mjs report.json
import assert from 'node:assert/strict'
import {mkdir, readFile, writeFile} from 'node:fs/promises'
import {dirname, resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import level from '../examples/breakwater/islands.tilemap.json' with {type: 'json'}
import {forecast, hash, initial, journal} from '../examples/breakwater/rules.mjs'
import {createSession} from '../examples/breakwater/session.mjs'
import {createGrid, UNREACHABLE} from '../web/2d/path.mjs'
import {createTrace, firstDivergence} from '../web/2d/trace.mjs'
import {createWasmField} from '../web/2d/wasm-field.mjs'

const W = 8
const CELLS = 64
const MAX_STEP = 3
const ACTIONS = [41, 25, 8, 0, 3, 20, 14]
const sea = level.layers[0].data
const jsGrid = createGrid(W, W)

function heapSnap() {
  const u = process.memoryUsage()
  return {
    heapUsed: u.heapUsed,
    heapTotal: u.heapTotal,
    external: u.external,
    arrayBuffers: u.arrayBuffers,
  }
}

function reef(i) {
  return sea[i] === 1
}

function flooded(state, index) {
  const n = (state.turn / 2) | 0
  if (n <= 0) return false
  return ((index / W) | 0) >= W - n
}

function costsOf(state) {
  const costs = new Uint8Array(CELLS)
  for (let i = 0; i < CELLS; i++) {
    if (reef(i) || flooded(state, i)) costs[i] = 0
    else costs[i] = 1
  }
  for (const c of state.crates) if (c >= 0) costs[c] = 0
  if (state.boat >= 0) costs[state.boat] = 1
  return costs
}

function seriesRow(trace) {
  return trace.snapshot().map(e => ({tick: e.tick, hash: e.hash}))
}

function traceJournal(actions, trace) {
  let state = initial()
  trace.begin(state.turn)
  trace.end(String(hash(state)))
  for (const to of actions) {
    const step = forecast(state, to)
    assert.ok(step, 'journal step')
    state = step.next
    trace.begin(state.turn)
    trace.end(String(hash(state)))
  }
  return state
}

function traceSessionPlay(actions, trace) {
  const session = createSession()
  trace.begin(session.state.turn)
  trace.end(String(hash(session.state)))
  for (const to of actions) {
    const turn = session.state.turn
    session.pick(session.state.boat)
    session.pick(to)
    assert.equal(session.confirm(turn), true)
    trace.begin(session.state.turn)
    trace.end(String(hash(session.state)))
  }
  return session.state
}

function traceSessionReplay(actions, trace) {
  const plan = actions.slice()
  const session = createSession()
  trace.begin(session.state.turn)
  trace.end(String(hash(session.state)))
  while (session.state.status === 'playing' && session.state.turn < plan.length) {
    const to = plan[session.state.turn]
    const turn = session.state.turn
    session.pick(session.state.boat)
    session.pick(to)
    assert.equal(session.confirm(turn), true)
    trace.begin(session.state.turn)
    trace.end(String(hash(session.state)))
  }
  return session.state
}

function traceRestoredPrefix(actions, trace) {
  trace.begin(0)
  trace.end(String(hash(initial())))
  for (let i = 0; i < actions.length; i++) {
    const s = createSession(actions.slice(0, i + 1))
    trace.begin(s.state.turn)
    trace.end(String(hash(s.state)))
  }
  return createSession(actions).state
}

function reachableJs(state) {
  const costs = costsOf(state)
  return jsGrid.range(state.boat, MAX_STEP, costs).filter(i => i !== state.boat)
}

const outPath = process.argv[2]
if (!outPath) throw new Error('Expected output path as process.argv[2]')

const report = {
  ok: false,
  errors: [],
  actions: ACTIONS,
  heap: {start: heapSnap()},
  traces: {},
  divergence: {},
  owners: {},
  wasm: {available: false, fieldChecks: 0, mismatches: 0},
}

try {
  const clock = (() => {
    let t = 0
    return () => (t += 1)
  })()

  const journalTrace = createTrace({capacity: 32, clock})
  const playTrace = createTrace({capacity: 32, clock})
  const replayTrace = createTrace({capacity: 32, clock})
  const restoreTrace = createTrace({capacity: 32, clock})

  const endJournal = traceJournal(ACTIONS, journalTrace)
  const endPlay = traceSessionPlay(ACTIONS, playTrace)
  const endReplay = traceSessionReplay(ACTIONS, replayTrace)
  const endRestore = traceRestoredPrefix(ACTIONS, restoreTrace)

  assert.equal(endJournal.status, 'won')
  assert.equal(endPlay.status, 'won')
  assert.equal(endReplay.status, 'won')
  assert.equal(endRestore.status, 'won')
  assert.equal(hash(endJournal), hash(journal(ACTIONS)))
  assert.equal(hash(endPlay), hash(endJournal))
  assert.equal(hash(endReplay), hash(endJournal))
  assert.equal(hash(endRestore), hash(endJournal))

  report.traces.journal = seriesRow(journalTrace)
  report.traces.live = seriesRow(playTrace)
  report.traces.replay = seriesRow(replayTrace)
  report.traces.restored = seriesRow(restoreTrace)

  report.divergence.liveVsJournal = firstDivergence(
    report.traces.journal,
    report.traces.live,
  )
  report.divergence.replayVsJournal = firstDivergence(
    report.traces.journal,
    report.traces.replay,
  )
  report.divergence.restoredVsJournal = firstDivergence(
    report.traces.journal,
    report.traces.restored,
  )

  assert.equal(report.divergence.liveVsJournal, null)
  assert.equal(report.divergence.replayVsJournal, null)
  assert.equal(report.divergence.restoredVsJournal, null)

  report.heap.afterTraces = heapSnap()

  const wasmPath = fileURLToPath(
    new URL('../target/wasm32-unknown-unknown/release/mauri_grid2.wasm', import.meta.url),
  )
  let bridge = null
  try {
    bridge = await createWasmField(await readFile(wasmPath))
    report.wasm.available = true
  } catch (e) {
    report.wasm.error = String(e.message || e)
  }

  const ownerTrace = createTrace({capacity: 8, clock: () => 0})
  let state = initial()
  const fieldSteps = [state]
  for (const to of ACTIONS) {
    const step = forecast(state, to)
    assert.ok(step)
    state = step.next
    fieldSteps.push(state)
  }

  if (bridge) {
    for (const st of fieldSteps) {
      if (st.status !== 'playing' || st.boat < 0) continue
      const costs = costsOf(st)
      const cells = costs.length
      const release = ownerTrace.allocate('wasm-field', cells + (cells << 2))
      let wasmDist
      try {
        wasmDist = bridge.field(W, W, st.boat, costs)
      } finally {
        release()
      }
      const jsDist = jsGrid.field(st.boat, costs)
      report.wasm.fieldChecks++
      for (let i = 0; i < cells; i++) {
        if (wasmDist[i] !== jsDist[i]) {
          report.wasm.mismatches++
          break
        }
      }
      const jsReach = reachableJs(st).sort((a, b) => a - b)
      const wasmReach = []
      for (let i = 0; i < cells; i++) {
        const d = wasmDist[i]
        if (d !== UNREACHABLE && d <= MAX_STEP && i !== st.boat) wasmReach.push(i)
      }
      wasmReach.sort((a, b) => a - b)
      assert.deepEqual(wasmReach, jsReach)
    }
    report.wasm.stats = bridge.stats
    assert.equal(report.wasm.mismatches, 0)
    report.owners.afterWasm = {...ownerTrace.owners()}
  } else {
    report.owners.afterWasm = {}
  }
  assert.deepEqual(report.owners.afterWasm, {})

  const leak = ownerTrace.allocate('qa-scratch', 16)
  leak()
  assert.deepEqual(ownerTrace.owners(), Object.create(null))
  report.owners.final = {...ownerTrace.owners()}
  report.owners.leaks = Object.keys(report.owners.final).length !== 0

  report.heap.end = heapSnap()
  report.heap.delta = {
    heapUsed: report.heap.end.heapUsed - report.heap.start.heapUsed,
    external: report.heap.end.external - report.heap.start.external,
  }

  report.ok = report.errors.length === 0 && !report.owners.leaks
} catch (e) {
  report.errors.push(String(e.message || e))
  report.ok = false
  if (!report.heap.end) report.heap.end = heapSnap()
}

const dest = resolve(outPath)
await mkdir(dirname(dest), {recursive: true})
await writeFile(dest, JSON.stringify(report, null, 2))
process.exit(report.ok ? 0 : 1)