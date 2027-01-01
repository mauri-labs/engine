// Reusable browser adapter for mauri-app. Game rules stay in the wasm `open`
// export; this module owns the canvas, DOM input, assets, saves and audio.
//
// API
//   run(open, canvas, {
//     load = async (path, signal) => Uint8Array from fetch(path, { signal }),
//     event = () => {},
//     storageKey = 'mauri',
//     forceGL = false,
//     prepareAudio = false, // opted-in hosts that can start audio during load
//   } = {})
//
// `open(canvas, forceGL)` is the game wasm wrapper around
// `mauri_app::browser::open`. It returns a Browser. `run` resolves to:
//   mute(bool)  — silence output and set io.muted
//   pause()     — freeze frames and mixer time; call again to resume
//   dispose()   — stop the loop, audio and listeners
//
// WebGPU is tried first with four samples. If that start fails, the canvas is
// replaced and WebGL2 is opened on the fresh element. The canvas backing store
// follows the real devicePixelRatio, including values above 2 or below 1, and
// shrinks both axes together only when needed to stay within
// host.max_texture_size(). Optional canvas data-max-dpr caps that ratio;
// pointer and touch stay in CSS pixels. Optional canvas data-fps="30" or
// data-fps="60" paces drawing on requestAnimationFrame deadlines. Absent
// attributes keep native refresh and devicePixelRatio. The game may later call
// Io::set_display_limits; the adapter consumes Browser.take_display_limits once
// after a frame and applies fps and an optional DPR cap at that boundary.
// Absent live requests keep the canvas attributes. Frames use
// requestAnimationFrame only when Browser.frame returns true, when a paced
// draw is still waiting for its deadline, or when input, resize or an asset
// delivery arrives. Idle sessions schedule no frames and no timers.

const AUDIO_RATE = 48000;
const AUDIO_FRAMES = 2048;
const AUDIO_CHUNKS = 3;

const ASSET_KEY_MAX = 4096
const ASSET_RANGE_MAX = 128 * 1024 * 1024
const ASSET_WHOLE_MAX = 128 * 1024 * 1024
const ASSET_ACTIVE_MAX = 4
const ASSET_PENDING_MAX = 64
const RANGE_HEADER = /^bytes (\d+)-(\d+)\/(\d+|\*)$/i
const DECIMAL = /^\d+$/

function assetFail(message) {
  throw new Error(message)
}

function parseAssetKey(key) {
  if (typeof key !== 'string' || key.length === 0 || key.length > ASSET_KEY_MAX) {
    assetFail('Invalid asset key')
  }
  if (/[\0\r\n]/.test(key)) assetFail('Invalid asset key')
  const hash = key.lastIndexOf('#')
  if (hash < 0) return { path: key, offset: 0, size: 0, ranged: false }
  const path = key.slice(0, hash)
  const slice = key.slice(hash + 1)
  if (!path) assetFail('Invalid asset key')
  const parts = slice.split(':')
  if (parts.length !== 2 || !DECIMAL.test(parts[0]) || !DECIMAL.test(parts[1])) {
    assetFail('Invalid asset range')
  }
  const offset = Number(parts[0])
  const size = Number(parts[1])
  if (!Number.isSafeInteger(offset) || offset < 0) assetFail('Invalid asset range')
  if (!Number.isSafeInteger(size) || size <= 0 || size > ASSET_RANGE_MAX) {
    assetFail('Invalid asset range')
  }
  if (!Number.isSafeInteger(offset + size) || offset + size - 1 < offset) {
    assetFail('Invalid asset range')
  }
  return { path, offset, size, ranged: true }
}

function headerValue(response, name) {
  try {
    return response?.headers?.get?.(name) ?? null
  } catch {
    return null
  }
}

function declaredLength(response) {
  const raw = headerValue(response, 'Content-Length')
  if (raw == null || raw === '') return null
  const text = String(raw).trim()
  if (!DECIMAL.test(text)) assetFail('Invalid Content-Length')
  const value = Number(text)
  if (!Number.isSafeInteger(value) || value < 0) assetFail('Invalid Content-Length')
  return value
}

function asAssetBytes(data) {
  if (data instanceof Uint8Array) return data
  if (data instanceof ArrayBuffer) return new Uint8Array(data)
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
  throw new Error('Invalid asset bytes')
}

async function readResponseBytes(response, limit, overflowMessage, signal) {
  if (signal?.aborted) assetFail('Asset load aborted')
  const declared = declaredLength(response)
  if (declared != null && declared > limit) assetFail(overflowMessage)
  const stream = response.body
  if (stream && typeof stream.getReader === 'function') {
    const reader = stream.getReader()
    const chunks = []
    let size = 0
    const cancel = () => {
      try { void reader.cancel() } catch {}
    }
    const onAbort = () => cancel()
    signal?.addEventListener('abort', onAbort)
    try {
      for (;;) {
        if (signal?.aborted) {
          cancel()
          assetFail('Asset load aborted')
        }
        const { value, done } = await reader.read()
        if (signal?.aborted) {
          cancel()
          assetFail('Asset load aborted')
        }
        if (done) break
        const chunk = value instanceof Uint8Array ? value : new Uint8Array(value)
        const next = size + chunk.byteLength
        if (next > limit) {
          cancel()
          assetFail(overflowMessage)
        }
        chunks.push(chunk)
        size = next
      }
    } catch (error) {
      cancel()
      throw error
    } finally {
      signal?.removeEventListener('abort', onAbort)
    }
    if (declared != null && size !== declared) assetFail(overflowMessage)
    const bytes = new Uint8Array(size)
    let at = 0
    for (const chunk of chunks) {
      bytes.set(chunk, at)
      at += chunk.byteLength
    }
    return bytes
  }
  const data = new Uint8Array(await response.arrayBuffer())
  if (signal?.aborted) assetFail('Asset load aborted')
  if (data.byteLength > limit) assetFail(overflowMessage)
  if (declared != null && data.byteLength !== declared) assetFail(overflowMessage)
  return data
}

