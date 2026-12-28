import {simplifyLevels} from './simplify.mjs'
import {simplifyInputs} from './codec.mjs'

// Renderer::upload removes unused vertices in original order. Convert generated
// GLB indices to that exact compact space, including shared gaps in the input.
export function buildLevels(opt, glb, budgets, policy) {
  const primitives = simplifyInputs(glb, policy)
  const levels = simplifyLevels(opt, primitives, budgets)
  const offsets = levels.map(() => 0)
  for (const p of primitives) {
    const map = new Uint32Array(p.positions.length / 3)
    for (const i of p.indices) map[i] = 1
    let live = 0
    for (let i = 0; i < map.length; i++) if (map[i]) map[i] = live++
    levels.forEach((level, j) => {
      const start = offsets[j] + 1,
        end = start + level[start - 1]
      if (live !== map.length) for (let k = start; k < end; k++) level[k] = map[level[k]]
      offsets[j] = end
    })
  }
  const packed = new Uint32Array(levels.reduce((n, l) => n + l.length + 1, 0))
  let at = 0
  for (const l of levels) {
    packed[at++] = l.length
    packed.set(l, at)
    at += l.length
  }
  return new Uint8Array(packed.buffer)
}
export function unpackLevels(bytes, count) {
  if (bytes.length % 4 || bytes.byteOffset % 4 || count < 1 || count > 6) throw Error('Bad LOD payload')
  const words = new Uint32Array(bytes.buffer, bytes.byteOffset, bytes.length / 4)
  const levels = []
  for (let i = 0; i < words.length;) {
    const n = words[i++]
    if (!n || n > words.length - i || levels.length >= count) throw Error('Truncated LOD payload')
    levels.push(words.subarray(i, i + n))
    i += n
  }
  if (levels.length !== count) throw Error('Incorrect LOD count')
  return levels
}
