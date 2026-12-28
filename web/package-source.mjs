// HTTP package source: signed catalog and content-addressed blocks.
// No imports. Callers verify hashes and signatures.

const HASH = /^[0-9a-f]{64}$/i
const MAX_CATALOG = 4 * 1024 * 1024
const SIGNATURE_BYTES = 64
const MAX_BLOCK = 1024 * 1024
const CONCURRENCY = 4
const QUEUE_LIMIT = 256

function fail(kind, message) {
  throw new kind(message)
}

function abortError() {
  const error = new Error('Aborted')
  error.name = 'AbortError'
  return error
}

function throwIfAborted(signal) {
  if (signal?.aborted) throw abortError()
}

function isLoopback(hostname) {
  const host = hostname.toLowerCase()
  if (host === 'localhost' || host === '[::1]') return true
  const parts = host.split('.')
  if (parts.length !== 4 || parts[0] !== '127') return false
  return parts.every((part) => /^\d{1,3}$/.test(part) && Number(part) <= 255)
}

function normalizeBase(base) {
  if (typeof base !== 'string' || base.length === 0) fail(TypeError, 'Invalid base')
  if (base.includes('%') || base.includes('\\')) fail(TypeError, 'Invalid base')
  let url
  try {
    url = new URL(base)
  } catch {
    fail(TypeError, 'Invalid base')
  }
  if (url.username || url.password) fail(TypeError, 'Invalid base')
  if (url.search || url.hash) fail(TypeError, 'Invalid base')
  if (url.href.includes('%')) fail(TypeError, 'Invalid base')
  if (url.protocol === 'https:') {
    // HTTPS is allowed for any host.
  } else if (url.protocol === 'http:' && isLoopback(url.hostname)) {
    // Plain HTTP is allowed only on loopback.
  } else {
    fail(TypeError, 'HTTPS or loopback required')
  }
  if (!url.pathname.endsWith('/')) url.pathname += '/'
  if (url.href.includes('%')) fail(TypeError, 'Invalid base')
  return url.href
}

function normalizeHash(hash) {
  if (typeof hash !== 'string' || !HASH.test(hash)) fail(TypeError, 'Invalid hash')
  return hash.toLowerCase()
}

function normalizeBytes(bytes) {
  if (!Number.isSafeInteger(bytes) || bytes < 0 || bytes > MAX_BLOCK) {
    fail(RangeError, 'Invalid block size')
  }
  return bytes
}

function headerLength(response) {
  const raw = response.headers?.get?.('content-length')
  if (raw == null || raw === '') return null
  if (!/^(0|[1-9][0-9]*)$/.test(raw)) fail(Error, 'Invalid content length')
  const value = Number(raw)
  if (!Number.isSafeInteger(value)) fail(Error, 'Invalid content length')
  return value
}

function concatChunks(chunks, total) {
  const out = new Uint8Array(total)
  let offset = 0
  for (const chunk of chunks) {
    out.set(chunk, offset)
    offset += chunk.byteLength
  }
  return out
}

function asChunk(value) {
  if (value instanceof Uint8Array) return value
  if (value instanceof ArrayBuffer) return new Uint8Array(value)
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
  }
  fail(TypeError, 'Expected bytes')
}

async function readBody(response, maxBytes, exactBytes, signal) {
  const declared = headerLength(response)
  // Fetch exposes decoded bytes. The wire length may be either smaller
  // or larger. CORS can hide Content-Encoding even for encoded bodies.
  const encoding = response.headers?.get?.('content-encoding')
  if (declared != null && response.type !== 'cors' && (!encoding || encoding === 'identity')) {
    if (declared > maxBytes) fail(RangeError, 'Response exceeds size limit')
    if (exactBytes != null && declared !== exactBytes) fail(Error, 'Unexpected body length')
  }
  const chunks = []
  let total = 0
  const push = (value) => {
    const chunk = asChunk(value)
    total += chunk.byteLength
    if (total > maxBytes) fail(RangeError, 'Response exceeds size limit')
    if (exactBytes != null && total > exactBytes) fail(Error, 'Unexpected body length')
    chunks.push(chunk)
  }
  if (response.body?.getReader) {
    const reader = response.body.getReader()
    try {
      while (true) {
        throwIfAborted(signal)
        const {done, value} = await reader.read()
        if (done) break
        if (value) push(value)
      }
    } catch (error) {
      try {
        await reader.cancel()
      } catch {
        // Ignore cancel failures after a size or abort error.
      }
      throw error
    }
  } else {
    const buffer = await response.arrayBuffer()
    throwIfAborted(signal)
    if (buffer.byteLength) push(new Uint8Array(buffer))
  }
  if (exactBytes != null && total !== exactBytes) fail(Error, 'Unexpected body length')
  return concatChunks(chunks, total)
}

