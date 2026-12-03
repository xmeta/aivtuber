import { DEFAULT_FRAMING, framedObsUrl, panFraming, zoomFraming, type Framing } from "./framing";
import { copyText, OBS_COPY_DONE, OBS_COPY_MANUAL } from "./obs-clipboard";

export function enableFramingControls(
  canvas: HTMLCanvasElement,
  initial: Framing,
  apply: (frame: Framing) => void,
): void {
  const tools = document.querySelector<HTMLElement>("#framing-tools")!;
  const field = tools.querySelector<HTMLInputElement>("#framing-url")!;
  const status = tools.querySelector<HTMLElement>("#framing-status")!;
  let frame = initial;
  let drag: { id: number; x: number; y: number } | null = null;

  function change(next: Framing): void {
    frame = next;
    apply(frame);
    field.hidden = true;
    status.textContent = "";
  }

  tools.hidden = false;
  canvas.classList.add("framing-canvas");
  canvas.tabIndex = 0;
  canvas.lang = "ja";
  canvas.setAttribute("aria-label", "アバターの構図");
  canvas.setAttribute("aria-describedby", "framing-help");

  canvas.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || drag !== null) return;
    drag = { id: event.pointerId, x: event.clientX, y: event.clientY };
    canvas.setPointerCapture(event.pointerId);
    canvas.classList.add("dragging");
  });
  canvas.addEventListener("pointermove", (event) => {
    if (drag === null || event.pointerId !== drag.id) return;
    const dx = (event.clientX - drag.x) / canvas.clientWidth;
    const dy = (event.clientY - drag.y) / canvas.clientHeight;
    drag.x = event.clientX;
    drag.y = event.clientY;
    change(panFraming(frame, dx, dy));
  });
  canvas.addEventListener("lostpointercapture", (event) => {
    if (event.pointerId !== drag?.id) return;
    drag = null;
    canvas.classList.remove("dragging");
  });
  canvas.addEventListener("wheel", (event) => {
    if (event.ctrlKey) return; // Preserve the browser's own zoom shortcut.
    event.preventDefault();
    const bounds = canvas.getBoundingClientRect();
    const x = (event.clientX - bounds.left) / bounds.width - 0.5;
    const y = (event.clientY - bounds.top) / bounds.height - 0.5;
    const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? bounds.height : 1;
    change(zoomFraming(frame, Math.exp(-event.deltaY * unit * 0.0015), x, y));
  }, { passive: false });
  canvas.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const step = 0.025;
    switch (event.key) {
      case "ArrowLeft": change(panFraming(frame, -step, 0)); break;
      case "ArrowRight": change(panFraming(frame, step, 0)); break;
      case "ArrowUp": change(panFraming(frame, 0, -step)); break;
      case "ArrowDown": change(panFraming(frame, 0, step)); break;
      case "+": case "=": change(zoomFraming(frame, 1.1)); break;
      case "-": change(zoomFraming(frame, 1 / 1.1)); break;
      case "0": change(DEFAULT_FRAMING); break;
      default: return;
    }
    event.preventDefault();
  });

  const reset = () => change(DEFAULT_FRAMING);
  canvas.addEventListener("dblclick", reset);
  tools.querySelector("#framing-reset")!.addEventListener("click", reset);
  tools.querySelector("#framing-copy")!.addEventListener("click", async () => {
    const saved = frame;
    const url = framedObsUrl(location.href, saved);
    const copied = (await copyText(url, navigator.clipboard)) === "copied";
    if (saved !== frame) return;
    field.hidden = copied;
    status.textContent = copied ? OBS_COPY_DONE : OBS_COPY_MANUAL;
    if (!copied) {
      field.value = url;
      field.focus();
      field.select();
    }
  });
}
