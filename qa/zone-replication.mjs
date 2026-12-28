// Standalone QA: zone_trip capture → Protobuf View rows → createSceneReplica.
// Usage: bun qa/zone-replication.mjs CAPTURE_JSON
import test from "node:test";
import assert from "node:assert/strict";
import { readFile, mkdtemp, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { WireCodec } from "../../multiplayer-sdk/sdk/browser/match-v1.js";
import { sampleZoneTripCapture } from "./zone-trip.mjs";
import {
  MATCH,
  OWNER_CAFE,
  OWNER_DOCK,
  PUBLIC_FIELDS,
  STABLE,
  applyDecoded,
  assignIds,
  codec,
  peerReplica,
  posesEqual,
  publicPose,
  requireCapture,
  roundTripView,
  rowsFromDecodedView,
  rowsFromFrame,
  toWireRows,
} from "./zone-wire.mjs";

export { rowsFromFrame } from "./zone-wire.mjs";

/**
 * Drive two createSceneReplica peers from a zone_trip capture.
 * WireCodec carries complete allowlisted Row[] in the state View.
 */
export function checkZoneReplication(capture) {
  const doc = requireCapture(capture);
  const pier = doc.frames[0];
  const cafe = doc.frames[1];
  const { toNum } = assignIds(doc.frames);
  for (const id of STABLE) {
    if (!toNum.has(id)) throw Error("Expected stable id " + id);
  }
  if (!toNum.has("dock/post")) throw Error("Expected dock/post in capture");
  if (!toNum.has("cafe/post")) throw Error("Expected cafe/post in capture");

  const pierRows = rowsFromFrame(pier, toNum, "dock");
  const cafeRows = rowsFromFrame(cafe, toNum, "cafe");
  const guardId = toNum.get("dock/guard");
  const cupId = toNum.get("dock/cup");
  const postId = toNum.get("dock/post");
  const cafePostId = toNum.get("cafe/post");

  const enc = codec();
  const decA = codec();
  const decB = codec();

  const a = peerReplica("a", {
    localOwner: OWNER_DOCK,
    allowlist: PUBLIC_FIELDS,
  });
  const b = peerReplica("b", {
    allowlist: PUBLIC_FIELDS,
  });

  let tick = 1;
  assert.equal(
    applyDecoded(a.r, enc, decA, { rev: 1, rows: pierRows }, 0, tick++),
    true,
  );
  assert.equal(
    applyDecoded(b.r, enc, decB, { rev: 1, rows: pierRows }, 0, tick++),
    true,
  );
  assert.equal(a.r.baselineReady, true);
  assert.equal(b.r.baselineReady, true);

  const guardHandleA = a.r.get(guardId);
  const cupHandleA = a.r.get(cupId);
  assert.ok(guardHandleA);
  assert.ok(cupHandleA);
  assert.equal(guardHandleA.owner, OWNER_DOCK);
  assert.equal(Object.hasOwn(guardHandleA.properties, "secret"), false);
  assert.equal(guardHandleA.properties.id, "dock/guard");
  assert.deepEqual(
    guardHandleA.properties.position,
    pier.entities.find((e) => e.id === "dock/guard").position,
  );

  assert.equal(a.r.writeLocal(guardId, { position: [0, 0, 0] }), true);
  assert.deepEqual(a.r.get(guardId).properties.position, [0, 0, 0]);

  assert.equal(
    applyDecoded(a.r, enc, decA, { rev: 2, rows: cafeRows }, 0, tick++),
    true,
  );
  assert.equal(a.r.get(guardId), guardHandleA);
  assert.equal(a.r.get(cupId), cupHandleA);
  assert.equal(guardHandleA.owner, OWNER_CAFE);
  assert.equal(cupHandleA.owner, OWNER_CAFE);
  const ownershipById = new Map(a.ownership.map((row) => [row[0], row]));
  assert.deepEqual(ownershipById.get(guardId), [
    guardId,
    OWNER_CAFE,
    OWNER_DOCK,
  ]);
  assert.deepEqual(ownershipById.get(cupId), [cupId, OWNER_CAFE, OWNER_DOCK]);
  assert.equal(a.r.writeLocal(guardId, { position: [1, 1, 1] }), false);
  assert.equal(a.r.get(postId), undefined);
  assert.ok(a.removed.includes(postId));
  assert.ok(a.r.get(cafePostId));
  assert.notDeepEqual(guardHandleA.properties.position, [0, 0, 0]);
  assert.deepEqual(
    guardHandleA.properties.position,
    cafe.entities.find((e) => e.id === "dock/guard").position,
  );

  const late = peerReplica("late", { allowlist: PUBLIC_FIELDS });
  const lateDec = codec();
  assert.equal(
    applyDecoded(late.r, enc, lateDec, { rev: 2, rows: cafeRows }, 0, tick++),
    true,
  );
  assert.equal(late.r.get(postId), undefined);
  assert.ok(late.r.get(guardId));
  assert.equal(late.r.get(guardId).owner, OWNER_CAFE);
  assert.equal(late.r.get(guardId).properties.id, "dock/guard");

  const staleEpoch = b.r.epoch;
  const guardB = b.r.get(guardId);
  b.r.reconnect(1);
  assert.equal(b.r.baselineReady, false);
  assert.equal(
    applyDecoded(b.r, enc, decB, { rev: 9, rows: cafeRows }, staleEpoch, tick++),
    false,
  );
  assert.equal(b.r.get(guardId), guardB);
  assert.equal(guardB.owner, OWNER_DOCK);
  assert.equal(
    applyDecoded(b.r, enc, decB, { rev: 1, rows: cafeRows }, 1, tick++),
    true,
  );
  assert.equal(b.r.baselineReady, true);
  assert.equal(b.r.get(guardId), guardB);
  assert.equal(guardB.owner, OWNER_CAFE);
  assert.equal(b.r.get(postId), undefined);

  assert.equal(
    applyDecoded(a.r, enc, decA, { rev: 1, rows: pierRows }, 0, tick++),
    false,
  );

  const poseA = {
    guard: publicPose(a.r.get(guardId)),
    cup: publicPose(a.r.get(cupId)),
  };
  const poseB = {
    guard: publicPose(b.r.get(guardId)),
    cup: publicPose(b.r.get(cupId)),
  };
  const poseLate = {
    guard: publicPose(late.r.get(guardId)),
    cup: publicPose(late.r.get(cupId)),
  };
  assert.ok(posesEqual(poseA, poseB));
  assert.ok(posesEqual(poseA, poseLate));

  a.r.dispose();
  b.r.dispose();
  late.r.dispose();

  return {
    ok: true,
    stable: STABLE,
    stableHandles: true,
    removed: true,
    redacted: true,
    ownership: true,
    lateJoin: true,
    reconnect: true,
    staleEpoch: true,
    freshBaseline: true,
    equalPoses: true,
    wire: "match-v1-view",
    wireRows: true,
    entities: cafeRows.length,
    cycles: doc.cycles,
  };
}

export async function checkZoneReplicationCapture(capturePath) {
  if (typeof capturePath !== "string" || !capturePath) {
    throw Error("Expected CAPTURE_JSON path");
  }
  const text = await readFile(resolve(capturePath), "utf8");
  let doc;
  try {
    doc = JSON.parse(text);
  } catch {
    throw Error("Invalid CAPTURE_JSON");
  }
  return checkZoneReplication(doc);
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes("--test") ||
  process.execArgv.some((a) => a.startsWith("--test="));
const invokedDirectly =
  process.argv[1] &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url;

if (underTest) {
  test("sample zone_trip capture: lifecycle, ownership, late join, reconnect", () => {
    const summary = checkZoneReplication(sampleZoneTripCapture());
    assert.equal(summary.ok, true);
    assert.equal(summary.stableHandles, true);
    assert.equal(summary.removed, true);
    assert.equal(summary.redacted, true);
    assert.equal(summary.ownership, true);
    assert.equal(summary.lateJoin, true);
    assert.equal(summary.reconnect, true);
    assert.equal(summary.staleEpoch, true);
    assert.equal(summary.freshBaseline, true);
    assert.equal(summary.equalPoses, true);
    assert.equal(summary.wire, "match-v1-view");
    assert.equal(summary.wireRows, true);
    assert.deepEqual(summary.stable, STABLE);
  });

  test("rowsFromFrame and checkZoneReplication reject bad input", () => {
    assert.throws(() => checkZoneReplication(null), /capture object/);
    assert.throws(() => checkZoneReplication({ frames: [] }), /two frames/);
    assert.throws(
      () => rowsFromFrame({ entities: null }, new Map(), "dock"),
      /entities/,
    );
    assert.throws(() => rowsFromDecodedView(null), /view\.rows/);
    assert.throws(() => rowsFromDecodedView({ rows: [{ id: 1 }] }), /id\/owner/);
    assert.throws(() => rowsFromDecodedView({ rows: [{ id: 1, owner: 1 }] }), /entityId/);
    const bad = sampleZoneTripCapture();
    bad.frames[1].entities = bad.frames[1].entities.filter(
      (e) => e.id !== "dock/guard",
    );
    assert.throws(() => checkZoneReplication(bad), /dock\/guard/);
  });

  test("checkZoneReplicationCapture reads disk and rejects bad paths", async () => {
    const root = await mkdtemp(join(tmpdir(), "zone-rep-"));
    try {
      const src = join(root, "capture.json");
      await writeFile(src, JSON.stringify(sampleZoneTripCapture()));
      const summary = await checkZoneReplicationCapture(src);
      assert.equal(summary.ok, true);
      assert.equal(summary.equalPoses, true);
      assert.equal(summary.wireRows, true);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
    await assert.rejects(
      () => checkZoneReplicationCapture(""),
      /Expected CAPTURE_JSON/,
    );
    await assert.rejects(
      () =>
        checkZoneReplicationCapture(join(tmpdir(), "missing-zone-rep.json")),
      /ENOENT/,
    );
  });

  test("allowlist redacts secret; WireCodec Row[] is not JSON and omits secret", () => {
    const enc = codec();
    const dec = codec();
    const { toNum } = assignIds(sampleZoneTripCapture().frames);
    const rows = rowsFromFrame(
      sampleZoneTripCapture().frames[0],
      toNum,
      "dock",
    );
    const guard = rows.find((r) => r[2].id === "dock/guard");
    assert.equal(guard[2].secret, "dock-intent");

    const view = roundTripView(
      enc,
      dec,
      {
        rev: 1,
        epoch: 0,
        full: true,
        rows: toWireRows(rows),
      },
      1,
    );
    assert.equal(view.full, true);
    assert.equal(view.rows.length, rows.length);
    const decodedGuard = view.rows.find((r) => r.entityId === "dock/guard");
    assert.ok(decodedGuard);
    assert.equal(decodedGuard.id, guard[0]);
    assert.equal(decodedGuard.owner, OWNER_DOCK);
    assert.deepEqual([...decodedGuard.position], guard[2].position);
    assert.equal(Object.hasOwn(decodedGuard, "secret"), false);

    const rebuilt = rowsFromDecodedView(view);
    assert.equal(rebuilt.length, rows.length);
    assert.equal(rebuilt[0][0], rows[0][0]);
    const rebuiltGuard = rebuilt.find((r) => r[2].id === "dock/guard");
    assert.equal(Object.hasOwn(rebuiltGuard[2], "secret"), false);

    assert.throws(
      () =>
        enc.encode({
          type: "state",
          matchId: MATCH,
          tick: 2,
          processedAck: 2,
          view: {
            rev: 2,
            epoch: 0,
            full: true,
            rows: [{ ...toWireRows([guard])[0], secret: "dock-intent" }],
          },
        }),
      /./,
    );

    const secretPeer = peerReplica("secret", {
      allowlist: [...PUBLIC_FIELDS, "secret"],
    });
    const publicPeer = peerReplica("public", { allowlist: PUBLIC_FIELDS });
    secretPeer.r.apply({ rev: 1, rows });
    publicPeer.r.apply({ rev: 1, rows });
    const gid = toNum.get("dock/guard");
    assert.equal(secretPeer.r.get(gid).properties.secret, "dock-intent");
    assert.equal(
      Object.hasOwn(publicPeer.r.get(gid).properties, "secret"),
      false,
    );
    secretPeer.r.dispose();
    publicPeer.r.dispose();
  });
}

if (invokedDirectly && !underTest) {
  const capturePath = process.argv[2];
  if (!capturePath) {
    console.error("Usage: bun qa/zone-replication.mjs CAPTURE_JSON");
    process.exitCode = 1;
  } else {
    checkZoneReplicationCapture(capturePath)
      .then((summary) => {
        console.log(JSON.stringify(summary));
      })
      .catch((error) => {
        console.error(error.message || error);
        process.exitCode = 1;
      });
  }
}