function matchContentRange(header, offset, size) {
  const match = header && RANGE_HEADER.exec(header)
  if (!match) return false
  const start = Number(match[1])
  const end = Number(match[2])
  if (start !== offset || end !== offset + size - 1) return false
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || end < start) return false
  if (match[3] === '*') return true
  const total = Number(match[3])
  return Number.isSafeInteger(total) && total >= end + 1
}

export async function readAsset(key, resource = fetch, signal) {
  const parsed = parseAssetKey(key)
  const { path, offset, size, ranged } = parsed
  if (typeof resource !== 'function') assetFail('Invalid asset resource')
  const init = ranged ? { headers: { Range: 'bytes=' + offset + '-' + (offset + size - 1) } } : {}
  if (signal) init.signal = signal
  if (signal?.aborted) assetFail('Asset load aborted')
  const response = await resource(path, init)
  if (signal?.aborted) assetFail('Asset load aborted')
  if (!response || !response.ok) throw new Error('Could not load ' + path + ' (' + (response && response.status) + ')')
  if (!ranged) return readResponseBytes(response, ASSET_WHOLE_MAX, 'Asset body too large', signal)
  if (response.status === 200) {
    const data = await readResponseBytes(response, ASSET_WHOLE_MAX, 'Asset body too large', signal)
    if (data.length < offset + size) throw Error('Invalid range for ' + path)
    return data.slice(offset, offset + size)
  }
  if (response.status !== 206 || !matchContentRange(headerValue(response, 'Content-Range'), offset, size)) {
    throw Error('Invalid range for ' + path)
  }
  const declared = declaredLength(response)
  if (declared != null && declared !== size) throw Error('Invalid range for ' + path)
  const data = await readResponseBytes(response, size, 'Invalid range for ' + path, signal)
  if (data.length !== size) throw Error('Invalid range for ' + path)
  return data
}

function defaultLoad(path, signal) {
  return readAsset(path, (url, init) => fetch(url, signal ? { ...init, signal } : init), signal)
}

const ROOT_RAW_MAX = 64 * 1024 * 1024;

function supportsRootInflate(host) {
  return (
    typeof host?.root_raw_size === "function" &&
    typeof host?.deliver_root === "function" &&
    typeof DecompressionStream === "function" &&
    typeof Blob === "function" &&
    typeof Blob.prototype.stream === "function"
  );
}

function packedRangeLength(path) {
  const match = /#(\d+):(\d+)$/.exec(String(path));
  if (!match) return null;
  const offset = Number(match[1]);
  const length = Number(match[2]);
  if (!Number.isSafeInteger(offset) || offset < 0) return null;
  if (!Number.isSafeInteger(length) || length <= 0) return null;
  return length;
}

async function inflateVirtualRoot(path, packed, rawSize, live, signal) {
  if (!Number.isSafeInteger(rawSize) || rawSize < 1 || rawSize > ROOT_RAW_MAX) {
    throw new Error("Invalid virtual scene root size");
  }
  const length = packedRangeLength(path);
  if (length == null || packed.byteLength !== length) {
    throw new Error("Invalid compressed root length");
  }
  const reader = new Blob([packed]).stream().pipeThrough(new DecompressionStream("gzip")).getReader();
  const out = new Uint8Array(rawSize);
  let at = 0;
  const cancel = () => {
    try {
      void reader.cancel();
    } catch {}
  };
  const onAbort = () => cancel();
  signal?.addEventListener("abort", onAbort);
  try {
    for (;;) {
      if (!live() || signal?.aborted) {
        cancel();
        return null;
      }
      const { value, done } = await reader.read();
      if (!live() || signal?.aborted) {
        cancel();
        return null;
      }
      if (done) break;
      const chunk = value instanceof Uint8Array ? value : new Uint8Array(value);
      if (chunk.byteLength > rawSize - at) {
        cancel();
        throw new Error("Oversized virtual scene root");
      }
      out.set(chunk, at);
      at += chunk.byteLength;
    }
  } catch (error) {
    if (!live() || signal?.aborted) return null;
    cancel();
    throw error;
  } finally {
    signal?.removeEventListener("abort", onAbort);
  }
  if (!live() || signal?.aborted) return null;
  if (at !== rawSize) throw new Error("Truncated virtual scene root");
  return out;
}

function freshCanvas(canvas) {
  const next = canvas.cloneNode(false);
  next.width = canvas.width;
  next.height = canvas.height;
  if (canvas.parentNode) canvas.replaceWith(next);
  return next;
}

