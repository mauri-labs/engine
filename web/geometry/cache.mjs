export function geometryCache({maxBytes} = {}) {
  if (!Number.isFinite(maxBytes) || maxBytes < 0) throw new TypeError('Invalid maxBytes')

  const pending = new Map()
  const settled = new Map()
  let used = 0

  const drop = (key) => {
    const value = settled.get(key)
    if (!value) return
    settled.delete(key)
    used -= value.byteLength
  }

  const admit = (key, value) => {
    const size = value.byteLength
    if (size > maxBytes) return
    drop(key)
    settled.set(key, value)
    used += size
    while (used > maxBytes) drop(settled.keys().next().value)
  }

  return {
    get(key, asyncFactory) {
      if (typeof asyncFactory !== 'function') throw new TypeError('Expected asyncFactory')

      if (settled.has(key)) {
        const value = settled.get(key)
        settled.delete(key)
        settled.set(key, value)
        return Promise.resolve(value)
      }

      const inflight = pending.get(key)
      if (inflight) return inflight.promise

      const entry = {promise: null}
      pending.set(key, entry)

      const finish = (error, value) => {
        const active = pending.get(key) === entry
        if (active) pending.delete(key)
        if (!error && !(value instanceof Uint8Array)) error = new TypeError('Expected Uint8Array')
        if (error) {
          entry.reject(error)
          return
        }
        if (active) admit(key, value)
        entry.resolve(value)
      }

      entry.promise = new Promise((resolve, reject) => {
        entry.resolve = resolve
        entry.reject = reject
      })

      let result
      try {
        result = asyncFactory()
      } catch (error) {
        finish(error)
        return entry.promise
      }

      Promise.resolve(result).then(
        (value) => finish(null, value),
        (error) => finish(error),
      )
      return entry.promise
    },
    delete(key) {
      drop(key)
      pending.delete(key)
    },
    clear() {
      settled.clear()
      pending.clear()
      used = 0
    },
    get bytes() {
      return used
    },
  }
}
