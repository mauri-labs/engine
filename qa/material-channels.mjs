/**
 * Local Chromium validation of existing GLB material fixtures through the
 * generated WASM Viewer (shared renderer) via WebGPU or WebGL2.
 *
 * Usage: bun qa/material-channels.mjs [--require-both] CLIENT_DIR
 * Tests:  bun test --isolate qa/material-channels.mjs
 *
 * Serves CLIENT_DIR as /pkg through qa/http.mjs. Uses installed Chrome and
 * Playwright from tools. Loopback only — no fixture downloads. Emits JSON.
 * Reports unsupported glTF material maps explicitly; does not claim full
 * material-channel or cross-backend pixel parity.
 *
 * Default exit: chrome soft-skip passes; a single available backend with
 * evidence is enough. --require-both: nonzero if WebGL2 or WebGPU is
 * unavailable (or the harness soft-skips); never masks report failures.
 */
import assert from 'node:assert/strict'
import test from 'node:test'
import { access, readFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { serveRoots } from './http.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const fixtureDir = resolve(here, '../crates/viewer/tests/fixtures')

/** Existing viewer GPU fixtures (mip pair demonstrates minification aliasing). */
export const FIXTURES = Object.freeze([
  Object.freeze({
    file: 'animated-texture.glb',
    /** Primary install key plus a short alias for the same bytes. */
    keys: Object.freeze(['animated-texture.glb', 'animated']),
    animation: 'Slide',
    times: Object.freeze([0, 0.75]),
    camera: Object.freeze({
      eye: [0, 0, 3],
      target: [0, 0, 0],
      ortho_height: 2,
    }),
  }),
  Object.freeze({
    file: 'checker-no-mip.glb',
    keys: Object.freeze(['checker-no-mip.glb', 'checker-alias-nearest']),
    animation: null,
    times: Object.freeze([0]),
    camera: Object.freeze({
      eye: [0, 0, 3],
      target: [0, 0, 0],
      ortho_height: 2,
    }),
    checker: 'no-mip',
  }),
  Object.freeze({
    file: 'checker-mip.glb',
    keys: Object.freeze(['checker-mip.glb', 'checker-alias-filtered']),
    animation: null,
    times: Object.freeze([0]),
    camera: Object.freeze({
      eye: [0, 0, 3],
      target: [0, 0, 0],
      ortho_height: 2,
    }),
    checker: 'mip',
  }),
])

/**
 * Capabilities this harness does not claim. Kept explicit so JSON never
 * implies full PBR channel or cross-backend pixel parity.
 */
export const UNSUPPORTED = Object.freeze([
  'emissiveTexture',
  'occlusionTexture',
  'KTX2',
  'materialGraphs',
  'environmentProbeLighting',
  'crossBackendPixelParity',
  'fullPbrMaterialChannelParity',
])

const WIDTH = 256
const HEIGHT = 160
const CHECKER_REGION = Object.freeze({ x0: 112, y0: 64, x1: 144, y1: 96 })

export function loadPlaywright() {
  return createRequire(new URL('../tools/package.json', import.meta.url))(
    'playwright-core',
  )
}

/**
 * Count non-clear / coloured samples and optional checker-region luma stats.
 * @param {Uint8ClampedArray|Uint8Array|number[]} data
 * @param {{width:number,height:number,clear?:[number,number,number],checker?:boolean}} opts
 */
export function pixelEvidence(data, opts) {
  const width = opts.width
  const height = opts.height
  const clear = opts.clear || [0, 0, 0]
  let nonempty = 0
  let red = 0
  let green = 0
  let sum = 0
  let sumSq = 0
  let checkerSamples = 0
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
      }
      if (r > 180 && g < 105) red++
      if (g > 180 && r < 105) green++
      if (
        opts.checker &&
        x >= CHECKER_REGION.x0 &&
        x < CHECKER_REGION.x1 &&
        y >= CHECKER_REGION.y0 &&
        y < CHECKER_REGION.y1
      ) {
        sum += r
        sumSq += r * r
        checkerSamples++
      }
    }
  }
  const out = {
    nonempty,
    red,
    green,
    samples: width * height,
  }
  if (opts.checker && checkerSamples > 0) {
    const mean = sum / checkerSamples
    out.checker = {
      samples: checkerSamples,
      lumaMean: mean,
      lumaStd: Math.sqrt(Math.max(0, sumSq / checkerSamples - mean * mean)),
    }
  }
  return out
}