function showError(canvas, message) {
  const root = canvas.parentElement || document.body;
  let banner = root.querySelector("[data-mauri-error]");
  if (!banner) {
    banner = document.createElement("pre");
    banner.dataset.mauriError = "";
    banner.setAttribute("role", "alert");
    banner.style.cssText =
      "position:absolute;left:.5rem;right:.5rem;bottom:.5rem;z-index:4;margin:0;padding:.6rem .75rem;color:#fff;background:#7a1f1fef;font:13px/1.4 ui-monospace,monospace;white-space:pre-wrap;pointer-events:none";
    root.append(banner);
  }
  banner.textContent = String(message);
}

function hideError(canvas) {
  const root = canvas.parentElement || document.body;
  root.querySelector("[data-mauri-error]")?.remove();
}

function screenAngle() {
  const current = globalThis.screen?.orientation?.angle;
  if (Number.isFinite(current)) {
    const snapped = ((Math.round(current) % 360) + 360) % 360;
    if (snapped === 0 || snapped === 90 || snapped === 180 || snapped === 270) return snapped;
  }
  const legacy = globalThis.orientation;
  if (legacy === 90 || legacy === 180) return legacy;
  if (legacy === -90 || legacy === 270) return 270;
  return 0;
}

function deviceGravity(beta, gamma) {
  if (!Number.isFinite(beta) || !Number.isFinite(gamma)) return null;
  const b = (beta * Math.PI) / 180;
  const g = (gamma * Math.PI) / 180;
  const cb = Math.cos(b);
  return [cb * Math.sin(g), -Math.sin(b), -cb * Math.cos(g)];
}

function screenGravity(device, angle) {
  if (!device) return null;
  const [x, y, z] = device;
  let sx = x;
  let sy = y;
  if (angle === 90) {
    sx = -y;
    sy = x;
  } else if (angle === 180) {
    sx = -x;
    sy = -y;
  } else if (angle === 270) {
    sx = y;
    sy = -x;
  }
  const length = Math.hypot(sx, sy, z);
  if (!Number.isFinite(length) || length < 1e-6) return null;
  return [sx / length, sy / length, z / length];
}

function orientationPermissionApi() {
  const ctor = globalThis.DeviceOrientationEvent;
  return typeof ctor?.requestPermission === "function" ? ctor : null;
}

function queryMap() {
  const query = {};
  for (const [key, value] of new URLSearchParams(location.search)) {
    query[key] = value;
  }
  return query;
}

function editing(event) {
  return event.composedPath().some(
    (node) =>
      node?.isContentEditable ||
      node?.matches?.("input,textarea,select") ||
      node?.closest?.("[data-mauri-motion]"),
  );
}

function canvasPoint(canvas, event) {
  const rect = canvas.getBoundingClientRect();
  return [event.clientX - rect.left, event.clientY - rect.top];
}

function canvasAttr(canvas, dataKey, attr) {
  const fromData = canvas?.dataset?.[dataKey];
  if (fromData != null && fromData !== "") return fromData;
  try {
    return canvas?.getAttribute?.(attr) ?? null;
  } catch {
    return null;
  }
}

// Read at the start of run. The game sets data-fps and data-max-dpr on the canvas first.
export function readCanvasRenderCaps(canvas) {
  const fps = Number(canvasAttr(canvas, "fps", "data-fps"));
  const maxDpr = Number(canvasAttr(canvas, "maxDpr", "data-max-dpr"));
  return {
    fps: fps === 30 || fps === 60 ? fps : 0,
    maxDpr: Number.isFinite(maxDpr) && maxDpr > 0 ? maxDpr : Infinity,
  };
}

// Fractional rAF deadlines. A 60 Hz display keeps 60, a 30 cap stays on 30,
// and sub-millisecond timestamp jitter does not drop 60 to 30 or 30 to 20.
export function createFrameDeadline(fps = 0) {
  let cap = fps === 30 || fps === 60 ? fps : 0;
  let next = -Infinity;
  return {
    get fps() {
      return cap;
    },
    setFps(value) {
      const nextCap = value === 30 || value === 60 ? value : 0;
      if (nextCap === cap) return;
      cap = nextCap;
      next = -Infinity;
    },
    due(now) {
      if (!cap) return true;
      if (!Number.isFinite(now)) return true;
      if (now + 1 < next) return false;
      const period = 1000 / cap;
      if (now - next >= period) next = now;
      next += period;
      return true;
    },
    reset() {
      next = -Infinity;
    },
  };
}

function parseDisplayLimits(raw) {
  if (raw == null || raw === "") return null;
  let value = raw;
  if (typeof raw === "string") {
    try {
      value = JSON.parse(raw);
    } catch {
      return null;
    }
  }
  if (!value || typeof value !== "object") return null;
  const fps = Number(value.fps);
  const maxDpr = value.max_dpr == null ? Infinity : Number(value.max_dpr);
  return {
    fps: fps === 30 || fps === 60 ? fps : 0,
    maxDpr: Number.isFinite(maxDpr) && maxDpr > 0 ? maxDpr : Infinity,
  };
}

function modifiers(host, event) {
  host.set_modifiers(!!event.altKey, !!event.ctrlKey, !!event.shiftKey, !!event.metaKey);
}