function assertResponse(response, url) {
  if (!response || typeof response !== 'object') fail(Error, 'Invalid response')
  if (response.redirected) fail(Error, 'Redirect rejected')
  if (response.type === 'opaqueredirect') fail(Error, 'Redirect rejected')
  if (response.url && response.url !== url) fail(Error, 'Redirect rejected')
  if (!response.ok) fail(Error, 'HTTP ' + response.status)
}

async function fetchBytes(url, maxBytes, exactBytes, signal) {
  throwIfAborted(signal)
  const response = await fetch(url, {
    method: 'GET',
    redirect: 'error',
    credentials: 'omit',
    signal,
  })
  throwIfAborted(signal)
  assertResponse(response, url)
  return readBody(response, maxBytes, exactBytes, signal)
}

export function packageSource(base) {
  const root = normalizeBase(base)
  const pending = new Map()
  const queue = []
  let active = 0

  function pump() {
    while (active < CONCURRENCY && queue.length) {
      const job = queue.shift()
      if (job.cancelled) continue
      start(job)
    }
  }

  function start(job) {
    job.started = true
    active++
    job.run().then(
      (bytes) => job.finish(null, bytes),
      (error) => job.finish(error),
    ).finally(() => {
      active--
      pump()
    })
  }

  function enqueue(job) {
    if (active < CONCURRENCY) {
      start(job)
      return
    }
    if (queue.length >= QUEUE_LIMIT) fail(RangeError, 'Read queue full')
    queue.push(job)
  }

  function subscribe(job, signal) {
    job.subs++
    return new Promise((resolve, reject) => {
      let settled = false
      const finish = (fn, value) => {
        if (settled) return
        settled = true
        signal?.removeEventListener('abort', onAbort)
        fn(value)
      }
      const onAbort = () => {
        job.subs--
        if (job.subs === 0) job.cancelJob()
        finish(reject, abortError())
      }
      if (signal?.aborted) {
        onAbort()
        return
      }
      signal?.addEventListener('abort', onAbort, {once: true})
      job.promise.then(
        (bytes) => {
          if (signal?.aborted) {
            finish(reject, abortError())
            return
          }
          finish(resolve, new Uint8Array(bytes))
        },
        (error) => {
          if (signal?.aborted) {
            finish(reject, abortError())
            return
          }
          finish(reject, error)
        },
      )
    })
  }

  return {
    async update(signal) {
      throwIfAborted(signal)
      const [catalog, signature] = await Promise.all([
        fetchBytes(root + 'catalog.json', MAX_CATALOG, null, signal),
        fetchBytes(root + 'catalog.sig', SIGNATURE_BYTES, SIGNATURE_BYTES, signal),
      ])
      throwIfAborted(signal)
      return {catalog, signature}
    },

    async read(hash, bytes, signal) {
      throwIfAborted(signal)
      const key = normalizeHash(hash)
      const size = normalizeBytes(bytes)
      const existing = pending.get(key)
      if (existing) {
        if (existing.bytes !== size) fail(Error, 'Conflicting block size')
        return subscribe(existing, signal)
      }

      let resolveJob
      let rejectJob
      const job = {
        bytes: size,
        subs: 0,
        started: false,
        cancelled: false,
        controller: new AbortController(),
        promise: new Promise((resolve, reject) => {
          resolveJob = resolve
          rejectJob = reject
        }),
        finish(error, value) {
          if (pending.get(key) === job) pending.delete(key)
          if (error) rejectJob(error)
          else resolveJob(value)
        },
        cancelJob() {
          if (job.cancelled) return
          job.cancelled = true
          if (pending.get(key) === job) pending.delete(key)
          job.controller.abort()
          if (!job.started) {
            const index = queue.indexOf(job)
            if (index !== -1) queue.splice(index, 1)
            job.finish(abortError())
          }
        },
        async run() {
          return fetchBytes(root + 'blocks/' + key, size, size, job.controller.signal)
        },
      }

      pending.set(key, job)
      try {
        enqueue(job)
      } catch (error) {
        pending.delete(key)
        throw error
      }
      return subscribe(job, signal)
    },
  }
}