/**
 * Decide whether a browser backend record is acceptable evidence (not parity).
 * @param {object} entry
 */
export function evaluateBackendRecord(entry) {
  if (!entry || typeof entry !== 'object') {
    return { ok: false, reason: 'missing backend record' }
  }
  if (entry.unavailable) {
    return {
      ok: true,
      skipped: true,
      reason: entry.reason || 'backend unavailable',
    }
  }
  if (entry.error) {
    return { ok: false, reason: String(entry.error) }
  }
  if (!Array.isArray(entry.fixtures) || !entry.fixtures.length) {
    return { ok: false, reason: 'no fixture evidence' }
  }
  for (const fix of entry.fixtures) {
    if (fix.error) return { ok: false, reason: String(fix.error) }
    for (const key of fix.keys || []) {
      const evidence = fix.evidence?.[key]
      if (!evidence) {
        return { ok: false, reason: `missing evidence for ${fix.file}:${key}` }
      }
      if (!(evidence.nonempty > 0)) {
        return {
          ok: false,
          reason: `empty frame for ${fix.file} key ${key}`,
        }
      }
    }
    if (fix.file === 'animated-texture.glb') {
      const primary = fix.evidence?.[fix.keys?.[0]]
      if (!primary || !(primary.red > 50 && primary.green > 50)) {
        return {
          ok: false,
          reason: 'animated-texture missing both material colours',
        }
      }
    }
  }
  return { ok: true, skipped: false }
}

/**
 * Build the final JSON report. Never sets parity:true.
 * @param {{chrome?:string,clientDir:string,backends:object,pageErrors?:string[]}} input
 */
export function buildReport(input) {
  const unsupported = [...UNSUPPORTED]
  const backends = {}
  const judgments = {}
  let ok = true
  let anyRan = false
  for (const name of ['webgpu', 'webgl2']) {
    const entry = input.backends?.[name] || {
      unavailable: true,
      reason: 'not attempted',
    }
    backends[name] = entry
    const judgment = evaluateBackendRecord(entry)
    judgments[name] = judgment
    if (judgment.skipped) continue
    anyRan = true
    if (!judgment.ok) ok = false
  }
  if (input.pageErrors?.length) ok = false
  if (!anyRan) {
    ok = false
  }
  return {
    ok,
    parity: false,
    unsupported,
    chrome: input.chrome || null,
    clientDir: input.clientDir,
    pageErrors: input.pageErrors || [],
    backends,
    judgments,
    note: 'Evidence only: nonempty pixels and fixture colour/alias samples. Unsupported maps listed; no cross-backend pixel parity claim.',
  }
}

const BACKEND_NAMES = Object.freeze(['webgpu', 'webgl2'])

/**
 * List backends marked unavailable / skipped on a harness report.
 * @param {object} report
 * @returns {string[]}
 */
export function unavailableBackends(report) {
  const missing = []
  for (const name of BACKEND_NAMES) {
    const entry = report?.backends?.[name]
    const judgment = report?.judgments?.[name]
    if (!entry || entry.unavailable || judgment?.skipped) {
      missing.push(name)
    }
  }
  return missing
}

/**
 * Pure exit / strict-policy summary. Does not mutate the input report.
 * Default keeps soft chrome skips as exitOk and allows one backend to pass.
 * With requireBoth, either unavailable backend (or harness skip) fails.
 * Existing report.ok === false is never treated as success.
 *
 * @param {object} report
 * @param {{requireBoth?:boolean}} [options]
 */
export function summarizeExit(report, options = {}) {
  const requireBoth = Boolean(options.requireBoth)
  if (!report || typeof report !== 'object') {
    return {
      exitOk: false,
      requireBoth,
      unavailable: [...BACKEND_NAMES],
      reason: 'missing report',
    }
  }
  const unavailable = unavailableBackends(report)
  if (report.skipped) {
    if (requireBoth) {
      return {
        exitOk: false,
        requireBoth,
        unavailable: unavailable.length ? unavailable : [...BACKEND_NAMES],
        reason: report.reason || 'harness skipped',
      }
    }
    return {
      exitOk: true,
      requireBoth,
      unavailable,
      reason: report.reason || 'harness skipped',
    }
  }
  if (report.ok === false) {
    return {
      exitOk: false,
      requireBoth,
      unavailable,
      reason: 'report failed',
    }
  }
  if (requireBoth && unavailable.length > 0) {
    return {
      exitOk: false,
      requireBoth,
      unavailable,
      reason: 'unavailable backends: ' + unavailable.join(','),
    }
  }
  return {
    exitOk: Boolean(report.ok),
    requireBoth,
    unavailable,
    reason: null,
  }
}

