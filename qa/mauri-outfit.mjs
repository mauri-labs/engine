// Rust `mauri` binary coverage for skinned outfit packing (asset_pack_skinned).
// Usage: bun qa/mauri-outfit.mjs <absolute-mauri-binary>
import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
const {NodeIO} = createRequire(new URL("../tools/package.json",import.meta.url))("@gltf-transform/core");
import { splitSurveyor } from "./split-surveyor.mjs";

const binArg = process.argv[2];
if (!binArg || !isAbsolute(binArg)) {
  console.error("Usage: bun qa/mauri-outfit.mjs <absolute-mauri-binary>");
  process.exit(2);
}

const io = new NodeIO();
const surveyorPath = fileURLToPath(
  new URL("../examples/switchpost/assets/surveyor.glb", import.meta.url),
);
const partBytes = splitSurveyor(await readFile(surveyorPath));

function emptyPathEnv() {
  const env = { PATH: "" };
  for (const key of ["SystemRoot", "WINDIR", "HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"]) {
    if (process.env[key] !== undefined) env[key] = process.env[key];
  }
  return env;
}

function runCall(cwd, args) {
  return spawnSync(
    binArg,
    ["call", "asset_pack_skinned", ".", JSON.stringify(args)],
    {
      cwd,
      encoding: "utf8",
      env: emptyPathEnv(),
      timeout: 120_000,
      maxBuffer: 32 * 1024 * 1024,
    },
  );
}

function mcpLines(cwd, calls) {
  const input =
    calls
      .map(({ id, arguments: arguments_ }) =>
        JSON.stringify({
          jsonrpc: "2.0",
          id,
          method: "tools/call",
          params: { name: "asset_pack_skinned", arguments: arguments_ },
        }),
      )
      .join("\n") + "\n";
  return spawnSync(binArg, ["mcp", "."], {
    cwd,
    input,
    encoding: "utf8",
    env: emptyPathEnv(),
    timeout: 120_000,
    maxBuffer: 32 * 1024 * 1024,
  });
}

function parseMcp(stdout) {
  return stdout
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}

async function writeParts(cwd, specs) {
  const paths = [];
  for (const [i, spec] of specs.entries()) {
    const path = `${i}.glb`;
    await writeFile(join(cwd, path), spec.bytes);
    paths.push({ path, ...(spec.tint ? { tint: spec.tint } : {}) });
  }
  return paths;
}

async function assertPackedGlb(bytes) {
  const root = (await io.readBinary(bytes)).getRoot();
  assert.equal(root.listAnimations().length, 6);
  assert.equal(root.listSkins().length, 1);
  assert.equal(root.listMeshes().length, 1);
  const p = root.listMeshes()[0].listPrimitives()[0];
  const color = p.getAttribute("COLOR_0");
  assert.ok(color && p.getIndices());
  const used = new Set(
    Array.from(p.getIndices().getArray(), (i) => {
      const [r, g] = color.getElement(i, []);
      return r > 0 && g === 0 ? "red" : g > 0 && r === 0 ? "green" : "other";
    }),
  );
  assert.deepEqual(used, new Set(["red", "green"]));
}

async function changePart(edit) {
  const doc = await io.readBinary(partBytes[1]);
  edit(doc.getRoot());
  return [partBytes[0], await io.writeBinary(doc)];
}

const tintedParts = () => [
  { bytes: partBytes[0], tint: [1, 0, 0] },
  { bytes: partBytes[1], tint: [0, 1, 0] },
];

test("call and MCP pack matching parts with independent tints", async (t) => {
  const cwd = await mkdtemp(join(tmpdir(), "mauri-outfit-"));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const parts = await writeParts(cwd, tintedParts());

  const call = runCall(cwd, { parts, output: "cli.glb" });
  assert.equal(call.status, 0, call.stderr || call.stdout);

  const callBytes = await readFile(join(cwd, "cli.glb"));
  await assertPackedGlb(callBytes);

  const mcpRun = mcpLines(cwd, [{ id: 1, arguments: { parts, output: "mcp.glb" } }]);
  assert.equal(mcpRun.status, 0, mcpRun.stderr || mcpRun.stdout);
  const mcpMsg = parseMcp(mcpRun.stdout).find((m) => m.id === 1);
  assert.ok(mcpMsg?.result);
  assert.notEqual(mcpMsg.result.isError, true);

  const mcpBytes = await readFile(join(cwd, "mcp.glb"));
  await assertPackedGlb(mcpBytes);
  assert.deepEqual(callBytes, mcpBytes);
});

test("rejects overwrite, incompatible rig edits, and invalid tint", async (t) => {
  const cwd = await mkdtemp(join(tmpdir(), "mauri-outfit-"));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const parts = await writeParts(cwd, tintedParts());
  const args = { parts, output: "out.glb" };

  assert.equal(runCall(cwd, args).status, 0);
  const again = runCall(cwd, args);
  assert.notEqual(again.status, 0);
  assert.match(again.stderr + again.stdout, /overwrite/i);

  const mcpDup = mcpLines(cwd, [{ id: 9, arguments: args }]);
  assert.equal(mcpDup.status, 0);
  const dupMsg = parseMcp(mcpDup.stdout).find((m) => m.id === 9);
  assert.equal(dupMsg?.result?.isError, true);
  assert.match(dupMsg?.result?.content?.[0]?.text ?? "", /overwrite/i);

  const badTint = [
    { path: "0.glb", tint: [1, 0, 0] },
    { path: "1.glb", tint: [2, 0, 1] },
  ];
  const tintFail = runCall(cwd, { parts: badTint, output: "tint.glb" });
  assert.notEqual(tintFail.status, 0);
  assert.match(tintFail.stderr + tintFail.stdout, /tint/i);

  for (const [label, edit, pattern] of [
    [
      "joints",
      (r) => r.listSkins()[0].listJoints()[0].setTranslation([9, 0, 0]),
      /Incompatible|hierarchy|skin|animation/i,
    ],
    [
      "bind",
      (r) => {
        r.listSkins()[0].getInverseBindMatrices().getArray()[0] += 1;
      },
      /Incompatible|hierarchy|skin|animation/i,
    ],
    [
      "clip",
      (r) => {
        r.listAnimations()[0].listSamplers()[0].getOutput().getArray()[0] += 1;
      },
      /Incompatible|hierarchy|skin|animation/i,
    ],
  ]) {
    const alt = await mkdtemp(join(tmpdir(), `mauri-outfit-${label}-`));
    t.after(() => rm(alt, { recursive: true, force: true }));
    const edited = await changePart(edit);
    const altParts = await writeParts(alt, [
      { bytes: edited[0], tint: [1, 0, 0] },
      { bytes: edited[1], tint: [0, 1, 0] },
    ]);
    const fail = runCall(alt, { parts: altParts, output: "bad.glb" });
    assert.notEqual(fail.status, 0, label);
    assert.match(fail.stderr + fail.stdout, pattern, label);

    const mcpFail = mcpLines(alt, [
      { id: 1, arguments: { parts: altParts, output: "bad-mcp.glb" } },
    ]);
    assert.equal(mcpFail.status, 0);
    const msg = parseMcp(mcpFail.stdout).find((m) => m.id === 1);
    assert.equal(msg?.result?.isError, true, label);
    const text = msg?.result?.content?.[0]?.text ?? "";
    assert.match(text, pattern, label);
  }
});