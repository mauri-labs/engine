import {groupHlod} from './hlod.mjs'
import {mergeCluster} from './cluster.mjs'
import {projectedPixels, selectLevel} from './selection.mjs'

function fail(kind, message) {
  throw new kind(message)
}

function finite3(value) {
  return (
    value != null &&
    typeof value.length === 'number' &&
    value.length === 3 &&
    Number.isFinite(+value[0]) &&
    Number.isFinite(+value[1]) &&
    Number.isFinite(+value[2])
  )
}

function eyeOf(camera) {
  if (camera === null || typeof camera !== 'object' || Array.isArray(camera))
    fail(TypeError, 'Expected camera object')
  if (!finite3(camera.eye)) fail(TypeError, 'Expected a length-3 finite eye')
  return [+camera.eye[0], +camera.eye[1], +camera.eye[2]]
}

function distanceTo(eye, center) {
  const d = Math.hypot(eye[0] - center[0], eye[1] - center[1], eye[2] - center[2])
  return Math.max(d, 1e-6)
}

function collectItems(items) {
  if (items == null || typeof items[Symbol.iterator] !== 'function')
    fail(TypeError, 'Expected an array or iterable of items')
  const list = []
  const seen = new Set()
  for (const item of items) {
    if (item === null || typeof item !== 'object') fail(TypeError, 'Expected a non-null item object')
    if (typeof item.id !== 'string' || item.id === '') fail(TypeError, 'Expected a non-empty item id')
    if (seen.has(item.id)) fail(TypeError, 'Duplicate item id')
    seen.add(item.id)
    if (item.dynamic === true) {
      list.push(item)
      continue
    }
    if (!finite3(item.center)) fail(TypeError, 'Expected a length-3 finite center')
    if (!(Number.isFinite(item.radius) && item.radius >= 0)) fail(TypeError, 'Expected a finite radius >= 0')
    if (!Array.isArray(item.parts)) fail(TypeError, 'Expected parts array')
    list.push(item)
  }
  return list
}

function mergeGroup(members, center, simplify) {
  const parts = []
  for (const item of members) {
    for (const part of item.parts) parts.push(part)
  }
  const merged = mergeCluster(parts, center)
  if (simplify === undefined) return merged
  return merged.map((part) => simplify(part))
}

export function buildHierarchy(items, options = {}) {
  if (options === null || typeof options !== 'object' || Array.isArray(options))
    fail(TypeError, 'Expected options object')
  const {cellSize, threshold = 65, simplify} = options
  if (!(typeof threshold === 'number' && Number.isFinite(threshold) && threshold > 0))
    fail(RangeError, 'Expected a finite positive threshold')
  if (simplify !== undefined && typeof simplify !== 'function') fail(TypeError, 'Expected simplify function')

  const list = collectItems(items)
  const byId = new Map()
  const staticItems = []
  for (const item of list) {
    byId.set(item.id, item)
    if (item.dynamic !== true) staticItems.push(item)
  }

  const groups = groupHlod(staticItems, cellSize).map((group) => {
    const members = group.ids.map((id) => byId.get(id))
    members.sort((a, b) =>
      a.id < b.id
        ? -1
        : a.id > b.id
          ? 1
          : a.center[0] - b.center[0] ||
            a.center[1] - b.center[1] ||
            a.center[2] - b.center[2] ||
            a.radius - b.radius,
    )
    return {
      ids: group.ids,
      center: group.center,
      radius: group.radius,
      parts: mergeGroup(members, group.center, simplify),
    }
  })

  const groupById = new Map()
  for (const group of groups) {
    for (const id of group.ids) groupById.set(id, group)
  }

  const previous = new Map()
  const thresholds = [threshold]

  function select(camera) {
    const eye = eyeOf(camera)
    const far = new Set()
    for (const group of groups) {
      const pixels = projectedPixels({
        diameter: group.radius * 2,
        height: camera.height,
        distance: distanceTo(eye, group.center),
        fovY: camera.fovY,
        orthoHeight: camera.orthoHeight,
      })
      const level = selectLevel({
        pixels,
        thresholds,
        previous: previous.get(group),
      })
      previous.set(group, level)
      // Multi-member groups switch to a far proxy. Singletons stay local draws.
      if (level > 0 && group.ids.length > 1) far.add(group)
    }

    const ids = []
    const proxies = []
    const emitted = new Set()
    for (const item of list) {
      if (item.dynamic === true) {
        ids.push(item.id)
        continue
      }
      const group = groupById.get(item.id)
      if (far.has(group)) {
        if (!emitted.has(group)) {
          proxies.push(group)
          emitted.add(group)
        }
        continue
      }
      ids.push(item.id)
    }
    return {ids, proxies}
  }

  return {groups, select}
}
