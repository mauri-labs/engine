import test from 'node:test'
import assert from 'node:assert/strict'
import {gzipSync} from 'node:zlib'
import {createFrameDeadline, readAsset, readCanvasRenderCaps, run} from './app.mjs'

const flush = async (n = 8) => {
  for (let i = 0; i < n; i++) await Promise.resolve()
}

function bytesResponse(body, {status = 200, headers = {}} = {}) {
  const data = body instanceof Uint8Array ? body : Uint8Array.from(body)
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: {
      get(name) {
        const key = String(name).toLowerCase()
        for (const [header, value] of Object.entries(headers)) {
          if (header.toLowerCase() === key) return value
        }
        return null
      },
    },
    async arrayBuffer() {
      return data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength)
    },
  }
}

function installBrowser(t) {
  const raf = []
  const listeners = []
  const previous = {}
  const keys = [
    'window', 'document', 'navigator', 'location', 'localStorage',
    'matchMedia', 'requestAnimationFrame', 'cancelAnimationFrame',
    'getComputedStyle', 'ResizeObserver', 'performance', 'screen',
    'fetch',
  ]
  for (const key of keys) previous[key] = Object.getOwnPropertyDescriptor(globalThis, key)

  const canvas = {
    tabIndex: 0,
    width: 64,
    height: 64,
    style: {},
    dataset: {},
    parentElement: null,
    parentNode: null,
    getBoundingClientRect: () => ({width: 64, height: 64, left: 0, top: 0}),
    focus() {},
    addEventListener(type, handler, opts) { listeners.push(['canvas', type, handler, opts]) },
    removeEventListener() {},
    setPointerCapture() {},
    cloneNode() { return canvas },
    getAttribute(name) {
      if (name === 'data-fps') return canvas.dataset.fps ?? null
      if (name === 'data-max-dpr') return canvas.dataset.maxDpr ?? null
      return null
    },
  }
  const document = {
    visibilityState: 'visible',
    body: {
      querySelector() { return null },
      append() {},
    },
    createElement() {
      return {
        style: {},
        dataset: {},
        setAttribute() {},
        append() {},
        addEventListener() {},
        remove() {},
        focus() {},
      }
    },
    addEventListener(type, handler, opts) { listeners.push(['document', type, handler, opts]) },
    removeEventListener() {},
  }
  const window = {
    devicePixelRatio: 1,
    addEventListener(type, handler, opts) { listeners.push(['window', type, handler, opts]) },
    removeEventListener() {},
  }
  const storage = new Map()

  const mocks = {
    window,
    document,
    navigator: {hardwareConcurrency: 2, deviceMemory: 4},
    location: {search: ''},
    localStorage: {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, String(value)),
    },
    matchMedia: () => ({
      matches: false,
      addEventListener() {},
      removeEventListener() {},
    }),
    requestAnimationFrame(cb) {
      raf.push(cb)
      return raf.length
    },
    cancelAnimationFrame() { raf.length = 0 },
    getComputedStyle: () => ({getPropertyValue: () => ''}),
    ResizeObserver: class {
      observe() {}
      disconnect() {}
    },
    performance: globalThis.performance || {now: () => 0},
    screen: {},
  }
  for (const [key, value] of Object.entries(mocks)) {
    Object.defineProperty(globalThis, key, {configurable: true, writable: true, value})
  }

  t.after(() => {
    for (const key of keys) {
      if (previous[key] === undefined) delete globalThis[key]
      else Object.defineProperty(globalThis, key, previous[key])
    }
  })

  async function pumpFrames(limit = 12) {
    for (let i = 0; i < limit; i++) {
      const batch = raf.splice(0)
      for (const cb of batch) cb(i)
      await flush()
      if (!raf.length) break
    }
  }

  function fire(target, type, event) {
    for (const [kind, name, handler] of listeners) {
      if (kind === target && name === type) handler(event)
    }
  }

  return {canvas, pumpFrames, raf, fire, window}
}

