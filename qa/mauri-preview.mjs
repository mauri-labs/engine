// Chrome smoke for tools/mauri preview: new + persistent serve across js/ts × canvas/webgl2/webgpu.
// Usage: bun qa/mauri-preview.mjs <absolute-mauri-binary>
// Copies the binary into OS temp (outside the repo) and spawns with PATH cleared.
import assert from 'node:assert/strict'
import {spawn, spawnSync} from 'node:child_process'
import {chmod, copyFile, mkdtemp, rm} from 'node:fs/promises'
import {createRequire} from 'node:module'
import {tmpdir} from 'node:os'
import {basename, isAbsolute, join, resolve} from 'node:path'
import {setTimeout as delay} from 'node:timers/promises'

const binArg = process.argv[2]
if (!binArg || !isAbsolute(binArg)) {
  console.error('Usage: bun qa/mauri-preview.mjs <absolute-mauri-binary>')
  process.exit(2)
}

const LANGS = ['js', 'ts']
const RENDERERS = ['canvas', 'webgl2', 'webgpu']
const MODES = ['new', 'persistent']
/** Atlas fill from tools/mauri/templates/main.mjs.in */
const GOLD = Object.freeze({r: 255, g: 210, b: 102, tol: 12})
const URL_WAIT_MS = 120_000
const PAGE_WAIT_MS = 20_000

const {chromium} = createRequire(new URL('../tools/package.json', import.meta.url))(
  'playwright-core',
)

function emit(payload) {
  console.log(JSON.stringify(payload))
}

function emptyPathEnv() {
  return {...process.env, PATH: ''}
}

async function stageBinary(source) {
  const dir = await mkdtemp(join(tmpdir(), 'mauri-preview-bin-'))
  const dest = join(dir, basename(source) || 'mauri')
  await copyFile(source, dest)
  await chmod(dest, 0o755)
  return {dir, dest}
}

function runSync(bin, args, label) {
  const result = spawnSync(bin, args, {
    encoding: 'utf8',
    env: emptyPathEnv(),
    timeout: URL_WAIT_MS,
    maxBuffer: 16 * 1024 * 1024,
  })
  if (result.error) throw result.error
  if (result.status !== 0) {
    throw new Error(
      `${label} failed (${result.status}): ${result.stderr || result.stdout || ''}`.trim(),
    )
  }
  return result.stdout
}

