const FRUSTUM_MARGIN = 1.15
const BEHIND_MARGIN = 1.5
const KEEP_THRESHOLD = 0.8
const KEEP_BOOST = 1.15

function normalize(v) {
  const len = Math.hypot(v[0], v[1], v[2])
  return len > 1e-8 ? [v[0] / len, v[1] / len, v[2] / len] : null
}

function cross(a, b) {
  return [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

function dot(a, b) {
  return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

function buildBasis(camera) {
  const eye = camera.eye
  const target = camera.target
  const forward = normalize([target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]]) ?? [0, 0, -1]

  let ref = (camera.up && normalize(camera.up)) || [0, 1, 0]
  let right = cross(forward, ref)
  let rlen = Math.hypot(right[0], right[1], right[2])
  if (rlen < 1e-4) {
    // Handle top-down and bottom-up views where forward is collinear with up.
    ref = Math.abs(forward[2]) < 0.9 ? [0, 0, forward[1] > 0 ? 1 : -1] : [1, 0, 0]
    right = cross(forward, ref)
    rlen = Math.hypot(right[0], right[1], right[2])
  }
  right = [right[0] / rlen, right[1] / rlen, right[2] / rlen]
  const up = cross(right, forward)
  return {eye, right, up, forward}
}

/**
 * Rank geometry pages by conservative frustum visibility, projected pixel size,
 * priority weight, and hysteresis favoring already-resident pages.
 */
export function rankPages(pages, camera, height, {minPixels = 60, aspect = 1.78, keep = new Set()} = {}) {
  if (!pages || !camera || !camera.eye || !camera.target || !(height > 0)) {
    return []
  }

  const safeAspect = Number.isFinite(aspect) && aspect > 0 ? aspect : 1.78
  const safeMin = Number.isFinite(minPixels) ? Math.max(0, minPixels) : 60
  const keptSet = keep instanceof Set ? keep : new Set(keep)
  const {eye, right, up, forward} = buildBasis(camera)
  const far = Number.isFinite(camera.far) && camera.far > 0 ? camera.far : null
  const isOrtho = Number.isFinite(camera.ortho_height) && camera.ortho_height > 0

  let padHalfH = 0
  let padHalfW = 0
  let tanV = 0
  let cosV = 0
  let sinV = 0
  let cosH = 0
  let sinH = 0

  if (isOrtho) {
    padHalfH = camera.ortho_height * 0.5 * FRUSTUM_MARGIN
    padHalfW = padHalfH * safeAspect
  } else {
    const fovDeg = Number.isFinite(camera.fov) && camera.fov > 0 ? Math.min(179, camera.fov) : 60
    tanV = Math.tan((fovDeg * Math.PI) / 360)
    const padTanV = tanV * FRUSTUM_MARGIN
    const padTanH = tanV * safeAspect * FRUSTUM_MARGIN
    const normV = Math.hypot(1, padTanV)
    cosV = 1 / normV
    sinV = padTanV / normV
    const normH = Math.hypot(1, padTanH)
    cosH = 1 / normH
    sinH = padTanH / normH
  }

  const ranked = []
  let index = 0
  for (const page of pages) {
    const currentIndex = index++
    if (!page || !page.center) continue
    const r = page.radius
    if (!Number.isFinite(r) || r <= 0) continue

    const rel = [page.center[0] - eye[0], page.center[1] - eye[1], page.center[2] - eye[2]]
    if (!Number.isFinite(rel[0]) || !Number.isFinite(rel[1]) || !Number.isFinite(rel[2])) {
      continue
    }

    const x = dot(rel, right)
    const y = dot(rel, up)
    const z = dot(rel, forward)

    // Keep a conservative behind-camera margin for shadow casters and near geometry.
    if (z < -r * BEHIND_MARGIN) continue
    if (far !== null && z > far + r * BEHIND_MARGIN) continue

    const dist = Math.hypot(x, y, z)
    let pixels
    if (isOrtho) {
      if (Math.abs(x) > padHalfW + r || Math.abs(y) > padHalfH + r) continue
      pixels = ((2 * r) / camera.ortho_height) * height
    } else {
      if (Math.abs(x) * cosH - z * sinH > r) continue
      if (Math.abs(y) * cosV - z * sinV > r) continue
      pixels = dist <= r ? Infinity : (r / (dist * tanV)) * height
    }

    const kept = keptSet.has(page.id)
    const threshold = kept ? safeMin * KEEP_THRESHOLD : safeMin
    if (pixels < threshold) continue

    const priority = Number.isFinite(page.priority) ? Math.max(0, page.priority) : 1
    const baseScore = pixels === Infinity ? (priority > 0 ? Infinity : 0) : pixels * priority
    const score = kept && baseScore !== Infinity ? baseScore * KEEP_BOOST : baseScore

    ranked.push({id: page.id, score, kept, dist, index: currentIndex})
  }

  ranked.sort((a, b) => {
    if (a.score !== b.score) return b.score - a.score
    if (a.kept !== b.kept) return a.kept ? -1 : 1
    if (a.dist !== b.dist) return a.dist - b.dist
    return a.index - b.index
  })

  return ranked.map((item) => item.id)
}
