// Static XZ-cell HLOD groups. No module imports.

function fail(message) {
  throw TypeError(message)
}

function finite3(center) {
  return (
    Array.isArray(center) &&
    center.length === 3 &&
    Number.isFinite(center[0]) &&
    Number.isFinite(center[1]) &&
    Number.isFinite(center[2])
  )
}

function enclose(members) {
  if (members.length === 1) {
    const m = members[0]
    return {center: [m.x, m.y, m.z], radius: m.r}
  }
  let x = 0,
    y = 0,
    z = 0
  for (const m of members) {
    x += m.x
    y += m.y
    z += m.z
  }
  const n = members.length
  x /= n
  y /= n
  z /= n
  let radius = 0
  for (const m of members) {
    const reach = Math.hypot(m.x - x, m.y - y, m.z - z) + m.r
    if (reach > radius) radius = reach
  }
  return {center: [x, y, z], radius}
}

export function groupHlod(items, cellSize) {
  if (items == null || typeof items[Symbol.iterator] !== 'function')
    fail('Expected an array or iterable of items')
  if (!(Number.isFinite(cellSize) && cellSize > 0)) throw RangeError('Expected a finite positive cellSize')

  const cells = new Map()
  for (const item of items) {
    if (item === null || typeof item !== 'object') fail('Expected a non-null item object')
    if (item.dynamic === true) continue
    if (typeof item.id !== 'string' || item.id === '') fail('Expected a non-empty item id')
    if (!finite3(item.center)) fail('Expected a length-3 finite center')
    if (!(Number.isFinite(item.radius) && item.radius >= 0)) fail('Expected a finite radius >= 0')

    const cx = Math.floor(item.center[0] / cellSize) + 0
    const cz = Math.floor(item.center[2] / cellSize) + 0
    const key = cx + ',' + cz
    let cell = cells.get(key)
    if (!cell) {
      cell = {cx, cz, members: []}
      cells.set(key, cell)
    }
    cell.members.push({
      id: item.id,
      x: item.center[0],
      y: item.center[1],
      z: item.center[2],
      r: item.radius,
    })
  }

  const groups = [...cells.values()]
  groups.sort((a, b) => a.cx - b.cx || a.cz - b.cz)
  const out = []
  for (const group of groups) {
    const members = group.members
    members.sort((a, b) =>
      a.id < b.id ? -1 : a.id > b.id ? 1 : a.x - b.x || a.y - b.y || a.z - b.z || a.r - b.r,
    )
    const ids = members.map((m) => m.id)
    ids.sort()
    const {center, radius} = enclose(members)
    out.push({ids, center, radius})
  }
  return out
}
