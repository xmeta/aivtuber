import type { AvatarState } from "./avatar-state";
import { Controller, backoffMs } from "./controller";
import { MAX_FRAME_BYTES, encodeRendererFrame } from "./protocol";

export function connectRenderer(token: string, state: AvatarState, modelHash: string, profile: string) {
  let ws: WebSocket | null = null;
  let stopped = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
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
    const socket = new WebSocket(`ws://${location.host}/ws?token=${encodeURIComponent(token)}`);
    ws = socket;
    socket.onopen = () => { if (!stopped) controller.onOpen(); };
    socket.onmessage = (event) => {
      if (!stopped && typeof event.data === "string" && event.data.length <= MAX_FRAME_BYTES) {
        controller.onMessage(event.data);
      }
    };
    socket.onclose = () => {
      ws = null;
      const next = controller.isReady ? 0 : attempt + 1;
      controller.onClose();
      if (!stopped) retry = setTimeout(() => connect(next), backoffMs(next));
    };
  }

  connect(0);
  return {
    controller,
    isConnected: () => ws !== null && ws.readyState === WebSocket.OPEN,
    close: () => {
      stopped = true;
      clearTimeout(retry);
      ws?.close();
      ws = null;
      controller.onClose();
    },
  };
}
