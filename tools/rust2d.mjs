import { readFile, realpath } from "node:fs/promises";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync, brotliCompressSync } from "node:zlib";
import * as esbuild from "esbuild";
import { atomicWrite, inside, projectPath } from "./files.mjs";

const BACKENDS = new Set(["canvas", "webgl2", "webgpu"]);
const HOST_REL = "tools/rust2d-host.mjs";
const WEB2D_BACKEND = new Set([
  "web/2d/canvas.mjs",
  "web/2d/webgl2.mjs",
  "web/2d/webgpu.mjs",
]);
const HOST_FIELDS = new Set([
  "id",
  "title",
  "help",
  "width",
  "height",
  "atlasWidth",
  "atlasHeight",
  "keys",
]);
const MAX_DIM = 4096;

const toPosix = (p) => (sep === "/" ? p : p.split(sep).join("/"));

function requireInt(n, label, min, max) {
  if (!Number.isInteger(n) || n < min || n > max)
    throw Error(`Expected integer ${label} in ${min}..${max}`);
  return n;
}

function requireString(v, label) {
  if (typeof v !== "string") throw Error(`Expected string ${label}`);
  return v;
}

function escapeHtml(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

/** @param {unknown} raw */
export function validateHost(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw))
    throw Error("Expected host object");
  for (const key of Object.keys(raw)) {
    if (!HOST_FIELDS.has(key)) throw Error("Unknown host field: " + key);
  }
  const id = requireString(raw.id, "id");
  if (!id || !/^[A-Za-z0-9._-]+$/.test(id)) throw Error("Invalid host id");
  const title = requireString(raw.title, "title");
  const help = requireString(raw.help, "help");
  const width = requireInt(raw.width, "width", 1, MAX_DIM);
  const height = requireInt(raw.height, "height", 1, MAX_DIM);
  const atlasWidth = requireInt(raw.atlasWidth, "atlasWidth", 1, MAX_DIM);
  const atlasHeight = requireInt(raw.atlasHeight, "atlasHeight", 1, MAX_DIM);
  if (!raw.keys || typeof raw.keys !== "object" || Array.isArray(raw.keys))
    throw Error("Expected keys object");
  const keys = Object.create(null);
  for (const [code, action] of Object.entries(raw.keys)) {
    if (typeof code !== "string" || !code) throw Error("Invalid key code");
    if (!Number.isInteger(action) || action < 0 || action > 0xffffffff)
      throw Error("Invalid key action: " + code);
    keys[code] = action >>> 0;
  }
  return { id, title, help, width, height, atlasWidth, atlasHeight, keys };
}

// Size includes each section's id and LEB128 length. Assets live in WASM data.
function wasmSections(bytes) {
  if (!WebAssembly.validate(bytes)) throw Error("Invalid WASM module");
  const sections = { header: 8 };
  const names = ["custom","type","import","function","table","memory","global","export","start","element","code","data","dataCount","tag"];
  for (let offset = 8; offset < bytes.length;) {
    const start = offset;
    const id = bytes[offset++];
    const name = names[id] ?? String(id);
    let size = 0, shift = 0, byte;
    do {
      byte = bytes[offset++];
      size += (byte & 127) * 2 ** shift;
      shift += 7;
    } while (byte & 128);
    offset += size;
    sections[name] = (sections[name] ?? 0) + offset - start;
  }
  return sections;
}

function buildHtml(js, host) {
  const safeJs = js.replace(/<\/script/gi, "<\\/script");
  const title = escapeHtml(host.title);
  const { width: VW, height: VH } = host;
  return (
    `<!doctype html>\n` +
    `<html lang="en">\n` +
    `<head>\n` +
    `<meta charset="utf-8">\n` +
    `<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">\n` +
    `<link rel="icon" href="data:,">\n` +
    `<title>${title}</title>\n` +
    `<style>` +
    `html,body{margin:0;min-height:100%;background:#0b132b;color:#b8c4dc;font:12px/1.45 system-ui,sans-serif;` +
    `display:flex;flex-direction:column;align-items:center;justify-content:center;gap:.6rem}` +
    `#game{display:block;width:min(100vw,calc((100dvh - 5rem)*${VW}/${VH}));max-width:100vw;aspect-ratio:${VW}/${VH};` +
    `background:#0b132b;image-rendering:pixelated;touch-action:none}` +
    `#help{margin:0;padding:0 1rem 1.25rem;max-width:36rem;text-align:center}\n` +
    `</style>\n` +
    `</head>\n` +
    `<body>\n` +
    `<canvas id="game" width="${VW}" height="${VH}"></canvas>\n` +
    `<p id="help"></p>\n` +
    `<script type="module">${safeJs}</script>\n` +
    `</body>\n` +
    `</html>\n`
  );
}