/**
 * Apply --require-both to a printed report. Default leaves reporting unchanged.
 * When requireBoth is set and either backend is unavailable (or harness skipped),
 * sets ok:false so JSON matches the nonzero exit; never clears an existing failure.
 *
 * @param {object} report
 * @param {boolean} requireBoth
 */
export function applyRequireBoth(report, requireBoth) {
  const summary = summarizeExit(report, { requireBoth })
  if (!requireBoth) {
    return report
  }
  const out = {
    ...report,
    requireBoth: true,
    unavailableBackends: summary.unavailable,
  }
  if (!summary.exitOk) {
    out.ok = false
    if (summary.reason && !out.reason) out.reason = summary.reason
  }
  return out
}

/**
 * Parse CLI argv for material-channels.
 * @param {string[]} argv process.argv-style (node + script + args)
 */
export function parseCliArgs(argv) {
  const args = Array.isArray(argv) ? argv.slice(2) : []
  let requireBoth = false
  const positional = []
  for (const arg of args) {
    if (arg === '--require-both') {
      requireBoth = true
      continue
    }
    if (arg.startsWith('-')) {
      throw new Error('unknown flag: ' + arg)
    }
    positional.push(arg)
  }
  return {
    requireBoth,
    clientDir: positional[0] || null,
  }
}

export async function assertGeneratedClient(clientDir) {
  if (!clientDir || typeof clientDir !== 'string') {
    throw new Error('Usage: bun qa/material-channels.mjs CLIENT_DIR')
  }
  const root = resolve(clientDir)
  for (const name of ['game_viewer.js', 'game_viewer_bg.wasm']) {
    try {
      await access(join(root, name))
    } catch {
      throw new Error(`missing generated client file: ${name}`)
    }
  }
  for (const fix of FIXTURES) {
    await access(join(fixtureDir, fix.file))
  }
  return root
}

function pageScript() {
  return async ({ fixtures, width, height, checkerRegion }) => {
    const { default: init, Viewer } = await import('/pkg/game_viewer.js')
    await init()
    let canvas = document.querySelector('canvas')
    const buffer = document.createElement('canvas')
    buffer.width = width
    buffer.height = height
    const ctx = buffer.getContext('2d', { willReadFrequently: true })

    async function readFrame() {
      const blob = await new Promise((done) => canvas.toBlob(done))
      if (!blob) throw new Error('canvas.toBlob returned empty')
      const frame = await createImageBitmap(blob)
      ctx.clearRect(0, 0, width, height)
      ctx.drawImage(frame, 0, 0)
      frame.close()
      return ctx.getImageData(0, 0, width, height).data
    }

    function evidence(data, checker) {
      const clear = [0, 0, 0]
      let nonempty = 0
      let red = 0
      let green = 0
      let sum = 0
      let sumSq = 0
      let checkerSamples = 0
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
          }
          if (r > 180 && g < 105) red++
          if (g > 180 && r < 105) green++
          if (
            checker &&
            x >= checkerRegion.x0 &&
            x < checkerRegion.x1 &&
            y >= checkerRegion.y0 &&
            y < checkerRegion.y1
          ) {
            sum += r
            sumSq += r * r
            checkerSamples++
          }
        }
      }
      const out = { nonempty, red, green, samples: width * height }
      if (checker && checkerSamples > 0) {
        const mean = sum / checkerSamples
        out.checker = {
          samples: checkerSamples,
          lumaMean: mean,
          lumaStd: Math.sqrt(Math.max(0, sumSq / checkerSamples - mean * mean)),
        }
      }
      return out
    }

    async function runBackend(forceWebGL) {
      // The context type is fixed on first use, even after freeing the viewer.
      const next = canvas.cloneNode(false)
      canvas.replaceWith(next)
      canvas = next
      const name = forceWebGL ? 'webgl2' : 'webgpu'
      let viewer
      try {
        viewer = await Viewer.create(canvas, forceWebGL)
      } catch (err) {
        return {
          unavailable: true,
          reason: String(err && err.message ? err.message : err),
        }
      }
      const expected = forceWebGL ? 'Gl' : 'BrowserWebGpu'
      if (viewer.backend() !== expected) {
        viewer.free()
        return {
          unavailable: true,
          reason: `backend()=${viewer.backend()} expected ${expected}`,
        }
      }
      const fixtureResults = []
      try {
        for (const fix of fixtures) {
          const bytes = new Uint8Array(
            await (await fetch('/fixture/' + fix.file)).arrayBuffer(),
          )
          const row = {
            file: fix.file,
            keys: fix.keys,
            evidence: {},
          }
          try {
            for (const key of fix.keys) {
              viewer.install_glb(key, bytes)
            }
            for (const key of fix.keys) {
              const entity = { asset: key }
              if (fix.animation) entity.animation = fix.animation
              const scene = {
                camera: fix.camera,
                lighting: { shadows: false },
                entities: [entity],
              }
              let last = null
              for (const t of fix.times) {
                viewer.render(JSON.stringify(scene), t)
                last = evidence(await readFrame(), Boolean(fix.checker))
              }
              row.evidence[key] = last
              viewer.unload_glb(key)
            }
          } catch (err) {
            row.error = String(err && err.message ? err.message : err)
          }
          fixtureResults.push(row)
        }
        return {
          unavailable: false,
          backend: viewer.backend(),
          fixtures: fixtureResults,
        }
      } finally {
        viewer.free()
      }
    }

    const backends = {
      webgpu: await runBackend(false),
      webgl2: await runBackend(true),
    }
    return { backends }
  }
}

