import { FRAMING_PREVIEW } from "./framing";
import { activeIdUrl, parseActiveSelection, RELOAD_POLL_MS, tokenProblem, tokenProblemMessage, TokenRejectedError } from "./model-source";
import { showAvatarProblem } from "./page-problem";
import { bindSelectionRevision } from "./renderer-connection";

async function boot(): Promise<void> {
  const params = new URLSearchParams(location.search);
  const token = params.get("token") ?? "";
  let savePreviewFraming: (() => void) | undefined;
  if (!params.has("model") && tokenProblem(token) === null) {
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let stopped = false;
    window.addEventListener("pagehide", () => {
      stopped = true;
      clearTimeout(timer);
      abort.abort();
    }, { once: true });
    const read = async () => {
      const response = await fetch(activeIdUrl(token), { credentials:"omit", cache:"no-store", redirect:"error", signal: abort.signal });
      if (response.status === 403) throw new TokenRejectedError();
      return response.ok ? parseActiveSelection(await response.json()) : null;
    };
    let baseline;
    try { baseline = await read(); } catch (error) {
      if (error instanceof TokenRejectedError) {
        showAvatarProblem("token-problem", tokenProblemMessage("rejected"));
        return;
      }
      baseline = null;
    }
    if (stopped) return;
    bindSelectionRevision(baseline?.revision);
    if (baseline?.model) params.set("model", baseline.model);
    // A full document reload is an intentional engine lifetime boundary.
    // Keep watching even when the selected engine fails to initialize.
    const poll = async () => {
      try {
        const next = await read();
        if (!stopped && next && (!baseline || next.id !== baseline.id || next.model !== baseline.model || next.revision !== baseline.revision)) {
          stopped = true;
          savePreviewFraming?.();
          location.reload();
          return;
        }
      } catch { /* transient host failure */ }
      if (!stopped) timer = setTimeout(poll, RELOAD_POLL_MS);
    };
    timer = setTimeout(poll, RELOAD_POLL_MS);
    if (!baseline) {
      showAvatarProblem("avatar-problem", "アバターの選択情報を取得できません。接続を確認してください。");
      return;
    }
  }
  const model = params.get("model") ?? "";
  const isInochi = /\.(inp|inx)$/i.test(model);
  const isMesh = model.endsWith(".mavatar");
  if (params.get(FRAMING_PREVIEW) === "1" && (isInochi || isMesh)) {
    showAvatarProblem("framing-problem", "構図プレビューを使うには、操作パネルでVRMモデルを選択してください。");
    return;
  }
  if (isInochi) {
    await (await import("./inochi")).startInochiRenderer(params);
  } else if (isMesh) {
    await (await import("./mesh")).startMeshRenderer(params);
  } else {
    ({ savePreviewFraming } = await import("./main"));
  }
}
void boot().catch(() => showAvatarProblem("avatar-problem",
  tokenProblem(new URLSearchParams(location.search).get("token") ?? "") !== null
    ? tokenProblemMessage("missing") : "アバターを表示できません。操作パネルから別のモデルを選択してください。"));
