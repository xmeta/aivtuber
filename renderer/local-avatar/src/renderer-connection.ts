import type { AvatarState } from "./avatar-state";
import { createCaptionView } from "./caption";
import { Controller, backoffMs } from "./controller";
import { MAX_FRAME_BYTES, encodeRendererFrame } from "./protocol";

let selectionRevision: number | undefined;
export function bindSelectionRevision(revision: number | undefined): void {
  selectionRevision = revision;
}

export function connectRenderer(token: string, state: AvatarState, modelHash: string, profile: string) {
  let ws: WebSocket | null = null;
  let stopped = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
  const caption = createCaptionView();
  const controller = new Controller({
    state,
    newEpoch: () => crypto.randomUUID(),
    modelHash,
    profile,
    send: (frame) => {
      if (ws !== null && ws.readyState === WebSocket.OPEN) ws.send(encodeRendererFrame(frame));
    },
  });

  function connect(attempt: number): void {
    if (stopped) return;
    const revision = selectionRevision === undefined ? "" : `&revision=${selectionRevision}`;
    const socket = new WebSocket(`ws://${location.host}/ws?token=${encodeURIComponent(token)}${revision}`);
    ws = socket;
    socket.onopen = () => { if (!stopped) controller.onOpen(); };
    socket.onmessage = (event) => {
      if (!stopped && typeof event.data === "string" && event.data.length <= MAX_FRAME_BYTES) {
        controller.onMessage(event.data);
        caption.show(state.caption);
      }
    };
    socket.onclose = (event) => {
      ws = null;
      const next = controller.isReady ? 0 : attempt + 1;
      controller.onClose();
      caption.show(state.caption);
      if (!stopped && !(selectionRevision !== undefined && event.code === 4001)) {
        retry = setTimeout(() => connect(next), backoffMs(next));
      }
    };
  }

  connect(0);
  return {
    controller,
    isConnected: () => ws !== null && ws.readyState === WebSocket.OPEN,
    close: () => {
      if (stopped) return;
      stopped = true;
      clearTimeout(retry);
      if (ws) {
        ws.onopen = ws.onmessage = ws.onclose = null;
        ws.close();
      }
      ws = null;
      controller.onClose();
      caption.remove();
    },
  };
}
