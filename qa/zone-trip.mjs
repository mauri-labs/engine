// Standalone QA for a Runtime zone_trip capture JSON.
// Usage: bun qa/zone-trip.mjs CAPTURE_JSON
import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  copyFile,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { inspectLifetimeCapture } from "../tools/lifetime-report.mjs";
import { inspectFrames } from "../tools/zone-report.mjs";
import { nativeBinary } from "../tools/fixtures/mauri.mjs";

const bin = nativeBinary();
const CAPTURE_REL = "captures/zone-trip.json";
const STABLE = ["dock/cup", "dock/guard"];
const GUARD_TRANSFER = { id: "dock/guard", from: "dock", to: "cafe" };

function runMauri(root, args, input) {
  return spawnSync(bin, args, {
    cwd: root,
    input,
    encoding: "utf8",
    timeout: 15000,
  });
}

function mcpCall(root, name, args = {}) {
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

function mcpErrorText(reply) {
  assert.equal(reply.result?.isError, true);
  return reply.result.content[0].text;
}

function frameReportCli(root, path) {
  const run = runMauri(root, [
    "call",
    "frame_report",
    root,
    JSON.stringify({ path }),
  ]);
  if (run.status !== 0) throw Error(run.stderr.trim() || "frame_report failed");
  return JSON.parse(run.stdout.trim());
}

function frameReportMcp(root, path) {
  const reply = mcpCall(root, "frame_report", { path });
  if (reply.result?.isError) throw Error(mcpErrorText(reply));
  return JSON.parse(reply.result.content[0].text);
}

function lifetimeReportCli(root, path) {
  const run = runMauri(root, [
    "call",
    "lifetime_report",
    root,
    JSON.stringify({ path }),
  ]);
  if (run.status !== 0)
    throw Error(run.stderr.trim() || "lifetime_report failed");
  return JSON.parse(run.stdout.trim());
}

function lifetimeReportMcp(root, path) {
  const reply = mcpCall(root, "lifetime_report", { path });
  if (reply.result?.isError) throw Error(mcpErrorText(reply));
  return JSON.parse(reply.result.content[0].text);
}

/** Optional physics block: guard body transfers dock → cafe on unload. */
export function sampleZoneTripPhysics() {
  return {
    before: {
      owners: ["cafe", "dock"],
      bodies: [
        {
          id: "dock/guard",
          owner: "dock",
          position: [-9.25, 0.55, 0.55],
          velocity: [0, 0, 0],
        },
      ],
    },
    after: {
      owners: ["cafe"],
      bodies: [
        {
          id: "dock/guard",
          owner: "cafe",
          position: [10.88, 0.56, 0.4],
          velocity: [0, 0, 0],
        },
      ],
    },
  };
}

/** Optional lifetime block: dock/stop_note released; cafe note retained. */
export function sampleZoneTripLifetime() {
  return {
    before: {
      owners: ["cafe", "dock"],
      resources: [
        { id: "cafe/stop_note", owner: "cafe", bytes: 48 },
        { id: "dock/stop_note", owner: "dock", bytes: 52 },
      ],
      subscriptions: [{ id: "visit", owner: "dock", event: "visit" }],
    },
    after: {
      owners: ["cafe"],
      resources: [{ id: "cafe/stop_note", owner: "cafe", bytes: 48 }],
      subscriptions: [{ id: "visit", owner: "cafe", event: "visit" }],
    },
  };
}

/** Minimal valid capture shaped like Runtime zone_trip stdout (no fixed décor counts). */
export function sampleZoneTripCapture() {
  return {
    cycles: 20,
    guards: 1,
    cups: 1,
    bodies: 2,
    entities: 7,
    staleRejected: true,
    rollback: true,
    frames: [
      {
        camera: {
          eye: [-11.8, 3.4, 5.8],
          target: [-9.4, 0.45, 0.35],
          fov: 48,
        },
        entities: [
          { id: "dock/floor", position: [-10, -0.1, 0], visible: true },
          { id: "dock/post", position: [-11.6, 0.9, 1.2], visible: true },
          { id: "dock/cleat", position: [-8.5, 0.25, -1.1], visible: true },
          { id: "dock/crate", position: [-9.2, 0.35, 1.3], visible: true },
          { id: "dock/pier", position: [-10.35, 0.08, 0.55], visible: true },
          { id: "dock/guard", position: [-9.2, 0.55, 0.4], visible: true },
          {
            id: "dock/cup",
            parent: "dock/guard",
            position: [-9, 1, 0.6],
            visible: true,
          },
        ],
      },
      {
        camera: {
          eye: [12.2, 3.1, 5.4],
          target: [10.7, 0.48, -0.32],
          fov: 48,
        },
        entities: [
          { id: "cafe/floor", position: [10, -0.1, 0], visible: true },
          { id: "cafe/post", position: [11.4, 1.15, -1.3], visible: true },
          { id: "cafe/counter", position: [9.4, 0.45, 0.2], visible: true },
          { id: "cafe/stool", position: [10.9, 0.25, 1.1], visible: true },
          { id: "dock/guard", position: [10.8, 0.55, -0.35], visible: true },
          {
            id: "dock/cup",
            parent: "dock/guard",
            position: [11, 1, -0.1],
            visible: true,
          },
        ],
      },
    ],
  };
}

function hasId(frame, id) {
  return (
    frame.visible.includes(id) ||
    frame.created.includes(id) ||
    frame.preserved.includes(id)
  );
}

/**
 * Concise deterministic summary of a frame-report for zone_trip.
 */
export function summarizeZoneTrip(report) {
  if (!report || typeof report !== "object" || Array.isArray(report))
    throw Error("Expected frame report object");
  if (!Array.isArray(report.frames) || report.frames.length < 2)
    throw Error("Expected two frames");
  const observed = report.observed || {};
  const pier = report.frames[0];
  const cafe = report.frames[1];
  const stable = STABLE.filter((id) => cafe.preserved.includes(id));
  const childParent =
    cafe.parents?.["dock/cup"] ?? pier.parents?.["dock/cup"];
  return {
    ok: report.ok === true,
    cycles: observed.cycles,
    guards: observed.guards,
    cups: observed.cups,
    staleRejected: observed.staleRejected,
    rollback: observed.rollback,
    pier: hasId(pier, "dock/pier"),
    stable,
    persistedChild:
      cafe.preserved.includes("dock/cup") &&
      (childParent === undefined || childParent === "dock/guard"),
    gone: cafe.removed.includes("dock/post"),
    added: cafe.created.includes("cafe/post"),
  };
}

/**
 * Verify zone_trip contract against a frame-report. Does not assume décor counts.
 */
export function verifyZoneTrip(report) {
  if (!report || typeof report !== "object" || Array.isArray(report))
    throw Error("Expected frame report object");
  if (report.ok !== true) throw Error("Frame analysis reported issues");
  if (!Array.isArray(report.frames) || report.frames.length !== 2)
    throw Error("Expected exactly two frames");

  const { observed } = report;
  if (!observed || typeof observed !== "object")
    throw Error("Expected observed counters");
  if (observed.cycles !== 20) throw Error("Expected cycles 20");
  if (observed.guards !== 1) throw Error("Expected guards 1");
  if (observed.cups !== 1) throw Error("Expected cups 1");
  if (observed.staleRejected !== true)
    throw Error("Expected staleRejected true");
  if (observed.rollback !== true) throw Error("Expected rollback true");

  const pier = report.frames[0];
  const cafe = report.frames[1];

  if (!hasId(pier, "dock/pier")) throw Error("Expected dock/pier in pier frame");
  for (const id of STABLE) {
    if (!hasId(pier, id)) throw Error("Expected " + id + " in pier frame");
    if (!cafe.preserved.includes(id))
      throw Error("Expected stable id " + id + " preserved into cafe");
    if (!hasId(cafe, id)) throw Error("Expected " + id + " in cafe frame");
  }

  if (!cafe.removed.includes("dock/post"))
    throw Error("Expected dock/post gone after pier unload");
  if (!cafe.created.includes("cafe/post"))
    throw Error("Expected cafe/post added in cafe");
  if (hasId(cafe, "dock/post"))
    throw Error("dock/post must not remain in cafe frame");

  const childParent =
    cafe.parents?.["dock/cup"] ?? pier.parents?.["dock/cup"];
  if (childParent !== undefined && childParent !== "dock/guard")
    throw Error("Expected dock/cup parent dock/guard");
  if (!cafe.preserved.includes("dock/cup"))
    throw Error("Expected persisted child dock/cup");

  return summarizeZoneTrip(report);
}

/**
 * Assert physics facts for a dock→cafe guard transfer. Call only when physics exists.
 */
export function verifyZoneTripPhysics(physics) {
  if (!physics || typeof physics !== "object" || Array.isArray(physics))
    throw Error("Expected physics report object");
  if (!Array.isArray(physics.transferred))
    throw Error("Expected transferred array");
  if (!Array.isArray(physics.orphaned)) throw Error("Expected orphaned array");
  if (!Array.isArray(physics.issues)) throw Error("Expected issues array");

  const guard = physics.transferred.find((row) => row.id === GUARD_TRANSFER.id);
  if (
    !guard ||
    guard.from !== GUARD_TRANSFER.from ||
    guard.to !== GUARD_TRANSFER.to
  )
    throw Error("Expected dock/guard transfer dock->cafe");
  if (physics.orphaned.length > 0) throw Error("Expected no orphaned bodies");
  if (physics.issues.length > 0) throw Error("Expected no physics issues");

  return {
    transferred: physics.transferred,
    orphaned: physics.orphaned,
    issues: physics.issues,
  };
}

/** Sum retained resource bytes by after-owner for ids present in both snapshots. */
export function retainedBytesFromSnapshots(before, after) {
  if (!before || typeof before !== "object" || Array.isArray(before))
    throw Error("Expected lifetime.before object");
  if (!after || typeof after !== "object" || Array.isArray(after))
    throw Error("Expected lifetime.after object");
  if (!Array.isArray(before.resources) || !Array.isArray(after.resources))
    throw Error("Expected resources arrays");

  const prior = new Set(before.resources.map((row) => row.id));
  const totals = new Map();
  for (const row of after.resources) {
    if (!prior.has(row.id)) continue;
    if (typeof row.bytes !== "number" || !Number.isSafeInteger(row.bytes))
      throw Error("Expected integer bytes for " + row.id);
    totals.set(row.owner, (totals.get(row.owner) ?? 0) + row.bytes);
  }
  const out = {};
  for (const owner of [...totals.keys()].sort((a, b) =>
    a.localeCompare(b, "en", { numeric: true }),
  )) {
    out[owner] = totals.get(owner);
  }
  return out;
}

/**
 * Assert lifetime facts for dock unload. Call only when lifetime captures exist.
 */
export function verifyZoneTripLifetime(report, lifetime) {
  if (!report || typeof report !== "object" || Array.isArray(report))
    throw Error("Expected lifetime report object");
  if (!lifetime || typeof lifetime !== "object" || Array.isArray(lifetime))
    throw Error("Expected lifetime snapshots");
  if (!report.released || !Array.isArray(report.released.resources))
    throw Error("Expected released.resources array");
  if (!report.released.resources.includes("dock/stop_note"))
    throw Error("Expected released dock/stop_note");
  if (!report.orphaned || typeof report.orphaned !== "object")
    throw Error("Expected orphaned object");
  if (
    (report.orphaned.resources?.length ?? 0) > 0 ||
    (report.orphaned.subscriptions?.length ?? 0) > 0
  )
    throw Error("Expected no orphaned lifetime entries");

  const expected = retainedBytesFromSnapshots(lifetime.before, lifetime.after);
  try {
    assert.deepEqual(report.retainedBytes, expected);
  } catch {
    throw Error("Expected retainedBytes from lifetime snapshots");
  }

  return {
    released: report.released.resources,
    orphaned: report.orphaned,
    retainedBytes: report.retainedBytes,
  };
}

async function stageCapture(source) {
  const root = await mkdtemp(join(tmpdir(), "zone-trip-"));
  await mkdir(join(root, "captures"), { recursive: true });
  const dest = join(root, CAPTURE_REL);
  if (typeof source === "string") {
    await copyFile(source, dest);
  } else {
    await writeFile(dest, JSON.stringify(source));
  }
  return root;
}

/**
 * Copy capture into a temp project (verbatim), run Rust call + MCP frame_report,
 * require matching analysis (incl. optional physics), verify zone_trip facts.
 * When lifetime is present, also compare lifetime_report call + MCP.
 */
export async function checkZoneTripCapture(capturePath) {
  if (typeof capturePath !== "string" || !capturePath)
    throw Error("Expected CAPTURE_JSON path");
  const root = await stageCapture(resolve(capturePath));
  try {
    const doc = JSON.parse(await readFile(join(root, CAPTURE_REL), "utf8"));
    const viaCli = frameReportCli(root, CAPTURE_REL);
    const viaMcp = frameReportMcp(root, CAPTURE_REL);
    assert.deepEqual(viaMcp.observed, viaCli.observed);
    assert.deepEqual(viaMcp.frames, viaCli.frames);
    assert.equal(viaMcp.ok, viaCli.ok);
    assert.deepEqual(viaMcp.physics, viaCli.physics);
    const staged = inspectFrames(doc);
    assert.deepEqual(staged.observed, viaCli.observed);
    assert.deepEqual(staged.frames, viaCli.frames);
    assert.equal(staged.ok, viaCli.ok);
    assert.deepEqual(staged.physics, viaCli.physics);
    if (viaCli.physics !== undefined) verifyZoneTripPhysics(viaCli.physics);

    if (doc.lifetime !== undefined) {
      const lifeCli = lifetimeReportCli(root, CAPTURE_REL);
      const lifeMcp = lifetimeReportMcp(root, CAPTURE_REL);
      assert.deepEqual(lifeMcp, lifeCli);
      const { path: _path, ...lifeFields } = lifeCli;
      assert.deepEqual(inspectLifetimeCapture(doc), lifeFields);
      verifyZoneTripLifetime(lifeCli, doc.lifetime);
    }

    return verifyZoneTrip(viaCli);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes("--test") ||
  process.execArgv.some((a) => a.startsWith("--test="));
const invokedDirectly =
  process.argv[1] &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url;

if (underTest) {
  test("positive capture: CLI and MCP frame_report match and pass zone_trip", async (t) => {
    const root = await stageCapture(sampleZoneTripCapture());
    t.after(() => rm(root, { recursive: true, force: true }));

    const viaCli = frameReportCli(root, CAPTURE_REL);
    const viaMcp = frameReportMcp(root, CAPTURE_REL);
    assert.deepEqual(viaMcp.observed, viaCli.observed);
    assert.deepEqual(viaMcp.frames, viaCli.frames);
    assert.deepEqual(viaMcp.physics, viaCli.physics);
    assert.equal(viaCli.ok, true);
    assert.equal("physics" in viaCli, false);

    const summary = verifyZoneTrip(viaCli);
    assert.deepEqual(summary, {
      ok: true,
      cycles: 20,
      guards: 1,
      cups: 1,
      staleRejected: true,
      rollback: true,
      pier: true,
      stable: ["dock/cup", "dock/guard"],
      persistedChild: true,
      gone: true,
      added: true,
    });
    assert.deepEqual(viaCli.frames[1].preserved, ["dock/cup", "dock/guard"]);
    assert.ok(viaCli.frames[1].removed.includes("dock/post"));
    assert.ok(viaCli.frames[1].created.includes("cafe/post"));
    assert.deepEqual(viaCli.frames[0].parents, { "dock/cup": "dock/guard" });
  });

  test("optional physics+lifetime: CLI/MCP/inspectFrames match and facts hold", async (t) => {
    const capture = {
      ...sampleZoneTripCapture(),
      physics: sampleZoneTripPhysics(),
      lifetime: sampleZoneTripLifetime(),
    };
    const root = await stageCapture(capture);
    t.after(() => rm(root, { recursive: true, force: true }));

    const viaCli = frameReportCli(root, CAPTURE_REL);
    const viaMcp = frameReportMcp(root, CAPTURE_REL);
    const staged = inspectFrames(capture);
    assert.deepEqual(viaMcp.physics, viaCli.physics);
    assert.deepEqual(staged.physics, viaCli.physics);
    assert.deepEqual(verifyZoneTripPhysics(viaCli.physics), {
      transferred: [GUARD_TRANSFER],
      orphaned: [],
      issues: [],
    });
    assert.equal(viaCli.ok, true);

    const lifeCli = lifetimeReportCli(root, CAPTURE_REL);
    const lifeMcp = lifetimeReportMcp(root, CAPTURE_REL);
    assert.deepEqual(lifeMcp, lifeCli);
    const { path: _path, ...lifeFields } = lifeCli;
    assert.deepEqual(inspectLifetimeCapture(capture), lifeFields);
    assert.deepEqual(verifyZoneTripLifetime(lifeCli, capture.lifetime), {
      released: ["dock/stop_note"],
      orphaned: { resources: [], subscriptions: [] },
      retainedBytes: { cafe: 48 },
    });

    const summary = await checkZoneTripCapture(join(root, CAPTURE_REL));
    assert.equal(summary.ok, true);
    assert.equal(summary.persistedChild, true);
  });

  test("tampered counters and missing stable ids fail verification", () => {
    const base = sampleZoneTripCapture();

    assert.throws(
      () => verifyZoneTrip(inspectFrames({ ...base, cycles: 19 })),
      /cycles 20/,
    );
    assert.throws(
      () =>
        verifyZoneTrip(inspectFrames({ ...base, staleRejected: false })),
      /staleRejected/,
    );
    assert.throws(
      () => verifyZoneTrip(inspectFrames({ ...base, rollback: false })),
      /rollback/,
    );

    const noPier = structuredClone(base);
    noPier.frames[0].entities = noPier.frames[0].entities.filter(
      (e) => e.id !== "dock/pier",
    );
    assert.throws(() => verifyZoneTrip(inspectFrames(noPier)), /dock\/pier/);

    const lostCup = structuredClone(base);
    lostCup.frames[1].entities = lostCup.frames[1].entities.filter(
      (e) => e.id !== "dock/cup",
    );
    assert.throws(() => verifyZoneTrip(inspectFrames(lostCup)), /dock\/cup/);

    const keptPost = structuredClone(base);
    keptPost.frames[1].entities.push({
      id: "dock/post",
      position: [0, 0, 0],
      visible: true,
    });
    assert.throws(() => verifyZoneTrip(inspectFrames(keptPost)), /dock\/post/);

    const noCafePost = structuredClone(base);
    noCafePost.frames[1].entities = noCafePost.frames[1].entities.filter(
      (e) => e.id !== "cafe/post",
    );
    assert.throws(
      () => verifyZoneTrip(inspectFrames(noCafePost)),
      /cafe\/post/,
    );
  });

  test("physics and lifetime verification errors", () => {
    assert.throws(() => verifyZoneTripPhysics(null), /physics report/);
    assert.throws(
      () =>
        verifyZoneTripPhysics({
          transferred: [{ id: "dock/guard", from: "dock", to: "dock" }],
          orphaned: [],
          issues: [],
        }),
      /dock\/guard transfer/,
    );
    assert.throws(
      () =>
        verifyZoneTripPhysics({
          transferred: [GUARD_TRANSFER],
          orphaned: ["stray"],
          issues: [],
        }),
      /orphaned bodies/,
    );
    assert.throws(
      () =>
        verifyZoneTripPhysics({
          transferred: [GUARD_TRANSFER],
          orphaned: [],
          issues: ["non-finite velocity"],
        }),
      /physics issues/,
    );

    const life = sampleZoneTripLifetime();
    const good = inspectLifetimeCapture({ lifetime: life });
    assert.deepEqual(good.retainedBytes, retainedBytesFromSnapshots(life.before, life.after));

    assert.throws(() => verifyZoneTripLifetime(null, life), /lifetime report/);
    assert.throws(
      () =>
        verifyZoneTripLifetime(
          { ...good, released: { resources: [], subscriptions: [] } },
          life,
        ),
      /released dock\/stop_note/,
    );
    assert.throws(
      () =>
        verifyZoneTripLifetime(
          {
            ...good,
            orphaned: { resources: ["leak"], subscriptions: [] },
          },
          life,
        ),
      /orphaned lifetime/,
    );
    assert.throws(
      () =>
        verifyZoneTripLifetime(
          { ...good, retainedBytes: { cafe: 1 } },
          life,
        ),
      /retainedBytes from lifetime snapshots/,
    );
  });

  test("malformed capture and CLI OPTIONS_JSON errors", async (t) => {
    assert.throws(() => inspectFrames(null), /Expected capture object/);
    assert.throws(() => inspectFrames({}), /Expected frames array/);
    assert.throws(
      () => summarizeZoneTrip({ ok: true, observed: {}, frames: [] }),
      /Expected two frames/,
    );
    assert.throws(
      () => verifyZoneTrip({ ok: false, frames: [{}, {}] }),
      /issues/,
    );

    const root = await stageCapture(sampleZoneTripCapture());
    t.after(() => rm(root, { recursive: true, force: true }));

    const bad = runMauri(root, ["call", "frame_report", root, "{not-json"]);
    assert.notEqual(bad.status, 0);
    assert.match(bad.stderr, /call expects JSON/);

    const missing = runMauri(root, ["call", "frame_report", root, "{}"]);
    assert.notEqual(missing.status, 0);
    assert.match(missing.stderr, /Missing argument path|Expected path/);

    const escape = mcpCall(root, "frame_report", { path: "../x.json" });
    assert.match(
      mcpErrorText(escape),
      /reserved project path|unsafe project path|path traversal|outside project/i,
    );

    const lifeBad = runMauri(root, [
      "call",
      "lifetime_report",
      root,
      "{not-json",
    ]);
    assert.notEqual(lifeBad.status, 0);
    assert.match(lifeBad.stderr, /call expects JSON/);

    const lifeMissing = runMauri(root, [
      "call",
      "lifetime_report",
      root,
      "{}",
    ]);
    assert.notEqual(lifeMissing.status, 0);
    assert.match(lifeMissing.stderr, /Missing argument path|Expected path/);

    const lifeEscape = mcpCall(root, "lifetime_report", {
      path: "../x.json",
    });
    assert.match(
      mcpErrorText(lifeEscape),
      /reserved project path|unsafe project path|path traversal|outside project/i,
    );
  });

  test("checkZoneTripCapture copies verbatim and rejects bad path", async () => {
    const root = await mkdtemp(join(tmpdir(), "zone-trip-src-"));
    try {
      const src = join(root, "report.json");
      await writeFile(src, JSON.stringify(sampleZoneTripCapture()));
      const summary = await checkZoneTripCapture(src);
      assert.equal(summary.ok, true);
      assert.equal(summary.cycles, 20);
      assert.equal(summary.persistedChild, true);
    } finally {
      await rm(root, { recursive: true, force: true });
    }

    await assert.rejects(
      () => checkZoneTripCapture(""),
      /Expected CAPTURE_JSON/,
    );
    await assert.rejects(
      () => checkZoneTripCapture(join(tmpdir(), "missing-zone-trip.json")),
      /ENOENT/,
    );
  });
}

if (invokedDirectly && !underTest) {
  const capturePath = process.argv[2];
  if (!capturePath) {
    console.error("Usage: bun qa/zone-trip.mjs CAPTURE_JSON");
    process.exitCode = 1;
  } else {
    checkZoneTripCapture(capturePath)
      .then((summary) => {
        console.log(JSON.stringify(summary));
      })
      .catch((error) => {
        console.error(error.message || error);
        process.exitCode = 1;
      });
  }
}
