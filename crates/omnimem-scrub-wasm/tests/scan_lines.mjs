// The Node half of scripts/scrub-wasm.sh --check: the same calls as
// examples/scan_lines.rs, through the .wasm.
//
// Usage: node scan_lines.mjs <module.wasm> <config.json> <file>...
import { readFileSync } from "node:fs";

const [wasmPath, configPath, ...files] = process.argv.slice(2);
const { instance } = await WebAssembly.instantiate(readFileSync(wasmPath), {});
const wasm = instance.exports;

function call(fn, bytes) {
  const ptr = bytes.length ? wasm.omm_alloc(bytes.length) : 0;
  if (bytes.length) new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  const packed = bytes === null ? fn() : fn(ptr, bytes.length);
  if (bytes.length) wasm.omm_free(ptr, bytes.length);
  return unpack(packed);
}

function unpack(packed) {
  const ptr = Number(packed >> 32n);
  const len = Number(packed & 0xffffffffn);
  const out = Buffer.from(new Uint8Array(wasm.memory.buffer, ptr, len));
  wasm.omm_free(ptr, len);
  return out;
}

const configured = JSON.parse(call(wasm.omm_configure, readFileSync(configPath)).toString());
if (!configured.ok) throw new Error(configured.error);

const chunks = [];
for (const file of files) {
  const bytes = readFileSync(file);
  let start = 0;
  for (;;) {
    let end = bytes.indexOf(0x0a, start);
    if (end === -1) end = bytes.length;
    chunks.push(call(wasm.omm_scan, bytes.subarray(start, end)), Buffer.from("\n"));
    if (end === bytes.length) break;
    start = end + 1;
  }
  chunks.push(unpack(wasm.omm_finish()), Buffer.from("\n"));
}
process.stdout.write(Buffer.concat(chunks));