/**
 * Run the Chromium harness against a generated client directory.
 * @param {string} clientDir path containing game_viewer.js + game_viewer_bg.wasm
 */
export async function runMaterialChannels(clientDir) {
  const root = await assertGeneratedClient(clientDir)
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
      skipped: true,
      parity: false,
      unsupported: [...UNSUPPORTED],
      reason: 'Chrome unavailable: ' + String(err?.message || err),
      clientDir: root,
    }
  }

  const html = `<!doctype html><meta charset="utf-8"><title>material-channels</title><canvas width="${WIDTH}" height="${HEIGHT}"></canvas>`
  const { server, port } = await serveRoots(
    { pkg: root, fixture: fixtureDir },
    '127.0.0.1',
    (_req, res, url) => {
      if (url.pathname === '/' || url.pathname === '/index.html') {
        res.writeHead(200, {
          'Content-Type': 'text/html; charset=utf-8',
          'Cache-Control': 'no-store',
        }).end(html)
        return true
      }
      return false
    },
  )

  const pageErrors = []
  try {
    const page = await browser.newPage({
      viewport: { width: WIDTH + 32, height: HEIGHT + 32 },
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
    await page.goto('http://127.0.0.1:' + port + '/', {
      waitUntil: 'domcontentloaded',
    })
    const payload = await page.evaluate(pageScript(), {
      fixtures: FIXTURES,
      width: WIDTH,
      height: HEIGHT,
      checkerRegion: CHECKER_REGION,
    })
    const report = buildReport({
      chrome: browser.version(),
      clientDir: root,
      backends: payload.backends,
      pageErrors,
    })
    report.port = port
    return report
  } finally {
    await browser.close()
    await new Promise((ok) => server.close(ok))
  }
}

async function main(argv = process.argv) {
  const { requireBoth, clientDir } = parseCliArgs(argv)
  if (!clientDir) {
    throw new Error(
      'Usage: bun qa/material-channels.mjs [--require-both] CLIENT_DIR',
    )
  }
  const raw = await runMaterialChannels(clientDir)
  const report = applyRequireBoth(raw, requireBoth)
  process.stdout.write(JSON.stringify(report, null, 2) + '\n')
  const summary = summarizeExit(raw, { requireBoth })
  if (!summary.exitOk) process.exitCode = 1
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes('--test') ||
  process.execArgv.some((a) => a.startsWith('--test='))
const invokedDirectly =
  process.argv[1] &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url

if (underTest) {
  test('UNSUPPORTED lists material maps instead of implying parity', () => {
    assert.ok(UNSUPPORTED.includes('emissiveTexture'))
    assert.ok(UNSUPPORTED.includes('occlusionTexture'))
    assert.ok(UNSUPPORTED.includes('crossBackendPixelParity'))
    assert.ok(UNSUPPORTED.includes('fullPbrMaterialChannelParity'))
  })

  test('FIXTURES point at existing on-disk GLBs with alias keys', async () => {
    for (const fix of FIXTURES) {
      assert.ok(fix.keys.length >= 2, fix.file + ' needs an alias key')
      const bytes = await readFile(join(fixtureDir, fix.file))
      assert.ok(bytes.length > 20, fix.file)
      assert.equal(bytes.toString('utf8', 0, 4), 'glTF')
    }
  })

  test('pixelEvidence detects empty vs nonempty and checker luma', () => {
    const empty = new Uint8ClampedArray(WIDTH * HEIGHT * 4)
    const emptyEv = pixelEvidence(empty, { width: WIDTH, height: HEIGHT })
    assert.equal(emptyEv.nonempty, 0)

    const filled = new Uint8ClampedArray(WIDTH * HEIGHT * 4)
    for (let i = 0; i < filled.length; i += 4) {
      filled[i] = 220
      filled[i + 1] = 40
      filled[i + 2] = 40
      filled[i + 3] = 255
    }
    const hot = pixelEvidence(filled, {
      width: WIDTH,
      height: HEIGHT,
      checker: true,
    })
    assert.ok(hot.nonempty > 0)
    assert.ok(hot.red > 0)
    assert.ok(hot.checker.lumaMean > 200)
  })

  test('evaluateBackendRecord fails on render errors and empty frames', () => {
    assert.equal(
      evaluateBackendRecord({ error: 'boom' }).ok,
      false,
    )
    assert.equal(
      evaluateBackendRecord({
        unavailable: false,
        fixtures: [
          {
            file: 'checker-mip.glb',
            keys: ['a'],
            evidence: { a: { nonempty: 0, red: 0, green: 0 } },
          },
        ],
      }).ok,
      false,
    )
    assert.equal(
      evaluateBackendRecord({
        unavailable: true,
        reason: 'No WebGPU',
      }).skipped,
      true,
    )
  })

  test('buildReport never claims parity and fails when nothing ran', () => {
    const report = buildReport({
      clientDir: '/tmp/x',
      backends: {
        webgpu: { unavailable: true, reason: 'no adapter' },
        webgl2: { unavailable: true, reason: 'no context' },
      },
    })
    assert.equal(report.parity, false)
    assert.equal(report.ok, false)
    assert.deepEqual(report.unsupported, [...UNSUPPORTED])
  })

  test('assertGeneratedClient rejects missing path and missing artifacts', async () => {
    await assert.rejects(() => assertGeneratedClient(''), /Usage/)
    await assert.rejects(
      () => assertGeneratedClient(join(here, 'http.mjs')),
      /missing generated client file/,
    )
  })

  test('buildReport accepts nonempty fixture evidence on one backend', () => {
    const animatedKeys = [...FIXTURES[0].keys]
    const evidence = Object.fromEntries(
      animatedKeys.map((k) => [
        k,
        { nonempty: 400, red: 120, green: 130, samples: WIDTH * HEIGHT },
      ]),
    )
    const report = buildReport({
      chrome: 'Chrome',
      clientDir: '/client',
      backends: {
        webgpu: { unavailable: true, reason: 'skip' },
        webgl2: {
          unavailable: false,
          backend: 'Gl',
          fixtures: [
            {
              file: 'animated-texture.glb',
              keys: animatedKeys,
              evidence,
            },
            {
              file: 'checker-no-mip.glb',
              keys: [...FIXTURES[1].keys],
              evidence: Object.fromEntries(
                FIXTURES[1].keys.map((k) => [
                  k,
                  {
                    nonempty: 200,
                    red: 0,
                    green: 0,
                    checker: { lumaMean: 128, lumaStd: 90, samples: 1024 },
                  },
                ]),
              ),
            },
            {
              file: 'checker-mip.glb',
              keys: [...FIXTURES[2].keys],
              evidence: Object.fromEntries(
                FIXTURES[2].keys.map((k) => [
                  k,
                  {
                    nonempty: 200,
                    red: 0,
                    green: 0,
                    checker: { lumaMean: 188, lumaStd: 1.5, samples: 1024 },
                  },
                ]),
              ),
            },
          ],
        },
      },
    })
    assert.equal(report.ok, true)
    assert.equal(report.parity, false)
    assert.equal(report.judgments.webgl2.ok, true)
    assert.equal(report.judgments.webgpu.skipped, true)
  })

  test('parseCliArgs accepts --require-both and rejects unknown flags', () => {
    assert.deepEqual(parseCliArgs(['node', 'qa/material-channels.mjs', '/client']), {
      requireBoth: false,
      clientDir: '/client',
    })
    assert.deepEqual(
      parseCliArgs([
        'node',
        'qa/material-channels.mjs',
        '--require-both',
        '/client',
      ]),
      { requireBoth: true, clientDir: '/client' },
    )
    assert.deepEqual(
      parseCliArgs([
        'node',
        'qa/material-channels.mjs',
        '/client',
        '--require-both',
      ]),
      { requireBoth: true, clientDir: '/client' },
    )
    assert.throws(
      () => parseCliArgs(['node', 'x', '--unknown', '/client']),
      /unknown flag/,
    )
  })

  test('summarizeExit default allows one unavailable backend; requireBoth fails', () => {
    const oneOk = buildReport({
      clientDir: '/client',
      backends: {
        webgpu: { unavailable: true, reason: 'no adapter' },
        webgl2: {
          unavailable: false,
          backend: 'Gl',
          fixtures: [
            {
              file: 'checker-mip.glb',
              keys: ['a'],
              evidence: { a: { nonempty: 10, red: 0, green: 0 } },
            },
          ],
        },
      },
    })
    assert.equal(oneOk.ok, true)
    assert.deepEqual(unavailableBackends(oneOk), ['webgpu'])
    assert.equal(summarizeExit(oneOk).exitOk, true)
    assert.equal(summarizeExit(oneOk, { requireBoth: true }).exitOk, false)
    assert.deepEqual(
      summarizeExit(oneOk, { requireBoth: true }).unavailable,
      ['webgpu'],
    )

    const bothGone = buildReport({
      clientDir: '/client',
      backends: {
        webgpu: { unavailable: true, reason: 'no adapter' },
        webgl2: { unavailable: true, reason: 'no context' },
      },
    })
    assert.equal(bothGone.ok, false)
    assert.equal(summarizeExit(bothGone).exitOk, false)
    assert.equal(summarizeExit(bothGone, { requireBoth: true }).exitOk, false)
    assert.deepEqual(unavailableBackends(bothGone), ['webgpu', 'webgl2'])
  })

  test('summarizeExit never hides report failures or chrome soft-skip under requireBoth', () => {
    const failed = buildReport({
      clientDir: '/client',
      backends: {
        webgpu: {
          unavailable: false,
          fixtures: [
            {
              file: 'checker-mip.glb',
              keys: ['a'],
              evidence: { a: { nonempty: 0, red: 0, green: 0 } },
            },
          ],
        },
        webgl2: { unavailable: true, reason: 'skip' },
      },
    })
    assert.equal(failed.ok, false)
    assert.equal(summarizeExit(failed).exitOk, false)
    assert.equal(summarizeExit(failed, { requireBoth: true }).exitOk, false)

    const chromeSkip = {
      ok: false,
      skipped: true,
      parity: false,
      reason: 'Chrome unavailable: missing',
      clientDir: '/client',
    }
    assert.equal(summarizeExit(chromeSkip).exitOk, true)
    assert.equal(summarizeExit(chromeSkip, { requireBoth: true }).exitOk, false)

    const oneUnavailable = buildReport({
      clientDir: '/client',
      backends: {
        webgpu: { unavailable: true, reason: 'no adapter' },
        webgl2: {
          unavailable: false,
          backend: 'Gl',
          fixtures: [
            {
              file: 'checker-mip.glb',
              keys: ['a'],
              evidence: { a: { nonempty: 10, red: 0, green: 0 } },
            },
          ],
        },
      },
    })
    const strict = applyRequireBoth(oneUnavailable, true)
    assert.equal(strict.ok, false)
    assert.equal(strict.requireBoth, true)
    assert.deepEqual(strict.unavailableBackends, ['webgpu'])
    const leftAlone = applyRequireBoth(oneUnavailable, false)
    assert.equal(leftAlone.ok, true)
    assert.equal(leftAlone.requireBoth, undefined)
  })
}

if (invokedDirectly && !underTest) {
  main(process.argv).catch((error) => {
    process.stdout.write(
      JSON.stringify(
        {
          ok: false,
          parity: false,
          unsupported: [...UNSUPPORTED],
          error: String(error?.message || error),
        },
        null,
        2,
      ) + '\n',
    )
    process.exitCode = 1
  })
}
