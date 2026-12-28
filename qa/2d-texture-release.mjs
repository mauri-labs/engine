// Chrome QA: URL/bitmap lifetime via web/2d/resources public APIs.
// Real decode, pixels, revoke/close; local ephemeral server. No fake timers.
// Usage: bun qa/2d-texture-release.mjs
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {fileURLToPath} from 'node:url'
import {serveRoots} from './http.mjs'

const web = fileURLToPath(new URL('../web', import.meta.url))
const {chromium} = createRequire(new URL('../tools/package.json', import.meta.url))(
  'playwright-core',
)

const BLUE = [0x11, 0x44, 0xdd, 0xff]
const RED = [0xdd, 0x44, 0x11, 0xff]
const SIZE = 8

const sharp = createRequire(new URL('../tools/package.json', import.meta.url))('sharp')
const pngSolid = ([r, g, b, a]) => sharp({
  create: {width: SIZE, height: SIZE, channels: 4, background: {r, g, b, alpha: a / 255}},
}).png().toBuffer()

const assets = {
  '/tex.png': await pngSolid(BLUE),
  '/alt.png': await pngSolid(RED),
  '/broken.png': Buffer.from('not-a-png'),
}

const html =
  '<!doctype html><meta charset="utf-8"><title>2d-texture-release</title>' +
  '<canvas width="8" height="8"></canvas>'

const {server, port} = await serveRoots({web}, '127.0.0.1', async (_req, res, url) => {
  if (url.pathname === '/' || url.pathname === '/index.html') {
    res.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
    }).end(html)
    return true
  }
  if (url.pathname === '/missing.png') {
    res.writeHead(404, {'Cache-Control': 'no-store'}).end()
    return true
  }
  const body = assets[url.pathname]
  if (body) {
    const ok = url.pathname !== '/broken.png'
    res.writeHead(200, {
      'Content-Type': ok ? 'image/png' : 'application/octet-stream',
      'Cache-Control': 'no-store',
      'Content-Length': body.length,
    }).end(body)
    return true
  }
  return false
})

const origin = 'http://127.0.0.1:' + port
let browser
let exitCode = 0

