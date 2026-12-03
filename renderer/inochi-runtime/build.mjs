// Generate the browser WASM from source after the Vite build. No network at
// runtime, no precompiled runtime binaries in git. Tools are exact-pinned.
import { execFileSync } from "node:child_process";
import { mkdirSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = dirname(fileURLToPath(import.meta.url));
const dist = resolve(root, "../local-avatar/dist");
if (!existsSync(join(dist, "index.html"))) throw new Error("build the avatar page first (bun run build)");
const out = join(dist, "inochi-runtime");
mkdirSync(out, {recursive:true});
// The native release sets Windows CRT flags; they do not apply to wasm.
const env = {...process.env, RUSTFLAGS: "", CARGO_ENCODED_RUSTFLAGS: ""};
const run = (bin, args, capture = false) => execFileSync(bin,args,{
  cwd:root,env,encoding:"utf8",stdio:capture?["ignore","pipe","inherit"]:"inherit",
});
if (run("wasm-bindgen",["--version"],true).trim() !== "wasm-bindgen 0.2.114") {
  throw new Error("install wasm-bindgen-cli 0.2.114 with --locked");
}
run("cargo",["build","--locked","--target","wasm32-unknown-unknown","--release"]);
const metadata = JSON.parse(run("cargo",["metadata","--locked","--no-deps","--format-version","1"],true));
run("wasm-bindgen",[
  join(metadata.target_directory,"wasm32-unknown-unknown","release","inochi_runtime.wasm"),
  "--target","web","--no-typescript","--out-dir",out,
]);
if (process.argv.includes("--notices")) {
  run("cargo",["about","generate","--locked","-c","about.toml","-o",join(out,"THIRD-PARTY-LICENSES.html"),
    resolve(root,"../../packaging/about.hbs")]);
}
