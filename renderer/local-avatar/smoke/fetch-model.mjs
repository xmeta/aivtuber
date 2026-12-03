// Fetches the smoke-test samples, pinned to upstream commits and verified by
// SHA-256. Their artwork has its own license (see docs/supply-chain.adoc section 8).
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

// The pin lives in packaging/local-profile-pins.json (shared with `aivtuber-setup local`).
const PINS = JSON.parse(readFileSync(resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "..", "packaging", "local-profile-pins.json"), "utf8"));
export const MODEL = { ...PINS.avatar, bytes: PINS.avatar.size };
// Miko © Yuki Shindo (AITuber OnAir). Test download only, under the sample's own terms.
export const MESH_MODEL = { ...PINS.avatar_mesh_smoke, bytes: PINS.avatar_mesh_smoke.size };
export const INOCHI_MODEL = { ...PINS.avatar_inochi_smoke, bytes: PINS.avatar_inochi_smoke.size };

const here = dirname(fileURLToPath(import.meta.url));
export const DEFAULT_MODEL_PATH = resolve(here, ".cache", "VRM1_Constraint_Twist_Sample.vrm");
export const DEFAULT_MESH_MODEL_PATH = resolve(here, ".cache", MESH_MODEL.file);
export const DEFAULT_INOCHI_MODEL_PATH = resolve(here, ".cache", INOCHI_MODEL.file);

const sha256 = (buf) => createHash("sha256").update(buf).digest("hex");

/// Returns the path of the verified model, downloading it if needed.
export async function ensureModel(dest = DEFAULT_MODEL_PATH, model = MODEL) {
  if (existsSync(dest) && sha256(readFileSync(dest)) === model.sha256) return dest;
  const response = await fetch(model.url);
  if (!response.ok) throw new Error(`model download failed: HTTP ${response.status}`);
  const buf = Buffer.from(await response.arrayBuffer());
  const actual = sha256(buf);
  if (buf.length !== model.bytes || actual !== model.sha256) {
    throw new Error(`model checksum mismatch: expected ${model.sha256}, got ${actual} (${buf.length} bytes)`);
  }
  mkdirSync(dirname(dest), { recursive: true });
  writeFileSync(`${dest}.part`, buf);
  renameSync(`${dest}.part`, dest);
  return dest;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  console.log(await ensureModel(process.argv[2] ? resolve(process.argv[2]) : DEFAULT_MODEL_PATH));
}
