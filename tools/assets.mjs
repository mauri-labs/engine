import { writeFile, readFile, mkdtemp, rm, realpath, readdir } from "node:fs/promises";
import {
  basename,
  dirname,
  extname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from "node:path";
import { fileURLToPath } from "node:url";
import { tmpdir } from "node:os";
import { createHash } from "node:crypto";
import { exists, inside, projectPath, run } from "./files.mjs";
import { commitFiles } from "./file-transaction.mjs";
import { preflightModelReimport } from "./asset-clips.mjs";

import { cookGLB, cookVersion } from "./cook.mjs";
const hash = (data) => createHash("sha256").update(data).digest("hex");
const projectRel = (path) => path.split(sep).join("/");
const lodSibling = (assetRel) => assetRel.replace(/\.glb$/i, ".lod1.glb");

async function snapProjectFile(root, rel) {
  const abs = await projectPath(root, rel);
  if (!(await exists(abs))) return null;
  return readFile(abs);
}

function requireReceiptAsset(asset) {
  if (typeof asset !== "string" || !asset || asset.includes("\0"))
    throw Error("Malformed import receipt asset path");
  const path = projectRel(asset);
  if (
    isAbsolute(path) ||
    path.includes("\\") ||
    /[:?#%]/.test(path) ||
    !path.toLowerCase().endsWith(".glb") ||
    path === ".." ||
    path.startsWith("../")
  )
    throw Error("Unsafe import receipt asset path");
  return path;
}

async function loadImportReceipt(root, receiptRel) {
  const abs = await projectPath(root, receiptRel);
  if (!(await exists(abs))) return null;
  let doc;
  try {
    doc = JSON.parse(await readFile(abs, "utf8"));
  } catch {
    throw Error("Malformed import receipt");
  }
  if (!doc || typeof doc !== "object" || Array.isArray(doc))
    throw Error("Malformed import receipt");
  return doc;
}

async function assertAssetUnclaimed(root, assetRel, id) {
  const folder = await projectPath(root, ".engine-imports");
  if (!(await exists(folder))) return;
  for (const file of (await readdir(folder)).sort()) {
    if (extname(file) !== ".json") continue;
    const otherId = basename(file, ".json");
    if (otherId === id) continue;
    let doc;
    try {
      doc = JSON.parse(
        await readFile(await projectPath(root, ".engine-imports/" + file), "utf8"),
      );
    } catch {
      continue;
    }
    if (!doc || typeof doc !== "object" || Array.isArray(doc)) continue;
    if (typeof doc.asset !== "string") continue;
    let claimed;
    try {
      claimed = requireReceiptAsset(doc.asset);
    } catch {
      continue;
    }
    if (claimed === assetRel) {
      const owner =
        typeof doc.id === "string" && doc.id ? doc.id : otherId;
      throw Error("Asset path claimed by import id " + owner);
    }
  }
}
const padded = (n) => Math.ceil(n / 4) * 4;
const pythonScript = fileURLToPath(
  new URL("./export-blend.py", import.meta.url),
);
const blenderDefault = "/Applications/Blender.app/Contents/MacOS/Blender";

// Collapse buffers and external images into a single portable GLB before deployment.
export async function packModel(filename) {
  const source = await readFile(filename);
  const folder = await realpath(dirname(filename));
  const dependencies = new Map([[filename, hash(source)]]);
  let doc, binary;
  if (extname(filename).toLowerCase() === ".glb") {
    if (
      source.length < 20 ||
      source.toString("ascii", 0, 4) !== "glTF" ||
      source.readUInt32LE(4) !== 2 ||
      source.readUInt32LE(8) !== source.length
    )
      throw Error("Invalid GLB header");
    for (let at = 12; at < source.length;) {
      if (at + 8 > source.length) throw Error("Truncated GLB");
      const end = at + 8 + source.readUInt32LE(at);
      if (end > source.length || end % 4) throw Error("Invalid GLB chunk");
      const data = source.subarray(at + 8, end);
      const type = source.readUInt32LE(at + 4);
      if (type === 0x4e4f534a) doc = JSON.parse(data.toString());
      if (type === 0x004e4942) binary = data;
      at = end;
    }
  } else doc = JSON.parse(source.toString());
  if (doc?.asset?.version !== "2.0") throw Error("Expected glTF 2.0");
  const chunks = [],
    offsets = [];
  let size = 0;
  async function fetchResource(uri) {
    if (typeof uri !== "string") throw Error("Missing resource path");
    if (uri.startsWith("data:")) {
      const match = /^data:([^,]*),([\s\S]*)$/.exec(uri);
      if (!match) throw Error("Invalid data URI");
      return match[1].endsWith(";base64")
        ? Buffer.from(match[2], "base64")
        : Buffer.from(decodeURIComponent(match[2]));
    }
    if (/^[a-z]+:|^\/|^\\/i.test(uri))
      throw Error("Only relative model dependencies are supported");
    const path = await realpath(resolve(folder, decodeURIComponent(uri)));
    if (!inside(folder, path))
      throw Error("Model dependency leaves source directory");
    const data = await readFile(path);
    dependencies.set(path, hash(data));
    return data;
  }
  function append(data) {
    const start = size;
    chunks.push(data, Buffer.alloc(padded(data.length) - data.length));
    size += padded(data.length);
    return start;
  }
  for (const [i, b] of (doc.buffers || []).entries()) {
    const bytes =
      b.uri === undefined && i === 0 ? binary : await fetchResource(b.uri);
    if (
      !bytes ||
      !Number.isSafeInteger(b.byteLength) ||
      b.byteLength < 0 ||
      bytes.length < b.byteLength
    )
      throw Error("Invalid glTF buffer");
    offsets.push(append(bytes.subarray(0, b.byteLength)));
  }
  for (const v of doc.bufferViews || []) {
    const off = v.byteOffset || 0;
    if (
      !doc.buffers?.[v.buffer] ||
      off < 0 ||
      v.byteLength < 0 ||
      off + v.byteLength > doc.buffers[v.buffer].byteLength
    )
      throw Error("Invalid glTF bufferView");
    v.byteOffset = offsets[v.buffer] + off;
    v.buffer = 0;
  }
  for (const img of doc.images || []) {
    if (img.uri === undefined) continue;
    const bytes = await fetchResource(img.uri);
    const mime =
      img.mimeType ||
      /^data:([^;,]+)/.exec(img.uri)?.[1] ||
      {
        ".png": "image/png",
        ".jpg": "image/jpeg",
        ".jpeg": "image/jpeg",
        ".webp": "image/webp",
        ".ktx2": "image/ktx2",
      }[extname(img.uri).toLowerCase()];
    if (!mime) throw Error("Unknown image format: " + img.uri);
    doc.bufferViews ??= [];
    img.bufferView =
      doc.bufferViews.push({
        buffer: 0,
        byteOffset: append(bytes),
        byteLength: bytes.length,
      }) - 1;
    img.mimeType = mime;
    delete img.uri;
  }
  // Compressed extension buffers use their own offsets and streams.
  if (
    (doc.bufferViews || []).some(
      (v) =>
        v.extensions?.EXT_meshopt_compression ||
        v.extensions?.KHR_meshopt_compression,
    )
  )
    throw Error("Meshopt-compressed GLB import is not supported");
  if (size) doc.buffers = [{ byteLength: size }];
  else delete doc.buffers;
  const json = Buffer.from(JSON.stringify(doc));
  const jsonSize = padded(json.length);
  const out = Buffer.alloc(20 + jsonSize + (size ? 8 + size : 0));
  out.write("glTF");
  out.writeUInt32LE(2, 4);
  out.writeUInt32LE(out.length, 8);
  out.writeUInt32LE(jsonSize, 12);
  out.writeUInt32LE(0x4e4f534a, 16);
  out.fill(0x20, 20, 20 + jsonSize);
  json.copy(out, 20);
  if (size) {
    const at = 20 + jsonSize;
    out.writeUInt32LE(size, at);
    out.writeUInt32LE(0x004e4942, at + 4);
    Buffer.concat(chunks).copy(out, at + 8);
  }
  return { out, dependencies };
}

export async function importAsset(
  root,
  filename,
  name,
  {
    saveReceipt = true,
    lod,
    preview = false,
    asset: assetPath,
    importId,
    settings,
  } = {},
) {
  root = await realpath(root);
  filename = await realpath(filename);
  const ext = extname(filename).toLowerCase();
  if (![".blend", ".glb", ".gltf", ".sculta"].includes(ext))
    throw Error("Supported asset sources: .blend .glb .gltf .sculta");
  name = name || basename(filename, ext);
  if (!/^[a-zA-Z0-9_-]+$/.test(name))
    throw Error("Asset name must use letters, digits, - or _");
  const id = importId ?? name;
  if (!/^[a-zA-Z0-9_-]+$/.test(id))
    throw Error("Import id must use letters, digits, - or _");
  const receiptRel = ".engine-imports/" + id + ".json";
  // Receipt is source-of-truth for the current destination before defaulting.
  const previous = saveReceipt
    ? await loadImportReceipt(root, receiptRel)
    : null;
  const assetRel =
    assetPath !== undefined
      ? projectRel(assetPath)
      : previous
        ? requireReceiptAsset(previous.asset)
        : projectRel("assets/" + name + ".glb");
  const dest = await projectPath(root, assetRel);
  await assertAssetUnclaimed(root, assetRel, id);
  if (preview && ext !== ".sculta") throw Error("Model preview requires a .sculta recipe");
  let model, scratch, generator, previewPng;
  try {
    if (ext === ".sculta") {
      // Only self-contained recipes can be refreshed from a single source hash.
      const source = await readFile(filename);
      scratch = await mkdtemp(join(tmpdir(), "engine-sculta-"));
      const recipe = join(scratch, "source.sculta");
      const built = join(scratch, "model.glb");
      const png = join(scratch, "preview.png");
      await writeFile(recipe, source);
      const program = process.env.SCULTA || "sculta";
      try {
        const version = (await run(program, ["--version"], { quiet: true })).trim();
        generator = { name: "sculta", version, scope: "scene" };
        await run(program, [
          "eval", "--strict", "--no-fs", "--scene", "--out", built,
          ...(preview ? ["--render", png, "--size", "512"] : []), recipe,
        ], { quiet: true });
      } catch (error) {
        if (error.code === "ENOENT")
          throw Error("Install the optional Sculta CLI or set SCULTA to its executable. See docs/sculta.md.");
        throw error;
      }
      model = await packModel(built);
      model.dependencies = new Map([[filename, hash(source)]]);
      if (preview) previewPng = await readFile(png);
    } else if (ext === ".blend") {
      scratch = await mkdtemp(join(tmpdir(), "engine-blender-"));
      const built = join(scratch, "asset.glb"),
        deps = join(scratch, "deps.json");
      const blender =
        process.env.BLENDER ||
        ((await exists(blenderDefault)) ? blenderDefault : "blender");
      await run(blender, [
        "--background",
        "--disable-autoexec",
        filename,
        "--python-exit-code",
        "1",
        "--python",
        pythonScript,
        "--",
        built,
        deps,
      ]);
      model = await packModel(built);
      model.dependencies.clear();
      for (const path of [
        filename,
        ...JSON.parse(await readFile(deps, "utf8")),
      ])
        model.dependencies.set(path, hash(await readFile(path)));
    } else model = await packModel(filename);
    if (dest === filename)
      throw Error(
        "Import from a source file outside the generated destination",
      );
    const cooked = await cookGLB(model.out, { lod });
    model.out = cooked.out;
    const lodRel = cooked.low
      ? projectRel(
          previous?.lodAsset != null
            ? requireReceiptAsset(previous.lodAsset)
            : lodSibling(assetRel),
        )
      : null;
    const result = {
      cookVersion,
      metrics: cooked.metrics,
      ...(generator ? { generator } : {}),
      ...(cooked.low
        ? {
            lodAsset: lodRel,
            lodSha256: hash(cooked.low),
            lod,
          }
        : {}),
      asset: assetRel,
      bytes: model.out.length,
      sha256: hash(model.out),
    };
    const receipt = {
      version: 1,
      id,
      ...(settings !== undefined
        ? { settings }
        : previous?.settings !== undefined
          ? { settings: previous.settings }
          : {}),
      ...result,
      source: projectRel(relative(root, filename)),
      dependencies: [...model.dependencies].map(([p, sha256]) => ({
        path: projectRel(relative(root, p)),
        sha256,
      })),
    };
    const changes = [];
    const mainBefore = await snapProjectFile(root, assetRel);
    if (mainBefore === null || hash(mainBefore) !== result.sha256)
      changes.push({ path: assetRel, before: mainBefore, after: model.out });
    if (cooked.low) {
      const lodBefore = await snapProjectFile(root, lodRel);
      if (lodBefore === null || hash(lodBefore) !== result.lodSha256)
        changes.push({ path: lodRel, before: lodBefore, after: cooked.low });
    } else if (previous?.lodAsset) {
      const oldLod = projectRel(previous.lodAsset);
      const lodBefore = await snapProjectFile(root, oldLod);
      if (
        lodBefore !== null &&
        (!previous.lodSha256 || hash(lodBefore) === previous.lodSha256)
      )
        changes.push({ path: oldLod, before: lodBefore, after: null });
    }
    if (saveReceipt) {
      const receiptBefore = await snapProjectFile(root, receiptRel);
      const receiptAfter = Buffer.from(
        JSON.stringify(receipt, null, 2) + "\n",
        "utf8",
      );
      if (receiptBefore === null || !receiptBefore.equals(receiptAfter))
        changes.push({
          path: receiptRel,
          before: receiptBefore,
          after: receiptAfter,
        });
    }
    if (changes.length) {
      if (mainBefore !== null || previous != null)
        await preflightModelReimport(root, assetRel, model.out);
      await commitFiles(root, changes);
    }
    return previewPng ? { ...result, previewPng } : result;
  } finally {
    if (scratch) await rm(scratch, { recursive: true, force: true });
  }
}

export async function refreshAssets(root) {
  const folder = await projectPath(root, ".engine-imports");
  if (!(await exists(folder))) return [];
  const updated = [];
  for (const file of (await readdir(folder)).sort()) {
    if (extname(file) !== ".json") continue;
    const r = JSON.parse(
      await readFile(
        await projectPath(root, ".engine-imports/" + file),
        "utf8",
      ),
    );
    const dest = await projectPath(root, r.asset);
    let changed =
      r.cookVersion !== cookVersion ||
      !(await exists(dest)) ||
      hash(await readFile(dest)) !== r.sha256;
    if (r.lodAsset) {
      const low = await projectPath(root, r.lodAsset);
      if (!(await exists(low)) || hash(await readFile(low)) !== r.lodSha256)
        changed = true;
    }
    for (const dep of r.dependencies ?? []) {
      if (hash(await readFile(resolve(root, dep.path))) !== dep.sha256)
        changed = true;
    }
    if (changed) {
      const importId = typeof r.id === "string" && r.id ? r.id : basename(file, ".json");
      updated.push(
        await importAsset(root, resolve(root, r.source), importId, {
          lod: r.lod ?? r.settings?.lod,
          asset: projectRel(r.asset),
          importId,
          settings: r.settings,
        }),
      );
    }
  }
  return updated;
}
