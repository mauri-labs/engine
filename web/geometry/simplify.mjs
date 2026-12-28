/**
 * Packed multi-level mesh simplification built on an injected, ready
 * MeshoptSimplifier instance (zero dependencies).
 *
 * Each output Uint32Array corresponds to one requested descending total
 * triangle budget and concatenates per-primitive index records in input order:
 *   [count, index..., count, index...]
 * where `count === 0` means keep the primitive's original indices.
 *
 * Primitives with `protect: true` or at most `MIN_PRIMITIVE_TRIANGLES`
 * triangles are kept untouched. Remaining budget is distributed across
 * simplifiable primitives proportionally to `currentTriangles * priority`
 * using iterative water-filling. Each level chains from the previously
 * accepted index buffer while retaining original vertex references.
 */

const MIN_PRIMITIVE_TRIANGLES = 12
const TARGET_ERROR = 0.25
const SIMPLIFY_FLAGS = Object.freeze(['Permissive'])
const POSITION_STRIDE = 3
const MAX_ATTRIBUTE_WEIGHTS = 32

function validateSimplifier(simplifier) {
  if (!simplifier || typeof simplifier !== 'object') {
    throw new TypeError('simplifier must be an initialized MeshoptSimplifier object')
  }
  if (simplifier.supported === false) {
    throw new RangeError('simplifier is not supported in this environment')
  }
  const hasSimplify = typeof simplifier.simplify === 'function'
  const hasSimplifyWithAttributes = typeof simplifier.simplifyWithAttributes === 'function'
  if (!hasSimplify && !hasSimplifyWithAttributes) {
    throw new TypeError('simplifier must expose simplify or simplifyWithAttributes')
  }
}

function validateBudgets(budgets) {
  if (!Array.isArray(budgets)) {
    throw new TypeError('budgets must be an array of non-negative integers')
  }
  for (let i = 0; i < budgets.length; i++) {
    const budget = budgets[i]
    if (typeof budget !== 'number' || !Number.isInteger(budget) || budget < 0) {
      throw new RangeError(`budgets[${i}] must be a non-negative integer`)
    }
    if (i > 0 && budget > budgets[i - 1]) {
      throw new RangeError(`budgets must be descending (budgets[${i}] > budgets[${i - 1}])`)
    }
  }
}

function validateAndInitPrimitive(primitive, index, simplifier) {
  if (!primitive || typeof primitive !== 'object') {
    throw new TypeError(`primitives[${index}] must be an object`)
  }

  const {positions, indices, attributes, weights} = primitive
  const protect = primitive.protect === undefined ? false : primitive.protect
  const priority = primitive.priority === undefined ? 1 : primitive.priority

  if (typeof protect !== 'boolean') {
    throw new TypeError(`primitives[${index}].protect must be a boolean`)
  }
  if (typeof priority !== 'number' || !Number.isFinite(priority) || priority <= 0) {
    throw new RangeError(`primitives[${index}].priority must be a finite positive number`)
  }
  if (!(positions instanceof Float32Array)) {
    throw new TypeError(`primitives[${index}].positions must be a Float32Array`)
  }
  if (positions.length % POSITION_STRIDE !== 0) {
    throw new RangeError(`primitives[${index}].positions length must be a multiple of 3`)
  }
  if (!(indices instanceof Uint32Array)) {
    throw new TypeError(`primitives[${index}].indices must be a Uint32Array`)
  }
  if (indices.length % 3 !== 0) {
    throw new RangeError(`primitives[${index}].indices length must be a multiple of 3`)
  }

  const vertexCount = positions.length / POSITION_STRIDE
  for (let i = 0; i < indices.length; i++) {
    if (indices[i] >= vertexCount) {
      throw new RangeError(
        `primitives[${index}].indices[${i}] (${indices[i]}) is out of range for ${vertexCount} vertices`,
      )
    }
  }

  const hasAttrs = attributes !== undefined && attributes !== null
  const hasWeights = weights !== undefined && weights !== null
  if (hasAttrs && !(attributes instanceof Float32Array)) {
    throw new TypeError(`primitives[${index}].attributes must be a Float32Array`)
  }
  if (hasWeights && !Array.isArray(weights)) {
    throw new TypeError(`primitives[${index}].weights must be an array of numbers`)
  }

  let useAttributes = false
  let attrStride = 0
  let validatedWeights = null

  if (hasWeights && weights.length > 0) {
    if (weights.length > MAX_ATTRIBUTE_WEIGHTS) {
      throw new RangeError(`primitives[${index}].weights length must be <= ${MAX_ATTRIBUTE_WEIGHTS}`)
    }
    for (let i = 0; i < weights.length; i++) {
      const w = weights[i]
      if (typeof w !== 'number' || !Number.isFinite(w) || w < 0) {
        throw new RangeError(`primitives[${index}].weights[${i}] must be a finite non-negative number`)
      }
    }
    if (!hasAttrs) {
      throw new TypeError(`primitives[${index}].attributes is required when weights are provided`)
    }
    if (vertexCount > 0) {
      if (attributes.length % vertexCount !== 0) {
        throw new RangeError(`primitives[${index}].attributes length must be divisible by vertex count`)
      }
      attrStride = attributes.length / vertexCount
      if (attrStride < weights.length) {
        throw new RangeError(
          `primitives[${index}].attributes stride (${attrStride}) must be >= weights length (${weights.length})`,
        )
      }
      useAttributes = true
      validatedWeights = weights.slice()
    } else if (attributes.length !== 0) {
      throw new RangeError(`primitives[${index}].attributes must be empty when positions are empty`)
    }
  } else if (hasAttrs && attributes.length > 0) {
    if (vertexCount === 0 || attributes.length % vertexCount !== 0) {
      throw new RangeError(`primitives[${index}].attributes length must be divisible by vertex count`)
    }
    if (!hasWeights) {
      throw new TypeError(`primitives[${index}].weights is required when attributes are non-empty`)
    }
  }

  const origTris = indices.length / 3
  const fixed = protect || origTris <= MIN_PRIMITIVE_TRIANGLES

  if (!fixed) {
    if (useAttributes) {
      if (typeof simplifier.simplifyWithAttributes !== 'function') {
        throw new TypeError(`simplifier.simplifyWithAttributes is required for primitives[${index}]`)
      }
    } else if (typeof simplifier.simplify !== 'function') {
      throw new TypeError(`simplifier.simplify is required for primitives[${index}]`)
    }
  }

  return {
    positions,
    indices,
    attributes: useAttributes ? attributes : null,
    attrStride,
    weights: validatedWeights,
    useAttributes,
    priority,
    vertexCount,
    currentTris: origTris,
    fixed,
    simplified: false,
  }
}

