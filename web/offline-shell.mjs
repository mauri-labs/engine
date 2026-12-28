// Reusable service-worker shell: precache listed same-origin code/CSS, then
// serve that shell offline. worker is the service worker global (self).

const CODE_CSS = /\.(?:html?|css|js|mjs|wasm)$/i

function scopeUrl(worker) {
  return new URL(worker.registration.scope)
}

function cachePrefix(scope) {
  return 'offline-shell:' + encodeURIComponent(scope) + ':'
}

function cacheName(scope, version) {
  return cachePrefix(scope) + version
}

function scopeRoot(scope) {
  return scope.pathname.endsWith('/') ? scope.pathname : scope.pathname + '/'
}

function inScope(url, scope) {
  if (url.origin !== scope.origin) return false
  const root = scopeRoot(scope)
  const bare = root.slice(0, -1) || '/'
  return url.pathname === bare || url.pathname.startsWith(root)
}

function shellName(file, scope) {
  if (typeof file !== 'string' || file.length === 0) return null
  if (/^[a-zA-Z][a-zA-Z+.-]*:/.test(file) || file.startsWith('//')) return null
  const trimmed = file.replace(/^\.\//, '')
  if (trimmed.includes('..')) return null
  let url
  try {
    url = new URL(trimmed, scope)
  } catch {
    return null
  }
  if (!inScope(url, scope)) return null
  const name = url.pathname.slice(scopeRoot(scope).length)
  if (!name || !CODE_CSS.test(name)) return null
  return name
}

function listedNames(files, scope) {
  const names = []
  const seen = new Set()
  for (const file of files || []) {
    const name = shellName(file, scope)
    if (!name || seen.has(name)) continue
    seen.add(name)
    names.push(name)
  }
  return names
}

function relativeName(requestUrl, scope) {
  let url
  try {
    url = new URL(requestUrl)
  } catch {
    return null
  }
  if (!inScope(url, scope)) return null
  const root = scopeRoot(scope)
  const bare = root.slice(0, -1) || '/'
  if (url.pathname === root || url.pathname === bare) return 'index.html'
  return url.pathname.slice(root.length)
}

function canonicalHref(name, scope) {
  return new URL(name, scopeRootUrl(scope)).href
}

function scopeRootUrl(scope) {
  const url = new URL(scope.href)
  url.pathname = scopeRoot(scope)
  url.search = ''
  url.hash = ''
  return url
}

function networkFetch(worker, request) {
  if (typeof worker.fetch === 'function') return worker.fetch(request)
  return fetch(request)
}

async function currentCache(worker, scope, version) {
  const id = cacheName(scope.href, version)
  const keys = await worker.caches.keys()
  if (!keys.includes(id)) return null
  return worker.caches.open(id)
}

async function readShell(worker, scope, version, name) {
  const cache = await currentCache(worker, scope, version)
  if (!cache) return undefined
  return cache.match(canonicalHref(name, scope), {ignoreSearch: true})
}

async function installShell(worker, scope, version, names) {
  const id = cacheName(scope.href, version)
  try {
    const cache = await worker.caches.open(id)
    for (const name of names) {
      const response = await networkFetch(
        worker,
        new Request(canonicalHref(name, scope), {cache: 'reload'}),
      )
      if (!response || !response.ok) throw new Error('offline shell install failed: ' + name)
      // Chrome limits concurrent install requests. Drain this response before
      // taking another slot and keep just one shell asset in flight.
      await cache.put(canonicalHref(name, scope), response)
    }
  } catch (error) {
    await worker.caches.delete(id)
    throw error
  }
}

async function activateShell(worker, scope, version) {
  const keep = cacheName(scope.href, version)
  const prefix = cachePrefix(scope.href)
  const keys = await worker.caches.keys()
  for (const key of keys) {
    if (key.startsWith(prefix) && key !== keep) await worker.caches.delete(key)
  }
  await worker.clients.claim()
}

async function networkOrIndex(worker, scope, version, request) {
  try {
    return await networkFetch(worker, request)
  } catch (error) {
    if (request.mode === 'navigate') {
      const fallback = await readShell(worker, scope, version, 'index.html')
      if (fallback) return fallback
    }
    throw error
  }
}

async function respondShell(worker, scope, version, listed, request) {
  const name = relativeName(request.url, scope)
  if (name && listed.has(name)) {
    const cached = await readShell(worker, scope, version, name)
    if (cached) return cached
  }
  return networkOrIndex(worker, scope, version, request)
}

export function offlineShell(worker, {version, files}) {
  const scope = scopeUrl(worker)
  const names = listedNames(files, scope)
  const listed = new Set(names)

  worker.addEventListener('install', (event) => {
    event.waitUntil(installShell(worker, scope, version, names))
  })

  worker.addEventListener('activate', (event) => {
    event.waitUntil(activateShell(worker, scope, version))
  })

  worker.addEventListener('fetch', (event) => {
    const request = event.request
    if (!request || request.method !== 'GET') return
    let url
    try {
      url = new URL(request.url)
    } catch {
      return
    }
    if (!inScope(url, scope)) return
    event.respondWith(respondShell(worker, scope, version, listed, request))
  })
}

// An active worker need not control the current document yet. Starting the
// module fetch in that interval bypasses the just-populated shell cache.
export async function controlShell(container, script, signal) {
  signal.throwIfAborted()
  const lifetime = AbortSignal.any([signal, AbortSignal.timeout(45_000)])
  return new Promise((resolve, reject) => {
    const finish = (error) => {
      lifetime.removeEventListener('abort', abort)
      container.removeEventListener('controllerchange', check)
      if (error) reject(error)
      else resolve()
    }
    const abort = () => finish(lifetime.reason)
    let registration
    const check = () => {
      if (registration?.active && container.controller === registration.active) finish()
    }
    lifetime.addEventListener('abort', abort, {once:true})
    container.addEventListener('controllerchange', check)
    Promise.resolve().then(() => {
      lifetime.throwIfAborted()
      return container.register(script, {type:'module'})
    }).then(value => {
      registration = value
      check()
    }).catch(finish)
  })
}