// Each staged value is a whole session snapshot. While a Web Lock is
// outstanding only the latest descendant needs to remain in memory.
export function checkpointWriter(key, storage, locks) {
  const initial = storage.getItem(key);
  function revision(text) {
    if (typeof text !== "string" || text.length > 1048576 ||
        new TextEncoder().encode(text).length > 1048576) throw Error("Invalid checkpoint");
    const entry = JSON.parse(text);
    if (!Number.isInteger(entry.revision) || entry.revision < 1 || entry.revision > 4294967295 ||
        !Number.isInteger(entry.base) || entry.base < 0 || entry.base >= entry.revision)
      throw Error("Invalid checkpoint revision");
    return entry;
  }
  let head = initial == null ? 0 : revision(initial).revision;
  let durable = initial, latest, active, failed;
  function write(text) {
    if (failed) return Promise.reject(failed);
    try {
      const entry = revision(text);
      if (entry.base !== head) throw Error("stale checkpoint");
      head = entry.revision;
      latest = text;
      if (!active) {
        if (!locks?.request) throw Error("Web Locks required for durable saves");
        active = locks.request("mauri-save-" + key, () => {
          if (storage.getItem(key) !== durable) throw Error("stale checkpoint from another tab");
          storage.setItem(key, latest);
          durable = latest;
          active = null;
        }).catch(error => {
          failed = error;
          throw error;
        });
      }
      return active;
    } catch (error) {
      return Promise.reject(error);
    }
  }
  return {initial,write};
}

