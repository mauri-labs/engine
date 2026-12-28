// Compare Rust `mauri call gameplay` (Chrome-backed) to tools/gameplay.mjs for
// deterministic successful fixtures from qa/gameplay-tools.mjs.
// Usage: bun qa/mauri-gameplay.mjs <absolute-mauri-binary>
import assert from 'node:assert/strict'
import {spawnSync} from 'node:child_process'
import {accessSync, constants, mkdtempSync, rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {isAbsolute, join} from 'node:path'
import {gameplay as reference} from '../tools/gameplay.mjs'
import {createMindBoard} from '../web/gameplay/mind.mjs'

const binArg = process.argv[2]
if (!binArg || !isAbsolute(binArg)) {
  console.error('Usage: bun qa/mauri-gameplay.mjs <absolute-mauri-binary>')
  process.exit(2)
}

const KEEP_ENV = [
  'SystemRoot',
  'WINDIR',
  'HOME',
  'USERPROFILE',
  'TMPDIR',
  'TMP',
  'TEMP',
  'MAURI_CHROME',
  'LOCALAPPDATA',
  'APPDATA',
  'PROGRAMFILES',
  'PROGRAMFILES(X86)',
]

const CHROME_CANDIDATES = [
  process.env.MAURI_CHROME,
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/Applications/Chromium.app/Contents/MacOS/Chromium',
  '/usr/bin/google-chrome-stable',
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
  '/snap/bin/chromium',
  process.env.PROGRAMFILES &&
    join(process.env.PROGRAMFILES, 'Google', 'Chrome', 'Application', 'chrome.exe'),
  process.env['PROGRAMFILES(X86)'] &&
    join(process.env['PROGRAMFILES(X86)'], 'Google', 'Chrome', 'Application', 'chrome.exe'),
  process.env.LOCALAPPDATA &&
    join(process.env.LOCALAPPDATA, 'Google', 'Chrome', 'Application', 'chrome.exe'),
].filter(Boolean)

function emptyPathEnv() {
  const env = {PATH: ''}
  for (const key of KEEP_ENV) {
    if (process.env[key] !== undefined) env[key] = process.env[key]
  }
  return env
}

function assertChromeInstalled() {
  for (const path of CHROME_CANDIDATES) {
    try {
      accessSync(path, constants.F_OK)
      return path
    } catch {
      /* try next */
    }
  }
  throw new Error('Chrome installed required for mauri gameplay (or set MAURI_CHROME)')
}

function rustGameplay(project, args) {
  const result = spawnSync(binArg, ['call', 'gameplay', project, JSON.stringify(args)], {
    encoding: 'utf8',
    env: emptyPathEnv(),
    timeout: 120_000,
    maxBuffer: 32 * 1024 * 1024,
  })
  if (result.error) throw result.error
  if (result.status !== 0) {
    throw new Error(
      `mauri gameplay ${args.op} failed (${result.status}): ${(result.stderr || result.stdout || '').trim()}`,
    )
  }
  return JSON.parse(result.stdout)
}

function compare(project, args, coverage) {
  const expected = reference(args)
  const actual = rustGameplay(project, args)
  assert.deepEqual(actual, expected, args.op)
  coverage.add(args.op)
  return {expected, actual}
}

const chrome = assertChromeInstalled()
const project = mkdtempSync(join(tmpdir(), 'mauri-gameplay-'))
const coverage = new Set()

try {
  const plan = {action: 'walk', ticks: 2}
  const first = compare(
    project,
    {op: 'action.simulate', data: {plans: {hero: plan}, ticks: 1}},
    coverage,
  )
  compare(
    project,
    {op: 'action.simulate', data: {snapshot: first.expected.snapshot, ticks: 1}},
    coverage,
  )
  compare(
    project,
    {op: 'action.explain', data: {plans: {hero: plan}, actor: 'hero'}},
    coverage,
  )
  compare(
    project,
    {op: 'action.cancel', data: {plans: {hero: plan}, actor: 'hero'}},
    coverage,
  )

  compare(
    project,
    {
      op: 'npc.plan',
      data: {
        facts: {hasKey: false},
        goal: {doorOpen: true},
        actions: [
          {id: 'getKey', requires: {hasKey: false}, effects: {hasKey: true}, cost: 2},
          {id: 'open', requires: {hasKey: true, doorOpen: false}, effects: {doorOpen: true}, cost: 1},
        ],
      },
    },
    coverage,
  )

  compare(
    project,
    {
      op: 'npc.perception',
      data: {
        observer: {id: 'guard', position: [0, 0], direction: [1, 0]},
        targets: [{id: 'thief', position: [8, 0], light: 1, noise: 1}],
        options: {range: 20, hearing: 20, fov: Math.PI / 2},
        occluded: ['thief'],
        ttl: 10,
        tick: 0,
      },
    },
    coverage,
  )

  compare(
    project,
    {
      op: 'npc.explain',
      data: {
        options: [
          {id: 'patrol', score: 3},
          {id: 'attack', score: 9},
          {id: 'flee', score: 50, allowed: false, reason: 'cornered'},
        ],
      },
    },
    coverage,
  )

  const world = compare(
    project,
    {
      op: 'world.simulate',
      data: {
        schedule: [
          {id: 'b', at: 3, actor: 'npc', payload: {n: 2}},
          {id: 'a', at: 3, actor: 'npc', payload: {n: 1}},
        ],
        to: 3,
      },
    },
    coverage,
  )
  compare(
    project,
    {
      op: 'world.simulate',
      data: {
        snapshot: world.expected.snapshot,
        schedule: [{id: 'c', at: 5, actor: 'boss', payload: null}],
        to: 5,
      },
    },
    coverage,
  )

  const spec = {id: 'ally', definitions: {guard: {conflicts: ['merchant']}, merchant: {}}}
  const inspected = compare(
    project,
    {op: 'entity.inspect', data: {...spec, entities: {ally: {guard: {}}}}},
    coverage,
  )
  const edit = {
    ...spec,
    snapshot: inspected.expected.snapshot,
    expectedRevision: inspected.expected.revision,
    change: {remove: ['guard'], add: {merchant: {}}},
  }
  const patched = compare(project, {op: 'entity.patch', data: edit}, coverage)
  compare(
    project,
    {
      op: 'entity.undo',
      data: {
        ...spec,
        snapshot: patched.expected.snapshot,
        expectedRevision: patched.expected.revision,
        previous: patched.expected.previous,
      },
    },
    coverage,
  )

  compare(
    project,
    {
      op: 'stat.explain',
      data: {
        base: {speed: 10},
        stat: 'speed',
        modifiers: [{id: 'ice', op: 'multiply', amount: 0.5, stat: 'speed'}],
      },
    },
    coverage,
  )
  compare(
    project,
    {op: 'inventory.inspect', data: {catalog: {key: {weight: 1, volume: 1}}}},
    coverage,
  )
  compare(
    project,
    {
      op: 'quest.inspect',
      data: {
        start: 'a',
        choice: 'yes',
        nodes: {a: {choices: [{id: 'yes', to: 'b'}]}, b: {terminal: true, reward: 'key'}},
      },
    },
    coverage,
  )
  compare(
    project,
    {
      op: 'market.preview',
      data: {
        accounts: {a: {coins: 4, items: {}}, b: {coins: 1, items: {fish: 1}}},
        buyer: 'a',
        seller: 'b',
        item: 'fish',
        quantity: 1,
        unitPrice: 3,
      },
    },
    coverage,
  )

  compare(project, {op: 'convoy.trace', data: {inputs: [[1, 1], [1, 0]]}}, coverage)
  compare(
    project,
    {
      op: 'mission.preview',
      data: {
        config: {
          width: 3,
          height: 1,
          actors: [
            {id: 'a', owner: 'a', team: 'red', hp: 6, ap: 4, x: 0, y: 0, power: 5, initiative: 6},
            {id: 'b', owner: 'b', team: 'blue', hp: 4, ap: 2, x: 2, y: 0, power: 1, initiative: 1},
          ],
        },
        intent: {type: 'attack', actor: 'a', owner: 'a', version: 0, target: 'b'},
      },
    },
    coverage,
  )

  const mindSpec = {
    id: 'watch',
    fsm: {initial: 'off', transitions: [{from: 'off', to: 'alert', event: 'noise'}]},
  }
  const minds = createMindBoard()
  minds.register(mindSpec).send('noise')
  compare(
    project,
    {op: 'npc.history', data: {actors: [mindSpec], snapshot: minds.snapshot()}},
    coverage,
  )

  const list = [...coverage].sort()
  console.log(
    JSON.stringify({
      ok: true,
      chrome,
      pathEmpty: true,
      coverage: list,
      ops: list.length,
    }),
  )
} finally {
  rmSync(project, {recursive: true, force: true})
}
