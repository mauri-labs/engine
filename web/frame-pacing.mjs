// Call due() before simulation and drawing, using the RAF timestamp. Advance
// simulation from the previous *draw*, so ambient animation keeps wall time.
// Static scenes must invalidate on asynchronous changes (assets, UI, etc.).
export function createFramePacer({
  page = globalThis.document,
  events = globalThis.window,
  holdMs = 450,
  activeFps = 60,
} = {}) {
  if (!(Number.isFinite(activeFps) && activeFps > 0 && Number.isFinite(holdMs) && holdMs >= 0))
    throw new RangeError("Invalid frame pacing settings");
  let until = -Infinity, next = -Infinity, last = -Infinity;
  let dirty = true, waking = false, disposed = false;
  let mode = "static", targetFps = 0;
  const invalidate = () => { dirty = true; };
  const wake = () => { waking = true; };
  function visibility() {
    last = next = until = -Infinity;
    waking = false;
    invalidate();
  }
  function drag(event) {
    if (event.buttons || event.pointerType === "touch" || page?.pointerLockElement) wake();
  }
  const inputs = ["keydown", "keyup", "pointerdown", "pointerup", "wheel", "resize"];
  for (const type of inputs) events?.addEventListener(type, wake, true);
  events?.addEventListener("pointermove", drag, true);
  page?.addEventListener("visibilitychange", visibility);
  return {
    invalidate, wake,
    get mode() { return page?.hidden ? "hidden" : mode; },
    get targetFps() { return page?.hidden ? 0 : targetFps; },
    get paced() { return mode !== "active"; },
    due(now, { moving = false, loading = false, animated = true, tier = 2 } = {}) {
      if (disposed || page?.hidden || !Number.isFinite(now)) return false;
      if (now < last) visibility();
      last = now;
      const active = waking || moving || loading;
      if (active) until = now + holdMs;
      const previous = targetFps;
      mode = active || now < until ? "active" : animated ? "animated" : "static";
      targetFps = mode === "active" ? activeFps : animated
        ? Math.min(activeFps, tier <= 0 ? 20 : tier === 1 ? 24 : 30) : 0;
      waking = false;
      if (!dirty && (!targetFps || (previous === targetFps && now + 1 < next))) return false;
      dirty = false;
      // Keep fractional deadlines (24 on 60 Hz), discard missed slots after
      // stalls, and tolerate sub-millisecond browser timestamp rounding.
      if (targetFps) {
        const period = 1000 / targetFps;
        if (previous !== targetFps || now + 1 < next || now - next >= period) next = now;
        next += period;
      }
      return true;
    },
    dispose() {
      disposed = true;
      for (const type of inputs) events?.removeEventListener(type, wake, true);
      events?.removeEventListener("pointermove", drag, true);
      page?.removeEventListener("visibilitychange", visibility);
    },
  };
}

// Submit the initial frame on readiness. A requestAnimationFrame callback can
// still be ahead of the very first paint, so keep nonessential work off it.
// The scene owns subsequent frames. Returning false rejects the launch.
export function presentFirstFrame(draw, afterPaint, {
  page = globalThis.document, raf = globalThis.requestAnimationFrame,
} = {}) {
  let cancelled = false;
  function present() {
    if (cancelled || page?.hidden) return;
    page?.removeEventListener("visibilitychange", present);
    if (!draw()) return;
    raf(() => {
      if (!cancelled) raf(() => { if (!cancelled) afterPaint(); });
    });
  }
  if (page?.hidden) page.addEventListener("visibilitychange", present);
  else present();
  return () => {
    cancelled = true;
    page?.removeEventListener("visibilitychange", present);
  };
}
