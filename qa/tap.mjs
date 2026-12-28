// Stage 1 scenario A acceptance: tap microgame JS/TS parity in isolated staging.
// Usage: bun qa/tap.mjs [artifacts-dir]
import {createHash} from 'node:crypto'
import {execFile} from 'node:child_process'
import {copyFile, mkdir, mkdtemp, writeFile, rm} from 'node:fs/promises'
import {createRequire} from 'node:module'
import {tmpdir} from 'node:os'
import {dirname, join, resolve} from 'node:path'
import {promisify} from 'node:util'
import {fileURLToPath, pathToFileURL} from 'node:url'

const execFileAsync = promisify(execFile)
const engineRoot = fileURLToPath(new URL('..', import.meta.url))
const tscCli = join(engineRoot, 'tools/node_modules/typescript/bin/tsc')
const {runTwo} = await import(new URL('../tools/two.mjs', import.meta.url).href)

const STAGE_FILES = [
  'examples/tap/main.mjs',
  'examples/tap/main.ts',
  'examples/tap/art.mjs',
  'examples/tap/art.d.mts',
  'web/2d/tap.mjs',
  'web/2d/tap.d.mts',
  'web/2d/commands.mjs',
  'web/2d/commands.d.mts',
  'web/2d/canvas.mjs',
  'web/2d/canvas.d.mts',
]

function loadPlaywright() {
  return createRequire(new URL('../tools/package.json', import.meta.url))(
    'playwright-core',
  )
}

async function ensureDir(path) {
  await mkdir(path, {recursive: true})
}

async function stageCopy(stagingRoot) {
  for (const rel of STAGE_FILES) {
    const dest = join(stagingRoot, rel)
    await ensureDir(dirname(dest))
    await copyFile(join(engineRoot, rel), dest)
  }
}

async function strictTypecheck(stagingRoot) {
  await execFileAsync(
    'bun',
    [
      tscCli,
      '--strict',
      '--noEmit',
      '--module',
      'esnext',
      '--moduleResolution',
      'bundler',
      '--target',
      'es2022',
      '--allowJs',
      'examples/tap/main.ts',
    ],
    {cwd: stagingRoot},
  )
}

async function runBrowserScenario(htmlPath) {
  const {chromium} = loadPlaywright()
  const browser = await chromium.launch({channel:'chrome'})
  try {
    const page = await browser.newPage({viewport:{width:400,height:300},hasTouch:true})
    const errors = []
    page.on('pageerror', e => errors.push(String(e)))
    await page.goto(pathToFileURL(htmlPath).href)
    const trace = []
    const canvas = page.locator('#game')
    const box = await canvas.boundingBox()
    async function snap(step, side, frames) {
      const st = await page.evaluate(() => globalThis.game.state())
      if(st.side!==side || st.frames!==frames) throw Error(step+JSON.stringify(st))
      const pixels = await canvas.evaluate(c => c.toDataURL())
      trace.push({step, ...st, pixelSha256:createHash('sha256').update(pixels).digest('hex')})
    }
    await snap('start',0,1)
    for(const [x,side,frames] of [[80,1,2],[240,0,3],[160,0,3]]) {
      await page.touchscreen.tap(box.x+x*box.width/320, box.y+box.height/2)
      await snap('tap '+x,side,frames)
    }
    if(trace[0].pixelSha256===trace[1].pixelSha256) throw Error('Unchanged image')
    await page.evaluate(() => {
      for(let i=0;i<20;i++) globalThis.game.restart()
      window.dispatchEvent(new Event('blur'))
      window.dispatchEvent(new Event('focus'))
    })
    await snap('restart',0,1)
    await page.evaluate(() => globalThis.game.dispose())
    if(errors.length) throw Error(errors.join('; '))
    return {trace, chrome:browser.version()}
  } finally {
    await browser.close()
  }
}

async function idleCheck(htmlPath) {
  const {chromium} = loadPlaywright()
  const browser = await chromium.launch({channel: 'chrome', headless: true})
  try {
    const page = await browser.newPage({
      viewport: {width: 400, height: 300},
      deviceScaleFactor: 1,
    })
    await page.goto(pathToFileURL(htmlPath).href, {waitUntil: 'load'})
    await page.waitForFunction(() => globalThis.game?.state)
    const before = await page.evaluate(() => globalThis.game.state().frames)
    await page.evaluate(
      () =>
        new Promise(ok => {
          setTimeout(ok, 30000)
        }),
    )
    const after = await page.evaluate(() => globalThis.game.state().frames)
    await page.evaluate(() => globalThis.game.dispose())
    return {before, after, chrome: browser.version()}
  } finally {
    await browser.close()
  }
}

const artifactsArg = process.argv[2]
const artifactsRoot = artifactsArg
  ? resolve(artifactsArg)
  : await mkdtemp(join(tmpdir(), 'tap-artifacts-'))
const stagingRoot = await mkdtemp(join(tmpdir(), 'tap-stage-'))

const report = {
  scenario: 'A',
  stage: 1,
  ok: false,
  stagingRoot,
  artifactsRoot,
  tsc: null,
  builds: {},
  traces: {},
  idle: {},
  parity: false,
  errors: [],
}

try {
  await stageCopy(stagingRoot)
  try {
    await strictTypecheck(stagingRoot)
    report.tsc = 'ok'
  } catch (e) {
    report.tsc = String(e.stderr || e.stdout || e.message || e)
    throw e
  }

  for (const [lang, entry] of [
    ['js', 'examples/tap/main.mjs'],
    ['ts', 'examples/tap/main.ts'],
  ]) {
    report.builds[lang] = await runTwo(stagingRoot, {
      op: 'build',
      entry,
      out: lang,
      micro: true,
    })
  }

  const jsHtml = join(stagingRoot, 'js', 'index.html')
  const tsHtml = join(stagingRoot, 'ts', 'index.html')

  const [jsRun, tsRun] = await Promise.all([
    runBrowserScenario(jsHtml),
    runBrowserScenario(tsHtml),
  ])
  report.traces.js = jsRun.trace
  report.traces.ts = tsRun.trace
  report.chrome = jsRun.chrome
  report.parity = JSON.stringify(jsRun.trace) === JSON.stringify(tsRun.trace)
  if (!report.parity) report.errors.push('JS/TS traces differ')

  const [jsIdle, tsIdle] = await Promise.all([
    idleCheck(jsHtml),
    idleCheck(tsHtml),
  ])
  report.idle = {js: jsIdle, ts: tsIdle}
  if (jsIdle.before !== jsIdle.after)
    report.errors.push('JS frames changed during 30s idle')
  if (tsIdle.before !== tsIdle.after)
    report.errors.push('TS frames changed during 30s idle')

  report.ok = report.errors.length === 0
} catch (e) {
  report.errors.push(String(e.stderr || e.message || e))
}

await ensureDir(artifactsRoot)
for (const lang of ['js', 'ts']) {
  const html = join(stagingRoot, lang, 'index.html')
  try {
    await copyFile(html, join(artifactsRoot, `${lang}-index.html`))
  } catch {}
  const built = join(stagingRoot, lang, 'report.json')
  try {
    await copyFile(built, join(artifactsRoot, `${lang}-report.json`))
  } catch {}
}
await writeFile(
  join(artifactsRoot, 'report.json'),
  JSON.stringify(report, null, 2),
)

await rm(stagingRoot,{recursive:true,force:true})
console.log(JSON.stringify(report))
process.exit(report.ok ? 0 : 1)