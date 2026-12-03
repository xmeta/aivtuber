import type { PerspectiveCamera } from "three";

export const FRAMING_PREVIEW = "framing";

export interface Framing {
  x: number;
  y: number;
  zoom: number;
}

export const DEFAULT_FRAMING: Readonly<Framing> = { x: 0, y: 0, zoom: 1 };

const framingKeys = { x: "frameX", y: "frameY", zoom: "zoom" } as const;
const clampOffset = (value: number): number => Math.max(-0.5, Math.min(0.5, value));
const clampZoom = (value: number): number => Math.max(0.5, Math.min(3, value));

// x and y are fractions of the viewport, positive towards the right and down.
export function panFraming(frame: Framing, dx: number, dy: number): Framing {
  return { ...frame, x: clampOffset(frame.x + dx), y: clampOffset(frame.y + dy) };
}

// Keep the point under the pointer fixed unless the offset reaches its limit.
export function zoomFraming(frame: Framing, factor: number, x = 0, y = 0): Framing {
  const zoom = clampZoom(frame.zoom * factor);
  const ratio = zoom / frame.zoom;
  return panFraming({ ...frame, zoom }, (x - frame.x) * (1 - ratio), (y - frame.y) * (1 - ratio));
}

export function readFraming(params: URLSearchParams): Framing {
  const read = (key: keyof Framing): number => {
    const raw = params.get(framingKeys[key]);
    if (raw === null || raw.trim() === "") return DEFAULT_FRAMING[key];
    const value = Number(raw);
    return Number.isFinite(value) ? value : DEFAULT_FRAMING[key];
  };
  return { x: clampOffset(read("x")), y: clampOffset(read("y")), zoom: clampZoom(read("zoom")) };
}

export function framedObsUrl(href: string, frame: Framing): string {
  const url = new URL(href);
  url.searchParams.delete(FRAMING_PREVIEW);
  for (const key of ["x", "y", "zoom"] as const) {
    const value = Number(frame[key].toFixed(4));
    if (value === DEFAULT_FRAMING[key]) url.searchParams.delete(framingKeys[key]);
    else url.searchParams.set(framingKeys[key], String(value));
  }
  return url.href;
}

/** The caller supplies a URL already checked by safeAvatarUrl. */
export function framingPreviewUrl(avatarUrl: string): string {
  const url = new URL(avatarUrl);
  url.searchParams.set(FRAMING_PREVIEW, "1");
  return url.href;
}

export function applyFraming(camera: PerspectiveCamera, width: number, height: number, frame: Framing): void {
  camera.zoom = frame.zoom;
  // Move the rendered image without moving the scene camera or the avatar's gaze target.
  camera.setViewOffset(width, height, -frame.x * width, -frame.y * height, width, height);
}
