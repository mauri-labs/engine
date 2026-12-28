const RANGE = /^bytes (\d+)-(\d+)\/(\d+|\*)$/i
const MAX_WHOLE = 128 * 1024 * 1024

function fail(message) {
  throw new Error(message)
}

function safeInt(value) {
  return Number.isSafeInteger(value)
}

function validUrl(url) {
  return url instanceof URL || (typeof url === 'string' && url.length > 0)
}

async function readBounded(response, limit, overflowMessage) {
  const stream = response.body
  if (!stream) return new Uint8Array(0)
  const reader = stream.getReader()
  const chunks = []
  let size = 0
  for (;;) {
    const {done, value} = await reader.read()
    if (done) break
    const chunk = value instanceof Uint8Array ? value : new Uint8Array(value)
    const next = size + chunk.byteLength
    if (next > limit) {
      try {
        await reader.cancel()
      } catch {}
      fail(overflowMessage)
    }
    chunks.push(chunk)
    size = next
  }
  const bytes = new Uint8Array(size)
  let offset = 0
  for (const chunk of chunks) {
    bytes.set(chunk, offset)
    offset += chunk.byteLength
  }
  return bytes
}

export async function rangeBytes(url, start, end, {fetcher = fetch, signal, total} = {}) {
  if (!validUrl(url)) fail('Invalid url')
  if (!safeInt(start) || !safeInt(end) || start < 0 || end < start) fail('Invalid range')
  if (typeof fetcher !== 'function') fail('Invalid fetcher')
  if (total !== undefined && (!safeInt(total) || total < 0 || end > total)) fail('Invalid total')

  if (start === end) return new Uint8Array(0)

  const response = await fetcher(url, {headers: {Range: `bytes=${start}-${end - 1}`}, signal})
  const status = response.status

  if (status === 206) {
    const header = response.headers.get('Content-Range')
    const match = header && RANGE.exec(header)
    if (!match) fail('Invalid Content-Range')
    const rangeStart = Number(match[1])
    const rangeEnd = Number(match[2])
    if (rangeStart !== start || rangeEnd !== end - 1) fail('Content-Range mismatch')
    if (match[3] !== '*') {
      const rangeTotal = Number(match[3])
      if (!safeInt(rangeTotal) || rangeTotal < end) fail('Invalid Content-Range total')
      if (total !== undefined && rangeTotal !== total) fail('Content-Range total mismatch')
    } else if (total !== undefined) {
      fail('Content-Range total mismatch')
    }
    const bytes = await readBounded(response, end - start, 'Range body size mismatch')
    if (bytes.byteLength !== end - start) fail('Range body size mismatch')
    return bytes
  }

  if (status === 200) {
    if (total !== undefined) {
      const length = response.headers.get('Content-Length')
      if (length != null && Number(length) !== total) fail('Content-Length mismatch')
    }
    const limit = total !== undefined ? total : MAX_WHOLE
    const overflowMessage = total !== undefined ? 'Whole body size mismatch' : 'Whole body too large'
    const full = await readBounded(response, limit, overflowMessage)
    if (full.byteLength < end) fail('Whole body too short')
    if (total !== undefined && full.byteLength !== total) fail('Whole body size mismatch')
    return full.slice(start, end)
  }

  fail(`Unexpected status ${status}`)
}