async function bundleHost(rootReal, backend, wasmBytes, host) {
  const hostAbs = await projectPath(rootReal, HOST_REL);
  const wasmB64 = wasmBytes.toString("base64");

  const guardPlugin = {
    name: "rust2d-import-guard",
    setup(build) {
      build.onResolve({ filter: /^\.\/selected-renderer\.mjs$/ }, () => ({
        path: "selected", namespace:"renderer"
      }))
      build.onLoad({ filter: /.*/, namespace:"renderer" }, () => ({
        contents: 'export { '+({canvas:"createCanvas",webgl2:"createWebGL2",webgpu:"createWebGPU"})[backend]+' as makeRenderer } from "../web/2d/'+backend+'.mjs"',
        resolveDir:dirname(hostAbs)
      }))
      build.onResolve({ filter: /.*/ }, async (args) => {
        if (args.kind === "entry-point" || args.pluginData?.checked) return null;
        if (
          /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(args.path) ||
          (!args.path.startsWith("./") && !args.path.startsWith("../"))
        ) {
          return { errors: [{ text: "External or bare imports are disallowed: " + args.path }] };
        }
        const resolved = await build.resolve(args.path, {
          resolveDir: args.resolveDir,
          kind: args.kind,
          importer: args.importer,
          pluginData: { checked: true },
        });
        if (resolved.errors.length) return resolved;
        if (!resolved.path) return { errors: [{ text: "Unresolved import: " + args.path }] };
        if (!inside(rootReal, resolved.path))
          return { errors: [{ text: "Import is outside project: " + args.path }] };
        const rel = toPosix(relative(rootReal, resolved.path));
        try {
          await projectPath(rootReal, rel);
        } catch (e) {
          return { errors: [{ text: String(e?.message || e) }] };
        }
        if (rel !== HOST_REL && !WEB2D_BACKEND.has(rel)) {
          return {
            errors: [{ text: "rust2d host may only import tools/rust2d-host.mjs and web/2d backends: " + rel }],
          };
        }
        return { path: resolved.path };
      });
    },
  };

  const result = await esbuild.build({
    entryPoints: [hostAbs],
    absWorkingDir: rootReal,
    bundle: true,
    metafile:true,
    write: false,
    format: "esm",
    platform: "browser",
    target: ["es2022"],
    minify: true,
    legalComments: "none",
    logLevel: "silent",
    define: {
      __RUST2D_BACKEND__: JSON.stringify(backend),
      __RUST2D_WASM_B64__: JSON.stringify(wasmB64),
      __RUST2D_HOST__: JSON.stringify(host),
    },
    plugins: [guardPlugin],
  });

  const js = result.outputFiles[0]?.text ?? "";
  return { js, html: buildHtml(js, host), inputs:Object.keys(result.metafile.inputs) };
}

/**
 * @param {string} root Project root
 * @param {{ wasm: string; out: string; backend: string; host: string; argv?: string[] }} opts
 */
export async function buildRust2d(root, { wasm, out, backend, host, argv }) {
  if (!BACKENDS.has(backend)) throw Error("Backend must be canvas, webgl2, or webgpu");
  if (typeof wasm !== "string" || !wasm) throw Error("Expected wasm path");
  if (typeof out !== "string" || !out) throw Error("Expected out directory");
  if (typeof host !== "string" || !host) throw Error("Expected host path");

  const rootReal = await realpath(root);
  const wasmAbs = await projectPath(rootReal, wasm);
  const wasmBytes = await readFile(wasmAbs);
  const sections = wasmSections(wasmBytes);
  const wasmRel = toPosix(relative(rootReal, wasmAbs));

  const hostAbs = await projectPath(rootReal, host);
  const hostBytes = await readFile(hostAbs);
  const hostConfig = validateHost(JSON.parse(hostBytes.toString("utf8")));
  const hostRel = toPosix(relative(rootReal, hostAbs));

  const outAbs = await projectPath(rootReal, out);

  const bundled = await bundleHost(rootReal, backend, wasmBytes, hostConfig);

  const htmlRel = join(out, "index.html");
  const htmlAbs = await projectPath(rootReal, htmlRel);
  await atomicWrite(htmlAbs, bundled.html);

  const report = {
    wasm: wasmRel,
    host: hostRel,
    out: toPosix(relative(rootReal, outAbs)),
    backend,
    inputs: [...bundled.inputs, wasmRel, hostRel],
    sizes: {
      wasm: wasmBytes.length,
      host: hostBytes.length,
      sections,
      externalAssets: 0,
      gzip: gzipSync(bundled.html).length,
      brotli: brotliCompressSync(bundled.html).length,
      hostJs: Buffer.byteLength(bundled.js, "utf8") - wasmBytes.toString("base64").length,
      embeddedBase64: wasmBytes.toString("base64").length,
      html: Buffer.byteLength(bundled.html, "utf8"),
    },
    files: {
      html: toPosix(relative(rootReal, htmlAbs)),
      report: toPosix(relative(rootReal, join(outAbs, "report.json"))),
    },
  };

  const reportAbs = join(outAbs, "report.json");
  await atomicWrite(reportAbs, JSON.stringify(report, null, 2) + "\n");
  return report;
}

const __self = fileURLToPath(import.meta.url);
const isMain = process.argv[1] && resolve(process.argv[1]) === __self;

if (isMain) {
  const argv = process.argv.slice(2);
  if (argv.length !== 4) {
    console.error("Usage: bun tools/rust2d.mjs INPUT.wasm OUT_DIR canvas|webgl2|webgpu HOST.json");
    process.exit(1);
  }
  const [wasmArg, outArg, backendArg, hostArg] = argv;
  const root = await realpath(resolve(dirname(__self), ".."));
  try {
    const report = await buildRust2d(root, {
      wasm: wasmArg,
      out: outArg,
      backend: backendArg,
      host: hostArg,
      argv,
    });
    console.log(report.files.html);
  } catch (e) {
    console.error(e?.message || e);
    process.exit(1);
  }
}
