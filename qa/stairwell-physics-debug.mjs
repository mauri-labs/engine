// bun qa/stairwell-physics-debug.mjs target/stairwell-playable/dist [report.json]
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { serveRoots } from "./http.mjs";

const require = createRequire(new URL("../tools/package.json", import.meta.url));
const { chromium } = require("playwright-core");
const [dist = "target/stairwell-playable/dist", reportFile] = process.argv.slice(2);
const { port, server } = await serveRoots({ game: resolve(dist) });
let browser;

async function inspectGame() {
  const game = window.engine;
  const ctx = document.createElement("canvas").getContext("2d", {willReadFrequently:true});
  async function pixels() {
    const image = await createImageBitmap(await game.capture());
    ctx.canvas.width = image.width;
    ctx.canvas.height = image.height;
    ctx.drawImage(image, 0, 0);
    image.close();
    return ctx.getImageData(0, 0, ctx.canvas.width, ctx.canvas.height).data;
  }
  function compare(before, after) {
    const counts = { changed:0, collider:0, contact:0, normal:0, sweep:0 };
    for (let i = 0; i < before.length; i += 4) {
      const r = after[i], g = after[i+1], b = after[i+2];
      if (before[i] === r && before[i+1] === g && before[i+2] === b && before[i+3] === after[i+3]) continue;
      counts.changed++;
      if (r < 40 && g > 210 && b < 40) counts.collider++;
      if (r > 210 && g < 40 && b < 40) counts.contact++;
      if (r > 210 && g > 210 && b < 40) counts.normal++;
      if (r > 210 && g < 40 && b > 210) counts.sweep++;
    }
    return counts;
  }
  function playerCrate({a,b}) {
    return (a === "player" && b === "crate") || (a === "crate" && b === "player");
  }
  const step = input => game.step(1/60, input);
  for (let i = 0; i < 15; i++) step({});
  const disabledByDefault = game.physicsDebug() === null;
  const normal = await pixels();
  game.setPhysicsDebug(true);
  const colliders = game.physicsDebug().colliders.map(c => c.entity);
  const initialOverlay = compare(normal, await pixels());
  game.setPhysicsDebug(false);
  const restoredPixelsChanged = compare(normal, await pixels()).changed;
  const disabledAfterToggle = game.physicsDebug() === null;
  game.setPhysicsDebug(true);
  let push;
  for (let i = 0; i < 160; i++) {
    const frame = step({x:1, interact:i < 65});
    const snapshot = game.physicsDebug();
    const contact = snapshot.contacts.find(playerCrate);
    const sweep = snapshot.sweeps.find(playerCrate);
    const crateX = frame.entities.find(e => e.id === "crate").position[0];
    if (crateX <= 2.52 || (!sweep && !contact?.points.length)) continue;
    const support = snapshot.contacts.find(({a,b}) => a === "crate" && b === "floor");
    push = {tick:frame.tick, crateX, contact, sweep,
      crateFloorContact:support?.points[0]};
    const overlay = await pixels();
    game.setPhysicsDebug(false);
    push.pixels = compare(await pixels(), overlay);
    game.setPhysicsDebug(true);
    break;
  }
  // Keep observing with diagnostics enabled until a new push is seen, then back away.
  let reacquired = false;
  for (let i = 0; i < 40 && !reacquired; i++) {
    step({x:1});
    const snapshot = game.physicsDebug();
    reacquired = snapshot.contacts.some(playerCrate) || snapshot.sweeps.some(playerCrate);
  }
  let separated;
  for (let i = 0; i < 26; i++) separated = step({x:-1});
  const current = game.physicsDebug();
  const position = id => separated.entities.find(e => e.id === id).position;
  return {backend:game.backend(), width:ctx.canvas.width, height:ctx.canvas.height, disabledByDefault,
    colliders, initialOverlay, restoredPixelsChanged, disabledAfterToggle, push, reacquired,
    separated:{tick:separated.tick, centerDistanceX:position("crate")[0]-position("player")[0],
      contact:current.contacts.some(playerCrate), sweep:current.sweeps.some(playerCrate)}};
}
try {
  browser = await chromium.launch({ channel:"chrome", executablePath:process.env.CHROME_PATH,
    args:["--enable-unsafe-webgpu","--enable-unsafe-swiftshader"] });
  const results = [];
  for (const [renderer, backend] of [["webgpu","BrowserWebGpu"],["webgl2","Gl"]]) {
    const page = await browser.newPage({ viewport:{width:800,height:480} });
    const errors = [];
    page.on("pageerror", e => errors.push(e.message));
    await page.goto(`http://127.0.0.1:${port}/game/?paused&renderer=${renderer}`);
    await page.waitForFunction(() => window.engineError || window.engine?.stats().loadedAssets > 0);
    assert.equal(await page.evaluate(() => window.engineError), undefined);
    const result = await page.evaluate(inspectGame);
    assert.deepEqual(errors, []);
    assert.equal(result.backend, backend);
    assert(result.disabledByDefault && result.disabledAfterToggle);
    for (const id of ["player","crate","hurdle","floor"]) assert(result.colliders.includes(id), id);
    assert(result.initialOverlay.collider > 50, JSON.stringify(result.initialOverlay));
    assert.equal(result.restoredPixelsChanged, 0);
    assert(result.push, "Missing player/crate impact while advancing the crate");
    assert(result.push.crateFloorContact?.position.every(Number.isFinite), "Crate/floor manifold missing");
    assert(Math.abs(result.push.crateFloorContact.normal[1]) > 0.9);
    assert(result.push.pixels.collider > 50 && result.push.pixels.contact > 0 &&
      result.push.pixels.normal > 0, JSON.stringify(result.push));
    if (result.push.sweep) assert(result.push.pixels.sweep > 0, JSON.stringify(result.push));
    assert(result.reacquired && result.separated.centerDistanceX > 1, JSON.stringify(result));
    assert.equal(result.separated.contact, false);
    assert.equal(result.separated.sweep, false);
    results.push(result);
    await page.close();
  }
  const json = JSON.stringify({browser:browser.version(), results}, null, 2) + "\n";
  if (reportFile) await writeFile(reportFile, json);
  process.stdout.write(json);
} finally {
  await browser?.close();
  server.closeAllConnections();
  server.close();
}
