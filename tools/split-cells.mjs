// Partition indexed triangles onto a floor XZ grid by centroid.
// Each triangle stays whole. Winding and encounter order stay unchanged.

export function splitCells(positions, indices, cellSize) {
  if (positions == null || typeof positions.length !== 'number') throw TypeError('Expected positions')
  if (indices == null || typeof indices.length !== 'number') throw TypeError('Expected indices')
  if (!(Number.isFinite(cellSize) && cellSize > 0)) throw RangeError('Expected a finite positive cellSize')
  if (positions.length % 3) throw RangeError('Expected xyz positions')
  if (indices.length % 3) throw RangeError('Expected triangle indices')

  const vertexCount = positions.length / 3
  const cells = new Map()

  for (let i = 0; i < indices.length; i += 3) {
    const a = indices[i]
    const b = indices[i + 1]
    const c = indices[i + 2]
    if (
      !Number.isInteger(a) ||
      !Number.isInteger(b) ||
      !Number.isInteger(c) ||
      a < 0 ||
      b < 0 ||
      c < 0 ||
      a >= vertexCount ||
      b >= vertexCount ||
      c >= vertexCount
    )
      throw RangeError('Index out of range')

    const ax = positions[a * 3]
    const az = positions[a * 3 + 2]
    const bx = positions[b * 3]
    const bz = positions[b * 3 + 2]
    const cx = positions[c * 3]
    const cz = positions[c * 3 + 2]
    const x = Math.floor((ax + bx + cx) / 3 / cellSize)
    const z = Math.floor((az + bz + cz) / 3 / cellSize)
    const key = x + ',' + z
    let cell = cells.get(key)
    if (!cell) {
      cell = {x, z, indices: []}
      cells.set(key, cell)
    }
    cell.indices.push(a, b, c)
  }

  return [...cells.values()].map((cell) => ({
    x: cell.x,
    z: cell.z,
    indices: Uint32Array.from(cell.indices),
  }))
}
