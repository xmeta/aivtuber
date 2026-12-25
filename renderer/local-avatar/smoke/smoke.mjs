// Headless end-to-end smoke test (no GPU): the REAL Rust LocalAvatarOutput
// server (crates/app/examples/local_avatar_smoke.rs) serves the built bundle
// plus the pinned sample model; Chromium under SwiftShader loads the launch
// URL. Assertions are state-based and tolerant: software GL renders at ~9 fps
// and spring bones move pixels, so nothing here is timing- or pixel-exact.
//
//   node smoke/smoke.mjs --bin <path to local_avatar_smoke> [--dist dist] [--out smoke/out]
//
// Env: SMOKE_BROWSER_CHANNEL=msedge|chrome  use a system browser instead of
//                                           Playwright's bundled Chromium
//      SMOKE_BROWSER_EXECUTABLE=/path/to/chromium  use a specific executable
//      SMOKE_GPU=1                          do not force SwiftShader
import { spawn } from "node:child_process";
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { inflateSync } from "node:zlib";
import { chromium } from "playwright-core";
import { DEFAULT_INOCHI_MODEL_PATH, DEFAULT_MESH_MODEL_PATH, INOCHI_MODEL, MESH_MODEL, MODEL, ensureModel } from "./fetch-model.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
const arg = (name, fallback) => {
  const i = argv.indexOf(name);
  return i >= 0 ? argv[i + 1] : fallback;
};
const bin = arg("--bin");
if (!bin) throw new Error("--bin <local_avatar_smoke executable> is required");
const dist = resolve(arg("--dist", join(here, "..", "dist")));
const outDir = resolve(arg("--out", join(here, "out")));
mkdirSync(outDir, { recursive: true });

