// Chrome smoke: real Web Audio lifecycle for spatial-audio + input-bindings.
// Usage: bun qa/scene-audio.mjs
// Loopback-only via qa/http.mjs; silent in-memory audio; skip if Chrome missing.
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {fileURLToPath} from 'node:url'
import {serveRoots} from './http.mjs'

const web = fileURLToPath(new URL('../web', import.meta.url))
const {chromium} = createRequire(new URL('../tools/package.json', import.meta.url))(
  'playwright-core',
)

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
  '<!doctype html><meta charset="utf-8"><title>scene-audio</title><button id="go">go</button>'

const {server, port} = await serveRoots({web}, '127.0.0.1', (_req, res, url) => {
  if (url.pathname === '/' || url.pathname === '/index.html') {
    res.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
    }).end(html)
    return true
  }
  return false
})

const origin = 'http://127.0.0.1:' + port
let exitCode = 0

try {
  const page = await browser.newPage()
  const pageErrors = []
  page.on('pageerror', err => pageErrors.push(String(err?.message || err)))

  await page.goto(origin + '/', {waitUntil: 'domcontentloaded'})
  await page.click('#go')

  const result = await page.evaluate(async () => {
    const {createSpatialAudio} = await import('/web/spatial-audio.mjs')
    const {createPlayerInput, bindPlayerInputLifecycle} = await import(
      '/web/input-bindings.mjs'
    )

    function memory() {
      const data = new Map()
      return () => ({
        getItem: key => (data.has(key) ? data.get(key) : null),
        setItem: (key, value) => {
          data.set(key, value)
        },
      })
    }

    function silentWav(seconds = 1, sampleRate = 8000) {
      const frames = Math.max(1, Math.floor(seconds * sampleRate))
      const dataBytes = frames * 2
      const bytes = new ArrayBuffer(44 + dataBytes)
      const view = new DataView(bytes)
      const write = (offset, text) => {
        for (let i = 0; i < text.length; i++) view.setUint8(offset + i, text.charCodeAt(i))
      }
      write(0, 'RIFF')
      view.setUint32(4, 36 + dataBytes, true)
      write(8, 'WAVE')
      write(12, 'fmt ')
      view.setUint32(16, 16, true)
      view.setUint16(20, 1, true)
      view.setUint16(22, 1, true)
      view.setUint32(24, sampleRate, true)
      view.setUint32(28, sampleRate * 2, true)
      view.setUint16(32, 2, true)
      view.setUint16(34, 16, true)
      write(36, 'data')
      view.setUint32(40, dataBytes, true)
      return new Blob([bytes], {type: 'audio/wav'})
    }

    async function waitState(ctx, state, ms = 3000) {
      const start = performance.now()
      while (ctx.state !== state) {
        if (performance.now() - start > ms)
          throw new Error('AudioContext state timeout: want ' + state + ' got ' + ctx.state)
        await new Promise(r => setTimeout(r, 15))
      }
    }

    const threw = (fn, Type) => {
      try {
        fn()
        return false
      } catch (err) {
        return Type ? err instanceof Type : true
      }
    }

    const errors = {
      badContext: threw(() => createSpatialAudio({}), TypeError),
      badOptions: false,
      emptyPause: false,
      badPlay: false,
      badBinding: threw(
        () =>
          createPlayerInput('bad', memory(), {
            defaults: {jump: {keyboard: ['Escape'], gamepad: []}},
          }),
        Error,
      ),
    }

    const ctx = new AudioContext()
    await ctx.resume()
    await waitState(ctx, 'running')
    errors.badOptions = threw(() => createSpatialAudio(ctx, null), TypeError)

    const spatial = createSpatialAudio(ctx, {voiceLimit: 8})
    errors.emptyPause = threw(() => spatial.pause(''), TypeError)
    errors.badPlay = threw(() => spatial.play('sfx', null), TypeError)

    // Keep graph silent: zero bus gain, never touch system volume APIs.
    const sfx = spatial.bus('sfx', {gain: 0})
    const music = spatial.bus('music', {gain: 0})
    const busGainZero = sfx.gain.gain.value === 0 && music.gain.gain.value === 0

    spatial.listener([0, 0, 0], [0, 0, -1], [0, 1, 0])

    const silent = ctx.createBuffer(1, ctx.sampleRate, ctx.sampleRate)
    silent.getChannelData(0).fill(0)

    spatial.scene('dock')
    const bufferVoice = spatial.play('sfx', silent, {
      position: [4, 0, -2],
      refDistance: 1,
      maxDistance: 20,
      rolloffFactor: 1,
      distanceModel: 'linear',
      gain: 1,
      offset: 0,
    })
    if (!bufferVoice) throw new Error('Expected buffer voice')
    if (!(bufferVoice.panner instanceof PannerNode))
      throw new Error('Expected real PannerNode')
    bufferVoice.seek(0.05)
    const afterSeekActive = spatial.active

    const blobUrl = URL.createObjectURL(silentWav(1.5, 8000))
    const media = new Audio()
    media.preload = 'auto'
    media.muted = true
    media.volume = 0
    media.src = blobUrl
    await new Promise((ok, bad) => {
      media.addEventListener('canplay', () => ok(), {once: true})
      media.addEventListener('error', () => bad(new Error('silent media failed')), {
        once: true,
      })
      media.load()
    })

    const mediaVoice = spatial.play('music', media, {
      position: [1, 0, 0],
      offset: 0.1,
      loop: true,
    })
    if (!mediaVoice) throw new Error('Expected media voice')
    if (!(mediaVoice.panner instanceof PannerNode))
      throw new Error('Expected media PannerNode')
    mediaVoice.seek(0.35)
    const mediaTime = media.currentTime

    const keep = spatial.play('sfx', silent, {scene: false, position: [0, 0, 0]})
    if (!keep) throw new Error('Expected unbound voice')

    const beforePauseActive = spatial.active
    spatial.pause('hidden')
    spatial.pause('menu')
    const stackedReasons = spatial.reasons().slice().sort()
    const pausedStacked = spatial.paused === true
    await waitState(ctx, 'suspended')
    const playWhilePaused = spatial.play('sfx', silent)
    const mediaPaused = media.paused === true

    spatial.resume('hidden')
    const stillPaused = spatial.paused === true && spatial.reasons().includes('menu')
    const playMidResume = spatial.play('sfx', silent)
    spatial.resume('menu')
    await waitState(ctx, 'running')
    const resumed = spatial.paused === false && spatial.reasons().length === 0

    spatial.scene('harbor')
    const afterScene = {
      sceneId: spatial.sceneId,
      active: spatial.active,
      pending: spatial.pending,
    }
    if (afterScene.sceneId !== 'harbor') throw new Error('scene id')
    if (afterScene.active !== 1) throw new Error('expected only unbound voice after scene')
    keep.stop()
    if (spatial.active !== 0) throw new Error('keep.stop left voices')

    spatial.release()
    spatial.dispose()
    const disposedBlocks = threw(() => spatial.play('sfx', silent), Error)
    URL.revokeObjectURL(blobUrl)

    const storage = memory()
    const mapA = createPlayerInput('scene-audio-a', storage, {
      defaults: {
        interact: {keyboard: ['KeyF'], gamepad: ['Button0']},
        jump: {keyboard: ['Space'], gamepad: ['Button1']},
      },
      pulse: ['jump'],
    })
    const mapB = createPlayerInput('scene-audio-b', storage, {
      defaults: {
        interact: {keyboard: ['KeyQ'], gamepad: []},
        dash: {keyboard: ['ShiftLeft'], gamepad: ['Button2']},
      },
    })
    const aOwnsF = mapA.key('KeyF', true) === true
    const bRejectsF = mapB.key('KeyF', true) === false
    const bOwnsQ = mapB.key('KeyQ', true) === true
    mapA.key('KeyF', false)
    mapB.key('KeyQ', false)

    const focus = window
    const life = bindPlayerInputLifecycle(mapA, {focus, page: document, gamepad: focus})
    mapA.key('ArrowLeft', true)
    const held = mapA.sample().x === -1
    focus.dispatchEvent(new Event('blur'))
    const cleared = mapA.sample().x === 0
    life.dispose()

    return {
      context: 'AudioContext',
      panner: true,
      busGainZero,
      afterSeekActive,
      mediaTime,
      beforePauseActive,
      stackedReasons,
      pausedStacked,
      playWhilePaused: playWhilePaused === null,
      mediaPaused,
      stillPaused,
      playMidResume: playMidResume === null,
      resumed,
      afterScene,
      disposedBlocks,
      maps: {aOwnsF, bRejectsF, bOwnsQ},
      blur: {held, cleared},
      errors,
      contextState: ctx.state,
    }
  })

  if (pageErrors.length) throw new Error('page errors: ' + pageErrors.join('; '))

  assert.equal(result.context, 'AudioContext')
  assert.equal(result.panner, true)
  assert.equal(result.busGainZero, true)
  assert.ok(result.afterSeekActive >= 1)
  assert.ok(Math.abs(result.mediaTime - 0.35) < 0.05, 'media seek ' + result.mediaTime)
  assert.ok(result.beforePauseActive >= 2)
  assert.deepEqual(result.stackedReasons, ['hidden', 'menu'])
  assert.equal(result.pausedStacked, true)
  assert.equal(result.playWhilePaused, true)
  assert.equal(result.mediaPaused, true)
  assert.equal(result.stillPaused, true)
  assert.equal(result.playMidResume, true)
  assert.equal(result.resumed, true)
  assert.equal(result.afterScene.sceneId, 'harbor')
  assert.equal(result.afterScene.active, 1)
  assert.equal(result.disposedBlocks, true)
  assert.equal(result.maps.aOwnsF, true)
  assert.equal(result.maps.bRejectsF, true)
  assert.equal(result.maps.bOwnsQ, true)
  assert.equal(result.blur.held, true)
  assert.equal(result.blur.cleared, true)
  assert.equal(result.errors.badContext, true)
  assert.equal(result.errors.badOptions, true)
  assert.equal(result.errors.emptyPause, true)
  assert.equal(result.errors.badPlay, true)
  assert.equal(result.errors.badBinding, true)

  emit({
    ok: true,
    skipped: false,
    chrome: browser.version(),
    port,
    origin,
    result,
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
