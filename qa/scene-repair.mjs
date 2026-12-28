/**
 * Rust CLI/MCP scene_inspect → scene_apply → stale reject → scene_undo on the
 * second classic 3D game (examples/puzzle, after arcade in GUIDE.ru.md).
 *
 * Fresh temp copy of scene.json only (no project source mutation).
 * Run: bun test --isolate qa/scene-repair.mjs
 */
import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFile, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { nativeBinary } from "../tools/fixtures/mauri.mjs";

const repo = fileURLToPath(new URL("..", import.meta.url));
const bin = nativeBinary();

/** Second shipped 3D example after arcade (GUIDE.ru.md). */
export const PROJECT_REL = "examples/puzzle";
export const SCENE_REL = "scene.json";
export const TARGET_ID = "crate--1";
export const EXPECTED_POSITION = Object.freeze([-1, 0.39, 0]);
/** Displaced crate: off the board and floating — realistic bad transform. */
export const WRONG_POSITION = Object.freeze([3.5, 2.1, 4]);

const sourceScene = join(repo, PROJECT_REL, SCENE_REL);

export function runMauri(root, args, input) {
  return spawnSync(bin, args, {
    cwd: root,
    input,
    encoding: "utf8",
    timeout: 30000,
    maxBuffer: 8 * 1024 * 1024,
  });
}

export function parseOk(result) {
  assert.equal(result.status, 0, result.stderr || result.stdout);
  return JSON.parse(result.stdout.trim());
}

/** Same RPC shape as qa/zone-trip.mjs. */
export function mcpCall(root, name, args = {}) {
  const result = runMauri(
    root,
    ["mcp", root],
    JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "tools/call",
      params: { name, arguments: args },
    }) + "\n",
  );
  assert.equal(result.status, 0, result.stderr);
  const reply = JSON.parse(result.stdout.trim().split("\n").at(-1));
  assert.equal(reply.id, 1);
  return reply;
}

export function mcpOk(reply) {
  assert.ok(!reply.result?.isError, reply.result?.content?.[0]?.text);
  return JSON.parse(reply.result.content[0].text);
}

export function mcpErrorText(reply) {
  assert.equal(reply.result?.isError, true);
  return reply.result.content[0].text;
}

export function callTool(root, name, args = {}) {
  return parseOk(
    runMauri(root, ["call", name, root, JSON.stringify(args)]),
  );
}

/**
 * Isolated workspace: copy puzzle scene.json only, then plant a wrong
 * transform on TARGET_ID. Returns paths and the broken file bytes.
 */