function mockHost(queue = []) {
  const host = {
    queue: [...queue],
    delivered: [],
    freed: false,
    hardware() {},
    set_touch() {},
    set_query() {},
    open_saves() {},
    max_texture_size() { return 4096 },
    safe_area() {},
    resizes: [],
    resize(width, height, dpr) { host.resizes.push([width, height, dpr]) },
    frames: [],
    pointers: [],
    focus() {},
    blur() {},
    mute() {},
    set_paused() {},
    set_modifiers() {},
    key() {},
    pointer_button(x, y, button, pressed) { host.pointers.push({x, y, button, pressed}) },
    pointer_moved() {},
    pointer_gone() {},
    scroll() {},
    touch() {},
    clear_gravity() {},
    deny_motion() {},
    set_gravity() {},
    audio_active() { return false },
    render_audio() {},
    frame(now) { host.frames.push(now); return false },
    take_checkpoint() { return null },
    take_events() { return '[]' },
    displayLimits: null,
    take_display_limits() {
      const next = host.displayLimits
      host.displayLimits = null
      return next
    },
    take_error() { return null },
    take_requests() {
      const out = host.queue
      host.queue = []
      return out
    },
    deliver(path, data, error) {
      host.delivered.push({path, data, error})
    },
    root_raw_size() { return 0 },
    deliver_root(path, data) {
      host.delivered.push({path, data, root: true})
    },
    free() { host.freed = true },
  }
  return host
}

async function startRun(t, {host, load, fetchImpl} = {}) {
  const env = installBrowser(t)
  if (fetchImpl) globalThis.fetch = fetchImpl
  const session = await run(async () => host, env.canvas, load ? {load} : {})
  await env.pumpFrames()
  return {session, env, host}
}

test('readAsset loads a whole file and a validated byte range', async () => {
  const file = Uint8Array.from([10, 11, 12, 13, 14, 15])
  const whole = await readAsset('pack.bin', async (path, init) => {
    assert.equal(path, 'pack.bin')
    assert.equal(init.headers, undefined)
    return bytesResponse(file)
  })
  assert.deepEqual(whole, file)

  const slice = await readAsset('pack.bin#2:3', async (path, init) => {
    assert.equal(path, 'pack.bin')
    assert.equal(init.headers.Range, 'bytes=2-4')
    return bytesResponse(file.subarray(2, 5), {
      status: 206,
      headers: {'Content-Range': 'bytes 2-4/6'},
    })
  })
  assert.deepEqual(slice, Uint8Array.from([12, 13, 14]))
})

test('readAsset rejects malformed ranges before I/O', async () => {
  const bad = [
    '',
    'pack.bin#',
    'pack.bin#2',
    'pack.bin#2:',
    'pack.bin#:3',
    'pack.bin#2:3:4',
    'pack.bin#-1:3',
    'pack.bin#1.5:3',
    'pack.bin#1e1:3',
    'pack.bin#2:0',
    'pack.bin#9007199254740991:2',
    'pack.bin#0:134217729',
    '#0:1',
    'pack.bin#0:1\n',
  ]
  for (const key of bad) {
    let called = 0
    await assert.rejects(
      () => readAsset(key, async () => {
        called++
        return bytesResponse([1])
      }),
      /./,
    )
    assert.equal(called, 0, key)
  }
})

test('readAsset requires an exact Content-Range and supports full-body fallback', async () => {
  const file = Uint8Array.from([1, 2, 3, 4, 5, 6])
  await assert.rejects(
    () => readAsset('pack.bin#2:3', async () => bytesResponse(file.subarray(2, 5), {
      status: 206,
      headers: {'Content-Range': 'bytes 2-4/6 extra'},
    })),
    /range/i,
  )
  await assert.rejects(
    () => readAsset('pack.bin#2:3', async () => bytesResponse(file.subarray(2, 5), {
      status: 206,
      headers: {'Content-Range': 'bytes 2-5/6'},
    })),
    /range/i,
  )
  await assert.rejects(
    () => readAsset('pack.bin#2:3', async () => bytesResponse(file.subarray(2, 5), {
      status: 206,
      headers: {'Content-Range': 'bytes 2-4/4'},
    })),
    /range/i,
  )
  await assert.rejects(
    () => readAsset('pack.bin#2:3', async () => bytesResponse(Uint8Array.from([3, 4]), {
      status: 206,
      headers: {'Content-Range': 'bytes 2-4/6'},
    })),
    /range/i,
  )

  const fallback = await readAsset('pack.bin#2:3', async () => bytesResponse(file, {status: 200}))
  assert.deepEqual(fallback, Uint8Array.from([3, 4, 5]))

  await assert.rejects(
    () => readAsset('pack.bin#4:3', async () => bytesResponse(file, {status: 200})),
    /range/i,
  )
})