function allocateTargets(eligible, budget) {
  const targets = new Array(eligible.length)
  let remaining = new Array(eligible.length)
  let remainingBudget = budget

  for (let i = 0; i < eligible.length; i++) {
    remaining[i] = i
  }

  while (remaining.length > 0) {
    if (remainingBudget <= remaining.length) {
      for (let k = 0; k < remaining.length; k++) {
        targets[remaining[k]] = 1
      }
      return targets
    }

    let weightSum = 0
    for (let k = 0; k < remaining.length; k++) {
      const state = eligible[remaining[k]]
      weightSum += state.currentTris * state.priority
    }

    if (weightSum <= 0 || !Number.isFinite(weightSum)) {
      const share = Math.max(1, Math.floor(remainingBudget / remaining.length))
      for (let k = 0; k < remaining.length; k++) {
        const idx = remaining[k]
        targets[idx] = Math.min(eligible[idx].currentTris, share)
      }
      return targets
    }

    let nextRemaining = []
    let clampedUpper = false

    for (let k = 0; k < remaining.length; k++) {
      const idx = remaining[k]
      const state = eligible[idx]
      const raw = remainingBudget * ((state.currentTris * state.priority) / weightSum)
      if (raw >= state.currentTris) {
        targets[idx] = state.currentTris
        remainingBudget -= state.currentTris
        clampedUpper = true
      } else {
        nextRemaining.push(idx)
      }
    }

    if (clampedUpper) {
      remaining = nextRemaining
      continue
    }

    nextRemaining = []
    let clampedLower = false

    for (let k = 0; k < remaining.length; k++) {
      const idx = remaining[k]
      const state = eligible[idx]
      const raw = remainingBudget * ((state.currentTris * state.priority) / weightSum)
      if (raw <= 1) {
        targets[idx] = 1
        remainingBudget -= 1
        clampedLower = true
      } else {
        nextRemaining.push(idx)
      }
    }

    if (clampedLower) {
      remaining = nextRemaining
      continue
    }

    const floors = new Array(remaining.length)
    const remainders = new Array(remaining.length)
    let assigned = 0

    for (let k = 0; k < remaining.length; k++) {
      const idx = remaining[k]
      const state = eligible[idx]
      const raw = remainingBudget * ((state.currentTris * state.priority) / weightSum)
      const floored = Math.max(1, Math.min(state.currentTris, Math.floor(raw)))
      floors[k] = floored
      assigned += floored
      remainders[k] = {k, frac: raw - Math.floor(raw)}
    }

    let leftover = Math.round(remainingBudget) - assigned
    remainders.sort((a, b) => b.frac - a.frac)
    for (let r = 0; r < remainders.length && leftover > 0; r++) {
      const k = remainders[r].k
      if (floors[k] < eligible[remaining[k]].currentTris) {
        floors[k] += 1
        leftover -= 1
      }
    }

    for (let k = 0; k < remaining.length; k++) {
      targets[remaining[k]] = floors[k]
    }
    break
  }

  return targets
}

