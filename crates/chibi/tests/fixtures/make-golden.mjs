// Writes frontend-golden.json from upstream chibi-runtime's js/frontend.js (development only; nothing runs JavaScript
// at build or run time). Usage, with a clone of chibi-runtime at tag v0.1.0:
//   bun crates/chibi/tests/fixtures/make-golden.mjs <clone>/js/frontend.js
import { writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const { reader, sentences, finished, shorter } = await import(pathToFileURL(process.argv[2]).href);
// The input inventory of chibi-tts-int8.gguf / -int4.gguf (input.symbols), in id order.
const symbols = ["<pad>", "<bos>", "<eos>", "<sp>", "<unk>", "_", "?", "!", "a", "i", "u", "e", "o", "A", "I", "U", "E",
  "O", "k", "g", "s", "z", "t", "d", "n", "h", "b", "p", "m", "y", "r", "w", "f", "j", "v", "N", "cl", "sh", "ch", "ts",
  "ky", "gy", "hy", "by", "py", "my", "ny", "ry", "fy", "ty", "dy", "kw", "gw"];
const read = reader(symbols);

// A fixed linear congruential generator, so the file is reproducible.
let state = 611;
const rand = (n) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return (state >>> 8) % n; };
const onsets = ["", "", "k", "s", "t", "h", "p", "f", "sh", "ch", "ts", "ky", "hy", "py", "fy", "ty", "kw", "g", "m", "n", "r"];
const vowels = ["i", "u", "i", "u", "a", "e", "o", "N", "cl"];
const marks = ["<sp>", "_", "?", "!"];

const layers = [];
for (let c = 0; c < 400; c++) {
  const layer = ["<bos>"], pitch = [0];
  const morae = 1 + rand(12);
  for (let m = 0; m < morae; m++) {
    const p = 1 + rand(3);
    const onset = onsets[rand(onsets.length)];
    if (onset) { layer.push(onset); pitch.push(p); }
    layer.push(vowels[rand(vowels.length)]);
    pitch.push(p);
    if (rand(6) === 0) { layer.push(marks[rand(marks.length)]); pitch.push(0); }
  }
  if (rand(20) === 0) { layer.splice(1, 0, "zz"); pitch.splice(1, 0, 2); }
  layer.push("<eos>");
  pitch.push(0);
  const result = read.fromLayer1(layer, pitch, 4);
  layers.push({ layer, pitch, ids: result && result.ids, stress: result && result.stress });
}

const texts = [
  "", "こんにちは。", "こんにちは", "やあ！？　元気？", "行こう！」と言った。", "「ねえ。聞いて。」って。", "値段は１．５倍です",
  "A.B! C… D", "一行目\n二行目\r\n三行目", "！！！", "はい、そうです；でも：まあ", "あいうえおかきくけこ", "あ", "終わり、", "（笑）", "  空白   あり  。 ",
];
const cases = texts.map((text) => ({ text, finished: finished(text), sentences: sentences(finished(text)), shorter: shorter(text) }));

writeFileSync(new URL("frontend-golden.json", import.meta.url), JSON.stringify({ symbols, pitch_values: 4, layers, texts: cases }) + "\n");