test('run passes a session AbortSignal into load and bounds concurrent work', async (t) => {
  const host = mockHost(Array.from({length: 12}, (_, i) => 'asset-' + i))
  const started = []
  let live = 0
  let peak = 0
  const {session, env} = await startRun(t, {
    host,
    load: (path, signal) => {
      assert.equal(typeof signal?.aborted, 'boolean')
      started.push({path, signal})
      live++
      peak = Math.max(peak, live)
      return new Promise((resolve) => {
        started[started.length - 1].resolve = (value) => {
          live--
          resolve(value)
        }
      })
    },
  })

  assert.equal(started.length, 4)
  assert.equal(peak, 4)
  const shared = started[0].signal
  for (const item of started) assert.equal(item.signal, shared)

  while (host.delivered.length < 12) {
    const next = started.find(item => item.resolve && !item.done)
    assert.ok(next, 'queued paths must start after a slot frees')
    next.done = true
    next.resolve(Uint8Array.of(1))
    await flush()
    await env.pumpFrames()
  }

  assert.equal(host.delivered.length, 12)
  assert.deepEqual(host.delivered.map(item => item.path).sort(), host.delivered.map((_, i) => 'asset-' + i).sort())
  session.dispose()
})

test('dispose aborts outstanding loads, ignores late bytes, and starts no fetch after exit', async (t) => {
  const host = mockHost(['slow.bin', 'later.bin', 'queued-a.bin', 'queued-b.bin', 'queued-c.bin', 'queued-d.bin'])
  const calls = []
  const pending = []
  const fetchImpl = (path, init) => {
    calls.push({path, signal: init?.signal})
    return new Promise((resolve, reject) => {
      pending.push({resolve, reject, signal: init?.signal})
      init?.signal?.addEventListener('abort', () => {
        reject(Object.assign(new Error('aborted'), {name: 'AbortError'}))
      })
    })
  }
  const {session, env} = await startRun(t, {host, fetchImpl})
  assert.ok(calls.length >= 1)
  const signal = calls[0].signal
  assert.equal(signal.aborted, false)

  session.dispose()
  assert.equal(signal.aborted, true)
  assert.equal(host.freed, true)
  const afterDispose = calls.length
  pending[0]?.resolve(bytesResponse([9, 9, 9]))
  await flush()
  await env.pumpFrames()
  host.queue.push('after-exit.bin')
  await env.pumpFrames()
  assert.equal(calls.length, afterDispose)
  assert.equal(host.delivered.length, 0)
})

test('a stalled custom resource is aborted on dispose and late delivery is ignored', async (t) => {
  const host = mockHost(['stall.bin'])
  let seen
  let finish
  const {session} = await startRun(t, {
    host,
    load: (path, signal) => {
      seen = {path, signal}
      return new Promise((resolve) => { finish = resolve })
    },
  })
  assert.equal(seen.path, 'stall.bin')
  assert.equal(seen.signal.aborted, false)
  session.dispose()
  assert.equal(seen.signal.aborted, true)
  finish(Uint8Array.of(7, 7, 7))
  await flush()
  assert.equal(host.delivered.length, 0)
})

