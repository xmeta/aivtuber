// The spoken line as a caption over the avatar. Shared by every renderer
// through connectRenderer; plain DOM, so OBS custom CSS can restyle #caption.

/** One phrase fits at full size; an unphrased reply shrinks instead of covering the avatar. */
export function captionScale(text: string): number {
  const length = [...text].length;
  return length <= 100 ? 1 : length <= 200 ? 0.75 : 0.55;
}

export function createCaptionView(): { show(text: string): void; remove(): void } {
  const box = document.createElement("div");
  box.id = "caption";
  box.lang = "ja";
  box.hidden = true;
  document.body.append(box);
  return {
    show(text) {
      if (box.textContent === text) return;
      box.textContent = text;
      box.style.setProperty("--caption-scale", String(captionScale(text)));
      box.hidden = text === "";
    },
    remove: () => box.remove(),
  };
}
