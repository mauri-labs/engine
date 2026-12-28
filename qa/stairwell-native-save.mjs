// bun qa/stairwell-native-save.mjs target/stairwell-playable qa/results/stairwell-native-save.json
import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { mkdtemp, readFile, realpath, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { nativeGameId } from "../tools/game-id.mjs";
import { nativeBinary } from "../tools/fixtures/mauri.mjs";

const run = promisify(execFile);
if (process.platform !== "darwin" || !process.argv[2]) throw Error("Pass a Stairwell project on macOS");
const project = await realpath(process.argv[2]);
const report = process.argv[3];
const sdk = fileURLToPath(new URL("../", import.meta.url));
const bin = nativeBinary();
const scratch = await mkdtemp(join(tmpdir(), "stairwell-native-"));
const helper = join(scratch, "key");
const gameId = await nativeGameId(project);
const slot = join(scratch, Buffer.from(gameId).toString("hex"), "slot-quick.json");
let game, closed, pid, log;

async function until(check, message, timeout = 15000) {
  const deadline = Date.now() + timeout;
  do {
    if (game.exitCode !== null || game.signalCode) throw Error("Runner closed: " + log);
    const result = await check();
    if (result) return result;
    await delay(100);
  } while (Date.now() < deadline);
  throw Error(message + "\n" + log);
}

const event = async (...args) => (await run(helper, [String(pid), ...args.map(String)])).stdout.trim();
const score = expected => until(async () => {
  const title = await event();
  return title.includes("Stairwell") && title.endsWith("·  " + expected) && title;
}, "Expected score " + expected);

async function launch() {
  log = "";
  game = spawn(bin, ["native", project], {
    detached: true, stdio: ["ignore", "ignore", "pipe"], env: { ...process.env, ENGINE_SAVE_DIR: scratch },
  });
  game.stderr.on("data", part => { log = (log + part).slice(-12000); });
  closed = new Promise((resolve, reject) => { game.once("close", resolve); game.once("error", reject); });
  pid = await until(async () => {
    const rows = (await run("ps", ["-axo", "pid=,command="])).stdout.split("\n");
    const child = rows.map(row => row.trim()).find(line =>
      line.includes("/sdk-native-player ") && line.includes(project));
    return child?.split(/\s+/, 1)[0];
  }, "mauri did not open the native player", 600000);
  return score(0);
}

async function close() {
  if (!game) return;
  if (pid) {
    try { process.kill(Number(pid)); } catch (error) { if (error.code !== "ESRCH") throw error; }
  } else if (game.exitCode === null) {
    process.kill(-game.pid);
  }
  await closed;
  pid = game = undefined;
}

async function save() {
  const previous = await stat(slot, { bigint: true }).catch(e => { if (e.code !== "ENOENT") throw e; });
  await event(96); // F5
  return until(async () => {
    try {
      const current = await stat(slot, { bigint: true });
      if (previous && current.ino === previous.ino && current.mtimeNs === previous.mtimeNs) return;
      return JSON.parse(await readFile(slot));
    } catch (e) { if (e.code !== "ENOENT") throw e; }
  }, "F5 did not replace the quick slot");
}

function pose(doc) {
  const { player, crate_body, delivered } = doc.state;
  return { player, cratePosition: crate_body.position, crateRotation: crate_body.rotation, delivered };
}
try {
  execFileSync("xcrun", ["clang", "-fobjc-arc", "-framework", "Cocoa", "-framework", "CoreGraphics",
    join(sdk, "qa/native-input.m"), "-o", helper]);
  const fresh = await launch();
  const firstPid = pid;
  await delay(400);
  // Hold D and tap E while approaching the hurdle. Continue pushing until delivery.
  const walk = event(2, 1850);
  await delay(130);
  await Promise.all([walk, event(14, 130)]);
  await event(2, 450);
  const firstTitle = await score(1);
  await delay(1800);
  const savedDoc = await save();
  assert.equal(savedDoc.game, gameId);
  assert.equal(savedDoc.scene, "scene.json");
  const saved = pose(savedDoc);
  assert.equal(saved.delivered, true);
  assert(saved.player[0] > 0 && saved.cratePosition[0] >= 4);
  await close();

  const restarted = await launch();
  assert.notEqual(pid, firstPid);
  await event(53); // Escape pauses the fresh game, allowing an exact comparison before its next tick.
  await event(101); // F9
  const restoredTitle = await score(1);
  const restoredDoc = await save();
  assert.deepEqual(restoredDoc, savedDoc);
  const restored = pose(restoredDoc);
  await event(53); // Resume the restored checkpoint.

  await event(0, 400); // A moves away from the delivered crate.
  const continuedDoc = await save();
  assert(continuedDoc.tick > restoredDoc.tick);
  const continued = pose(continuedDoc);
  assert(continued.player[0] < restored.player[0] - 0.3);
  assert(continued.cratePosition[0] >= 4 && continued.delivered);
  const finalTitle = await score(1);
  const result = { platform: "macOS", method: "Two independent native mauri launches with isolated disk storage and PID-targeted keyboard events",
    titles: [fresh, firstTitle, restarted, restoredTitle, finalTitle], scene: savedDoc.scene,
    savedTick: savedDoc.tick, restoredTick: restoredDoc.tick, continuedTick: continuedDoc.tick,
    exactDocumentMatchBeforeFirstTick: true, saved, restored, continued };
  if (report) await writeFile(report, JSON.stringify(result, null, 2) + "\n");
  console.log(JSON.stringify(result));
} finally {
  await close();
  await rm(scratch, { recursive: true, force: true });
}