test('range failures are delivered to the host instead of dropped', async (t) => {
  const host = mockHost(['pack.bin#1:2'])
  const fetchImpl = async () => bytesResponse(Uint8Array.from([1, 2]), {
    status: 206,
    headers: {'Content-Range': 'bytes 0-1/4'},
  })
  const {session} = await startRun(t, {host, fetchImpl})
  await flush()
  assert.equal(host.delivered.length, 1)
  assert.equal(host.delivered[0].path, 'pack.bin#1:2')
  assert.equal(host.delivered[0].data, undefined)
  assert.match(String(host.delivered[0].error), /range/i)
  session.dispose()
})

test('shared session disposal aborts every in-flight callback once', async (t) => {
  const host = mockHost(['a.bin', 'b.bin'])
  const signals = []
  const {session} = await startRun(t, {
    host,
    load: (path, signal) => {
      signals.push(signal)
      return new Promise(() => {})
    },
  })
  assert.equal(signals.length, 2)
  assert.equal(signals[0], signals[1])
  session.dispose()
  session.dispose()
  assert.equal(signals[0].aborted, true)
  assert.equal(host.delivered.length, 0)
})

test('invalid host keys are delivered as errors and never reach load', async (t) => {
  const host = mockHost(['pack.bin#1:2\n', 'pack.bin#-1:2', 'ok.bin'])
  const loaded = []
  const {session} = await startRun(t, {
    host,
    load: (path) => {
      loaded.push(path)
      return Uint8Array.of(1)
    },
  })
  await flush()
  assert.deepEqual(loaded, ['ok.bin'])
  const failed = host.delivered.filter(item => item.path !== 'ok.bin')
  assert.equal(failed.length, 2)
  for (const item of failed) {
    assert.equal(item.data, undefined)
    assert.match(String(item.error), /invalid/i)
  }
  assert.equal(host.delivered.find(item => item.path === 'ok.bin')?.data?.[0], 1)
  session.dispose()
})

test('pending overflow is delivered and a thrown load result is not dropped', async (t) => {
  const host = mockHost(Array.from({length: 70}, (_, i) => 'pending-' + i))
  const started = []
  const {session, env} = await startRun(t, {
    host,
    load: (path, signal) => {
      started.push(path)
      assert.equal(signal.aborted, false)
      return new Promise(() => {})
    },
  })
  await flush()
  assert.equal(started.length, 4)
  const overflow = host.delivered.filter(item => /pending/i.test(String(item.error)))
  assert.equal(overflow.length, 6)
  session.dispose()

  const broken = mockHost(['broken.bin'])
  const again = await startRun(t, {
    host: broken,
    load: () => ({not: 'bytes'}),
  })
  await flush()
  await again.env.pumpFrames()
  assert.equal(broken.delivered.length, 1)
  assert.equal(broken.delivered[0].path, 'broken.bin')
  assert.equal(broken.delivered[0].data, undefined)
  assert.ok(broken.delivered[0].error)
  again.session.dispose()
})

test('readAsset rejects oversized declared bodies before reading', async () => {
  let read = 0
  await assert.rejects(
    () => readAsset('pack.bin', async () => ({
      ok: true,
      status: 200,
      headers: {
        get(name) {
          return String(name).toLowerCase() === 'content-length' ? String(128 * 1024 * 1024 + 1) : null
        },
      },
      async arrayBuffer() {
        read++
        return new ArrayBuffer(1)
      },
    })),
    /./,
  )
  assert.equal(read, 0)
})

test('canvas render caps read data-fps 30 or 60 and optional max dpr', () => {
  assert.deepEqual(readCanvasRenderCaps({dataset: {}}), {fps: 0, maxDpr: Infinity})
  assert.deepEqual(readCanvasRenderCaps({dataset: {fps: '30', maxDpr: '1.25'}}), {fps: 30, maxDpr: 1.25})
  assert.deepEqual(readCanvasRenderCaps({dataset: {fps: '60'}}), {fps: 60, maxDpr: Infinity})
  assert.deepEqual(readCanvasRenderCaps({getAttribute: name => name === 'data-fps' ? '30' : name === 'data-max-dpr' ? '1.25' : null}), {fps: 30, maxDpr: 1.25})
  assert.equal(readCanvasRenderCaps({dataset: {fps: '20'}}).fps, 0)
  assert.equal(readCanvasRenderCaps({dataset: {maxDpr: '0'}}).maxDpr, Infinity)
})