function allIndicesInRange(indices, vertexCount) {
  for (let i = 0; i < indices.length; i++) {
    if (indices[i] >= vertexCount) {
      return false
    }
  }
  return true
}

function packLevel(states) {
  let totalLength = states.length
  for (let i = 0; i < states.length; i++) {
    if (states[i].simplified) {
      totalLength += states[i].indices.length
    }
  }

  const packed = new Uint32Array(totalLength)
  let offset = 0
  for (let i = 0; i < states.length; i++) {
    const state = states[i]
    if (state.simplified) {
      packed[offset++] = state.indices.length
      packed.set(state.indices, offset)
      offset += state.indices.length
    } else {
      packed[offset++] = 0
    }
  }
  return packed
}

/**
 * Generates chained LOD index streams for descending total triangle budgets.
 *
 * @param {{ supported?: boolean, simplify?: Function, simplifyWithAttributes?: Function }} simplifier
 *   Ready MeshoptSimplifier instance.
 * @param {Array<{
 *   positions: Float32Array,
 *   indices: Uint32Array,
 *   attributes?: Float32Array | null,
 *   weights?: number[] | null,
 *   protect?: boolean,
 *   priority?: number,
 * }>} primitives
 *   Input primitives; `priority` defaults to `1` (higher keeps more triangles)
 *   and `protect: true` preserves original indices.
 * @param {number[]} budgets
 *   Descending non-negative integer total triangle budgets.
 * @returns {Uint32Array[]}
 *   One packed index stream per budget containing concatenated
 *   `[count, index..., count, index...]` records (`count === 0` keeps original).
 */
export function simplifyLevels(simplifier, primitives, budgets) {
  validateSimplifier(simplifier)
  if (!Array.isArray(primitives)) {
    throw new TypeError('primitives must be an array')
  }
  validateBudgets(budgets)

  const states = new Array(primitives.length)
  for (let i = 0; i < primitives.length; i++) {
    states[i] = validateAndInitPrimitive(primitives[i], i, simplifier)
  }

  const levels = new Array(budgets.length)

  for (let b = 0; b < budgets.length; b++) {
    const budget = budgets[b]
    let totalCurrentTris = 0
    let fixedTris = 0
    const eligible = []

    for (let i = 0; i < states.length; i++) {
      const state = states[i]
      totalCurrentTris += state.currentTris
      if (state.fixed || state.currentTris <= 1) {
        fixedTris += state.currentTris
      } else {
        eligible.push(state)
      }
    }

    if (totalCurrentTris > budget && eligible.length > 0) {
      const availableBudget = Math.max(0, budget - fixedTris)
      const targets = allocateTargets(eligible, availableBudget)

      for (let i = 0; i < eligible.length; i++) {
        const state = eligible[i]
        const targetTris = targets[i]
        if (targetTris >= state.currentTris) {
          continue
        }

        const targetIndexCount = targetTris * 3
        const result = state.useAttributes
          ? simplifier.simplifyWithAttributes(
              state.indices,
              state.positions,
              POSITION_STRIDE,
              state.attributes,
              state.attrStride,
              state.weights,
              null,
              targetIndexCount,
              TARGET_ERROR,
              SIMPLIFY_FLAGS,
            )
          : simplifier.simplify(
              state.indices,
              state.positions,
              POSITION_STRIDE,
              targetIndexCount,
              TARGET_ERROR,
              SIMPLIFY_FLAGS,
            )

        if (!Array.isArray(result) || !(result[0] instanceof Uint32Array) || typeof result[1] !== 'number') {
          continue
        }

        const [nextIndices, error] = result
        if (
          nextIndices.length === 0 ||
          nextIndices.length % 3 !== 0 ||
          nextIndices.length >= state.indices.length ||
          !Number.isFinite(error) ||
          error < 0 ||
          error > TARGET_ERROR ||
          !allIndicesInRange(nextIndices, state.vertexCount)
        ) {
          continue
        }

        state.indices = nextIndices
        state.currentTris = nextIndices.length / 3
        state.simplified = true
      }
    }

    levels[b] = packLevel(states)
  }

  return levels
}
