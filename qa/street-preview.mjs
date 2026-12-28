/**
 * Pack street_mesh example JSON into street.glb + street-frame.json for engine-viewer capture.
 * Usage: bun qa/street-preview.mjs INPUT_JSON OUTPUT_DIR
 * Tests:  bun test --isolate qa/street-preview.mjs
 */
import assert from "node:assert/strict";
import test from "node:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { packMeshGlb } from "../tools/mesh-glb.mjs";

/** Three authored colours indexed by street_mesh material ids (road, curb, arch). */
export const STREET_MATERIALS = Object.freeze([
  Object.freeze({ name: "road", color: Object.freeze([0.12, 0.12, 0.14, 1]) }),
  Object.freeze({ name: "curb", color: Object.freeze([0.12, 0.58, 0.52, 1]) }),
  Object.freeze({ name: "arch", color: Object.freeze([0.62, 0.48, 0.38, 1]) }),
]);

export const STREET_CAMERA = Object.freeze({
  eye: Object.freeze([-5.7, 5.6, 6.4]),
  target: Object.freeze([3.25, 1.45, 1.45]),
  ortho_height: 6.6,
});

export const STREET_LIGHTING = Object.freeze({
  direction: Object.freeze([-0.62, 0.95, 0.29]),
  shadows: true,
  ambient: 0.32,
  intensity: 2.1,
});

function finite(n) {
  return typeof n === "number" && Number.isFinite(n);
}

/** Reject non-object / missing primitives before packing. */
export function requireStreetExport(doc) {
  if (!doc || typeof doc !== "object" || Array.isArray(doc))
    throw Error("Expected street_mesh export object");
  if (!Array.isArray(doc.primitives))
    throw Error("Expected primitives array");
  if (!doc.primitives.length) throw Error("Expected non-empty primitives");
  return doc;
}

/** Primitive counts per material index plus axis-aligned bounds. */
export function summarizeStreetMesh(mesh) {
  const { primitives } = requireStreetExport(mesh);
  const materialCounts = Array(STREET_MATERIALS.length).fill(0);
  let min = [Infinity, Infinity, Infinity];
  let max = [-Infinity, -Infinity, -Infinity];
  for (const p of primitives) {
    if (!p || typeof p !== "object") throw Error("malformed primitive");
    const mat = p.material;
    if (!Number.isInteger(mat) || mat < 0 || mat >= STREET_MATERIALS.length)
      throw Error(`material index out of range: ${mat}`);
    materialCounts[mat]++;
    if (!Array.isArray(p.positions)) throw Error("malformed positions");
    for (const pos of p.positions) {
      if (!Array.isArray(pos) || pos.length !== 3 || !pos.every(finite))
        throw Error("malformed position");
      for (let c = 0; c < 3; c++) {
        min[c] = Math.min(min[c], pos[c]);
        max[c] = Math.max(max[c], pos[c]);
      }
    }
  }
  if (!min.every(finite) || !max.every(finite))
    throw Error("geometry bounds are non-finite");
  return { materialCounts, bounds: { min, max } };
}

/** Frame JSON for `engine-viewer capture` with assets resolved beside the file. */
export function streetFrame() {
  return {
    camera: {
      eye: [...STREET_CAMERA.eye],
      target: [...STREET_CAMERA.target],
      ortho_height: STREET_CAMERA.ortho_height,
    },
    lighting: {
      direction: [...STREET_LIGHTING.direction],
      shadows: STREET_LIGHTING.shadows,
      ambient: STREET_LIGHTING.ambient,
      intensity: STREET_LIGHTING.intensity,
    },
    entities: [{ id: "street", shape: "mesh", asset: "street.glb" }],
  };
}

/**
 * Convert street_mesh export → OUTPUT_DIR/street.glb + street-frame.json.
 * @returns {Promise<{ glb: string, frame: string, materialCounts: number[], bounds: {min:number[],max:number[]} }>}
 */
export async function writeStreetPreview(inputPath, outputDir) {
  if (typeof inputPath !== "string" || !inputPath)
    throw Error("Expected INPUT_JSON");
  if (typeof outputDir !== "string" || !outputDir)
    throw Error("Expected OUTPUT_DIR");
  const text = await readFile(resolve(inputPath), "utf8");
  let doc;
  try {
    doc = JSON.parse(text);
  } catch {
    throw Error("malformed INPUT_JSON");
  }
  const summary = summarizeStreetMesh(doc);
  const bytes = await packMeshGlb(
    { primitives: doc.primitives },
    STREET_MATERIALS.map((m) => ({ name: m.name, color: [...m.color] })),
  );
  const out = resolve(outputDir);
  await mkdir(out, { recursive: true });
  const glb = join(out, "street.glb");
  const frame = join(out, "street-frame.json");
  await writeFile(glb, bytes);
  await writeFile(frame, JSON.stringify(streetFrame()) + "\n");
  return { glb, frame, ...summary };
}

