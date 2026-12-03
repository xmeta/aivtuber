import { expect, test } from "bun:test";
import { DEFAULT_FRAMING, framedObsUrl, framingPreviewUrl, panFraming, readFraming, zoomFraming } from "../src/framing";

test("framing parameters have safe defaults and bounds", () => {
  expect(readFraming(new URLSearchParams("frameX=NaN&frameY=Infinity&zoom="))).toEqual(DEFAULT_FRAMING);
  expect(readFraming(new URLSearchParams("frameX=-10&frameY=10&zoom=100"))).toEqual({ x: -0.5, y: 0.5, zoom: 3 });
  expect(readFraming(new URLSearchParams("zoom=0"))).toEqual({ x: 0, y: 0, zoom: 0.5 });
});

test("the preview and copied URL preserve model, idle and token settings", () => {
  const original = "http://127.0.0.1:1234/?token=example&model=custom.vrm&idle=0";
  const preview = framingPreviewUrl(original);
  expect(new URL(preview).searchParams.get("framing")).toBe("1");
  const frame = { x: -0.125, y: 0.25, zoom: 1.5 };
  const copied = framedObsUrl(preview, frame);
  expect(copied).toBe(`${original}&frameX=-0.125&frameY=0.25&zoom=1.5`);
  expect(readFraming(new URL(copied).searchParams)).toEqual(frame);
  const reloaded = new URL(framingPreviewUrl(copied));
  expect(reloaded.searchParams.get("framing")).toBe("1");
  expect(readFraming(reloaded.searchParams)).toEqual(frame);
  expect(framedObsUrl(framingPreviewUrl(copied), DEFAULT_FRAMING)).toBe(original);
});

test("zooming off center pans to preserve the point under the pointer", () => {
  const panned = panFraming(DEFAULT_FRAMING, 0.125, 0.25);
  expect(zoomFraming(panned, 2, 0.25, 0.125)).toEqual({ x: 0, y: 0.375, zoom: 2 });
  expect(zoomFraming(panned, 100, -0.5, 0.5)).toEqual({ x: 0.5, y: -0.25, zoom: 3 });
});
