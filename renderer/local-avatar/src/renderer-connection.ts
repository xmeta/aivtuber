import type { AvatarState } from "./avatar-state";
import { Controller, backoffMs } from "./controller";
import { MAX_FRAME_BYTES, encodeRendererFrame } from "./protocol";

export function connectRenderer(token: string, state: AvatarState, modelHash: string, profile: string) {
  let ws: WebSocket | null = null;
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
    const socket = new WebSocket(`ws://${location.host}/ws?token=${encodeURIComponent(token)}`);
    ws = socket;
    socket.onopen = () => controller.onOpen();
    socket.onmessage = (event) => {
      if (typeof event.data === "string" && event.data.length <= MAX_FRAME_BYTES) {
        controller.onMessage(event.data);
      }
    };
    socket.onclose = () => {
      ws = null;
      const next = controller.isReady ? 0 : attempt + 1;
      controller.onClose();
      setTimeout(() => connect(next), backoffMs(next));
    };
  }

  connect(0);
  return { controller, isConnected: () => ws !== null && ws.readyState === WebSocket.OPEN };
}
