import { AvatarState, MAX_STEP_S } from "./avatar-state";
import { INOCHI_PROFILE_ID, MAX_PROFILE_BYTES, inochiPose, parseRigProfile } from "./inochi-profile";
import { MAX_MODEL_BYTES, sha256Hex, tokenProblem, tokenProblemMessage, TokenRejectedError } from "./model-source";
import { showAvatarProblem } from "./page-problem";
import { connectRenderer } from "./renderer-connection";

interface PuppetRenderer {
  parameters(): string;
  set_parameter(name: string, x: number, y: number): void;
  render(dt: number): void;
  resize(width: number, height: number): void;
  set_camera(x: number, y: number, scale: number): void;
  free(): void;
}
interface Runtime {
  default(): Promise<unknown>;
  PuppetRenderer: new (canvas: HTMLCanvasElement, bytes: Uint8Array) => PuppetRenderer;
}

export function inochiModelUrl(name: string, token: string, profile = false): string | null {
  if (name.length > 128 || /[^A-Za-z0-9._-]/.test(name) ||
      !/^[A-Za-z0-9._-]+\.(inp|inx)$/.test(name)) return null;
  return "/" + name + (profile ? ".json" : "") + "?token=" + encodeURIComponent(token);
}

// Check the byte cap before retaining each network chunk. A missing profile is
// valid; a malformed or oversized profile is an operator error, not a guess.
async function fetchBytes(url: string, cap: number, signal: AbortSignal, optional = false): Promise<Uint8Array | null> {
  const response = await fetch(url, {credentials:"omit", cache:"no-store", redirect:"error", signal});
  if (response.status === 403) throw new TokenRejectedError();
  if (optional && response.status === 404) return null;
  if (!response.ok || !response.body) throw new Error("model or profile unavailable");
  const declared = response.headers.get("content-length");
  if (declared !== null && Number(declared) > cap) {
    await response.body.cancel();
    throw new Error("file exceeds size limit");
  }
  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    for (;;) {
      const {value, done} = await reader.read();
      if (done) break;
      size += value.length;
      if (size > cap) throw new Error("file exceeds size limit");
      chunks.push(value);
    }
  } finally {
    await reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
  const bytes = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.length; }
  return bytes;
}

