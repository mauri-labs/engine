/**
 * Concise Chrome QA for staged arcade + puzzle web export dirs.
 *
 * Usage: bun qa/runtime-pair.mjs ARCADE_DIST PUZZLE_DIST
 * Tests:  bun test --isolate qa/runtime-pair.mjs
 *
 * Serves both dists through qa/http.mjs. Uses installed Chrome and
 * Playwright from tools (same conventions as qa/material-channels.mjs).
 * After initial simulation frames, checks real game module load, non-black
 * capture, and no page errors. Emits JSON evidence only (no PNG snapshots).
 * Fails when Chrome/backends/frames are unavailable or black.
 */
import assert from 'node:assert/strict'
import test from 'node:test'
import { access, lstat, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { serveRoots } from './http.mjs'

const WIDTH = 960
const HEIGHT = 540
const STEPS = 90
const REQUIRED = Object.freeze([
  'index.html',
  'game.js',
  'game_bg.wasm',
  'game_viewer.js',
  'game_viewer_bg.wasm',
])

export const GAMES = Object.freeze(['arcade', 'puzzle'])

export function loadPlaywright() {
  return createRequire(new URL('../tools/package.json', import.meta.url))(
    'playwright-core',
  )
}

/**
 * Count samples that differ from clear colour (non-black / non-empty frame).
 * @param {Uint8ClampedArray|Uint8Array|number[]} data
 * @param {{width:number,height:number,clear?:[number,number,number]}} opts
 */
export function frameEvidence(data, opts) {
  const width = opts.width
  const height = opts.height
  const clear = opts.clear || [0, 0, 0]
  let nonempty = 0
  let sum = 0
  const samples = width * height
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = (y * width + x) * 4
      const r = data[i]
      const g = data[i + 1]
      const b = data[i + 2]
      const a = data[i + 3]
      if (
        a > 8 &&
        (Math.abs(r - clear[0]) > 8 ||
          Math.abs(g - clear[1]) > 8 ||
          Math.abs(b - clear[2]) > 8)
      ) {
        nonempty++
        sum += (r + g + b) / 3
      }
    }
  }
  return {
    nonempty,
    samples,
    meanLuma: nonempty > 0 ? sum / nonempty : 0,
    black: nonempty === 0,
  }
}

/**
 * @param {ReturnType<typeof frameEvidence>|null|undefined} evidence
 */
export function isBlackFrame(evidence) {
  return !evidence || evidence.black === true || !(evidence.nonempty > 0)
}

/**
 * @param {object} entry per-game probe result
 */
export function evaluateGameRecord(entry) {
  if (!entry || typeof entry !== 'object') {
    return { ok: false, reason: 'missing game record' }
  }
  if (entry.unavailable) {
    return {
      ok: false,
      reason: entry.reason || 'unavailable',
    }
  }
  if (entry.error) {
    return { ok: false, reason: String(entry.error) }
  }
  if (entry.pageErrors?.length) {
    return { ok: false, reason: 'page errors: ' + entry.pageErrors.join('; ') }
  }
  if (!entry.moduleLoaded) {
    return { ok: false, reason: 'game module not loaded' }
  }
  if (isBlackFrame(entry.evidence)) {
    return { ok: false, reason: 'black or empty frame' }
  }
  return { ok: true }
}

/**
 * @param {{chrome?:string|null,arcade:string,puzzle:string,games:object,pageErrors?:string[]}} input
 */
export function buildReport(input) {
  const games = {}
  const judgments = {}
  let ok = true
  for (const name of GAMES) {
    const entry = input.games?.[name] || {
      unavailable: true,
      reason: 'not attempted',
    }
    games[name] = entry
    const judgment = evaluateGameRecord(entry)
    judgments[name] = judgment
    if (!judgment.ok) ok = false
  }
  if (input.pageErrors?.length) ok = false
  return {
    ok,
    chrome: input.chrome || null,
    arcade: input.arcade,
    puzzle: input.puzzle,
    pageErrors: input.pageErrors || [],
    games,
    judgments,
    note: 'Evidence only: nonempty capture after initial frames; no PNG snapshots.',
  }
}

/**
 * @param {string} dir
 * @param {string} label
 */
export async function assertDistDir(dir, label) {
  if (!dir || typeof dir !== 'string') {
    throw new Error(
      'Usage: bun qa/runtime-pair.mjs ARCADE_DIST PUZZLE_DIST',
    )
  }
  const root = resolve(dir)
  let info
  try {
    info = await lstat(root)
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new Error(`missing ${label} dist: ${root}`)
    }
    throw error
  }
  if (!info.isDirectory()) {
    throw new Error(`expected ${label} dist directory: ${root}`)
  }
  for (const name of REQUIRED) {
    try {
      await access(join(root, name))
    } catch {
      throw new Error(`missing ${label} artifact: ${name}`)
    }
  }
  return root
}

/**
 * Probe one staged export under a running Chromium page.
 * @param {import('playwright-core').Browser} browser
 * @param {{name:string,port:number,width?:number,height?:number,steps?:number}} opts
 */
