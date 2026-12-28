// Node QA: in-memory Protobuf v1 two-viewer replica + authoritative NPC decisions.
// Usage: bun qa/gameplay-wire.mjs
import assert from 'node:assert/strict'
import {WireCodec} from '../../multiplayer-sdk/sdk/browser/match-v1.js'
import {chooseUtility, createFSM} from '../web/gameplay/decisions.mjs'
import {createReplica, projectView} from '../web/gameplay/replica.mjs'

const MATCH = 'gw'
const RELEASE = 'r1'
const SCHEMA = {
  Input: {ping: [1, 'sint32']},
  View: {
    seq: [1, 'uint32'],
    epoch: [2, 'uint32'],
    full: [3, 'bool'],
    npcHp: [4, 'sint32'],
    npcChoice: [5, 'string'],
    npcRev: [6, 'uint32'],
    npcPhase: [7, 'string'],
    secret: [8, 'sint32'],
    hasSecret: [9, 'bool'],
  },
  Result: {ok: [1, 'bool']},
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

function decideNpc(hp) {
  return chooseUtility([
    {id: 'flee', score: hp < 4 ? 9 : 1},
    {id: 'attack', score: 5},
    {id: 'heal', score: hp < 6 ? 8 : 2},
  ]).choice
}

function worldOf(hp, choice, secret) {
  return {
    entities: {
      npc: {owner: 'server', hp, choice, private: {intent: choice}},
      intel: {owner: 'p1', tag: 1, private: {code: secret}},
    },
  }
}

/** Host projection → game View protobuf fields only (no JSON blob). */
function viewerView(world, viewer, meta) {
  const projected = projectView(world, viewer)
  const npc = projected.entities.find((e) => e.id === 'npc')
  assert.ok(npc, 'npc in interest')
  assert.equal('private' in npc, false)
  const view = {
    seq: meta.seq,
    epoch: meta.epoch,
    full: meta.full,
    npcHp: npc.hp,
    npcChoice: npc.choice,
    npcRev: meta.npcRev,
    npcPhase: meta.phase,
  }
  if (viewer.id === 'p1') {
    view.hasSecret = true
    view.secret = world.entities.intel.private.code
  }
  return view
}

function encodeState(enc, view, tick) {
  const bytes = enc.encode({
    type: 'state',
    matchId: MATCH,
    tick,
    processedAck: tick,
    view,
  })
  assert.ok(bytes instanceof Uint8Array)
  assert.notEqual(bytes[0], 0x7b) // not JSON `{`
  return bytes
}

function deliver(dec, bytes) {
  const msg = dec.decode(bytes)
  assert.equal(msg.type, 'state')
  assert.equal(typeof msg.view.npcChoice, 'string')
  assert.equal(typeof msg.view.npcHp, 'number')
  return msg.view
}

function applyView(replica, view) {
  const upserts = [
    {
      id: 'npc',
      owner: 'server',
      revision: view.npcRev,
      data: {hp: view.npcHp, choice: view.npcChoice, phase: view.npcPhase},
    },
  ]
  if (view.hasSecret) {
    upserts.push({
      id: 'intel',
      owner: 'p1',
      revision: view.npcRev,
      data: {secret: view.secret},
    })
  }
  return replica.apply({
    seq: view.seq,
    epoch: view.epoch,
    full: view.full === true,
    upserts,
    removed: [],
  })
}

function publicNpc(snap) {
  const npc = snap.entities.find((e) => e.id === 'npc')
  assert.ok(npc)
  return {hp: npc.data.hp, choice: npc.data.choice, phase: npc.data.phase, rev: npc.revision}
}

const viewers = {
  p1: {id: 'p1', interest: ['npc', 'intel']},
  p2: {id: 'p2', interest: ['npc']},
}

const enc = codec()
const dec1 = codec()
const dec2 = codec()
const r1 = createReplica(viewers.p1)
const r2 = createReplica(viewers.p2)

const fsm = createFSM('patrol', [
  {from: 'patrol', event: 'spot', to: 'combat.aim'},
  {from: 'combat', event: 'hurt', to: 'combat.cover'},
  {from: 'combat.cover', event: 'safe', to: 'patrol'},
])

let losses = 0
let staleIgnored = 0
let secret = 42
let hp = 10
let choice = decideNpc(hp)
assert.equal(choice, 'attack')
fsm.send('spot')
assert.equal(fsm.state(), 'combat.aim')

// --- full baseline (seq 1) to both viewers ---
let world = worldOf(hp, choice, secret)
let meta = {seq: 1, epoch: 1, full: true, npcRev: 1, phase: fsm.state()}
const v1a = viewerView(world, viewers.p1, meta)
const v2a = viewerView(world, viewers.p2, meta)
assert.equal(v1a.hasSecret, true)
assert.equal(v1a.secret, secret)
assert.equal(v2a.hasSecret, undefined)
assert.equal(v2a.secret, undefined)

applyView(r1, deliver(dec1, encodeState(enc, v1a, 1)))
applyView(r2, deliver(dec2, encodeState(enc, v2a, 1)))

// --- authoritative decision tick (seq 2): damage → flee; loss for p2 ---
hp = 3
choice = decideNpc(hp)
assert.equal(choice, 'flee')
fsm.send('hurt')
assert.equal(fsm.state(), 'combat.cover')
secret = 7
world = worldOf(hp, choice, secret)
meta = {seq: 2, epoch: 1, full: false, npcRev: 2, phase: fsm.state()}
const v1b = viewerView(world, viewers.p1, meta)
const v2b = viewerView(world, viewers.p2, meta)
const bytes2p1 = encodeState(enc, v1b, 2)
const bytes2p2 = encodeState(enc, v2b, 2)

applyView(r1, deliver(dec1, bytes2p1))
losses += 1 // drop p2's seq 2 (disconnect / loss)

// stale: re-deliver seq 1 to p1 after seq 2
const staleSnap = applyView(r1, deliver(dec1, encodeState(enc, v1a, 1)))
assert.deepEqual(publicNpc(staleSnap), publicNpc(r1.snapshot()))
assert.equal(staleSnap.seq, 2)
staleIgnored += 1

assert.equal(r2.snapshot().seq, 1)
assert.deepEqual(publicNpc(r2.snapshot()).choice, 'attack')

// --- resync p2 with full frame after disconnect ---
meta = {seq: 2, epoch: 1, full: true, npcRev: 2, phase: fsm.state()}
const v2full = viewerView(world, viewers.p2, {...meta, full: true})
assert.equal(v2full.full, true)
assert.equal(v2full.hasSecret, undefined)
applyView(r2, deliver(dec2, encodeState(enc, v2full, 2)))

const pub1 = publicNpc(r1.snapshot())
const pub2 = publicNpc(r2.snapshot())
assert.deepEqual(pub1, pub2)
assert.deepEqual(pub1, {hp: 3, choice: 'flee', phase: 'combat.cover', rev: 2})

const intel1 = r1.snapshot().entities.find((e) => e.id === 'intel')
assert.deepEqual(intel1?.data, {secret: 7})
assert.equal(
  r2.snapshot().entities.some((e) => e.id === 'intel'),
  false,
)

assert.equal(losses, 1)
assert.equal(staleIgnored, 1)
assert.ok(bytes2p2 instanceof Uint8Array) // encoded but never delivered (loss)

console.log(
  `gameplay-wire: npc=${pub1.choice}@${pub1.hp} loss=${losses} stale=${staleIgnored} secretOwner=p1 ok`,
)
