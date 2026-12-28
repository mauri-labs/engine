// Browser pixel parity for web/2d sprite backends vs Canvas 2D.
// Usage: bun qa/sprite-parity.mjs
// Playwright: tools/node_modules via tools/package.json, or PLAYWRIGHT_PATH package root.
import {createRequire} from 'node:module'
import {createServer} from 'node:http'
import {readFile} from 'node:fs/promises'
import {extname, join} from 'node:path'
import {fileURLToPath} from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const webRoot = join(root, 'web')
const CELL = 20
const BOARD = 8
const SIZE = CELL * BOARD
const SEED = 42
const TOLERANCE = 2

function loadPlaywright() {
  if (process.env.PLAYWRIGHT_PATH) {
    const req = createRequire(join(process.env.PLAYWRIGHT_PATH, 'package.json'))
    try {
      return req('.')
    } catch {
      return req('playwright-core')
    }
  }
  return createRequire(new URL('../tools/package.json', import.meta.url))('playwright-core')
}

const {chromium} = loadPlaywright()

const mime = {
  '.html': 'text/html; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
}

const pageHtml = `<!doctype html>
<meta charset="utf-8">
<title>sprite-parity</title>
<body>
<script type="module">
const CELL = ${CELL}
const BOARD = ${BOARD}
const SIZE = ${SIZE}
const SEED = ${SEED}
const TOLERANCE = ${TOLERANCE}

function makeAtlas() {
  const c = document.createElement('canvas')
  c.width = 4
  c.height = 4
  const ctx = c.getContext('2d', {alpha: true})
  const colors = [
    [220, 60, 60, 255], [60, 120, 220, 255], [60, 200, 100, 255], [240, 200, 40, 255],
    [160, 80, 200, 255], [40, 180, 160, 255], [230, 120, 40, 255], [255, 255, 255, 255],
    [30, 30, 30, 255], [90, 90, 90, 255], [140, 140, 140, 255], [190, 190, 190, 255],
    [255, 0, 255, 255], [0, 255, 255, 255], [255, 255, 0, 255], [0, 0, 0, 255],
  ]
  const img = ctx.createImageData(4, 4)
  for (let i = 0; i < 16; i++) img.data.set(colors[i], i * 4)
  ctx.putImageData(img, 0, 0)
  return c
}

function readPixels(source) {
  const c = document.createElement('canvas')
  c.width = source.width
  c.height = source.height
  const ctx = c.getContext('2d', {alpha: true, willReadFrequently: true})
  ctx.clearRect(0, 0, c.width, c.height)
  ctx.drawImage(source, 0, 0)
  return ctx.getImageData(0, 0, c.width, c.height).data
}

function maxDelta(a, b) {
  let max = 0
  for (let i = 0; i < a.length; i++) {
    const d = Math.abs(a[i] - b[i])
    if (d > max) max = d
  }
  return max
}

function buildScene(createBoard, createCommands) {
  const board = createBoard(SEED)
  const from = [...board.pieces].findIndex(v => v)
  if (from < 0) throw Error('Expected at least one piece')
  const to = [...board.pieces].findIndex((v, i) => !v && i !== from)
  if (to < 0) throw Error('Expected an empty cell')
  board.apply({type: 'select', index: from})
  if (!board.apply({type: 'move', from, to})) throw Error('Move failed')
  const commands = createCommands(256)
  board.compose(commands, {x: 0, y: 0, cell: CELL})
  return {board, commands, from, to}
}

window.__parity = (async () => {
  const report = {canvas: null, webgl2: null, webgpu: null}
  const {createCommands} = await import('/2d/commands.mjs')
  const {createBoard} = await import('/2d/board.mjs')
  const {createCanvas} = await import('/2d/canvas.mjs')
  const atlas = makeAtlas()
  const {commands, from, to} = buildScene(createBoard, createCommands)

  const canvasEl = document.createElement('canvas')
  canvasEl.width = SIZE
  canvasEl.height = SIZE
  document.body.appendChild(canvasEl)
  const canvasRenderer = createCanvas(canvasEl, atlas)
  canvasRenderer.draw(commands)
  const reference = readPixels(canvasEl)
  report.canvas = {ok: true, selected: to, from, pixels: reference.length}
  canvasRenderer.dispose()

  async function checkBackend(name, factory, asyncFactory) {
    try {
      const supported = asyncFactory ? !!(await navigator.gpu?.requestAdapter()) :
        !!document.createElement('canvas').getContext('webgl2')
      if (!supported) {
        report[name] = {ok: false, unavailable: true, reason: 'No adapter or context'}
        return
      }
      const mod = await import('/2d/' + name + '.mjs')
      const create = factory(mod)
      if (typeof create !== 'function') {
        report[name] = {ok: false, reason: 'missing export'}
        return
      }
      const el = document.createElement('canvas')
      el.width = SIZE
      el.height = SIZE
      document.body.appendChild(el)
      let renderer
      try {
        renderer = asyncFactory ? await create(el, atlas) : create(el, atlas)
      } catch (e) {
        report[name] = {ok: false, reason: String(e && e.message || e)}
        return
      }
      if (!renderer || typeof renderer.draw !== 'function') {
        report[name] = {ok: false, reason: 'invalid renderer'}
        return
      }
      renderer.draw(commands)
      const pixels = readPixels(el)
      const delta = maxDelta(reference, pixels)
      renderer.dispose()
      if (delta > TOLERANCE) {
        report[name] = {ok: false, unavailable: false, maxDelta: delta, tolerance: TOLERANCE}
        return
      }
      report[name] = {ok: true, maxDelta: delta}
    } catch (e) {
      report[name] = {ok: false, reason: String(e && e.message || e)}
    }
  }

  await checkBackend('webgl2', m => m.createWebGL2, false)
  await checkBackend('webgpu', m => m.createWebGPU, true)
  return report
})()
</script>
`