test('frame deadline keeps 30 and 60 without 60 to 30 or 30 to 20 jitter', () => {
  for (const hz of [60, 90, 120, 144]) {
    for (const fps of [30, 60]) {
      const gate = createFrameDeadline(fps)
      let count = 0
      for (let i = 0; i < hz * 10; i++) {
        if (gate.due(Math.round(i * 1000 / hz))) count++
      }
      assert.equal(count, fps * 10, JSON.stringify({hz, fps, count}))
    }
  }
  const uncapped = createFrameDeadline(0)
  assert.equal(uncapped.due(0), true)
  assert.equal(uncapped.due(1), true)
  const live = createFrameDeadline(0)
  live.setFps(30)
  assert.equal(live.fps, 30)
  let count = 0
  for (let i = 0; i < 60; i++) if (live.due(Math.round(i * 1000 / 60))) count++
  assert.equal(count, 30)
  live.setFps(0)
  assert.equal(live.fps, 0)
  assert.equal(live.due(0), true)
})

async function assertFpsCap(t, fps) {
  const host = mockHost()
  let drawing = true
  host.frame = (now) => {
    host.frames.push(now)
    return drawing
  }
  const env = installBrowser(t)
  env.canvas.dataset.fps = String(fps)
  const session = await run(async () => host, env.canvas)
  const wallBefore = performance.now() / 1000
  for (let i = 0; i < 60; i++) {
    const stamp = Math.round(i * 1000 / 60)
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(stamp)
    await flush()
  }
  const wallAfter = performance.now() / 1000
  assert.equal(host.frames.length, fps, 'fps ' + fps + ' draws per second on 60 Hz')
  for (let i = 0; i < host.frames.length; i++) {
    if (i) assert.ok(host.frames[i] >= host.frames[i - 1], 'simulation time must not go backwards')
    assert.ok(host.frames[i] >= wallBefore - 0.05 && host.frames[i] <= wallAfter + 0.05, 'simulation uses wall time')
  }
  drawing = false
  for (let i = 60; i < 70; i++) {
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(Math.round(i * 1000 / 60))
    await flush()
  }
  assert.equal(env.raf.length, 0, 'idle must not keep requesting frames')
  const idle = host.frames.length
  env.fire('canvas', 'pointerdown', {
    pointerType: 'mouse', pointerId: 1, button: 0, clientX: 10, clientY: 12,
    altKey: false, ctrlKey: false, shiftKey: false, metaKey: false,
  })
  assert.equal(host.pointers.at(-1)?.x, 10)
  assert.equal(host.pointers.at(-1)?.y, 12)
  assert.ok(env.raf.length > 0, 'input still wakes a frame')
  for (let i = 70; i < 80; i++) {
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(Math.round(i * 1000 / 60))
    await flush()
    if (!env.raf.length) break
  }
  assert.ok(host.frames.length > idle)
  session.dispose()
  assert.equal(env.raf.length, 0)
}

test('data-fps 30 paces drawing on rAF, keeps wall time, and stays idle without polling', async (t) => {
  await assertFpsCap(t, 30)
})

test('data-fps 60 paces drawing on rAF, keeps wall time, and stays idle without polling', async (t) => {
  await assertFpsCap(t, 60)
})

test('data-max-dpr=1.25 limits canvas ratio and keeps CSS input coords', async (t) => {
  const host = mockHost()
  const env = installBrowser(t)
  env.window.devicePixelRatio = 2
  env.canvas.dataset.maxDpr = '1.25'
  const session = await run(async () => host, env.canvas)
  await env.pumpFrames()
  assert.deepEqual(host.resizes.at(-1), [80, 80, 1.25])
  env.fire('canvas', 'pointerdown', {
    pointerType: 'mouse', pointerId: 1, button: 0, clientX: 16, clientY: 20,
    altKey: false, ctrlKey: false, shiftKey: false, metaKey: false,
  })
  assert.deepEqual(host.pointers.at(-1), {x: 16, y: 20, button: 0, pressed: true})
  session.dispose()
})