try {
  browser = await chromium.launch({channel: 'chrome', headless: true})
  const page = await browser.newPage()
  const pageErrors = []
  page.on('pageerror', err => pageErrors.push(String(err?.message || err)))
  await page.goto(origin + '/', {waitUntil: 'domcontentloaded'})

  const result = await page.evaluate(async () => {
    const {
      createAssetCache,
      createExternalResource,
      AssetAbandonedError,
    } = await import('/web/2d/resources.mjs')

    const assertEq = (a, b, label) => {
      if (a !== b) throw new Error((label || 'assertEq') + ': ' + a + ' !== ' + b)
    }
    const assertDeep = (a, b, label) => {
      if (JSON.stringify(a) !== JSON.stringify(b)) {
        throw new Error(
          (label || 'assertDeep') + ': ' + JSON.stringify(a) + ' !== ' + JSON.stringify(b),
        )
      }
    }

    const created = []
    const revoked = []
    const closed = []
    const realCreate = URL.createObjectURL.bind(URL)
    const realRevoke = URL.revokeObjectURL.bind(URL)
    URL.createObjectURL = blob => {
      const url = realCreate(blob)
      created.push(url)
      return url
    }
    URL.revokeObjectURL = url => {
      revoked.push(url)
      realRevoke(url)
    }

    function sample(bitmap) {
      const canvas = document.querySelector('canvas')
      const ctx = canvas.getContext('2d', {willReadFrequently: true})
      ctx.clearRect(0, 0, canvas.width, canvas.height)
      ctx.drawImage(bitmap, 0, 0)
      return Array.from(ctx.getImageData(4, 4, 1, 1).data)
    }

    function wrapBitmap(bitmap) {
      const slot = {count: 0}
      closed.push(slot)
      const orig = bitmap.close.bind(bitmap)
      bitmap.close = () => {
        slot.count++
        orig()
      }
      return bitmap
    }

    function closeTotal() {
      return closed.reduce((n, c) => n + c.count, 0)
    }

    async function decodeExternal(key, signal) {
      const res = await fetch(key, {signal, cache: 'no-store'})
      if (!res.ok) throw new Error('fetch failed: ' + res.status)
      const blob = await res.blob()
      const bitmap = wrapBitmap(await createImageBitmap(blob))
      return createExternalResource({blob, bitmap})
    }

    const report = {
      pixelBlue: null,
      pixelAlt: null,
      sharedSame: false,
      createdBeforeRelease: 0,
      revokedAfterEvict: 0,
      closedAfterEvict: 0,
      failedFetch: false,
      failedDecode: false,
      keptAfterFail: null,
      lateAbandoned: false,
      lateReleased: false,
      lateRevokeCount: 0,
      lateCloseCount: 0,
      disposeRevokeCount: 0,
      disposeCloseCount: 0,
      doubleReleaseCloseCount: 0,
      errors: [],
    }

    try {
      const cache = createAssetCache({
        byteLimit: 4096,
        bytes: (_k, v) => v.bytes,
        retryMs: 0,
        load: decodeExternal,
      })

      const a = cache.scope()
      const b = cache.scope()
      const first = await a.load('/tex.png')
      const again = await b.load('/tex.png')
      report.sharedSame = first === again
      report.pixelBlue = sample(first.bitmap)
      report.createdBeforeRelease = created.length
      assertEq(first.released, false, 'first live')
      assertEq(typeof first.url, 'string', 'object url')
      assertEq(first.bitmap.width, 8, 'bitmap width')

      a.unload()
      b.unload()
      assertEq(first.released, false, 'idle still resident')
      assertEq(revoked.length, 0, 'no revoke while resident')

      // Replacement under byte pressure: idle tex evicted when alt installs.
      const tight = createAssetCache({
        byteLimit: first.bytes,
        bytes: (_k, v) => v.bytes,
        retryMs: 0,
        load: decodeExternal,
      })
      const s1 = tight.scope()
      const held = await s1.load('/tex.png')
      const blueUrl = held.url
      const blueCloseBefore = closeTotal()
      const revokeBeforeEvict = revoked.length
      s1.unload()
      const s2 = tight.scope()
      const alt = await s2.load('/alt.png')
      report.pixelAlt = sample(alt.bitmap)
      report.revokedAfterEvict = revoked.slice(revokeBeforeEvict).filter(u => u === blueUrl).length
      report.closedAfterEvict = closeTotal() - blueCloseBefore
      assertEq(held.released, true, 'evicted released')
      assertEq(alt.released, false, 'replacement live')
      s2.unload()
      tight.dispose()

      // Failed fetch / decode must not install; prior resident stays usable.
      const live = createAssetCache({
        bytes: (_k, v) => v.bytes,
        retryMs: 0,
        load: decodeExternal,
      })
      const keep = live.scope()
      const good = await keep.load('/tex.png')
      const goodPixel = sample(good.bitmap)
      const createdAtFail = created.length
      const revokedAtFail = revoked.length
      const closedAtFail = closeTotal()

      try {
        await keep.load('/missing.png')
      } catch {
        report.failedFetch = true
      }
      try {
        await keep.load('/broken.png')
      } catch {
        report.failedDecode = true
      }
      report.keptAfterFail = sample(good.bitmap)
      assertDeep(report.keptAfterFail, goodPixel, 'kept pixels')
      assertEq(good.released, false, 'good still live')
      assertEq(created.length, createdAtFail, 'no url on fail')
      assertEq(revoked.length, revokedAtFail, 'no revoke on fail')
      assertEq(closeTotal(), closedAtFail, 'no close on fail')

      // Late arrival after abandon: decode still finishes; cache disposes once.
      const lateCreatedBefore = created.length
      const lateRevokeBefore = revoked.length
      const lateCloseBefore = closeTotal()
      const lateCache = createAssetCache({
        bytes: (_k, v) => v.bytes,
        retryMs: 0,
        load: async (_key, signal) => {
          await new Promise(resolve => {
            if (signal.aborted) {
              resolve()
              return
            }
            const done = () => {
              signal.removeEventListener('abort', done)
              resolve()
            }
            signal.addEventListener('abort', done, {once: true})
            // Real timer fallback if unload is delayed.
            setTimeout(done, 150)
          })
          const res = await fetch('/tex.png', {cache: 'no-store'})
          if (!res.ok) throw new Error('fetch failed: ' + res.status)
          const blob = await res.blob()
          const bitmap = wrapBitmap(await createImageBitmap(blob))
          return createExternalResource({blob, bitmap})
        },
      })
      const lateScope = lateCache.scope()
      const pending = lateScope.load('late')
      lateScope.unload()
      let abandoned = false
      try {
        await pending
      } catch (error) {
        abandoned = error instanceof AssetAbandonedError
          || error?.name === 'AssetAbandonedError'
      }
      report.lateAbandoned = abandoned
      await new Promise(r => setTimeout(r, 50))
      const lateUrls = created.slice(lateCreatedBefore)
      report.lateRevokeCount = revoked.slice(lateRevokeBefore).filter(u => lateUrls.includes(u)).length
      report.lateCloseCount = closeTotal() - lateCloseBefore
      report.lateReleased = lateUrls.length === 1
        && report.lateRevokeCount === 1
        && report.lateCloseCount === 1
      lateCache.dispose()

      // Successful dispose: revoke + close once; second release is a no-op.
      const fin = createAssetCache({
        bytes: (_k, v) => v.bytes,
        retryMs: 0,
        load: decodeExternal,
      })
      const finScope = fin.scope()
      const last = await finScope.load('/alt.png')
      const lastUrl = last.url
      const closeBeforeDispose = closeTotal()
      const revokeBefore = revoked.length
      fin.dispose()
      report.disposeRevokeCount = revoked.slice(revokeBefore).filter(u => u === lastUrl).length
      report.disposeCloseCount = closeTotal() - closeBeforeDispose
      assertEq(last.released, true, 'disposed released')
      last.release()
      report.doubleReleaseCloseCount = closeTotal() - closeBeforeDispose

      keep.unload()
      live.dispose()
      cache.dispose()
    } catch (error) {
      report.errors.push(String(error?.stack || error))
    }

    return report
  })

  assert.deepEqual(pageErrors, [])
  assert.deepEqual(result.errors, [])
  assert.equal(result.sharedSame, true)
  assert.deepEqual(result.pixelBlue, BLUE)
  assert.deepEqual(result.pixelAlt, RED)
  assert.ok(result.createdBeforeRelease >= 1)
  assert.equal(result.revokedAfterEvict, 1)
  assert.equal(result.closedAfterEvict, 1)
  assert.equal(result.failedFetch, true)
  assert.equal(result.failedDecode, true)
  assert.deepEqual(result.keptAfterFail, BLUE)
  assert.equal(result.lateAbandoned, true)
  assert.equal(result.lateReleased, true)
  assert.equal(result.lateRevokeCount, 1)
  assert.equal(result.lateCloseCount, 1)
  assert.equal(result.disposeRevokeCount, 1)
  assert.equal(result.disposeCloseCount, 1)
  assert.equal(result.doubleReleaseCloseCount, 1)

  console.log('2d texture release: decode, acquire, replace, fail, abandon, dispose ok')
} catch (error) {
  exitCode = 1
  console.error(error)
} finally {
  await browser?.close()
  await new Promise((ok, bad) => server.close(err => (err ? bad(err) : ok())))
  process.exit(exitCode)
}
