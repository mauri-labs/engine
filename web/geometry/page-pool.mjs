// Priority page residency with reused integer slots. No imports.

function requireFunction(value, label) {
  if (typeof value !== 'function') throw new TypeError('Expected ' + label)
  return value
}

function requireCount(value, label, min) {
  if (!Number.isInteger(value) || value < min) throw new RangeError('Expected ' + label)
  return value
}

export function pagePool({capacity, concurrency, load, install, remove, onError} = {}) {
  const slots = requireCount(capacity, 'capacity', 0)
  const limit = requireCount(concurrency, 'concurrency', 1)
  requireFunction(load, 'load')
  requireFunction(install, 'install')
  requireFunction(remove, 'remove')
  if (onError != null) requireFunction(onError, 'onError')

  const residentSlots = new Map()
  const inflight = new Map()
  const draining = new Set()
  const failed = new Set()
  const freeSlots = []
  for (let slot = 0; slot < slots; slot++) freeSlots.push(slot)

  let desired = []
  let wanted = new Set()
  let disposed = false
  let pumping = false
  let pumpQueued = false
  const idleWaiters = []

  const report = (id, error) => {
    if (!onError) return
    try {
      onError(id, error)
    } catch {
      // Keep the pool live if the error handler throws.
    }
  }

  const takeSlot = () => {
    let best = 0
    for (let i = 1; i < freeSlots.length; i++) {
      if (freeSlots[i] < freeSlots[best]) best = i
    }
    const slot = freeSlots[best]
    freeSlots[best] = freeSlots[freeSlots.length - 1]
    freeSlots.pop()
    return slot
  }

  const releaseSlot = (slot) => {
    freeSlots.push(slot)
  }

  const evict = (id) => {
    const slot = residentSlots.get(id)
    if (slot === undefined) return
    residentSlots.delete(id)
    releaseSlot(slot)
    try {
      remove(id, slot)
    } catch (error) {
      report(id, error)
    }
  }

  const abort = (id) => {
    const job = inflight.get(id)
    if (!job) return
    inflight.delete(id)
    draining.add(job)
    job.controller.abort()
  }

  const working = () => inflight.size + draining.size

  const settled = () => {
    if (disposed) return draining.size === 0
    if (working() !== 0) return false
    for (const id of desired) {
      if (!residentSlots.has(id) && !failed.has(id)) return false
    }
    return true
  }

  const notifyIdle = () => {
    if (!settled()) return
    const waiters = idleWaiters.splice(0)
    for (const resolve of waiters) resolve()
  }

  const finish = (id, job, error, value) => {
    if (draining.has(job)) {
      draining.delete(job)
      pump()
      return
    }
    if (inflight.get(id) !== job) {
      pump()
      return
    }
    inflight.delete(id)
    if (disposed || !wanted.has(id) || job.controller.signal.aborted) {
      pump()
      return
    }
    if (error) {
      failed.add(id)
      report(id, error)
      pump()
      return
    }
    if (freeSlots.length === 0) {
      failed.add(id)
      report(id, new Error('No free page slot'))
      pump()
      return
    }
    const slot = takeSlot()
    try {
      install(id, value, slot)
      residentSlots.set(id, slot)
    } catch (installError) {
      releaseSlot(slot)
      failed.add(id)
      report(id, installError)
    }
    pump()
  }

  const start = (id) => {
    const job = {id, controller: new AbortController()}
    inflight.set(id, job)
    Promise.resolve()
      .then(() => load(id, job.controller.signal))
      .then(
        (value) => finish(id, job, null, value),
        (error) => finish(id, job, error),
      )
  }

  const pumpOnce = () => {
    if (disposed) return

    for (const id of [...inflight.keys()]) {
      if (!wanted.has(id)) abort(id)
    }
    for (const id of [...residentSlots.keys()]) {
      if (!wanted.has(id)) evict(id)
    }
    for (const id of [...failed]) {
      if (!wanted.has(id)) failed.delete(id)
    }

    for (const id of desired) {
      if (working() >= limit) break
      if (residentSlots.has(id) || inflight.has(id) || failed.has(id)) continue
      let blocked = false
      for (const job of draining) {
        if (job.id === id) {
          blocked = true
          break
        }
      }
      if (blocked) continue
      start(id)
    }
  }

  const pump = () => {
    if (pumping) {
      pumpQueued = true
      return
    }
    pumping = true
    try {
      do {
        pumpQueued = false
        pumpOnce()
      } while (pumpQueued)
    } finally {
      pumping = false
    }
    notifyIdle()
  }

  const selectDesired = (orderedIds) => {
    const next = []
    const seen = new Set()
    if (!slots || orderedIds == null) return next
    for (const id of orderedIds) {
      if (seen.has(id)) continue
      seen.add(id)
      next.push(id)
      if (next.length >= slots) break
    }
    return next
  }

  return {
    update(orderedIds) {
      if (disposed) return
      desired = selectDesired(orderedIds)
      wanted = new Set(desired)
      pump()
    },
    idle() {
      if (settled()) return Promise.resolve()
      return new Promise((resolve) => {
        idleWaiters.push(resolve)
      })
    },
    dispose() {
      if (disposed) {
        notifyIdle()
        return
      }
      disposed = true
      for (const id of [...inflight.keys()]) abort(id)
      for (const id of [...residentSlots.keys()]) evict(id)
      desired = []
      wanted = new Set()
      failed.clear()
      pump()
    },
    resident() {
      return new Set(residentSlots.keys())
    },
  }
}