function samplePrimitive(material, ox = 0) {
  return {
    material,
    positions: [
      [ox, 0.25, -0.5],
      [ox + 1, 0.25, -0.5],
      [ox + 1, 0.25, 0.5],
      [ox, 0.25, 0.5],
    ],
    normals: [
      [0, 1, 0],
      [0, 1, 0],
      [0, 1, 0],
      [0, 1, 0],
    ],
    uvs: [
      [0, 0],
      [1, 0],
      [1, 1],
      [0, 1],
    ],
    indices: [0, 1, 2, 0, 2, 3],
  };
}

function sampleExport() {
  return {
    cell_size: 1,
    ground_y: 0.25,
    primitives: [
      samplePrimitive(0, 0),
      samplePrimitive(1, 1),
      samplePrimitive(2, 2),
      samplePrimitive(0, 3),
    ],
  };
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes("--test") ||
  process.execArgv.some((a) => a.startsWith("--test="));
const invokedDirectly =
  process.argv[1] &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url;

if (underTest) {
  test("writeStreetPreview packs glb, frame, and material/bounds summary", async (t) => {
    const root = await mkdtemp(join(tmpdir(), "street-preview-"));
    t.after(() => rm(root, { recursive: true, force: true }));
    const input = join(root, "street.json");
    const out = join(root, "out");
    await writeFile(input, JSON.stringify(sampleExport()));
    const summary = await writeStreetPreview(input, out);
    assert.deepEqual(summary.materialCounts, [2, 1, 1]);
    assert.deepEqual(summary.bounds.min, [0, 0.25, -0.5]);
    assert.deepEqual(summary.bounds.max, [4, 0.25, 0.5]);
    const glb = await readFile(summary.glb);
    assert.ok(glb.byteLength > 0);
    assert.equal(String.fromCharCode(glb[0], glb[1], glb[2], glb[3]), "glTF");
    const frame = JSON.parse(await readFile(summary.frame, "utf8"));
    assert.deepEqual(frame.camera, streetFrame().camera);
    assert.deepEqual(frame.lighting, streetFrame().lighting);
    assert.equal(frame.entities[0].asset, "street.glb");
  });

  test("rejects malformed input", async () => {
    assert.throws(() => requireStreetExport(null), /export object/);
    assert.throws(() => requireStreetExport({}), /primitives array/);
    assert.throws(() => requireStreetExport({ primitives: [] }), /non-empty/);
    assert.throws(
      () => summarizeStreetMesh({ primitives: [samplePrimitive(9)] }),
      /material index out of range/,
    );
    assert.throws(
      () =>
        summarizeStreetMesh({
          primitives: [{ material: 0, positions: [[NaN, 0, 0]] }],
        }),
      /malformed position/,
    );
    await assert.rejects(() => writeStreetPreview("", "out"), /INPUT_JSON/);
    await assert.rejects(
      () => writeStreetPreview("street.json", ""),
      /OUTPUT_DIR/,
    );
    const root = await mkdtemp(join(tmpdir(), "street-preview-bad-"));
    try {
      const bad = join(root, "bad.json");
      await writeFile(bad, "{not-json");
      await assert.rejects(() => writeStreetPreview(bad, root), /malformed/);
      await writeFile(bad, JSON.stringify({ primitives: [] }));
      await assert.rejects(
        () => writeStreetPreview(bad, root),
        /non-empty/,
      );
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
}

if (invokedDirectly && !underTest) {
  const input = process.argv[2];
  const output = process.argv[3];
  if (!input || !output) {
    console.error("Usage: bun qa/street-preview.mjs INPUT_JSON OUTPUT_DIR");
    process.exitCode = 1;
  } else {
    writeStreetPreview(input, output)
      .then((summary) => {
        console.log(
          JSON.stringify({
            glb: summary.glb,
            frame: summary.frame,
            materialCounts: summary.materialCounts,
            bounds: summary.bounds,
          }),
        );
      })
      .catch((error) => {
        console.error(error.message || error);
        process.exitCode = 1;
      });
  }
}
