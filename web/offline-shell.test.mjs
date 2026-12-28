import test from 'node:test'
import assert from 'node:assert/strict'
import {offlineShell, controlShell} from './offline-shell.mjs'

const SCOPE = 'https://play.test/app/'
const OTHER_SCOPE = 'https://play.test/other/'
const FILES = ['index.html', 'app.css', 'engine/game.js']

function href(name, scope = SCOPE) {
  return new URL(name, scope).href
}

function createCaches() {
  const stores = new Map()

  function requestKey(request, ignoreSearch) {
    const url = new URL(typeof request === 'string' ? request : request.url, SCOPE)
    if (ignoreSearch) url.search = ''
    return url.href
  }

  function openStore(name) {
    if (!stores.has(name)) stores.set(name, new Map())
    const entries = stores.get(name)
    return {
      async put(request, response) {
        entries.set(requestKey(request, true), response.clone())
      },
      async match(request, options = {}) {
        const stripped = entries.get(requestKey(request, true))
        if (options.ignoreSearch) return stripped ? stripped.clone() : undefined
        const exact = entries.get(requestKey(request, false))
        if (exact) return exact.clone()
        return stripped ? stripped.clone() : undefined
      },
      async keys() {
        return [...entries.keys()].map((url) => new Request(url))
      },
    }
  }

  return {
    async open(name) {
      return openStore(name)
    },
    async keys() {
      return [...stores.keys()]
    },
    async delete(name) {
      return stores.delete(name)
    },
    async match(request, options) {
      for (const name of stores.keys()) {
        const hit = await openStore(name).match(request, options)
        if (hit) return hit
      }
      return undefined
    },
  }
}

function createWorker({scope = SCOPE, origin = 'https://play.test', network} = {}) {
  const listeners = {install: [], activate: [], fetch: []}
  const caches = createCaches()
  const claimed = {count: 0}
  const fetches = []
  const worker = {
    registration: {scope},
    location: {origin, href: scope},
    caches,
    clients: {
      async claim() {
        claimed.count++
      },
    },
    fetches,
    claimed,
    listeners,
    addEventListener(type, handler) {
      listeners[type].push(handler)
    },
    async fetch(input, init) {
      const request = input instanceof Request
        ? input
        : {url: typeof input === 'string' ? input : input.url, method: input.method || init?.method || 'GET'}
      fetches.push(request)
      if (network) return network(request)
      return new Response('net:' + new URL(request.url).pathname, {status: 200})
    },
  }
  return worker
}

async function dispatch(worker, type, event) {
  for (const handler of worker.listeners[type]) handler(event)
  if (event.pending) return event.pending
}

function lifetime() {
  return {
    pending: null,
    waitUntil(promise) {
      this.pending = Promise.resolve(promise)
    },
  }
}

function fetchEvent(request) {
  return {
    request,
    pending: null,
    respondWith(promise) {
      this.pending = Promise.resolve(promise)
    },
  }
}

function navigate(url) {
  return {url, method: 'GET', mode: 'navigate', headers: new Headers({accept: 'text/html'})}
}

async function boot(worker, options) {
  offlineShell(worker, options)
  await dispatch(worker, 'install', lifetime())
}

async function activate(worker) {
  await dispatch(worker, 'activate', lifetime())
}

async function handle(worker, request) {
  const event = fetchEvent(request)
  await dispatch(worker, 'fetch', event)
  return event.pending
}

test('install caches listed same-origin GET code and CSS under a versioned cache', async () => {
  const worker = createWorker()
  await boot(worker, {version: 'v1', files: FILES})
  const names = await worker.caches.keys()
  assert.equal(names.length, 1)
  assert.match(names[0], /v1/)
  const cache = await worker.caches.open(names[0])
  assert.equal(await (await cache.match(href('index.html'))).text(), 'net:/app/index.html')
  assert.equal(await (await cache.match(href('app.css'))).text(), 'net:/app/app.css')
  assert.equal(await (await cache.match(href('engine/game.js'))).text(), 'net:/app/engine/game.js')
  assert.equal(worker.fetches.every((request) => request.method === 'GET'), true)
  assert.equal(worker.fetches.every((request) => new URL(request.url).origin === 'https://play.test'), true)
})