export async function startInochiRenderer(params: URLSearchParams): Promise<void> {
  const token = params.get("token") ?? "";
  const problem = tokenProblem(token);
  if (problem !== null) {
    showAvatarProblem("token-problem", tokenProblemMessage(problem));
    return;
  }
  const name = params.get("model") ?? "";
  const url = inochiModelUrl(name, token);
  const profileUrl = inochiModelUrl(name, token, true);
  const idle = params.get("idle") !== "0";
  const abort = new AbortController();
  const canvas = document.createElement("canvas");
  canvas.id = "inochi-avatar";
  canvas.style.width = "100%";
  canvas.style.height = "100%";
  let renderer: PuppetRenderer | undefined;
  let connection: ReturnType<typeof connectRenderer> | undefined;
  let raf = 0;
  let stopped = false;
  function stop(): void {
    if (stopped) return;
    stopped = true;
    abort.abort();
    cancelAnimationFrame(raf);
    connection?.close();
    window.removeEventListener("resize", resize);
    window.removeEventListener("pagehide", stop);
    canvas.removeEventListener("webglcontextlost", contextLost);
    try { renderer?.free(); } catch { /* a trapped WASM instance may not be usable */ }
    // Also release a context allocated by a constructor that threw, or by a
    // trapped WASM instance whose destructor could not finish.
    if (canvas.isConnected) {
      try { canvas.getContext("webgl2")?.getExtension("WEBGL_lose_context")?.loseContext(); } catch { /* context unavailable */ }
    }
    renderer = undefined;
    canvas.remove();
  }
  function fail(error: unknown): void {
    stop();
    if (error instanceof TokenRejectedError) {
      showAvatarProblem("token-problem", tokenProblemMessage("rejected"));
    } else {
      // No filename, token, arbitrary model metadata or URL in diagnostic logs.
      console.error("[local-avatar/inochi] renderer unavailable", error instanceof Error ? error.name : "Error");
      showAvatarProblem("inochi-problem", "Inochi2D を表示できません。対応するモデル形式、パラメータ設定、WASM と WebGL 2 を確認してください。");
    }
  }
  function contextLost(event: Event): void {
    event.preventDefault();
    fail(new Error("WebGL context lost"));
  }
  function resize(): void {
    if (!renderer || stopped) return;
    try {
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const width = Math.min(4096, Math.max(1, Math.round(innerWidth*dpr)));
      const height = Math.min(4096, Math.max(1, Math.round(innerHeight*dpr)));
      canvas.width = width;
      canvas.height = height;
      renderer.resize(width,height);
    } catch (error) { fail(error); }
  }
  window.addEventListener("pagehide", stop);
  try {
    if (!url || !profileUrl) throw new Error("invalid model filename");
    const [bytes, profileBytes] = await Promise.all([
      fetchBytes(url, MAX_MODEL_BYTES, abort.signal),
      fetchBytes(profileUrl, MAX_PROFILE_BYTES, abort.signal, true),
    ]);
    if (stopped) return;
    if (!bytes || bytes.length < 8) throw new Error("invalid model");
    // Inox2D accepts legacy INP (TRNSRTS\0). INP2 support must be verified
    // separately. Do not pass unknown formats into the parser.
    const magic = new TextDecoder().decode(bytes.subarray(0,8));
    if (magic !== "TRNSRTS\0") throw new Error("unsupported Inochi2D format");
    const hash = await sha256Hex(bytes.buffer as ArrayBuffer);
    const runtimePath = "/inochi-runtime/inochi_runtime.js";
    const runtime = await import(/* @vite-ignore */ runtimePath) as Runtime;
    await runtime.default();
    if (stopped) return;
    document.body.append(canvas);
    canvas.addEventListener("webglcontextlost", contextLost);
    renderer = new runtime.PuppetRenderer(canvas, bytes);
    const rig = parseRigProfile(JSON.parse(renderer.parameters()),
      profileBytes ? JSON.parse(new TextDecoder("utf-8", {fatal:true}).decode(profileBytes)) : {});
    renderer.set_camera(rig.camera.x,rig.camera.y,rig.camera.scale);
    resize();
    if (stopped) return;
    window.addEventListener("resize", resize);
    if (rig.missing.length) {
      console.warn("[local-avatar/inochi] unbound channels", rig.missing.join(", "));
      // Visible in the browser without writing text into the OBS capture.
      document.title = "aivtuber Inochi2D — unbound: " + rig.missing.join(", ");
    }
    const state = new AvatarState();
    connection = connectRenderer(token,state,hash,INOCHI_PROFILE_ID);
    let last: number | null = null;
    let time = 0;
    let frame = 0;
    let applied = new Map<string,[number,number]>();
    if (params.get("debug") === "1") {
      Object.defineProperty(window,"__avatarDebug",{value:Object.freeze({
        snapshot: () => ({ profile:INOCHI_PROFILE_ID, ready:connection?.controller.isReady ?? false,
          epoch:connection?.controller.currentEpoch, connected:connection?.isConnected() ?? false,
          modelHash:hash, frame,idle, parameters:Object.fromEntries(applied), missing:rig.missing,
          descriptors:[...rig.parameters.values()] }),
      })});
    }
    function tick(now: number): void {
      if (stopped || !renderer || !connection) return;
      try {
        const dt = last === null ? 0 : Math.min(MAX_STEP_S,Math.max(0,(now-last)/1000));
        last = now;
        time += dt;
        state.step(dt);
        const pose = inochiPose(rig,state,time,idle && connection.controller.isReady);
        for (const [name,[x,y]] of pose) renderer.set_parameter(name,x,y);
        renderer.render(dt);
        if (stopped) return;
        applied = pose;
        frame++;
        connection.controller.onFrameRendered();
        raf = requestAnimationFrame(tick);
      } catch (error) { fail(error); }
    }
    raf = requestAnimationFrame(tick);
  } catch (error) {
    if (!stopped) fail(error);
  }
}