const typesOk = new Set(['.mjs', '.js', '.html'])

async function serveFile(urlPath, res) {
  const rel = decodeURIComponent(urlPath).replace(/^\/+/, '')
  if (!rel || rel.includes('\\') || rel.split('/').some(p => p === '..')) {
    res.writeHead(403).end()
    return
  }
  const path = join(webRoot, rel)
  if (!path.startsWith(webRoot)) {
    res.writeHead(403).end()
    return
  }
  const ext = extname(path)
  if (!typesOk.has(ext)) {
    res.writeHead(404).end()
    return
  }
  try {
    const body = await readFile(path)
    res.writeHead(200, {'Content-Type': mime[ext] || 'application/octet-stream', 'Cache-Control': 'no-store'}).end(body)
  } catch {
    res.writeHead(404).end()
  }
}

const server = createServer((req, res) => {
  const url = new URL(req.url || '/', 'http://127.0.0.1')
  if (url.pathname === '/' || url.pathname === '/index.html') {
    res.writeHead(200, {'Content-Type': mime['.html'], 'Cache-Control': 'no-store'}).end(pageHtml)
    return
  }
  serveFile(url.pathname, res)
})

await new Promise((ok, bad) => server.listen(0, '127.0.0.1', err => (err ? bad(err) : ok())))
const port = server.address().port
const origin = 'http://127.0.0.1:' + port

let browser
let failed = false
try {
  browser = await chromium.launch({
    channel: 'chrome',
    headless: true,
    args: ['--enable-unsafe-webgpu'],
  })
  const page = await browser.newPage({
    viewport: {width: SIZE + 32, height: SIZE + 32},
    deviceScaleFactor: 1,
  })
  const pageErrors = []
  page.on('pageerror', e => pageErrors.push(String(e)))
  await page.goto(origin + '/', {waitUntil: 'domcontentloaded'})
  const report = await page.evaluate(() => window.__parity)
  if (pageErrors.length) {
    console.error('page errors:', pageErrors.join('; '))
    failed = true
  }
  console.log(JSON.stringify({chrome: browser.version(), port, cell: CELL, seed: SEED, tolerance: TOLERANCE, report}, null, 2))
  if (!report?.canvas?.ok) {
    console.error('canvas reference draw failed')
    failed = true
  }
  for (const name of ['webgl2', 'webgpu']) {
    const entry = report?.[name]
    if (!entry) {
      console.error(name + ': missing report')
      failed = true
      continue
    }
    if (entry.unavailable) {
      console.log(name + ': unavailable (' + (entry.reason || 'unknown') + ')')
      continue
    }
    if (!entry.ok) {
      console.error(name + ': ' + (entry.reason || ('pixel mismatch maxDelta=' + entry.maxDelta + ' tolerance=' + entry.tolerance)))
      failed = true
    } else {
      console.log(name + ': ok maxDelta=' + entry.maxDelta)
    }
  }
} catch (e) {
  console.error(e)
  failed = true
} finally {
  await browser?.close()
  await new Promise(resolve => server.close(resolve))
}

process.exit(failed ? 1 : 0)
