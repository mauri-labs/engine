import {refine, batchPreview} from './codec.mjs'
export async function decodePages(pages, sizes) {
  const raw = []
  for (const [i, page] of pages.entries()) {
    const n = sizes[i]
    if (!Number.isSafeInteger(n) || n <= 0 || n > 64 * 1024 * 1024) throw Error('Invalid geometry page size')
    const reader = new Blob([page]).stream().pipeThrough(new DecompressionStream('gzip')).getReader()
    const b = new Uint8Array(n)
    let at = 0
    for (;;) {
      const {value, done} = await reader.read()
      if (done) break
      if (value.length > n - at) {
        await reader.cancel()
        throw Error('Oversized geometry page')
      }
      b.set(value, at)
      at += value.length
    }
    if (at !== n) throw Error('Truncated geometry page')
    raw.push(b)
  }
  return raw.length === 1 ? batchPreview(raw[0]) : refine(...raw)
}