export async function stageBrokenPuzzle(t) {
  const root = await mkdtemp(join(tmpdir(), "scene-repair-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  await copyFile(sourceScene, join(root, SCENE_REL));
  const good = JSON.parse(await readFile(join(root, SCENE_REL), "utf8"));
  const entity = good.entities.find((e) => e.id === TARGET_ID);
  assert.ok(entity, "puzzle scene must include " + TARGET_ID);
  assert.deepEqual(entity.position, [...EXPECTED_POSITION]);
  entity.position = [...WRONG_POSITION];
  const brokenText = JSON.stringify(good, null, 2) + "\n";
  await writeFile(join(root, SCENE_REL), brokenText);
  return {
    root,
    brokenText,
    brokenBytes: Buffer.from(brokenText),
  };
}

/** Spatial inspect: offender sits inside the wrong-position AABB. */
export function wrongArea() {
  const [x, y, z] = WRONG_POSITION;
  return {
    min: [x - 0.05, y - 0.05, z - 0.05],
    max: [x + 0.05, y + 0.05, z + 0.05],
  };
}

export function repairArgs(expectedRevision) {
  return {
    expectedRevision,
    operations: [
      {
        op: "patch",
        id: TARGET_ID,
        values: { position: [...EXPECTED_POSITION] },
      },
    ],
  };
}

test("CLI inspect finds displaced crate; repair, stale reject, undo restore bytes", async (t) => {
  const { root, brokenBytes } = await stageBrokenPuzzle(t);

  const byId = callTool(root, "scene_inspect", { id: TARGET_ID });
  assert.deepEqual(byId.entity.position, [...WRONG_POSITION]);
  assert.match(byId.revision, /^[a-f0-9]{64}$/);

  const area = callTool(root, "scene_inspect", {
    area: wrongArea(),
    limit: 5,
  });
  assert.ok(
    area.matches.some((m) => m.id === TARGET_ID),
    "area inspect must hit the displaced crate",
  );
  assert.equal(area.revision, byId.revision);

  const repaired = callTool(root, "scene_apply", repairArgs(byId.revision));
  assert.match(repaired.checkpoint, /^[a-f0-9]{64}$/);
  assert.notEqual(repaired.revision, byId.revision);
  const after = callTool(root, "scene_inspect", { id: TARGET_ID });
  assert.deepEqual(after.entity.position, [...EXPECTED_POSITION]);
  assert.equal(after.revision, repaired.revision);

  const repairedBytes = await readFile(join(root, SCENE_REL));
  const stale = runMauri(root, [
    "call",
    "scene_apply",
    root,
    JSON.stringify(repairArgs(byId.revision)),
  ]);
  assert.notEqual(stale.status, 0);
  assert.match(stale.stderr, /Revision conflict/i);
  assert.ok(
    repairedBytes.equals(await readFile(join(root, SCENE_REL))),
    "stale apply must leave repaired scene bytes unchanged",
  );
  assert.deepEqual(
    callTool(root, "scene_inspect", { id: TARGET_ID }).entity.position,
    [...EXPECTED_POSITION],
  );

  const undone = callTool(root, "scene_undo", {
    checkpoint: repaired.checkpoint,
  });
  assert.match(undone.checkpoint, /^[a-f0-9]{64}$/);
  assert.ok(
    brokenBytes.equals(await readFile(join(root, SCENE_REL))),
    "undo must restore exact pre-repair scene bytes",
  );
  assert.deepEqual(
    callTool(root, "scene_inspect", { id: TARGET_ID }).entity.position,
    [...WRONG_POSITION],
  );
});

test("MCP inspect, repair, stale revision, undo match CLI contract", async (t) => {
  const { root, brokenBytes } = await stageBrokenPuzzle(t);

  const inspected = mcpOk(mcpCall(root, "scene_inspect", { id: TARGET_ID }));
  assert.deepEqual(inspected.entity.position, [...WRONG_POSITION]);

  const hit = mcpOk(
    mcpCall(root, "scene_inspect", { area: wrongArea(), limit: 3 }),
  );
  assert.ok(hit.matches.some((m) => m.id === TARGET_ID));

  const applied = mcpOk(
    mcpCall(root, "scene_apply", repairArgs(inspected.revision)),
  );
  assert.match(applied.checkpoint, /^[a-f0-9]{64}$/);
  assert.deepEqual(
    mcpOk(mcpCall(root, "scene_inspect", { id: TARGET_ID })).entity.position,
    [...EXPECTED_POSITION],
  );

  const stale = mcpCall(root, "scene_apply", repairArgs(inspected.revision));
  assert.match(mcpErrorText(stale), /Revision conflict/i);
  assert.deepEqual(
    mcpOk(mcpCall(root, "scene_inspect", { id: TARGET_ID })).entity.position,
    [...EXPECTED_POSITION],
  );

  mcpOk(mcpCall(root, "scene_undo", { checkpoint: applied.checkpoint }));
  assert.ok(brokenBytes.equals(await readFile(join(root, SCENE_REL))));
});

test("errors: unknown entity, bad checkpoint, invalid apply JSON", async (t) => {
  const { root } = await stageBrokenPuzzle(t);
  const { revision } = callTool(root, "scene_inspect", { id: TARGET_ID });

  const missing = runMauri(root, [
    "call",
    "scene_inspect",
    root,
    JSON.stringify({ id: "no-such-crate" }),
  ]);
  assert.notEqual(missing.status, 0);
  assert.match(missing.stderr, /Unknown entity/);

  const mcpMissing = mcpCall(root, "scene_inspect", { id: "no-such-crate" });
  assert.match(mcpErrorText(mcpMissing), /Unknown entity/);

  const badUndo = runMauri(root, [
    "call",
    "scene_undo",
    root,
    JSON.stringify({ checkpoint: "0".repeat(64) }),
  ]);
  assert.notEqual(badUndo.status, 0);

  const mcpBadUndo = mcpCall(root, "scene_undo", {
    checkpoint: "not-a-checkpoint",
  });
  assert.match(
    mcpErrorText(mcpBadUndo),
    /Invalid checkpoint|ENOENT|no such file|Damaged checkpoint/i,
  );

  const badJson = runMauri(root, ["call", "scene_apply", root, "{not-json"]);
  assert.notEqual(badJson.status, 0);
  assert.match(badJson.stderr, /call expects JSON/);

  const emptyOps = runMauri(root, [
    "call",
    "scene_apply",
    root,
    JSON.stringify({ expectedRevision: revision, operations: [] }),
  ]);
  assert.notEqual(emptyOps.status, 0);
  assert.match(emptyOps.stderr, /operations|Expected revision/i);
});

test("puzzle source scene.json stays untouched", async () => {
  const before = await readFile(sourceScene);
  const doc = JSON.parse(before.toString("utf8"));
  const crate = doc.entities.find((e) => e.id === TARGET_ID);
  assert.deepEqual(crate.position, [...EXPECTED_POSITION]);
  assert.ok(before.equals(await readFile(sourceScene)));
});
