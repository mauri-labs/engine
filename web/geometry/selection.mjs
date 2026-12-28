// Screen-space LOD selection. No imports.

function inputObject(value, label) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw new TypeError('Expected ' + label + ' object')
  }
  return value
}

function finiteNumber(value, label) {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new TypeError('Expected finite ' + label)
  }
  return value === 0 ? 0 : value
}

export function projectedPixels(input) {
  const {diameter, height, distance, fovY, orthoHeight} = inputObject(input, 'projection')
  const d = finiteNumber(diameter, 'diameter')
  const h = finiteNumber(height, 'height')
  if (d < 0) throw new RangeError('Expected diameter >= 0')
  if (h <= 0) throw new RangeError('Expected height > 0')
  if (orthoHeight !== undefined) {
    const ortho = finiteNumber(orthoHeight, 'orthoHeight')
    if (ortho <= 0) throw new RangeError('Expected orthoHeight > 0')
    return (d / ortho) * h
  }
  const dist = finiteNumber(distance, 'distance')
  const fov = finiteNumber(fovY, 'fovY')
  if (dist <= 0) throw new RangeError('Expected distance > 0')
  if (!(fov > 0 && fov < Math.PI)) throw new RangeError('Expected 0 < fovY < PI')
  return (d / (2 * dist * Math.tan(fov / 2))) * h
}

function levelWithoutHistory(effective, thresholds) {
  for (let i = 0; i < thresholds.length; i++) {
    if (effective >= thresholds[i]) return i
  }
  return thresholds.length
}

function levelWithHistory(effective, thresholds, previous, hysteresis) {
  const raise = 1 + hysteresis
  const drop = 1 - hysteresis
  for (let i = 0; i < previous; i++) {
    if (effective >= thresholds[i] * raise) return i
  }
  let level = previous
  while (level < thresholds.length && effective < thresholds[level] * drop) {
    level++
  }
  return level
}

export function selectLevel(input) {
  const {pixels, thresholds, previous, hysteresis = 0.1, pressure = 1} = inputObject(input, 'selection')
  const px = finiteNumber(pixels, 'pixels')
  const hyst = finiteNumber(hysteresis, 'hysteresis')
  const press = finiteNumber(pressure, 'pressure')
  if (px < 0) throw new RangeError('Expected pixels >= 0')
  if (!(hyst >= 0 && hyst < 1)) throw new RangeError('Expected hysteresis in [0, 1)')
  if (press <= 0) throw new RangeError('Expected pressure > 0')
  if (!Array.isArray(thresholds)) throw new TypeError('Expected thresholds array')
  let prior = Infinity
  for (let i = 0; i < thresholds.length; i++) {
    const t = finiteNumber(thresholds[i], 'thresholds[' + i + ']')
    if (t <= 0) throw new RangeError('Expected positive thresholds')
    if (!(t < prior)) throw new RangeError('Expected strictly descending thresholds')
    prior = t
  }
  if (previous !== undefined) {
    if (typeof previous !== 'number' || !Number.isInteger(previous)) {
      throw new TypeError('Expected integer previous')
    }
    if (previous < 0 || previous > thresholds.length) {
      throw new RangeError('Expected previous in [0, thresholds.length]')
    }
  }
  if (thresholds.length === 0) return 0
  const effective = px / press
  if (previous === undefined) return levelWithoutHistory(effective, thresholds)
  return levelWithHistory(effective, thresholds, previous, hyst)
}
