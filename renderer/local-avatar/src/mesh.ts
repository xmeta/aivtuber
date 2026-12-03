import { loadMeshAvatar, PARAMS } from "mesh-avatar";
import { AvatarState, MAX_STEP_S } from "./avatar-state";
import { MESH_PROFILE_ID, meshPose } from "./mesh-profile";
import { MAX_MODEL_BYTES, meshModelUrl, sha256Hex, tokenProblem, tokenProblemMessage } from "./model-source";
import { showAvatarProblem } from "./page-problem";
import { connectRenderer } from "./renderer-connection";

export async function startMeshRenderer(params: URLSearchParams): Promise<void> {
  const token = params.get("token") ?? "";
  const problem = tokenProblem(token);
  if (problem !== null) {
    showAvatarProblem("token-problem", tokenProblemMessage(problem));
    return;
  }
  const url = meshModelUrl(params.get("model") ?? "", token);
  const idle = params.get("idle") !== "0";
  const abort = new AbortController();
  const canvas = document.createElement("canvas");
  let avatar: Awaited<ReturnType<typeof loadMeshAvatar>> | undefined;
  let connection: ReturnType<typeof connectRenderer> | undefined;
  let stopped = false;
  let raf = 0;
  function stop(): void {
    if (stopped) return;
    stopped = true;
    abort.abort();
    cancelAnimationFrame(raf);
    connection?.close();
    canvas.removeEventListener("webglcontextlost", lost);
    try { avatar?.destroy(); } catch { /* continue cleanup */ }
    if (canvas.isConnected) {
      try { canvas.getContext("webgl2")?.getExtension("WEBGL_lose_context")?.loseContext(); } catch { /* already lost */ }
    }
    canvas.remove();
    window.removeEventListener("pagehide", stop);
  }
  function fail(error: unknown): void {
    stop();
    console.error("[local-avatar/mesh] model could not be loaded", error instanceof Error ? error.name : "Error");
    showAvatarProblem("mesh-problem", "2D アバターを表示できません。指定した .mavatar ファイルと WebGL の設定を確認してください。");
  }
  function lost(event: Event): void { event.preventDefault(); fail(new Error("WebGL context lost")); }
  window.addEventListener("pagehide", stop, {once:true});
  try {
    if (url === null) throw new Error("invalid 2D model filename");
    const response = await fetch(url, { credentials: "omit", cache: "no-store", redirect: "error", signal:abort.signal });
    if (response.status === 403) {
      stop();
      showAvatarProblem("token-problem", tokenProblemMessage("rejected"));
      return;
    }
    if (!response.ok) throw new Error("2D model unavailable");
    const bytes = await response.arrayBuffer();
    if (bytes.byteLength > MAX_MODEL_BYTES) throw new Error("2D model exceeds size limit");

    if (stopped) return;
    canvas.id = "mesh-avatar";
    document.body.append(canvas);
    canvas.addEventListener("webglcontextlost", lost);
    const loaded = await loadMeshAvatar(canvas, bytes, { manual: true, fit: "contain" });
    if (stopped) { loaded.destroy(); return; }
    avatar = loaded;
    const hash = await sha256Hex(bytes);
    if (stopped) return;
    const { name, author, license } = avatar.package.manifest;
    console.info("[local-avatar/mesh] model loaded", { sha256: hash, name, author, license });
    // The runtime supplies the small ambient deformation, including breathing.
    // Host commands remain the source of expressions, visemes, and gestures.
    avatar.setAutoMotion(false);
    avatar.setAutoIdle(false);
    if (!idle) avatar.setSwayGain(0);
    const still = idle ? {} : Object.fromEntries(PARAMS.map(({ id, def }) => [id, def]));
    const state = new AvatarState();
    const connected = connectRenderer(token, state, hash, MESH_PROFILE_ID);
    connection = connected;
    let last: number | null = null;
    let clock = 0;
    let frame = 0;

    if (params.get("debug") === "1") {
      Object.defineProperty(window, "__avatarDebug", { value: Object.freeze({
        snapshot: () => ({
          profile: MESH_PROFILE_ID, ready: connected.controller.isReady, epoch: connected.controller.currentEpoch,
          connected: connected.isConnected(), modelHash: hash, frame, idle, parameters: loaded.getParameters(),
        }),
      }) });
    }
    function tick(now: number): void {
      if (stopped) return;
      try {
        const dt = last === null ? 0 : Math.min(MAX_STEP_S, Math.max(0, (now - last) / 1000));
        last = now;
        clock += dt;
        state.step(dt);
        loaded.setParameters({ ...still, ...meshPose(state, clock, idle) });
        // Manual mode advances one frame at this delta without the engine's own RAF.
        loaded.advance(dt, dt > 0 ? 1 / dt : undefined);
        frame += 1;
        connected.controller.onFrameRendered();
        raf = requestAnimationFrame(tick);
      } catch (error) { fail(error); }
    }
    raf = requestAnimationFrame(tick);
  } catch (error) {
    if (!stopped) fail(error);
  }
}