function spawnPreview(bin, args) {
  const child = spawn(bin, args, {
    env: emptyPathEnv(),
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let stderr = ''
  child.stderr.setEncoding('utf8')
  child.stderr.on('data', chunk => {
    stderr += chunk
  })
  child.stderrBuf = () => stderr
  return child
}

function readUrlLine(child, timeoutMs = URL_WAIT_MS) {
  return new Promise((resolveUrl, reject) => {
    let buf = ''
    const timer = setTimeout(() => {
      cleanup()
      reject(new Error('timeout waiting for preview URL: ' + child.stderrBuf()))
    }, timeoutMs)
    const onData = chunk => {
      buf += chunk
      for (const line of buf.split(/\r?\n/)) {
        const trimmed = line.trim()
        if (/^http:\/\/127\.0\.0\.1:\d+\/?$/.test(trimmed)) {
          cleanup()
          resolveUrl(trimmed.endsWith('/') ? trimmed.slice(0, -1) : trimmed)
          return
        }
      }
    }
    const onExit = (code, signal) => {
      cleanup()
      reject(
        new Error(
          `preview exited before URL (code=${code} signal=${signal}): ${child.stderrBuf()}`,
        ),
      )
    }
    const cleanup = () => {
      clearTimeout(timer)
      child.stdout.off('data', onData)
      child.off('exit', onExit)
    }
    child.stdout.setEncoding('utf8')
    child.stdout.on('data', onData)
    child.once('exit', onExit)
  })
}

async function stopChild(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return
  const closed = new Promise(ok => child.once('exit', ok))
  child.kill('SIGTERM')
  const winner = await Promise.race([closed.then(() => 'exit'), delay(2000).then(() => 'wait')])
  if (winner === 'wait' && child.exitCode === null && child.signalCode === null) {
    child.kill('SIGKILL')
    await closed
  }
}

/** Load PNG via browser Image → canvas and require at least one near-#ffd266 pixel. */
async function assertGoldPixel(page, png) {
  const found = await page.evaluate(
    async ({b64, gold}) => {
      const img = new Image()
      img.src = 'data:image/png;base64,' + b64
      await img.decode()
      const canvas = document.createElement('canvas')
      canvas.width = img.naturalWidth
      canvas.height = img.naturalHeight
      const ctx = canvas.getContext('2d')
      if (!ctx) throw new Error('missing 2d context')
      ctx.drawImage(img, 0, 0)
      const {data} = ctx.getImageData(0, 0, canvas.width, canvas.height)
      for (let i = 0; i < data.length; i += 4) {
        if (
          Math.abs(data[i] - gold.r) <= gold.tol &&
          Math.abs(data[i + 1] - gold.g) <= gold.tol &&
          Math.abs(data[i + 2] - gold.b) <= gold.tol &&
          data[i + 3] > 200
        ) {
          return true
        }
      }
      return false
    },
    {b64: png.toString('base64'), gold: GOLD},
  )
  assert.equal(found, true, 'screenshot missing gold pixel #ffd266')
}

async function checkPage(browser, url, label) {
  const page = await browser.newPage({
    viewport: {width: 320, height: 180},
    deviceScaleFactor: 1,
  })
  const pageErrors = []
  page.on('pageerror', err => pageErrors.push(String(err?.message || err)))
  try {
    await page.goto(url + '/', {waitUntil: 'domcontentloaded', timeout: PAGE_WAIT_MS})
    await page.waitForFunction(
      () => {
        const state = globalThis.game?.state?.()
        return Array.isArray(state?.objects) && state.objects.length > 0
      },
      null,
      {timeout: PAGE_WAIT_MS},
    )
    const state = await page.evaluate(() => globalThis.game.state())
    assert.ok(Array.isArray(state.objects) && state.objects.length > 0, label + ' objects')
    const png = await page.screenshot({type: 'png'})
    await assertGoldPixel(page, png)
    if (pageErrors.length) throw new Error(label + ' page errors: ' + pageErrors.join('; '))
    return {objects: state.objects.length, scene: state.scene}
  } finally {
    await page.close()
  }
}

const sourceBin = resolve(binArg)
const temps = []
const children = []
let browser
let exitCode = 0
const results = []

try {
  const staged = await stageBinary(sourceBin)
  temps.push(staged.dir)
  const bin = staged.dest

  try {
    browser = await chromium.launch({
      channel: 'chrome',
      headless: true,
      args: ['--enable-unsafe-webgpu'],
    })
  } catch (err) {
    throw new Error('Chrome unavailable: ' + String(err?.message || err))
  }

  for (const lang of LANGS) {
    for (const renderer of RENDERERS) {
      const project = await mkdtemp(join(tmpdir(), `mauri-preview-${lang}-${renderer}-`))
      temps.push(project)

      runSync(
        bin,
        ['new', project, '--lang', lang, '--renderer', renderer, '--id', `qa-${lang}-${renderer}`],
        `new ${lang}/${renderer}`,
      )

      for (const mode of MODES) {
        const label = `${lang}/${renderer}/${mode}`
        let child
        try {
          const args =
            mode === 'new'
              ? ['run', project, '--port', '0']
              : ['serve', project, '--port', '0']
          child = spawnPreview(bin, args)
          children.push(child)
          const url = await readUrlLine(child)
          const checked = await checkPage(browser, url, label)
          const row = {ok: true, lang, renderer, mode, url, ...checked}
          results.push(row)
          emit(row)
        } catch (err) {
          const row = {
            ok: false,
            lang,
            renderer,
            mode,
            error: String(err?.message || err),
            stderr: child?.stderrBuf?.() || '',
          }
          results.push(row)
          emit(row)
          throw err
        } finally {
          await stopChild(child)
        }
      }
    }
  }

  emit({
    ok: true,
    chrome: browser.version(),
    cases: results.length,
    results,
  })
} catch (err) {
  exitCode = 1
  emit({
    ok: false,
    chrome: browser?.version?.(),
    error: String(err?.message || err),
    results,
  })
} finally {
  for (const child of children) await stopChild(child)
  if (browser) await browser.close()
  for (const dir of temps) await rm(dir, {recursive: true, force: true})
}

process.exit(exitCode)