export async function run(open, canvas, options = {}) {
  const load = options.load || defaultLoad;
  const emit = options.event || (() => {});
  const storageKey = options.storageKey || "mauri";
  const forceGL = !!options.forceGL;

  let host;
  try {
    host = await open(canvas, forceGL);
  } catch (error) {
    if (forceGL) {
      showError(canvas, error?.message || error);
      throw error;
    }
    canvas = freshCanvas(canvas);
    try {
      host = await open(canvas, true);
    } catch (fallback) {
      showError(canvas, fallback?.message || fallback);
      throw fallback;
    }
  }

  if (canvas.tabIndex < 0) canvas.tabIndex = 0;
  canvas.style.touchAction = "none";
  canvas.style.outline = canvas.style.outline || "none";

  try {
    host.hardware(navigator.hardwareConcurrency || 0, navigator.deviceMemory || 0);
    host.set_touch(matchMedia("(pointer: coarse)").matches);
    host.set_query(JSON.stringify(queryMap()));
  } catch (error) {
    showError(canvas, error?.message || error);
  }
  let writer;
  try {
    const {owner="guest",world="local",profile="default"} = options.saveScope || {};
    if (![owner,world,profile].every(x=>typeof x==="string" && /^[a-z0-9_.-]{1,64}$/.test(x)))
      throw Error("Invalid save scope");
    const key = JSON.stringify(["slots-v1",storageKey,owner,world,profile]);
    writer = checkpointWriter(key,localStorage,navigator.locks);
    host.open_saves(owner,world,profile,writer.initial);
  } catch (error) {
    host.free?.();
    showError(canvas, "Could not read checkpoint: " + (error?.message || error));
    throw error;
  }

  const { fps: fpsCap, maxDpr: initialMaxDpr } = readCanvasRenderCaps(canvas);
  let maxDpr = initialMaxDpr;
  const deadline = createFrameDeadline(fpsCap);

  let disposed = false;
  let paused = false;
  let muted = false;
  let raf = 0;
  let drawing = false;
  let flushing = false;
  let queued = false;
  let audio;
  let audioGain;
  let audioTime = 0;
  let audioTimer = 0;
  let audioResuming = false;
  const heldKeys = new Set();
  const session = new AbortController();
  const assetQueue = [];
  const assetKnown = new Set();
  let assetActive = 0;
  const listeners = [];
  let windowFocused = true;
  let motionWanted = false;
  let motionListening = false;
  let motionGranted = !orientationPermissionApi();
  let lastBeta = null;
  let lastGamma = null;
  let motionPrompt = null;

  function listen(target, type, handler, opts) {
    target.addEventListener(type, handler, opts);
    listeners.push([target, type, handler, opts]);
  }

  function requestFrame() {
    if (disposed || paused || !host || raf) return;
    raf = requestAnimationFrame(tick);
  }

  function cancelAudioTimer() {
    if (audioTimer) {
      clearTimeout(audioTimer);
      audioTimer = 0;
    }
  }

  function suspendAudio() {
    if (audio && audio.state !== "suspended" && audio.state !== "closed") {
      void audio.suspend().catch(() => {});
    }
  }

  function resumeAudio() {
    if (
      disposed ||
      paused ||
      muted ||
      !host ||
      !audio ||
      audio.state === "running" ||
      audio.state === "closed" ||
      audioResuming
    ) {
      return;
    }
    const ctx = audio;
    audioResuming = true;
    try {
      void Promise.resolve(ctx.resume())
        .then(() => {
          if (disposed || audio !== ctx) return;
          if (paused || muted || !host) {
            if (ctx.state === "running") void ctx.suspend().catch(() => {});
            return;
          }
          if (ctx.state === "running") {
            audioTime = ctx.currentTime;
            scheduleAudio();
          }
        })
        .catch(() => {})
        .finally(() => {
          if (audio === ctx) audioResuming = false;
        });
    } catch {
      if (audio === ctx) audioResuming = false;
    }
  }

  function onAudioStateChange() {
    if (disposed || !audio) return;
    if (audio.state === "running") {
      if (paused || muted || !host) {
        suspendAudio();
        return;
      }
      audioTime = audio.currentTime;
      scheduleAudio();
    } else {
      cancelAudioTimer();
    }
  }

  let dprMedia = null;
  let lastDpr = 0;
  function nativeRatio() {
    const value = window.devicePixelRatio;
    return Number.isFinite(value) && value > 0 ? value : 1;
  }
  function deviceRatio() {
    return Math.min(nativeRatio(), maxDpr);
  }
  function disarmDprWatch() {
    if (!dprMedia) return;
    dprMedia.removeEventListener("change", onDprChange);
    dprMedia = null;
  }
  function onDprChange() {
    if (disposed) return;
    armDprWatch();
    resize();
  }
  function armDprWatch() {
    disarmDprWatch();
    if (disposed || typeof matchMedia !== "function") return;
    dprMedia = matchMedia("(resolution: " + nativeRatio() + "dppx)");
    dprMedia.addEventListener("change", onDprChange);
  }
  function resize() {
    if (disposed || !host) return;
    const rect = canvas.getBoundingClientRect();
    const cssWidth = Math.max(1, rect.width);
    const cssHeight = Math.max(1, rect.height);
    const limit = host.max_texture_size();
    const dpr = Math.min(deviceRatio(), limit / cssWidth, limit / cssHeight);
    const width = Math.max(1, Math.round(cssWidth * dpr));
    const height = Math.max(1, Math.round(cssHeight * dpr));
    const css = getComputedStyle(canvas);
    const inset = side => parseFloat(css.getPropertyValue("--mauri-safe-" + side)) || 0;
    host.safe_area(inset("left"), inset("top"), inset("right"), inset("bottom"));
    if (lastDpr === dpr && canvas.width === width && canvas.height === height) {
      requestFrame();
      return;
    }
    lastDpr = dpr;
    host.resize(width, height, dpr);
    requestFrame();
  }

  function consumeDisplayLimits() {
    if (typeof host.take_display_limits !== "function") return;
    let raw;
    try {
      raw = host.take_display_limits();
    } catch {
      return;
    }
    const limits = parseDisplayLimits(raw);
    if (!limits) return;
    deadline.setFps(limits.fps);
    if (limits.maxDpr === maxDpr) return;
    maxDpr = limits.maxDpr;
    lastDpr = 0;
    resize();
  }

  function drainHost(target, loadAssets) {
    const save = target.take_checkpoint();
    let events = [];
    let eventsError = null;
    try {
      events = JSON.parse(target.take_events() || "[]");
    } catch (error) {
      eventsError = error;
    }
    const error = target.take_error();
    const requests = loadAssets ? target.take_requests() || [] : [];
    return { save, events, eventsError, error, requests };
  }

  function deliverBatch({ save, events, eventsError, error, requests }, loadAssets) {
    if (save != null) {
      void writer.write(save).catch(err => {
        if (!disposed) showError(canvas, "Could not write checkpoint: " + (err?.message || err));
      });
    }
    if (eventsError) {
      showError(canvas, "Could not read events: " + (eventsError?.message || eventsError));
    }
    for (const item of events) {
      if (loadAssets && disposed) break;
      if (item.kind === "mauri-orientation") {
        motionWanted = item.wanted;
        syncMotion(item.request);
      } else emit(item);
    }
    if (error) showError(canvas, error);
    if (!loadAssets || disposed || !host) return;
    for (const path of requests) enqueueAsset(path);
    pumpAssets();
  }

  function liveAsset() {
    return !disposed && !!host && !session.signal.aborted;
  }

  function reportAsset(path, data, error, root = false) {
    if (!liveAsset() || !host) return;
    try {
      if (error != null) host.deliver(path, undefined, String(error));
      else if (root) host.deliver_root(path, data);
      else host.deliver(path, data, undefined);
    } catch (err) {
      if (!liveAsset() || !host) return;
      try {
        host.deliver(path, undefined, String(err?.message || err));
      } catch {}
    }
  }

  function enqueueAsset(path) {
    if (!liveAsset()) return;
    if (typeof path !== 'string') {
      reportAsset(String(path), undefined, 'Invalid asset key');
      return;
    }
    try {
      parseAssetKey(path);
    } catch (err) {
      reportAsset(path, undefined, err?.message || err);
      return;
    }
    if (assetKnown.has(path)) return;
    if (assetKnown.size >= ASSET_PENDING_MAX) {
      reportAsset(path, undefined, 'Too many pending assets');
      return;
    }
    assetKnown.add(path);
    assetQueue.push(path);
  }

  function pumpAssets() {
    if (!liveAsset()) return;
    while (assetActive < ASSET_ACTIVE_MAX && assetQueue.length) {
      const path = assetQueue.shift();
      assetActive++;
      startAsset(path);
    }
  }

  function finishAsset(path) {
    assetKnown.delete(path);
    assetActive = Math.max(0, assetActive - 1);
    if (!liveAsset()) return;
    pumpAssets();
    if (!paused) requestFrame();
  }

  function startAsset(path) {
    Promise.resolve()
      .then(async () => {
        if (!liveAsset()) return;
        try {
          parseAssetKey(path);
          const data = await load(path, session.signal);
          if (!liveAsset()) return;
          const bytes = asAssetBytes(data);
          if (supportsRootInflate(host)) {
            let rawSize = 0;
            try {
              rawSize = host.root_raw_size(path);
            } catch (err) {
              reportAsset(path, undefined, err?.message || err);
              return;
            }
            if (rawSize > 0) {
              const decoded = await inflateVirtualRoot(
                path,
                bytes,
                rawSize,
                liveAsset,
                session.signal,
              );
              if (!liveAsset() || !decoded) return;
              reportAsset(path, decoded, undefined, true);
              return;
            }
          }
          reportAsset(path, bytes, undefined, false);
        } catch (err) {
          reportAsset(path, undefined, err?.message || err);
        }
      })
      .finally(() => {
        finishAsset(path);
      });
  }

  function flushHost() {
    if (disposed || !host || flushing) return;
    flushing = true;
    try {
      const batch = drainHost(host, true);
      deliverBatch(batch, true);
    } finally {
      flushing = false;
    }
  }

  function unlockAudio() {
    if (disposed || paused || muted || !host) return;
    const Ctor = window.AudioContext || window.webkitAudioContext;
    if (!Ctor) return;
    try {
      if (!audio) {
        audio = new Ctor({ sampleRate: AUDIO_RATE });
        audioGain = audio.createGain();
        audioGain.gain.value = muted ? 0 : 1;
        audioGain.connect(audio.destination);
        listen(audio, "statechange", onAudioStateChange);
      }
      if (audio.state === "running") {
        audioTime = Math.max(audioTime, audio.currentTime);
        scheduleAudio();
      } else {
        resumeAudio();
      }
    } catch (error) {
      showError(canvas, "Audio: " + (error?.message || error));
    }
  }

  function pumpAudio() {
    cancelAudioTimer();
    if (disposed || paused || muted || !host) return;
    if (!audio || !audioGain || audio.state !== "running") return;
    if (!host.audio_active()) return;
    if (audioTime < audio.currentTime) audioTime = audio.currentTime;
    const chunkSec = AUDIO_FRAMES / AUDIO_RATE;
    const horizon = audio.currentTime + chunkSec * AUDIO_CHUNKS;
    while (audioTime < horizon) {
      if (disposed || paused || muted || !host || audio.state !== "running") return;
      const pcm = new Float32Array(AUDIO_FRAMES * 2);
      host.render_audio(pcm);
      if (disposed || paused || muted || !host || audio.state !== "running") return;
      let voiced = false;
      for (let i = 0; i < pcm.length; i++) {
        if (pcm[i] !== 0) {
          voiced = true;
          break;
        }
      }
      const start = Math.max(audio.currentTime, audioTime);
      if (voiced) {
        const buffer = audio.createBuffer(2, AUDIO_FRAMES, AUDIO_RATE);
        const left = buffer.getChannelData(0);
        const right = buffer.getChannelData(1);
        for (let i = 0; i < AUDIO_FRAMES; i++) {
          left[i] = pcm[i * 2];
          right[i] = pcm[i * 2 + 1];
        }
        const source = audio.createBufferSource();
        source.buffer = buffer;
        source.connect(audioGain);
        source.start(start);
      }
      audioTime = start + chunkSec;
    }
    const remaining = audioTime - audio.currentTime - chunkSec;
    const delayMs = Math.max(1, Math.ceil(remaining * 1000));
    audioTimer = setTimeout(pumpAudio, delayMs);
  }

  function scheduleAudio() {
    if (disposed || paused || muted || !host) {
      cancelAudioTimer();
      return;
    }
    if (!audio || !audioGain || audio.state !== "running") return;
    if (!host.audio_active()) {
      cancelAudioTimer();
      return;
    }
    pumpAudio();
  }

  function tick(stamp) {
    raf = 0;
    if (disposed || paused || !host) return;
    if (drawing) {
      queued = true;
      return;
    }
    const pacedAt = Number.isFinite(stamp) ? stamp : performance.now();
    if (!deadline.due(pacedAt)) {
      requestFrame();
      return;
    }
    drawing = true;
    queued = false;
    let again = false;
    try {
      again = !!host.frame(performance.now() / 1000);
      flushHost();
      consumeDisplayLimits();
    } catch (error) {
      if (!disposed) showError(canvas, error?.message || error);
      drawing = false;
      return;
    }
    drawing = false;
    if (disposed || paused || !host) return;
    scheduleAudio();
    if (queued || again) requestFrame();
  }

  function pageVisible() {
    const state = document.visibilityState;
    return state !== "hidden" && state !== "prerender";
  }

  function hideMotionPrompt() {
    motionPrompt?.remove();
    motionPrompt = null;
  }

  function stopMotionListen() {
    if (!motionListening) return;
    window.removeEventListener("deviceorientation", onDeviceOrientation);
    motionListening = false;
  }

  function clearMotionSample() {
    lastBeta = null;
    lastGamma = null;
    try {
      host?.clear_gravity();
    } catch {}
  }

  function denyMotion() {
    stopMotionListen();
    lastBeta = null;
    lastGamma = null;
    hideMotionPrompt();
    try {
      host?.deny_motion();
    } catch {}
  }

  function publishGravity() {
    if (disposed || paused || !host) return;
    const gravity = screenGravity(deviceGravity(lastBeta, lastGamma), screenAngle());
    try {
      if (!gravity) {
        lastBeta = null;
        lastGamma = null;
        host.deny_motion();
      } else host.set_gravity(gravity[0], gravity[1], gravity[2]);
    } catch {}
    requestFrame();
  }

  function onDeviceOrientation(event) {
    if (disposed || paused || !host || !motionListening) return;
    lastBeta = event.beta;
    lastGamma = event.gamma;
    publishGravity();
  }

  function startMotionListen() {
    if (motionListening || disposed || paused || !host) return;
    if (typeof DeviceOrientationEvent === "undefined") {
      denyMotion();
      return;
    }
    try {
      window.addEventListener("deviceorientation", onDeviceOrientation);
      motionListening = true;
    } catch {
      denyMotion();
    }
  }

  function showMotionPrompt() {
    if (motionPrompt || disposed || paused || !host) return;
    const root = canvas.parentElement || document.body;
    const panel = document.createElement("div");
    panel.dataset.mauriMotion = "";
    panel.setAttribute("role", "dialog");
    panel.setAttribute("aria-label", "Доступ к наклону устройства");
    panel.style.cssText =
      "position:absolute;left:50%;top:50%;transform:translate(-50%,-50%);width:min(310px,85%);box-sizing:border-box;z-index:5;padding:16px;border:1px solid #ffffff33;border-radius:16px;color:white;background:#101e29;box-shadow:0 8px 30px #0008;font:15px/1.4 system-ui,sans-serif;display:flex;flex-wrap:wrap;gap:10px;justify-content:center";
    const text = document.createElement("span");
    text.textContent = "Разрешить доступ к наклону устройства?";
    const allow = document.createElement("button");
    allow.type = "button";
    allow.textContent = "Разрешить наклон";
    const dismiss = document.createElement("button");
    dismiss.type = "button";
    dismiss.textContent = "Не сейчас";
    dismiss.setAttribute("aria-label", "Закрыть запрос наклона");
    for (const button of [allow, dismiss]) {
      button.style.cssText = "min-height:44px;padding:0 12px;font:inherit;border:0;border-radius:10px;color:white;background:#344551";
    }
    allow.style.background = "#ffda65";
    allow.style.color = "#10202b";
    allow.addEventListener("click", () => {
      const api = orientationPermissionApi();
      if (!api) {
        motionGranted = true;
        hideMotionPrompt();
        syncMotion();
        return;
      }
      let pending;
      try {
        pending = api.requestPermission();
      } catch {
        denyMotion();
        return;
      }
      Promise.resolve(pending).then(
        (state) => {
          if (disposed || !host) return;
          if (state === "granted") {
            motionGranted = true;
            hideMotionPrompt();
            try {
              host.clear_gravity();
            } catch {}
            syncMotion();
            requestFrame();
          } else {
            motionGranted = false;
            denyMotion();
            requestFrame();
          }
        },
        () => {
          if (disposed || !host) return;
          denyMotion();
          requestFrame();
        },
      );
    });
    dismiss.addEventListener("click", () => {
      hideMotionPrompt();
      canvas.focus();
    });
    panel.append(text, allow, dismiss);
    root.append(panel);
    motionPrompt = panel;
    allow.focus();
  }

  function syncMotion(requested = false) {
    if (disposed || !host) return;
    if (!motionWanted || paused || !pageVisible() || !windowFocused) {
      stopMotionListen();
      hideMotionPrompt();
      clearMotionSample();
      return;
    }
    if (typeof DeviceOrientationEvent === "undefined") {
      denyMotion();
      return;
    }
    const needsPermission = !!orientationPermissionApi();
    if (needsPermission && !motionGranted) {
      stopMotionListen();
      clearMotionSample();
      if (requested) showMotionPrompt();
      return;
    }
    hideMotionPrompt();
    startMotionListen();
  }

  function onScreenRotate() {
    resize();
    if (disposed || paused || !host) return;
    clearMotionSample();
    requestFrame();
  }

  listen(window, "keydown", (event) => {
    if (disposed || paused || !host || editing(event)) return;
    unlockAudio();
    modifiers(host, event);
    heldKeys.add(event.code);
    const text = event.key && event.key.length === 1 ? event.key : undefined;
    host.key(event.code, true, !!event.repeat, text);
    if (["Space", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Tab"].includes(event.code)) {
      event.preventDefault();
    }
    requestFrame();
  });
  listen(window, "keyup", (event) => {
    if (disposed || paused || !host) return;
    const wasHeld = heldKeys.delete(event.code);
    if (!wasHeld && editing(event)) return;
    modifiers(host, event);
    host.key(event.code, false, false, undefined);
    requestFrame();
  });
  listen(window, "blur", () => {
    if (disposed || !host) return;
    windowFocused = false;
    heldKeys.clear();
    host.blur();
    stopMotionListen();
    hideMotionPrompt();
    clearMotionSample();
    if (!paused) requestFrame();
  });
  listen(window, "focus", () => {
    if (disposed || !host) return;
    windowFocused = true;
    host.focus();
    if (!paused) {
      syncMotion();
      requestFrame();
    }
  });
  listen(document, "visibilitychange", () => {
    if (disposed || !host) return;
    if (!pageVisible()) {
      heldKeys.clear();
      host.blur();
      stopMotionListen();
      hideMotionPrompt();
      clearMotionSample();
    } else if (!paused) {
      if (windowFocused) host.focus();
      syncMotion();
    }
    if (!paused) requestFrame();
  });
  listen(canvas, "pointerdown", (event) => {
    if (disposed || paused || !host || event.pointerType === "touch") return;
    unlockAudio();
    canvas.focus();
    canvas.setPointerCapture?.(event.pointerId);
    modifiers(host, event);
    const [x, y] = canvasPoint(canvas, event);
    host.pointer_button(x, y, event.button, true);
    requestFrame();
  });
  listen(canvas, "pointermove", (event) => {
    if (disposed || paused || !host || event.pointerType === "touch") return;
    modifiers(host, event);
    const [x, y] = canvasPoint(canvas, event);
    host.pointer_moved(x, y);
    requestFrame();
  });
  listen(canvas, "pointerup", (event) => {
    if (disposed || paused || !host || event.pointerType === "touch") return;
    modifiers(host, event);
    const [x, y] = canvasPoint(canvas, event);
    host.pointer_button(x, y, event.button, false);
    requestFrame();
  });
  listen(canvas, "pointerleave", (event) => {
    if (disposed || paused || !host || event.pointerType === "touch") return;
    host.pointer_gone();
    requestFrame();
  });
  listen(canvas, "pointercancel", (event) => {
    if (disposed || paused || !host || event.pointerType === "touch") return;
    host.pointer_gone();
    requestFrame();
  });
  listen(
    canvas,
    "wheel",
    (event) => {
      if (disposed || paused || !host) return;
      modifiers(host, event);
      const unit = event.deltaMode === 1 ? "line" : event.deltaMode === 2 ? "page" : "point";
      host.scroll(-event.deltaX, -event.deltaY, unit);
      event.preventDefault();
      requestFrame();
    },
    { passive: false },
  );

  function touchPhase(type) {
    if (type === "touchstart") return "start";
    if (type === "touchmove") return "move";
    if (type === "touchend") return "end";
    return "cancel";
  }
  function onTouch(event) {
    if (disposed || paused || !host) return;
    unlockAudio();
    host.set_touch(true);
    modifiers(host, event);
    const phase = touchPhase(event.type);
    const rect = canvas.getBoundingClientRect();
    const list = event.changedTouches;
    for (let i = 0; i < list.length; i++) {
      const touch = list[i];
      host.touch(
        touch.identifier,
        phase,
        touch.clientX - rect.left,
        touch.clientY - rect.top,
        Number.isFinite(touch.force) ? touch.force : undefined,
      );
    }
    if (options.immediateTouch && host.dispatch_touches(list.length, performance.now() / 1000)) {
      flushHost();
    }
    event.preventDefault();
    requestFrame();
  }
  listen(canvas, "touchstart", onTouch, { passive: false });
  listen(canvas, "touchmove", onTouch, { passive: false });
  listen(canvas, "touchend", onTouch, { passive: false });
  listen(canvas, "touchcancel", onTouch, { passive: false });

  const observer = typeof ResizeObserver === "function" ? new ResizeObserver(resize) : null;
  observer?.observe(canvas);
  listen(window, "resize", resize);
  listen(window, "orientationchange", onScreenRotate);
  if (screen.orientation) listen(screen.orientation, "change", onScreenRotate);
  if (window.visualViewport) listen(window.visualViewport, "resize", resize);
  armDprWatch();

  hideError(canvas);
  resize();
  host.focus();
  // A native shell may already have user consent. Prepare the mixer before
  // the first input, retaining gesture-based unlock if the context suspends.
  if (options.prepareAudio === true) unlockAudio();
  requestFrame();

  return {
    mute(value) {
      if (disposed || !host) return;
      muted = !!value;
      host.mute(muted);
      if (audioGain) audioGain.gain.value = muted ? 0 : 1;
      if (muted) {
        cancelAudioTimer();
        suspendAudio();
      } else if (!paused) {
        if (audio) {
          if (audio.state === "running") {
            audioTime = audio.currentTime;
            scheduleAudio();
          } else {
            resumeAudio();
          }
        }
        requestFrame();
      }
    },
    pause() {
      if (disposed || !host) return;
      paused = !paused;
      host.set_paused(paused);
      if (paused) {
        if (raf) cancelAnimationFrame(raf);
        raf = 0;
        cancelAudioTimer();
        heldKeys.clear();
        stopMotionListen();
        hideMotionPrompt();
        clearMotionSample();
        suspendAudio();
      } else {
        if (!muted && audio) {
          if (audio.state === "running") {
            audioTime = audio.currentTime;
            scheduleAudio();
          } else {
            resumeAudio();
          }
        }
        deadline.reset();
        syncMotion();
        requestFrame();
      }
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      try { session.abort(); } catch {}
      assetQueue.length = 0;
      assetKnown.clear();
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
      cancelAudioTimer();
      stopMotionListen();
      hideMotionPrompt();
      lastBeta = null;
      lastGamma = null;
      observer?.disconnect();
      disarmDprWatch();
      for (const [target, type, handler, opts] of listeners) {
        target.removeEventListener(type, handler, opts);
      }
      heldKeys.clear();
      if (audio) {
        const ctx = audio;
        audio = undefined;
        audioGain = undefined;
        audioResuming = false;
        void ctx.close().catch(() => {});
      }
      const dying = host;
      host = null;
      let batch = null;
      try {
        if (!flushing && dying) {
          batch = drainHost(dying, false);
        }
      } catch {} finally {
        dying?.free?.();
      }
      if (batch) {
        try {
          deliverBatch(batch, false);
        } catch {}
      }
    },
  };
}