export async function probeGame(browser, opts) {
  const name = opts.name
  const width = opts.width ?? WIDTH
  const height = opts.height ?? HEIGHT
  const steps = opts.steps ?? STEPS
  const pageErrors = []
  const page = await browser.newPage({
    viewport: { width, height },
    deviceScaleFactor: 1,
  })
  page.on('pageerror', (e) => pageErrors.push(String(e?.message || e)))
  page.on('console', (msg) => {
    if (
      msg.type() === 'error' &&
      !msg.text().includes('favicon') &&
      !msg.text().includes('404')
    ) {
      pageErrors.push(msg.text())
    }
  })
  try {
    await page.goto(
      `http://127.0.0.1:${opts.port}/${name}/?paused&renderer=webgpu`,
      { waitUntil: 'domcontentloaded' },
    )
    await page.waitForFunction(
      () => window.engine || window.engineError,
      null,
      { timeout: 20000 },
    )
    const boot = await page.evaluate(() => ({
      error: window.engineError || null,
      hasEngine: Boolean(window.engine),
      backend: window.engine?.backend?.() ?? null,
    }))
    if (boot.error || !boot.hasEngine) {
      return {
        unavailable: true,
        reason: boot.error || 'engine missing',
        moduleLoaded: false,
        pageErrors,
      }
    }
    if (boot.backend !== 'BrowserWebGpu') {
      return {
        unavailable: true,
        reason: `backend=${boot.backend} expected BrowserWebGpu`,
        moduleLoaded: true,
        backend: boot.backend,
        pageErrors,
      }
    }

    const state = await page.evaluate((n) => {
      const e = window.engine
      for (let i = 0; i < n; i++) {
        e.step(1 / 60, { x: i < 7 ? 1 : 0, interact: i === 9 })
      }
      const hud = e.state()?.hud
      return {
        backend: e.backend(),
        tick: e.state()?.tick,
        score: hud?.score,
      }
    }, steps)

    const rgba = await page.evaluate(async () => {
      const bitmap = await createImageBitmap(await window.engine.capture())
      const c = new OffscreenCanvas(bitmap.width, bitmap.height)
      const ctx = c.getContext('2d', { willReadFrequently: true })
      ctx.drawImage(bitmap, 0, 0)
      bitmap.close()
      const data = ctx.getImageData(0, 0, c.width, c.height).data
      const chunks = []
      for (let at = 0; at < data.length; at += 8192) {
        chunks.push(String.fromCharCode(...data.subarray(at, at + 8192)))
      }
      return {
        width: c.width,
        height: c.height,
        pixels: btoa(chunks.join('')),
      }
    })

    const bytes = Buffer.from(rgba.pixels, 'base64')
    const evidence = frameEvidence(bytes, {
      width: rgba.width,
      height: rgba.height,
    })

    return {
      unavailable: false,
      moduleLoaded: true,
      backend: state.backend,
      tick: state.tick,
      score: state.score,
      evidence,
      pageErrors,
    }
  } catch (err) {
    return {
      unavailable: true,
      reason: String(err?.message || err),
      moduleLoaded: false,
      pageErrors,
    }
  } finally {
    await page.close()
  }
}

/**
 * @param {string} arcadeDir
 * @param {string} puzzleDir
 */
export async function runRuntimePair(arcadeDir, puzzleDir) {
  const arcade = await assertDistDir(arcadeDir, 'arcade')
  const puzzle = await assertDistDir(puzzleDir, 'puzzle')
  const { chromium } = loadPlaywright()

  let browser
  try {
    browser = await chromium.launch({
      channel: 'chrome',
      headless: true,
      args: ['--enable-unsafe-webgpu'],
      ignoreDefaultArgs: ['--enable-unsafe-swiftshader'],
    })
  } catch (err) {
    return {
      ok: false,
      chrome: null,
      arcade,
      puzzle,
      pageErrors: [],
      games: {
        arcade: {
          unavailable: true,
          reason: 'Chrome unavailable: ' + String(err?.message || err),
        },
        puzzle: {
          unavailable: true,
          reason: 'Chrome unavailable: ' + String(err?.message || err),
        },
      },
      judgments: {
        arcade: {
          ok: false,
          reason: 'Chrome unavailable: ' + String(err?.message || err),
        },
        puzzle: {
          ok: false,
          reason: 'Chrome unavailable: ' + String(err?.message || err),
        },
      },
      note: 'Evidence only: nonempty capture after initial frames; no PNG snapshots.',
    }
  }

  const { server, port } = await serveRoots({ arcade, puzzle })
  const pageErrors = []
  try {
    const games = {}
    for (const name of GAMES) {
      games[name] = await probeGame(browser, { name, port })
      if (games[name].pageErrors?.length) {
        pageErrors.push(...games[name].pageErrors.map((e) => `${name}: ${e}`))
      }
    }
    return buildReport({
      chrome: browser.version(),
      arcade,
      puzzle,
      games,
      pageErrors,
    })
  } finally {
    await browser.close()
    await new Promise((ok) => server.close(ok))
  }
}

