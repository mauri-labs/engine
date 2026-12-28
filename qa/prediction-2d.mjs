// Node QA: interleaved prediction/reconcile + Rapier ball/floor under loss & reorder.
// Usage: bun qa/prediction-2d.mjs report.json
import assert from 'node:assert/strict'
import {mkdir, readFile, writeFile} from 'node:fs/promises'
import {dirname, resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import {predictionJournal} from '../../multiplayer-sdk/sdk/browser/motion.js'
import {WireCodec} from '../../multiplayer-sdk/sdk/browser/match-v1.js'
import {createPhysics} from '../web/2d/rapier.mjs'
import {createTimeline} from '../web/2d/timeline.mjs'

const MATCH = 'pred'
const RELEASE = 'r1'
const CAP = 32
const LATENCY = 3
const BOUND = 0
const DT = 1 / 60
const SCHEMA = {
  Input: {x: [1, 'sint32'], y: [2, 'sint32']},
  View: {x: [1, 'sint32'], y: [2, 'sint32']},
  Result: {ok: [1, 'bool']},
}

const outPath = process.argv[2]
if (!outPath) throw new Error('Expected output path as process.argv[2]')

const root = fileURLToPath(new URL('..', import.meta.url))
const wasmPath = resolve(
  root,
  'target/wasm32-unknown-unknown/release/mauri_physics2_web.wasm',
)

function step(state, input) {
  return {x: input.x, y: input.y}
}

function dist(a, b) {
  return Math.hypot(a.x - b.x, a.y - b.y)
}

function codec() {
  const c = new WireCodec()
  c.decode(
    new WireCodec().encode({
      type: 'schema',
      matchId: MATCH,
      release: RELEASE,
      wireSchema: SCHEMA,
    }),
  )
  return c
}

const targets = [
  {x: 10, y: 0},
  {x: 20, y: 5},
  {x: 35, y: 5},
  {x: 40, y: 12},
  {x: 55, y: 12},
  {x: 60, y: 20},
  {x: 72, y: 20},
  {x: 80, y: 28},
]

// Deterministic delivery: drop seq 3, deliver 5 before 4, then the rest in order.
const drop = new Set([3])
const schedule = [
  {seq: 1, at: 1 + LATENCY},
  {seq: 2, at: 2 + LATENCY},
  {seq: 5, at: 4 + LATENCY},
  {seq: 4, at: 5 + LATENCY},
  {seq: 6, at: 6 + LATENCY},
  {seq: 7, at: 7 + LATENCY},
  {seq: 8, at: 8 + LATENCY},
]

const recvAt = new Map()
for (const row of schedule) {
  const list = recvAt.get(row.at) ?? []
  list.push(row.seq)
  recvAt.set(row.at, list)
}

const enc = codec()
const dec = codec()
const journal = predictionJournal(CAP)
const tl = createTimeline({capacity: 512})

const wasmBytes = await readFile(wasmPath)

let auth = {x: 0, y: 0}
let predicted = {x: 0, y: 0}
let latestSeq = 0
let appliedAck = 0
let lastAck = 0
const packets = new Map()
const correctAt = new Map()
let maxPending = 0
let losses = 0
let reorders = 0
let lastDelivered = 0
const coverage = new Set()

const maxTick = Math.max(
  targets.length,
  ...schedule.map((r) => r.at + LATENCY),
)

const phys = await createPhysics(wasmBytes, {gravity: 9.81})
phys.add({kind:'fixed',x:0,y:2,width:20,height:1})
const ball=phys.add({kind:'dynamic',x:0,y:1.22,radius:0.25})
let maxCorrection=0, maxContacts=0
try {
  for (let tick = 1; tick <= maxTick; tick++) {
    const endPhys = tl.enter('physics','step',tick)
    const endWasm = tl.enter('wasm','boundary',tick)
    phys.step(DT)
    const contacts=phys.contacts()
    const [x,y]=phys.position(ball)
    endWasm()
    endPhys()
    maxContacts=Math.max(maxContacts,contacts.length)
    tl.mark('physics','contacts',tick,{count:contacts.length,x,y})
    const {heapUsed,external}=process.memoryUsage()
    tl.mark('counter','memory',tick,{heapUsed,external})
    for (const cat of ['wasm','physics','counter']) coverage.add(cat)

    if (tick <= targets.length) {
      const seq = tick
      const input = targets[seq - 1]
      assert.equal(journal.append(input), true)
      predicted = step(predicted, input)
      maxPending = Math.max(maxPending, journal.pending)
      const endSend = tl.enter('net', 'send', tick, {seq, x: input.x, y: input.y})
      coverage.add('net')
      if (drop.has(seq)) {
        losses++
        tl.mark('net', 'loss', tick, {seq})
        endSend()
      } else {
        packets.set(seq, enc.encode({type: 'input', matchId: MATCH, seq, payload: input}))
        tl.mark('net', 'queued', tick, {seq, latency: LATENCY})
        endSend()
      }
    }

    for (const seq of recvAt.get(tick) ?? []) {
      if (seq < lastDelivered) reorders++
      lastDelivered = seq
      const endRecv = tl.enter('net', 'recv', tick, {seq})
      coverage.add('net')
      const bytes = packets.get(seq)
      assert.ok(bytes, 'scheduled packet')
      const msg = dec.decode(bytes)
      assert.equal(msg.type, 'input')
      assert.equal(msg.seq, seq)
      if (msg.seq > latestSeq) {
        latestSeq = msg.seq
        // The server knows about a barrier that is absent from the client's map.
        auth = step(auth, {...msg.payload,x:Math.min(msg.payload.x,74)})
        appliedAck = msg.seq
        const at = tick + LATENCY
        const list = correctAt.get(at) ?? []
        list.push({ack: appliedAck, state: {...auth}})
        correctAt.set(at, list)
        tl.mark('net', 'apply', tick, {seq, ack: appliedAck, x: auth.x, y: auth.y})
      } else {
        tl.mark('net', 'stale', tick, {seq, latestSeq})
      }
      endRecv()
    }

    for (const corr of correctAt.get(tick) ?? []) {
      const endCorr = tl.enter('net', 'correct', tick, {ack: corr.ack})
      const endCpu = tl.enter('cpu', 'reconcile', tick, {ack: corr.ack})
      coverage.add('net')
      coverage.add('cpu')
      const next = journal.reconcile(corr.ack, corr.state, step)
      assert.notEqual(next, undefined)
      maxCorrection = Math.max(maxCorrection,dist(predicted,next))
      predicted = next
      lastAck = corr.ack
      tl.mark('cpu', 'reconcile', tick, {
        ack: corr.ack,
        pending: journal.pending,
        px: predicted.x,
        py: predicted.y,
        ax: corr.state.x,
        ay: corr.state.y,
      })
      endCpu()
      endCorr()
    }
  }
} finally { phys.dispose() }

assert.equal(maxCorrection,6)
assert.ok(maxContacts>0)
assert.equal(losses, 1)
assert.ok(reorders >= 1)
assert.ok(maxPending <= CAP)
assert.equal(coverage.size,5)
assert.equal(journal.ack, lastAck)
assert.equal(lastAck, 8)
assert.equal(journal.pending, 0)
assert.ok(dist(predicted, auth) <= BOUND)
assert.deepEqual(predicted, auth)

const report = tl.exportTrace()
report.args = {
  losses,
  reorders,
  maxPending,
  ack: journal.ack,
  pending: journal.pending,
  predicted,
  authority: auth,
  bound: BOUND,
  maxCorrection, maxContacts,
  coverage: [...coverage],
  ok: true,
}

const dest = resolve(outPath)
await mkdir(dirname(dest), {recursive: true})
await writeFile(dest, JSON.stringify(report))
console.log(
  `prediction-2d: ack=${journal.ack} pending=${journal.pending} loss=${losses} reorder=${reorders} coverage=${coverage.size} ok`,
)