const failures = [];
const log = [];
const check = (name, ok, detail = "") => {
  log.push({ name, ok, detail });
  console.log(`${ok ? "ok  " : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
  if (!ok) failures.push(name);
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, what, timeoutMs = 30000) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const value = await fn();
    if (value) return value;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(100);
  }
}

// ---- minimal PNG decoder (8-bit RGBA, non-interlaced: what Chromium emits) --
function decodePng(buf) {
  let pos = 8;
  let ihdr = null;
  const idat = [];
  while (pos < buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.toString("latin1", pos + 4, pos + 8);
    const body = buf.subarray(pos + 8, pos + 8 + len);
    if (type === "IHDR") ihdr = body;
    else if (type === "IDAT") idat.push(body);
    pos += 12 + len;
  }
  const width = ihdr.readUInt32BE(0);
  const height = ihdr.readUInt32BE(4);
  if (ihdr[8] !== 8 || ihdr[9] !== 6 || ihdr[12] !== 0) {
    throw new Error(`unsupported PNG (depth ${ihdr[8]}, color type ${ihdr[9]}, interlace ${ihdr[12]})`);
  }
  const raw = inflateSync(Buffer.concat(idat));
  const stride = width * 4;
  const px = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    for (let x = 0; x < stride; x++) {
      const a = x >= 4 ? px[y * stride + x - 4] : 0;
      const b = y > 0 ? px[(y - 1) * stride + x] : 0;
      const c = x >= 4 && y > 0 ? px[(y - 1) * stride + x - 4] : 0;
      let v = line[x];
      if (filter === 1) v += a;
      else if (filter === 2) v += b;
      else if (filter === 3) v += (a + b) >> 1;
      else if (filter === 4) {
        const p = a + b - c;
        const pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c);
        v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      }
      px[y * stride + x] = v & 255;
    }
  }
  return { width, height, alphaAt: (x, y) => px[y * stride + x * 4 + 3] };
}

function analyze(pngBuf) {
  const { width, height, alphaAt } = decodePng(pngBuf);
  const corners = [alphaAt(0, 0), alphaAt(width - 1, 0), alphaAt(0, height - 1), alphaAt(width - 1, height - 1)];
  let middleOpaque = 0;
  for (let y = Math.floor(height * 0.3); y < Math.floor(height * 0.7); y++) {
    for (let x = Math.floor(width * 0.35); x < Math.floor(width * 0.65); x++) if (alphaAt(x, y) > 0) middleOpaque++;
  }
  return { width, height, corners, middleOpaque };
}

function avatarBounds(pngBuf) {
  const { width, height, alphaAt } = decodePng(pngBuf);
  let left = width, right = 0, top = height, bottom = 0;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      if (alphaAt(x, y) < 128) continue;
      left = Math.min(left, x);
      right = Math.max(right, x);
      top = Math.min(top, y);
      bottom = Math.max(bottom, y);
    }
  }
  return [left, right, top, bottom];
}

// ---- host process (the real Rust server) -------------------------------------
const pageDir = mkdtempSync(join(tmpdir(), "local-avatar-smoke-"));
cpSync(dist, pageDir, { recursive: true });
copyFileSync(await ensureModel(), join(pageDir, "model.vrm"));
copyFileSync(await ensureModel(DEFAULT_MESH_MODEL_PATH, MESH_MODEL), join(pageDir, "model.mavatar"));
copyFileSync(await ensureModel(DEFAULT_INOCHI_MODEL_PATH, INOCHI_MODEL), join(pageDir, "aka.inx"));
copyFileSync(join(here, "aka-profile.json"), join(pageDir, "aka.inx.json"));
writeFileSync(join(pageDir, "broken.inp"), "not a puppet");
writeFileSync(join(pageDir, "malformed.inp"), Buffer.from("TRNSRTS\0"));

const host = spawn(bin, ["--page-dir", pageDir], { stdio: ["pipe", "pipe", "inherit"] });
const replies = [];
const waiters = [];
createInterface({ input: host.stdout }).on("line", (line) => {
  const w = waiters.shift();
  if (w) w(JSON.parse(line));
  else replies.push(JSON.parse(line));
});
const nextReply = () => (replies.length ? Promise.resolve(replies.shift()) : new Promise((r) => waiters.push(r)));
const hostSend = async (line) => {
  host.stdin.write(`${line}\n`);
  return nextReply();
};
const health = async () => (await hostSend("health")).health;
const cmd = (kind, fields = {}) => JSON.stringify({ kind, generation: 1, at_ms: 0, ...fields });
const ackedAll = async () => {
  const h = await health();
  return h.sent > 0 && h.acked === h.sent ? h : null;
};

let browser;
let exitCode = 1;
try {
  const listening = await nextReply();
  const launchUrl = new URL(listening.url);
  check("host serves on loopback", launchUrl.hostname === "127.0.0.1");

  const channel = process.env.SMOKE_BROWSER_CHANNEL || undefined;
  const executablePath = process.env.SMOKE_BROWSER_EXECUTABLE || undefined;
  const gpuArgs = process.env.SMOKE_GPU === "1" ? [] : [
    "--disable-gpu", "--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader", "--ignore-gpu-blocklist",
  ];
  browser = await chromium.launch({ channel, executablePath, headless: true, args: gpuArgs });
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 }, reducedMotion: "reduce" }); // idle must not follow it (#387)
  const problems = [];
  page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
  page.on("console", (m) => {
    const text = m.text();
    if (m.type() === "error" || /Content Security Policy|Refused to/i.test(text)) problems.push(`console ${m.type()}: ${text.replace(/token=[0-9a-f]{64}/g, "token=[REDACTED]")}`);
  });

  launchUrl.searchParams.set("debug", "1");
  await page.goto(launchUrl.toString());
  const snap = () => page.evaluate(() => window.__avatarDebug?.snapshot());

  // 1. handshake: hello -> first neutral frame -> ready; host answers with reset (seq 1)
  await until(async () => (await snap())?.ready, "renderer ready");
  const first = await snap();
  check("ready arrives", first.ready === true && typeof first.epoch === "string");
  check("idle motion is on by default even with reduced motion emulated", first.idle === true, String(first.idle));
  check("epoch is a UUID", /^[0-9a-f-]{36}$/.test(first.epoch), first.epoch);
  check("model hash is the pinned SHA-256", first.modelHash === MODEL.sha256, first.modelHash);
  const h0 = await until(async () => {
    const h = await health();
    return h.state === "Ready" ? h : null;
  }, "host Ready");
  check("host reports Ready", h0.state === "Ready");
  const afterReset = await until(ackedAll, "initial reset acked");
  check("first command of the epoch (reset) acked", afterReset.sent === 1 && afterReset.acked === 1);

  // 2. transparent capture of the neutral avatar
  const neutralPng = await page.screenshot({ omitBackground: true });
  writeFileSync(join(outDir, "neutral.png"), neutralPng);
  const a = analyze(neutralPng);
  check("screenshot corners are fully transparent", a.corners.every((v) => v === 0), a.corners.join(","));
  check("avatar pixels present in the middle", a.middleOpaque > 2000, `${a.middleOpaque} non-transparent px`);

  // 3. scripted sequence; every command acked, renderer values follow
  const near = (v, want) => Math.abs(v - want) < 0.05;
  const settled = async (pred, what) => {
    await until(async () => pred(await snap()), what, 20000);
    check(what, true);
  };
  const run = async (name, line, pred) => {
    const reply = await hostSend(line);
    check(`${name}: accepted by host`, reply.event === "executed", JSON.stringify(reply));
    await until(ackedAll, `${name} acked`);
    check(`${name}: acked`, true);
    await settled(pred, `${name}: renderer values follow`);
  };
  const allZero = (s) =>
    Object.values(s.expressions).every((v) => near(v, 0)) &&
    Object.values(s.visemes).every((v) => near(v, 0)) &&
    near(s.gaze.yaw, 0) && near(s.gaze.pitch, 0);

  await run("reset", cmd("reset"), allZero);
  await run("expression joy", cmd("expression", { preset: "joy", intensity: 1 }), (s) => near(s.expressions.joy, 1));
  writeFileSync(join(outDir, "joy.png"), await page.screenshot({ omitBackground: true }));
  // Real pack presets go through the host-side mapping (#219 S4): the renderer
  // only knows its own vocabulary, so surprise_medium (intensity 0.8) must
  // arrive as `surprise` at 0.8 * moderate(0.75) = 0.6.
  await run("pack preset surprise_medium", cmd("expression", { preset: "surprise_medium", intensity: 0.8 }), (s) => near(s.expressions.surprise, 0.6));
  await run("pack gesture nod_small", cmd("gesture", { preset: "nod_small", amplitude: 1 }), () => true);
  // No renderer equivalent: never sent, never an error, counted by name.
  const beforeUnmapped = await health();
  for (const line of [cmd("gesture", { preset: "recoil_small", amplitude: 1 }), cmd("expression", { preset: "thinking_soft", intensity: 0.5 })]) {
    const reply = await hostSend(line);
    check("unsupported pack preset: accepted by host", reply.event === "executed", JSON.stringify(reply));
  }
  const afterUnmapped = await health();
  check("unsupported presets are not sent", afterUnmapped.sent === beforeUnmapped.sent, `${beforeUnmapped.sent} -> ${afterUnmapped.sent}`);
  check(
    "unsupported presets are counted by name",
    afterUnmapped.unmapped_presets?.recoil_small === 1 && afterUnmapped.unmapped_presets?.thinking_soft === 1 && afterUnmapped.dropped?.UnmappedPreset === 2,
    JSON.stringify(afterUnmapped.unmapped_presets),
  );
  await run("gaze away", cmd("gaze", { target: "away" }), (s) => Math.abs(s.gaze.yaw - 35) < 1.5 && Math.abs(s.gaze.pitch - 10) < 1.5);
  await run("viseme aa", cmd("viseme", { viseme: "aa", weight: 0.8 }), (s) => near(s.visemes.aa, 0.8));
  await run("viseme ih replaces aa", cmd("viseme", { viseme: "ih", weight: 0.5 }), (s) => near(s.visemes.ih, 0.5) && near(s.visemes.aa, 0));
  await run("viseme neutral", cmd("viseme", { viseme: "neutral", weight: 0 }), (s) => Object.values(s.visemes).every((v) => near(v, 0)));
  // The spoken line over the avatar: plain text (never markup), inside the
  // frame, one line per phrase, gone when the host clears it.
  const caption = page.locator("#caption");
  const captionIs = async (what, text) => {
    await hostSend(`caption ${text}`);
    // The host sends a caption as state, a moment after it answers here.
    await until(async () => (await caption.textContent()) === text, what);
    check(what, (await caption.isVisible()) === (text !== ""));
    await until(ackedAll, `${what} acked`);
  };
  await captionIs("caption shows the text as text", "こんにちは！<b>今日</b>も配信に来てくれてありがとう。");
  check("caption markup is not interpreted", (await caption.locator("b").count()) === 0);
  writeFileSync(join(outDir, "caption.png"), await page.screenshot({ omitBackground: true }));
  await captionIs("the longest caption is shown", "とても長い返事です。".repeat(40));
  for (const [width, height] of [[540, 960], [1280, 720]]) {
    await page.setViewportSize({ width, height });
    const box = await caption.boundingBox();
    check(`the longest caption stays in the lower half at ${width}x${height}`, box.x >= 0 && box.x + box.width <= width && box.y > height / 2 && box.y + box.height <= height, JSON.stringify(box));
    writeFileSync(join(outDir, `caption-long-${width}.png`), await page.screenshot({ omitBackground: true }));
  }
  await captionIs("an empty caption hides the box", "");
  await captionIs("caption before reset", "リセット前");
  await run("reset", cmd("reset"), allZero);
  check("reset clears the caption", !(await caption.isVisible()));
  const seqHealth = await health();
  check("no rejects, strays or protocol errors", Object.keys(seqHealth.rejected).length === 0 && seqHealth.stray_acks === 0 && seqHealth.protocol_errors === 0, JSON.stringify(seqHealth));

  // 4. restart: reload = new page = new epoch, neutral, nothing replayed
  await run("expression joy before reload", cmd("expression", { preset: "joy", intensity: 1 }), (s) => near(s.expressions.joy, 1));
  const before = await snap();
  const sentBefore = (await health()).sent;
  await page.reload();
  await until(async () => {
    const s = await snap();
    return s?.ready && s.epoch !== before.epoch ? s : null;
  }, "renderer ready after reload");
  const after = await snap();
  check("reload mints a new epoch", after.epoch !== before.epoch && typeof after.epoch === "string");
  const h1 = await until(async () => {
    const h = await health();
    return h.state === "Ready" && h.reconnects >= 1 && h.acked === h.sent ? h : null;
  }, "host Ready on the new epoch");
  await sleep(1500); // give a (wrongly) replayed command time to show up
  const settledAfter = await snap();
  check("new epoch starts neutral", allZero(settledAfter), JSON.stringify(settledAfter.expressions));
  check("only the new epoch's reset was sent (no replay)", h1.sent === sentBefore + 1 && settledAfter.lastSeq === 1, `sent ${sentBefore} -> ${h1.sent}, lastSeq ${settledAfter.lastSeq}`);
  const finalHealth = await health();
  check("no rejects, strays or protocol errors after reload", Object.keys(finalHealth.rejected).length === 0 && finalHealth.stray_acks === 0 && finalHealth.protocol_errors === 0, JSON.stringify(finalHealth));
  const postPng = await page.screenshot({ omitBackground: true });
  writeFileSync(join(outDir, "after-reload.png"), postPng);
  check("avatar still drawn after reload", analyze(postPng).middleOpaque > 2000);

  // 5. Frame the avatar in a separate preview while the live renderer is connected.
  // Keep both canvases small while they share one software renderer.
  await page.setViewportSize({ width: 640, height: 360 });
  const portrait = { width: 360, height: 480 };
  const preview = await browser.newPage({ viewport: portrait });
  preview.setDefaultTimeout(30000);
  preview.on("pageerror", (e) => problems.push(`framing pageerror: ${e.message}`));
  let previewSockets = 0;
  preview.on("websocket", () => { previewSockets++; });
  await preview.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
  });
  const previewUrl = new URL(launchUrl);
  previewUrl.searchParams.set("framing", "1");
  previewUrl.searchParams.set("idle", "0");
  await preview.goto(previewUrl.href);
  await preview.locator("#framing-tools").waitFor({ state: "visible" });
  await preview.waitForFunction(() => window.__avatarDebug?.snapshot().frame > 0);
  const copy = preview.locator("#framing-copy");
  const fallback = preview.locator("#framing-url");
  const copyUrl = async () => {
    await copy.click();
    await fallback.waitFor({ state: "visible" });
    return new URL(await fallback.inputValue());
  };
  const portraitPng = () => preview.screenshot({
    omitBackground: true,
    style: "#framing-tools { visibility: hidden } canvas { outline: none !important }",
  });
  const startBounds = avatarBounds(await portraitPng());
  await preview.mouse.move(180, 240);
  await preview.mouse.down();
  await preview.mouse.move(207, 264, { steps: 3 });
  await preview.mouse.up();
  check("framing drag moves the avatar", (await copyUrl()).searchParams.get("frameX") === "0.075");
  const canvas = preview.locator("canvas");
  await canvas.evaluate((el) => el.dispatchEvent(new WheelEvent("wheel", {
    clientX: 180, clientY: 240, deltaY: -150, cancelable: true,
  })));
  await canvas.press("ArrowRight");
  const adjusted = await copyUrl();
  check("wheel zoom and keyboard pan are copied", adjusted.searchParams.get("zoom") === "1.2523" && adjusted.searchParams.get("frameX") === "0.1189");
  check("copied URL preserves token and omits preview mode", !adjusted.searchParams.has("framing") && adjusted.searchParams.get("token") === launchUrl.searchParams.get("token"));
  check("manual URL field is selected", await fallback.evaluate((el) => el.selectionStart === 0 && el.selectionEnd === el.value.length));
  const previewBounds = avatarBounds(await portraitPng());
  check("rendered portrait avatar shifts and grows", previewBounds[1] > startBounds[1] + 18 && previewBounds[1] - previewBounds[0] > startBounds[1] - startBounds[0] + 8, `${startBounds} -> ${previewBounds}`);
  await preview.locator("#framing-reset").click();
  const resetUrl = await copyUrl();
  check("framing reset removes overrides", ["frameX", "frameY", "zoom"].every((key) => !resetUrl.searchParams.has(key)));
  check("framing preview leaves the live connection alone", previewSockets === 0 && (await snap()).epoch === after.epoch && (await health()).state === "Ready");
  await preview.close();

  await page.setViewportSize(portrait);
  await page.goto(adjusted.href);
  await until(async () => (await snap())?.ready, "framed live renderer ready");
  const framedPng = await page.screenshot({ omitBackground: true });
  const framedBounds = avatarBounds(framedPng);
  check("live URL reproduces the preview framing", framedBounds.every((value, i) => Math.abs(value - previewBounds[i]) <= 8));
  check("framed live render is transparent and hides the controls", analyze(framedPng).corners.slice(0, 2).every((v) => v === 0) && !(await page.locator("#framing-tools").isVisible()));

  // 6. Exercise the 2D engine through the same Rust host and command path.
  launchUrl.searchParams.set("model", "model.mavatar");
  await page.goto(launchUrl.toString());
  await until(async () => {
    const s = await snap();
    return s?.profile === "mesh-avatar@1" && s.ready && s.parameters.breath > 0.1;
  }, "2D avatar renders and breathes");
  check("2D archive hash and idle breathing", (await snap()).modelHash === MESH_MODEL.sha256);
  const meshPng = await page.screenshot({ omitBackground: true });
  writeFileSync(join(outDir, "mesh.png"), meshPng);
  const meshImage = analyze(meshPng);
  check("2D avatar draws on a transparent canvas", meshImage.corners.every((v) => v === 0) && meshImage.middleOpaque > 2000);
  await run("2D expression", cmd("expression", { preset: "surprise", intensity: 1 }), (s) => s.parameters.browY > 0.8);
  await run("2D vowel", cmd("viseme", { viseme: "oh", weight: 0.8 }), (s) => near(s.parameters.mouthOpen, 0.6) && near(s.parameters.mouthForm, 0.48));
  await run("2D gaze", cmd("gaze", { target: "away" }), (s) => s.parameters.gazeX > 0.9);
  await captionIs("2D avatar shows the caption", "2Dでも字幕");
  await run("2D reset", cmd("reset"), (s) => s.parameters.mouthOpen === 0 && s.parameters.browY === 0 && Math.abs(s.parameters.gazeX) < 0.1);

  // 6. Real Inochi2D puppet through the same host; idle is disabled for
  // exact reset/motion checks. The next session must not replay commands.
  launchUrl.searchParams.set("model", "aka.inx");
  launchUrl.searchParams.set("idle", "0");
  await page.goto(launchUrl.toString());
  await until(async () => {
    const s = await snap();
    return s?.profile === "inochi2d@1" && s.ready;
  }, "Inochi2D avatar ready");
  check("Inochi2D model hash", (await snap()).modelHash === INOCHI_MODEL.sha256);
  const inochiPng = await page.screenshot({ omitBackground: true });
  writeFileSync(join(outDir, "inochi.png"), inochiPng);
  const inochiImage = analyze(inochiPng);
  check("Inochi2D transparent canvas", inochiImage.corners.every(v => v === 0) && inochiImage.middleOpaque > 2000,
    JSON.stringify(inochiImage));
  await run("Inochi2D expression", cmd("expression", {preset:"surprise",intensity:1}), s => s.parameters["Brow:: Left:: Lift"][0] > 0.8);
  await run("Inochi2D vowel", cmd("viseme", {viseme:"oh",weight:0.8}), s =>
    near(s.parameters["Mouth:: Shape"][1],0.4) && near(s.parameters["Mouth:: Width"][0],0.48));
  writeFileSync(join(outDir, "inochi-speaking.png"), await page.screenshot({omitBackground:true}));
  await run("Inochi2D gaze", cmd("gaze", {target:"away"}), s => s.parameters["Eye:: Left:: Move"][0] > 0.9);
  await run("Inochi2D gesture", cmd("gesture", {preset:"nod",amplitude:1}), s => Math.abs(s.parameters["Head:: Yaw-Pitch"][1] - 10/90) > 0.05);
  await captionIs("Inochi2D avatar shows the caption", "Inochi2Dでも字幕");
  await run("Inochi2D reset", cmd("reset"), s =>
    s.parameters["Mouth:: Shape"][1] === 1 && s.parameters["Brow:: Left:: Lift"][0] === 0 &&
    s.parameters["Eye:: Left:: Move"][0] === 0 && s.parameters["Head:: Yaw-Pitch"][1] === 0);
  const inochiEpoch = (await snap()).epoch;
  await page.reload();
  await until(async () => {
    const s = await snap();
    return s?.ready && s.epoch !== inochiEpoch && s.parameters["Mouth:: Shape"][1] === 1;
  }, "Inochi2D reload starts neutral");
  await until(ackedAll, "Inochi2D reload reset acknowledged");
  launchUrl.searchParams.delete("idle");
  await page.goto(launchUrl.toString());
  await until(async () => {
    const s = await snap();
    return s?.ready && s.parameters["Breath"][0] > 0.1;
  }, "Inochi2D idle breathing");
  check("Inochi2D idle breathing", true);

  check("no page errors or CSP violations", problems.length === 0, [...new Set(problems)].slice(0, 5).join(" | "));
  // An unsupported model must not become ready or prevent a later VRM load.
  launchUrl.searchParams.set("model", "broken.inp");
  await page.goto(launchUrl.toString());
  await page.locator("#inochi-problem").waitFor();
  check("unsupported Inochi2D model refuses readiness", !(await snap())?.ready);
  launchUrl.searchParams.delete("model");
  await page.goto(launchUrl.toString());
  await until(async () => (await snap())?.ready, "VRM ready after failed Inochi2D load");
  await until(ackedAll, "VRM recovery reset acknowledged");

  // Managed mode: the real controller changes the selection, not the URL.
  // The browser must dispose/reload and reconnect on its own.
  const managedUrl = page.url();
  const select = async (name) => {
    const reply = await hostSend(`select ${name}`);
    if (reply.event !== "selected") throw new Error(`selection refused: ${name}`);
  };
  const switchModel = async (name, hash, profile) => {
    const previous = await snap().catch(() => undefined);
    const sent = (await health()).sent;
    await select(name);
    const current = await until(async () => {
      const s = await snap().catch(() => undefined);
      return s?.ready && s.epoch !== previous?.epoch && s.modelHash === hash ? s : null;
    }, `managed ${name} ready`, 60000);
    check(`managed ${name}: format and stable URL`, page.url() === managedUrl && (profile ? current.profile === profile : !!current.visemes));
    const h = await until(ackedAll, `managed ${name} reset ACK`);
    check(`managed ${name}: fresh reset only`, h.sent === sent + 1 && h.state === "Ready");
    const image = analyze(await page.screenshot({omitBackground:true}));
    check(`managed ${name}: transparent visible model`, image.corners.every(v => v === 0) && image.middleOpaque > 2000);
    check(`managed ${name}: one canvas`, await page.locator("canvas").count() === 1);
  };
  problems.length = 0; // exclude the intentional explicit broken-model error
  await switchModel("model.mavatar", MESH_MODEL.sha256, "mesh-avatar@1");
  await switchModel("aka.inx", INOCHI_MODEL.sha256, "inochi2d@1");
  await run("managed Inochi2D vowel", cmd("viseme", {viseme:"oh",weight:0.8}), s =>
    near(s.parameters["Mouth:: Shape"][1],0.4));
  await switchModel("sample", MODEL.sha256);
  await switchModel("aka.inx", INOCHI_MODEL.sha256, "inochi2d@1");
  await switchModel("model.mavatar", MESH_MODEL.sha256, "mesh-avatar@1");
  check("managed switches have no unexpected page errors", problems.length === 0, [...new Set(problems)].slice(0,5).join(" | "));
  await select("malformed.inp");
  await page.locator("#inochi-problem").waitFor({timeout:60000});
  await until(async () => (await health()).state === "Disconnected", "failed selection disconnected");
  check("failed managed load has no canvas or ready session", await page.locator("canvas").count() === 0 && !(await snap())?.ready);
  await switchModel("sample", MODEL.sha256);
  // A failed WASM initialization must not open a renderer session.
  await page.route("**/inochi-runtime/*.wasm", route => route.abort());
  await select("aka.inx");
  await page.locator("#inochi-problem").waitFor({timeout:60000});
  await until(async () => (await health()).state === "Disconnected", "WASM failure disconnected");
  check("WASM initialization failure leaves no ready renderer", !(await snap())?.ready && await page.locator("canvas").count() === 0);
  await page.unroute("**/inochi-runtime/*.wasm");
  await switchModel("model.mavatar", MESH_MODEL.sha256, "mesh-avatar@1");
  await switchModel("aka.inx", INOCHI_MODEL.sha256, "inochi2d@1");
  // Trigger an actual WebGL context loss, not a synthetic event.
  const lost = await page.evaluate(() => {
    const extension = document.querySelector("canvas")?.getContext("webgl2")?.getExtension("WEBGL_lose_context");
    if (!extension) return false;
    extension.loseContext();
    return true;
  });
  check("WebGL context loss triggered", lost);
  await page.locator("#inochi-problem").waitFor({timeout:60000});
  await until(async () => (await health()).state === "Disconnected", "context loss disconnected");
  check("context loss stops rendering and removes canvas", await page.locator("canvas").count() === 0 && !(await snap())?.ready);
  await switchModel("model.mavatar", MESH_MODEL.sha256, "mesh-avatar@1");
  await switchModel("sample", MODEL.sha256);
  const managedHealth = await health();
  check("managed switch protocol remains consistent", managedHealth.stray_acks === 0 && managedHealth.protocol_errors === 0 && Object.keys(managedHealth.rejected).length === 0);
  exitCode = failures.length === 0 ? 0 : 1;
} catch (error) {
  check("smoke run completed", false, String(error?.stack ?? error));
} finally {
  writeFileSync(join(outDir, "smoke-result.json"), JSON.stringify({ log, failures }, null, 2));
  await browser?.close().catch(() => {});
  host.stdin.write("quit\n");
  host.stdin.end();
  setTimeout(() => host.kill(), 2000).unref();
  rmSync(pageDir, { recursive: true, force: true });
}
console.log(failures.length === 0 ? "SMOKE PASSED" : `SMOKE FAILED: ${failures.join("; ")}`);
process.exit(exitCode);