async function main(arcadeDir, puzzleDir) {
  const report = await runRuntimePair(arcadeDir, puzzleDir)
  process.stdout.write(JSON.stringify(report, null, 2) + '\n')
  if (!report.ok) process.exitCode = 1
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes('--test') ||
  process.execArgv.some((a) => a.startsWith('--test='))
const invokedDirectly =
  process.argv[1] &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url

if (underTest) {
  test('frameEvidence marks clear buffer black and filled buffer nonempty', () => {
    const empty = new Uint8ClampedArray(WIDTH * HEIGHT * 4)
    const emptyEv = frameEvidence(empty, { width: WIDTH, height: HEIGHT })
    assert.equal(emptyEv.nonempty, 0)
    assert.equal(emptyEv.black, true)
    assert.equal(isBlackFrame(emptyEv), true)

    const filled = new Uint8ClampedArray(WIDTH * HEIGHT * 4)
    for (let i = 0; i < filled.length; i += 4) {
      filled[i] = 40
      filled[i + 1] = 120
      filled[i + 2] = 200
      filled[i + 3] = 255
    }
    const hot = frameEvidence(filled, { width: WIDTH, height: HEIGHT })
    assert.ok(hot.nonempty > 0)
    assert.equal(hot.black, false)
    assert.equal(isBlackFrame(hot), false)
  })

  test('evaluateGameRecord fails on unavailable, errors, unloaded module, black', () => {
    assert.equal(
      evaluateGameRecord({ unavailable: true, reason: 'no chrome' }).ok,
      false,
    )
    assert.equal(evaluateGameRecord({ error: 'boom' }).ok, false)
    assert.equal(
      evaluateGameRecord({
        unavailable: false,
        moduleLoaded: false,
        evidence: { nonempty: 10, black: false },
      }).ok,
      false,
    )
    assert.equal(
      evaluateGameRecord({
        unavailable: false,
        moduleLoaded: true,
        evidence: { nonempty: 0, black: true },
        pageErrors: [],
      }).ok,
      false,
    )
    assert.equal(
      evaluateGameRecord({
        unavailable: false,
        moduleLoaded: true,
        evidence: { nonempty: 100, black: false },
        pageErrors: ['x'],
      }).ok,
      false,
    )
    assert.equal(
      evaluateGameRecord({
        unavailable: false,
        moduleLoaded: true,
        evidence: { nonempty: 100, black: false },
        pageErrors: [],
      }).ok,
      true,
    )
  })

  test('buildReport fails when either game is black or unavailable', () => {
    const good = {
      unavailable: false,
      moduleLoaded: true,
      evidence: { nonempty: 50, black: false, samples: 100 },
      pageErrors: [],
    }
    const black = {
      unavailable: false,
      moduleLoaded: true,
      evidence: { nonempty: 0, black: true, samples: 100 },
      pageErrors: [],
    }
    const report = buildReport({
      chrome: 'Chrome',
      arcade: '/a',
      puzzle: '/p',
      games: { arcade: good, puzzle: black },
    })
    assert.equal(report.ok, false)
    assert.equal(report.judgments.arcade.ok, true)
    assert.equal(report.judgments.puzzle.ok, false)
    assert.match(report.judgments.puzzle.reason, /black/)

    const both = buildReport({
      arcade: '/a',
      puzzle: '/p',
      games: {
        arcade: { unavailable: true, reason: 'Chrome unavailable' },
        puzzle: { unavailable: true, reason: 'Chrome unavailable' },
      },
    })
    assert.equal(both.ok, false)
  })

  test('assertDistDir rejects missing args, non-directories, and incomplete stage', async (t) => {
    await assert.rejects(() => assertDistDir('', 'arcade'), /Usage/)
    await assert.rejects(
      () => assertDistDir(join(resolve('.'), 'qa/http.mjs'), 'arcade'),
      /directory/,
    )
    await assert.rejects(
      () =>
        assertDistDir(
          join(resolve('.'), 'qa/runtime-pair-missing-' + Date.now()),
          'puzzle',
        ),
      /missing puzzle dist/,
    )
    const dir = await mkdtemp(join(tmpdir(), 'runtime-pair-'))
    t.after(() => rm(dir, { recursive: true, force: true }))
    await mkdir(dir, { recursive: true })
    await writeFile(join(dir, 'index.html'), '<!doctype html>')
    await assert.rejects(() => assertDistDir(dir, 'arcade'), /missing arcade artifact/)
  })

  test('GAMES lists arcade then puzzle', () => {
    assert.deepEqual([...GAMES], ['arcade', 'puzzle'])
  })
}

if (invokedDirectly && !underTest) {
  main(process.argv[2], process.argv[3]).catch((error) => {
    process.stdout.write(
      JSON.stringify(
        {
          ok: false,
          chrome: null,
          error: String(error?.message || error),
        },
        null,
        2,
      ) + '\n',
    )
    process.exitCode = 1
  })
}