test('absent canvas caps keep native devicePixelRatio', async (t) => {
  const host = mockHost()
  const env = installBrowser(t)
  env.window.devicePixelRatio = 2
  const session = await run(async () => host, env.canvas)
  await env.pumpFrames()
  assert.deepEqual(host.resizes.at(-1), [128, 128, 2])
  session.dispose()
})

test('live display limits apply fps and dpr after a frame without polling', async (t) => {
  const host = mockHost()
  let drawing = true
  let takes = 0
  host.frame = (now) => {
    host.frames.push(now)
    return drawing
  }
  const originalTake = host.take_display_limits
  host.take_display_limits = () => {
    takes++
    return originalTake()
  }
  const env = installBrowser(t)
  env.window.devicePixelRatio = 2
  const session = await run(async () => host, env.canvas)
  await env.pumpFrames()
  assert.deepEqual(host.resizes.at(-1), [128, 128, 2])
  const takesAfterStart = takes
  host.displayLimits = JSON.stringify({fps: 30, max_dpr: 1.25})
  for (let i = 0; i < 8; i++) {
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(Math.round(i * 1000 / 60))
    await flush()
  }
  assert.ok(takes > takesAfterStart)
  assert.equal(host.displayLimits, null)
  assert.deepEqual(host.resizes.at(-1), [80, 80, 1.25])
  env.fire('canvas', 'pointerdown', {
    pointerType: 'mouse', pointerId: 1, button: 0, clientX: 16, clientY: 20,
    altKey: false, ctrlKey: false, shiftKey: false, metaKey: false,
  })
  assert.deepEqual(host.pointers.at(-1), {x: 16, y: 20, button: 0, pressed: true})
  host.frames.length = 0
  for (let i = 0; i < 60; i++) {
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(Math.round((i + 8) * 1000 / 60))
    await flush()
  }
  assert.equal(host.frames.length, 30)
  drawing = false
  for (let i = 68; i < 80; i++) {
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(Math.round(i * 1000 / 60))
    await flush()
  }
  assert.equal(env.raf.length, 0, 'idle must not keep requesting frames')
  const idleTakes = takes
  await flush()
  assert.equal(takes, idleTakes, 'idle must not poll display limits')
  host.displayLimits = JSON.stringify({fps: 0, max_dpr: null})
  env.fire('canvas', 'pointerdown', {
    pointerType: 'mouse', pointerId: 1, button: 0, clientX: 10, clientY: 12,
    altKey: false, ctrlKey: false, shiftKey: false, metaKey: false,
  })
  for (let i = 80; i < 90; i++) {
    const batch = env.raf.splice(0)
    for (const cb of batch) cb(Math.round(i * 1000 / 60))
    await flush()
    if (!env.raf.length) break
  }
  assert.deepEqual(host.resizes.at(-1), [128, 128, 2])
  session.dispose()
})

test('untouched games keep canvas caps when take_display_limits stays empty', async (t) => {
  const host = mockHost()
  const env = installBrowser(t)
  env.window.devicePixelRatio = 2
  env.canvas.dataset.maxDpr = '1.25'
  env.canvas.dataset.fps = '60'
  const session = await run(async () => host, env.canvas)
  await env.pumpFrames()
  assert.deepEqual(host.resizes.at(-1), [80, 80, 1.25])
  session.dispose()
  assert.equal(env.raf.length, 0)
})

test('root inflate stays inside the same lifetime and late roots are ignored', async (t) => {
  const packed = gzipSync(Uint8Array.from([1, 2, 3, 4]))
  const host = mockHost(['scene.bin#0:' + packed.length])
  host.root_raw_size = () => 4
  let finish
  const {session} = await startRun(t, {
    host,
    load: () => new Promise((resolve) => { finish = () => resolve(packed) }),
  })
  session.dispose()
  finish()
  await flush()
  assert.equal(host.delivered.length, 0)
})