test('install is atomic: a failed listed asset leaves no new version cache', async () => {
  const worker = createWorker({
    network: async (request) => {
      if (request.url.endsWith('/engine/game.js')) return new Response('missing', {status: 404})
      return new Response('ok:' + new URL(request.url).pathname)
    },
  })
  await worker.caches.open('seed-v0')
  offlineShell(worker, {version: 'v1', files: FILES})
  await assert.rejects(dispatch(worker, 'install', lifetime()))
  const names = await worker.caches.keys()
  assert.equal(names.some((name) => name.includes('v1')), false)
  assert.equal(names.includes('seed-v0'), true)
})

test('install never caches data files or third-party URLs even if listed', async () => {
  const worker = createWorker()
  await boot(worker, {
    version: 'v1',
    files: [...FILES, 'state.json', 'save.bin', 'https://cdn.other/lib.js', '//cdn.other/x.css'],
  })
  const cache = await worker.caches.open((await worker.caches.keys())[0])
  assert.equal(await cache.match(href('state.json')), undefined)
  assert.equal(await cache.match(href('save.bin')), undefined)
  assert.equal(await cache.match('https://cdn.other/lib.js'), undefined)
  assert.equal(worker.fetches.some((request) => request.url.includes('cdn.other')), false)
  assert.equal(worker.fetches.some((request) => request.url.endsWith('state.json')), false)
})

test('activate drops only older caches for this scope and claims clients', async () => {
  const worker = createWorker()
  await boot(worker, {version: 'v1', files: FILES})
  const current = (await worker.caches.keys()).find((name) => name.includes('v1'))
  const older = current.replaceAll('v1', 'v0')
  const other = current.includes(encodeURIComponent(SCOPE))
    ? current.replaceAll(encodeURIComponent(SCOPE), encodeURIComponent(OTHER_SCOPE)).replaceAll('v1', 'v0')
    : current.replaceAll(SCOPE, OTHER_SCOPE).replaceAll('v1', 'v0')
  await worker.caches.open(older)
  await worker.caches.open(other === current ? 'other-scope-cache' : other)
  await worker.caches.open('unrelated-cache')
  await activate(worker)
  const names = await worker.caches.keys()
  assert.equal(names.includes(older), false)
  assert.equal(names.includes(other === current ? 'other-scope-cache' : other), true)
  assert.equal(names.includes('unrelated-cache'), true)
  assert.equal(names.includes(current), true)
  assert.equal(worker.claimed.count, 1)
})

test('listed assets and scope root are served from cache ignoring query', async () => {
  const worker = createWorker()
  await boot(worker, {version: 'v1', files: FILES})
  worker.fetch = async (input) => {
    worker.fetches.push(input instanceof Request ? input : {url: String(input), method: 'GET'})
    throw new Error('offline')
  }
  worker.fetches.length = 0
  const root = await handle(worker, new Request(SCOPE + '?utm=1'))
  const page = await handle(worker, new Request(href('index.html') + '?v=9'))
  const css = await handle(worker, new Request(href('app.css') + '?x=2'))
  const js = await handle(worker, new Request(href('engine/game.js') + '?x=3'))
  assert.equal(await root.text(), 'net:/app/index.html')
  assert.equal(await page.text(), 'net:/app/index.html')
  assert.equal(await css.text(), 'net:/app/app.css')
  assert.equal(await js.text(), 'net:/app/engine/game.js')
  assert.equal(worker.fetches.length, 0)
})

test('unlisted, data, third-party and non-GET requests use the network and are not cached', async () => {
  const worker = createWorker()
  await boot(worker, {version: 'v1', files: FILES})
  const cached = await worker.caches.keys()
  worker.fetches.length = 0

  const data = await handle(worker, new Request(href('state.json')))
  const image = await handle(worker, new Request(href('hero.png')))
  const third = await handle(worker, new Request('https://cdn.other/lib.js'))
  const post = await handle(worker, new Request(href('engine/game.js'), {method: 'POST', body: 'x'}))

  assert.equal(await data.text(), 'net:/app/state.json')
  assert.equal(await image.text(), 'net:/app/hero.png')
  assert.equal(third, null)
  assert.equal(post, null)
  assert.equal(worker.fetches.some((request) => request.url.endsWith('/state.json')), true)
  assert.equal(worker.fetches.some((request) => request.url.endsWith('/hero.png')), true)
  assert.equal(worker.fetches.some((request) => request.url.includes('cdn.other')), false)

  assert.deepEqual(await worker.caches.keys(), cached)
  const cache = await worker.caches.open(cached[0])
  assert.equal(await cache.match(href('state.json')), undefined)
  assert.equal(await cache.match(href('hero.png')), undefined)
  assert.equal(await cache.match('https://cdn.other/lib.js'), undefined)
})

test('offline navigation falls back to cached index.html', async () => {
  const worker = createWorker()
  await boot(worker, {version: 'v1', files: FILES})
  worker.fetch = async () => {
    throw new TypeError('Failed to fetch')
  }
  const response = await handle(worker, navigate(SCOPE + 'rooms/1'))
  assert.equal(await response.text(), 'net:/app/index.html')
})

test('a new install keeps the previous version cache until activate', async () => {
  const worker = createWorker()
  await boot(worker, {version: 'v1', files: FILES})
  const previous = (await worker.caches.keys()).find((name) => name.includes('v1'))

  offlineShell(worker, {version: 'v2', files: FILES})
  const installEvent = lifetime()
  worker.listeners.install.at(-1)(installEvent)
  await installEvent.pending
  let names = await worker.caches.keys()
  assert.equal(names.includes(previous), true)
  assert.equal(names.some((name) => name.includes('v2')), true)

  const activateEvent = lifetime()
  worker.listeners.activate.at(-1)(activateEvent)
  await activateEvent.pending
  names = await worker.caches.keys()
  assert.equal(names.includes(previous), false)
  assert.equal(names.some((name) => name.includes('v2')), true)
})

test('listed cache miss falls back to the network without writing extra entries', async () => {
  const worker = createWorker()
  offlineShell(worker, {version: 'v1', files: FILES})
  const response = await handle(worker, new Request(href('app.css')))
  assert.equal(await response.text(), 'net:/app/app.css')
  const names = await worker.caches.keys()
  if (names.length) {
    const cache = await worker.caches.open(names[0])
    assert.equal(await cache.match(href('state.json')), undefined)
    assert.equal((await cache.keys()).some((request) => request.url.includes('app.css')), false)
  }
})

test('shell waits for its own controller, even if another active worker is ready', async () => {
  const client = new EventTarget()
  const active = {}
  const registered = Promise.withResolvers()
  const abort = new AbortController()
  client.register = () => { registered.resolve(); return {active} }
  let done = false
  const launch = controlShell(client, 'shell.js', abort.signal).then(() => { done = true })
  await registered.promise
  client.controller = {}
  client.dispatchEvent(new Event('controllerchange'))
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(done, false)
  client.controller = active
  client.dispatchEvent(new Event('controllerchange'))
  await launch
  await controlShell(client, 'shell.js', abort.signal)
})

test('cancelling during first installation cannot start a module fetch', async () => {
  const client = new EventTarget()
  const abort = new AbortController()
  client.register = () => new Promise(() => {})
  const pending = controlShell(client, 'shell.js', abort.signal)
  await Promise.resolve()
  abort.abort()
  await assert.rejects(pending, {name:'AbortError'})
})

test('install consumes each body before asking a constrained worker for another connection', async () => {
  let inFlight = false
  const worker = createWorker({
    network() {
      assert.equal(inFlight, false, 'previous response still occupies the connection')
      inFlight = true
      return new Response(new ReadableStream({
        pull(controller) {
          inFlight = false
          controller.enqueue(new Uint8Array([1]))
          controller.close()
        },
      }, {highWaterMark: 0}))
    },
  })
  const open = worker.caches.open
  worker.caches.open = async name => {
    const cache = await open(name)
    const put = cache.put
    cache.put = async (url, response) => put(url, new Response(await response.arrayBuffer()))
    return cache
  }
  await boot(worker, {version:'v1', files:FILES})
  assert.equal(inFlight, false)
})
