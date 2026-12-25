// Unit tests for the operation panel's pure logic (issue #335).
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { copyText, OBS_COPY_DONE, OBS_COPY_MANUAL } from "../src/obs-clipboard";
import {
  atLogEnd,
  cardSummaries,
  discardConfirmText,
  LOG_END_SLACK_PX,
  reloadConfirmText,
  shutdownConfirmText,
  AVATAR_WARNING_TEXT,
  CHAT_PLATFORMS,
  MAX_VRM_BYTES,
  MAX_CHAT_CHARS,
  MAX_CHAT_LOG,
  MAX_CHAT_TARGET_CHARS,
  MAX_CREDIT_CHARS,
  MAX_KEY_CHARS,
  MAX_MODEL_CHOICES,
  SEARCH_PAGE_SIZE,
  type VoiceModel,
  avatarView,
  parseUsageState,
  usageView,
  checkChat,
  checkVrmFile,
  licenceRows,
  parseAvatarState,
  valueLabel,
  checkTwitchChannel,
  checkYoutubeVideo,
  chatIngressView,
  connectBody,
  checkCredit,
  checkKey,
  checkKeyword,
  clampTuning,
  creditFor,
  defaultSelection,
  enablePatch,
  keyCheckLabel,
  modelView,
  otherReplies,
  parseChatIngressState,
  parseModelState,
  parseSearchPage,
  parseState,
  parsePersonaEditorState,
  parseVoiceInputState,
  parseInitiativeState,
  parseTopicsState,
  topicsView,
  topicsSetBody,
  topicSpeakBody,
  topicSpeakResultText,
  topicSpeakRows,
  topicsGetBody,
  topicsTextFrom,
  topicsResultText,
  topicLines,
  TOPICS_CLOUD_NOTE,
  TOPICS_EXPLANATION,
  TOPICS_MEMORY_ONLY_NOTE,
  MAX_TOPICS,
  MAX_TOPIC_CHARS,
  initiativeView,
  initiativeBody,
  initiativeResultText,
  captionsResultText,
  parseSessionLogState,
  sessionLogView,
  parseViewerNamesState,
  viewerNamesBody,
  viewerNamesResultText,
  viewerNamesView,
  sessionLogBody,
  sessionLogDeleteBody,
  sessionLogResultText,
  sessionLogDeleteResultText,
  SESSION_LOG_DELETE_CONFIRM_TEXT,
  voiceMeterView,
  METER_SEGMENTS,
  SPEAKING_TEXT,
  MAX_SEED_ENTRIES,
  MAX_SEED_FILE_BYTES,
  SEED_CLOUD_NOTE,
  SEED_EXPLANATION,
  SEED_KINDS,
  SEED_MEMORY_ONLY_NOTE,
  parseMemorySeedEditorState,
  parseSeedDocument,
  seedClaimBytes,
  SEED_CHIP_MAX_CHARS,
  SEED_EMPTY_CHIP_TEXT,
  seedChipView,
  seedGetBody,
  seedOpenAfterAdd,
  seedOpenAfterDelete,
  seedOpenAfterOpen,
  seedResultText,
  seedSetBody,
  seedTextFrom,
  seedView,
  type SeedKind,
  personaBytes,
  personaGetBody,
  personaResultText,
  personaSetBody,
  personaTextFrom,
  personaView,
  MAX_PERSONA_BYTES,
  PERSONA_CLOUD_NOTE,
  PERSONA_EXPLANATION,
  PERSONA_MEMORY_ONLY_NOTE,
  parseVoiceState,
  pushChat,
  replyRecordsFor,
  firstSeen,
  formatClock,
  bubbleMeta,
  MAX_SEEN_REPLIES,
  repliesFor,
  safeAvatarUrl,
  searchPageCount,
  statusRows,
  shouldReloadForHash,
  MAX_HOST_TEXT_CHARS,
  avatarLinkState,
  connectionText,
  controlResultText,
  reasonText,
  SHUTDOWN_CONFIRM_TEXT,
  SHUTDOWN_ENDED_TEXT,
  shutdownResultText,
  tokenFromHash,
  tuningPatch,
  voiceInputBody,
  voiceInputChoiceResultText,
  voiceInputDeviceBody,
  voiceInputDuplexBody,
  voiceInputResultText,
  voiceInputView,
  VOICE_INPUT_CLOUD_NOTE,
  VOICE_INPUT_EXPLANATION,
  MAX_VOICE_INPUT_REASON_CHARS,
  voiceView,
  localVoiceView,
  voiceEngineView,
  conversation,
  conversationLog,
  voiceEntries,
  parseVoiceTurns,
  MAX_VOICE_TURNS,
  chatEndNote,
  parseChatEnds,
  MAX_CHAT_ENDS,
} from "../src/panel-core";

const TOKEN = "ab".repeat(32);

const state = (over: Record<string, unknown> = {}) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
    },
    replies: [
      { seq: 1, event_id: "panel-chat-1", text: "こんにちは" },
      { seq: 2, event_id: "evt-9", text: "stdin reply" },
    ],
    avatar_url: "http://127.0.0.1:8765/?token=x",
    ...over,
  });

describe("tokenFromHash", () => {
  test("accepts only the exact fragment form the server mints", () => {
    expect(tokenFromHash(`#token=${TOKEN}`)).toBe(TOKEN);
    expect(tokenFromHash("")).toBeNull();
    expect(tokenFromHash("#token=short")).toBeNull();
    expect(tokenFromHash(`#token=${TOKEN}&x=1`)).toBeNull();
    expect(tokenFromHash(`?token=${TOKEN}`)).toBeNull();
    expect(tokenFromHash(`#token=${TOKEN.toUpperCase()}`)).toBeNull();
  });
});

describe("parseState", () => {
  test("rejects another schema or a malformed document", () => {
    expect(state()).not.toBeNull();
    expect(state({ schema: "local-panel/2" })).toBeNull();
    expect(state({ replies: "x" })).toBeNull();
    expect(parseState(null)).toBeNull();
    expect(parseState("{}")).toBeNull();
    expect(state({ status: { muted: "yes" } })).toBeNull();
  });
});

describe("voice turns (#571)", () => {
  const turn = (seq: number, event_id: string | null, text: string, status = "heard") => ({ seq, event_id, text, status });

  test("a heard turn is a voice entry with its reply attached by event id", () => {
    const s = state({
      voice_turns: [turn(1, "evt-speech-1", "おはよう")],
      replies: [{ seq: 5, event_id: "evt-speech-1", text: "おはようございます" }, { seq: 6, event_id: "stdin-1", text: "other" }],
    })!;
    const [entry] = voiceEntries(s, () => 100);
    expect(entry).toMatchObject({ id: "evt-speech-1", text: "おはよう", voice: true, sentAt: 100, note: "返答を待っています…" });
    expect(repliesFor(s, entry.id)).toEqual(["おはようございます"]);
    // The voice reply is not listed again as an unrelated reply.
    expect(otherReplies(s)).toEqual([{ seq: 6, event_id: "stdin-1", text: "other" }]);
    expect(bubbleMeta("voice", 0).label).toContain("🎤");
  });

  test("a dropped or refused turn carries a short status", () => {
    const s = state({ voice_turns: [turn(1, null, "x", "echo"), turn(2, "evt-speech-2", "y", "refused"), turn(3, null, "z", "overflow")] })!;
    const notes = voiceEntries(s, () => 0).map((e) => e.note);
    expect(new Set(notes).size).toBe(3);
    for (const note of notes) expect(note.length).toBeGreaterThan(0);
    expect(notes[0]).not.toBe("返答を待っています…");
  });

  test("typed and voice entries interleave by time and stay bounded", () => {
    const typed = [{ id: "panel-chat-1", text: "a", sentAt: 10, note: "" }, { id: "panel-chat-2", text: "c", sentAt: 30, note: "" }];
    const voice = [{ id: "evt-speech-1", text: "b", sentAt: 20, note: "", voice: true }];
    expect(conversation(typed, voice).map((e) => e.text)).toEqual(["a", "b", "c"]);
    const many = Array.from({ length: MAX_CHAT_LOG + 5 }, (_, i) => ({ id: null, text: String(i), sentAt: i, note: "", voice: true }));
    expect(conversation([], many)).toHaveLength(MAX_CHAT_LOG);
  });

  test("an older host without voice turns, or malformed records, are tolerated", () => {
    expect(state()!.voice_turns).toEqual([]);
    expect(voiceEntries(null, () => 0)).toEqual([]);
    const parsed = parseVoiceTurns([turn(1, "e", "ok"), { seq: "1" }, turn(2, "e", "x", "bogus"), turn(3, 5 as unknown as string, "x"), null]);
    expect(parsed.map((t) => t.text)).toEqual(["ok"]);
    const flood = parseVoiceTurns(Array.from({ length: 100 }, (_, i) => turn(i, null, "t")));
    expect(flood).toHaveLength(MAX_VOICE_TURNS);
    expect(parseVoiceTurns([turn(1, null, "あ".repeat(900))])[0].text.length).toBe(401);
  });
});

describe("one conversation log (#622)", () => {
  const reply = (seq: number, event_id: string, text: string) => ({ seq, event_id, text });
  const line = (id: string, text: string, sentAt: number, voice = false) => ({ id, text, sentAt, note: "", voice });
  const texts = (items: ReturnType<typeof conversationLog>) => items.map((i) => (i.kind === "line" ? i.entry.text : i.text));

  test("other replies sit among typed and voice lines by first-seen time, labelled from the id", () => {
    const seen = new Map<string, number>();
    const at = (now: number) => (id: string) => firstSeen(seen, id, now);
    const lines = [line("panel-chat-1", "typed", 10), line("evt-speech-1", "voice", 30, true)];
    const first = state({ replies: [reply(1, "initiative-000001", "self")] })!;
    expect(texts(conversationLog(first, lines.slice(0, 1), at(20)))).toEqual(["typed", "self"]);

    const later = state({
      voice_turns: [{ seq: 1, event_id: "evt-speech-1", text: "voice", status: "heard" }],
      replies: [reply(1, "initiative-000001", "self"), reply(2, "panel-chat-1", "to typed"), reply(3, "evt-speech-1", "to voice"), reply(4, "twitch-abc", "chat")],
    })!;
    const items = conversationLog(later, lines, at(40));
    expect(texts(items)).toEqual(["typed", "self", "voice", "chat"]);
    expect(items.flatMap((i) => (i.kind === "line" ? i.replies.map((r) => r.text) : []))).toEqual(["to typed", "to voice"]);
    expect(items.flatMap((i) => (i.kind === "reply" ? [i.speaker] : []))).toEqual(["initiative", "other"]);
    expect(conversationLog(later, lines, at(99))).toEqual(items);
    expect(bubbleMeta("initiative", 0).label).not.toBe(bubbleMeta("other", 0).label);
  });

  test("a phrase joining a reply (new seq) does not move it", () => {
    const seen = new Map<string, number>();
    const at = (now: number) => (id: string) => firstSeen(seen, id, now);
    const lines = [line("panel-chat-1", "typed", 20)];
    conversationLog(state({ replies: [reply(1, "initiative-000001", "a")] })!, [], at(10));
    const items = conversationLog(state({ replies: [reply(2, "initiative-000001", "ab")] })!, lines, at(30));
    expect(texts(items)).toEqual(["ab", "typed"]);
    expect(items[0].at).toBe(10);
  });

  test("the merged log is bounded and works without a state", () => {
    const lines = Array.from({ length: MAX_CHAT_LOG }, (_, i) => line(`panel-chat-${i}`, String(i), i));
    const items = conversationLog(state({ replies: [reply(1, "initiative-000001", "new")] })!, lines, () => 1000);
    expect(items).toHaveLength(MAX_CHAT_LOG);
    expect(texts(items).at(-1)).toBe("new");
    expect(conversationLog(null, lines.slice(0, 1), () => 0)).toHaveLength(1);
  });
});

describe("panel line endings (#572)", () => {
  const end = (event_id: string, reason: string) => ({ event_id, reason });

  test("a line the burst lane ended shows a short final status instead of waiting", () => {
    const s = state({ chat_ends: [end("panel-chat-2", "busy"), end("panel-chat-3", "not_selected")] })!;
    expect(chatEndNote(s, "panel-chat-2")).toBe("返答を見送りました(混雑)");
    expect(chatEndNote(s, "panel-chat-3")).toContain("見送りました");
    expect(chatEndNote(s, "panel-chat-3")).not.toBe(chatEndNote(s, "panel-chat-2"));
  });

  test("a line with no ending, an unknown id or an older host keeps its pending note", () => {
    expect(chatEndNote(state()!, "panel-chat-1")).toBeNull();
    expect(chatEndNote(state({ chat_ends: [end("panel-chat-2", "busy")] })!, "panel-chat-9")).toBeNull();
    expect(chatEndNote(state({ chat_ends: [end("panel-chat-2", "busy")] })!, null)).toBeNull();
    expect(chatEndNote(null, "panel-chat-2")).toBeNull();
  });

  test("malformed or unknown records are dropped and the list stays bounded", () => {
    const parsed = parseChatEnds([end("a", "superseded"), end("b", "bogus"), { event_id: 5, reason: "busy" }, null, "x"]);
    expect(parsed).toEqual([end("a", "superseded")]);
    expect(parseChatEnds("nope")).toEqual([]);
    expect(parseChatEnds(Array.from({ length: 100 }, (_, i) => end(`panel-chat-${i}`, "busy")))).toHaveLength(MAX_CHAT_ENDS);
    for (const reason of ["busy", "superseded", "not_selected", "rate_limited", "crowd", "failed", "cancelled", "erased", "shutdown"]) {
      expect(chatEndNote(state({ chat_ends: [end("x", reason)] })!, "x")).toBeTruthy();
    }
  });
});

describe("safeAvatarUrl", () => {
  test("offers only an http loopback link", () => {
    expect(safeAvatarUrl("http://127.0.0.1:8765/?token=x")).toBe("http://127.0.0.1:8765/?token=x");
    expect(safeAvatarUrl("https://evil.example/")).toBeNull();
    expect(safeAvatarUrl("javascript:alert(1)")).toBeNull();
    expect(safeAvatarUrl("http://evil.example:8765/")).toBeNull();
    expect(safeAvatarUrl(null)).toBeNull();
  });
});

describe("statusRows", () => {
  test("flags mute and adapter errors", () => {
    const rows = statusRows(state({ status: { ...state()!.status, muted: true, audio_error: "ffplay missing" } })!);
    expect(rows.find((r) => r.label === "ミュート")?.health).toBe("warn");
    const audio = rows.find((r) => r.label === "音声出力");
    expect(audio?.health).toBe("warn");
    expect(audio?.value).toBe("ffplay missing");
    expect(statusRows(state()!).every((r) => r.health === "ok")).toBe(true);
  });
});

describe("chat", () => {
  test("pairs a reply with its line by event id and keeps the rest apart", () => {
    const s = state();
    expect(repliesFor(s, "panel-chat-1")).toEqual(["こんにちは"]);
    expect(repliesFor(s, "panel-chat-7")).toEqual([]);
    expect(repliesFor(s, null)).toEqual([]);
    expect(otherReplies(s)).toEqual([{ seq: 2, event_id: "evt-9", text: "stdin reply" }]);
  });

  test("the log is bounded", () => {
    let log: { id: string | null; text: string; sentAt: number; note: string }[] = [];
    for (let i = 0; i < MAX_CHAT_LOG + 10; i++) log = pushChat(log, { id: null, text: String(i), sentAt: 0, note: "" });
    expect(log).toHaveLength(MAX_CHAT_LOG);
    expect(log.at(-1)?.text).toBe(String(MAX_CHAT_LOG + 9));
  });

  test("bubble labels and local HH:MM", () => {
    const at = new Date(2026, 10, 20, 9, 5, 59).getTime();
    expect(formatClock(at)).toBe("09:05");
    expect(bubbleMeta("operator", at)).toEqual({ label: "オペレーター", time: "09:05" });
    expect(bubbleMeta("ai", at)).toEqual({ label: "AI", time: "09:05" });
  });

  test("reply first-seen time is stable across polls and bounded", () => {
    const seen = new Map<number, number>();
    expect(firstSeen(seen, 1, 1000)).toBe(1000);
    expect(firstSeen(seen, 1, 9999)).toBe(1000);
    for (let i = 2; i < MAX_SEEN_REPLIES + 10; i++) firstSeen(seen, i, i);
    expect(seen.size).toBe(MAX_SEEN_REPLIES);
    expect(replyRecordsFor(state(), "panel-chat-1")).toEqual([{ seq: 1, text: "こんにちは" }]);
    expect(replyRecordsFor(state(), null)).toEqual([]);
  });

  test("panel.ts renders chat text without innerHTML", async () => {
    const src = await Bun.file(new URL("../src/panel.ts", import.meta.url)).text();
    expect(src.includes("innerHTML")).toBe(false);
  });

  test("checkChat trims, refuses empty and over-long text", () => {
    expect(checkChat("  hi ")).toEqual({ ok: true, text: "hi" });
    expect(checkChat("   ").ok).toBe(false);
    expect(checkChat("あ".repeat(MAX_CHAT_CHARS)).ok).toBe(true);
    expect(checkChat("あ".repeat(MAX_CHAT_CHARS + 1)).ok).toBe(false);
  });
});

const model = (over: Record<string, unknown> = {}) => ({
  active: "gemma-4-e4b-it-qat",
  active_version: "UD-Q4_K_XL",
  state: "ready",
  target: null,
  available: [
    { alias: "gemma-4-e4b-it-qat", version: "UD-Q4_K_XL" },
    { alias: "qwen3-4b-instruct-2507", version: "Q4_K_M" },
  ],
  ...over,
});

const withModel = (m: unknown) =>
  state({
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      thinking_model: m,
    },
  });

describe("model selector state", () => {
  test("a state without the selector has no model view", () => {
    expect(state()!.status.thinking_model).toBeNull();
    expect(modelView(state())).toBeNull();
    expect(modelView(null)).toBeNull();
  });

  test("parseModelState accepts exactly the documented shape", () => {
    expect(parseModelState(model())?.available).toHaveLength(2);
    expect(parseModelState(model({ state: "switching", target: "qwen3-4b-instruct-2507" }))?.state).toBe("switching");
    for (const bad of [
      null,
      "x",
      model({ active: "C:\\evil.gguf" }),
      model({ active: "Gemma" }),
      model({ active_version: "a b" }),
      model({ state: "loading" }),
      model({ target: "../x" }),
      model({ available: [] }),
      model({ available: [{ alias: "a", version: "v" }, { alias: "a", version: "v" }] }),
      model({ available: [{ alias: "a", version: "v", path: "/x" }, { alias: "<b>", version: "v" }] }),
      model({ available: Array.from({ length: MAX_MODEL_CHOICES + 1 }, (_, i) => ({ alias: `m${i}`, version: "v" })) }),
    ]) {
      expect(parseModelState(bad)).toBeNull();
    }
  });

  test("OpenRouter-style ids (vendor/model:variant) are accepted, malformed ones are not", () => {
    const ok = "meta-llama/llama-3.3-70b-instruct:free";
    const parsed = parseModelState(model({ active: ok, available: [{ alias: ok, version: "or-free" }] }));
    expect(parsed?.active).toBe(ok);
    expect(parseModelState(model({ active: "a".repeat(96), available: [{ alias: "a".repeat(96), version: "v" }] }))).not.toBeNull();
    for (const bad of ["a//b", "/a", "a/", "a:b:c", "a:b/c", "a/b/c", "A/b", "a".repeat(97)]) {
      expect(parseModelState(model({ active: bad, available: [{ alias: bad, version: "v" }] }))).toBeNull();
    }
  });

  test("a malformed selector is dropped without rejecting the whole state", () => {
    const s = withModel({ active: "<script>", available: [] });
    expect(s).not.toBeNull();
    expect(s!.status.thinking_model).toBeNull();
    expect(modelView(s)).toBeNull();
  });

  test("ready: two models can be switched between, one cannot", () => {
    const two = modelView(withModel(model()))!;
    expect(two.disabled).toBe(false);
    expect(two.selected).toBe("gemma-4-e4b-it-qat");
    expect(two.options.map((o) => o.label)).toEqual([
      "gemma-4-e4b-it-qat (UD-Q4_K_XL)",
      "qwen3-4b-instruct-2507 (Q4_K_M)",
    ]);
    expect(two.health).toBe("ok");
    const one = modelView(withModel(model({ available: [{ alias: "gemma-4-e4b-it-qat", version: "UD-Q4_K_XL" }] })))!;
    expect(one.options).toHaveLength(1);
    expect(one.disabled).toBe(true);
    expect(one.message).toContain("--with-model");
  });

  test("switching shows the target and locks the selector; failed says what stayed", () => {
    const switching = modelView(
      withModel(model({ active: "qwen3-4b-instruct-2507", active_version: "Q4_K_M", state: "switching", target: "qwen3-4b-instruct-2507" })),
    )!;
    expect(switching.disabled).toBe(true);
    expect(switching.selected).toBe("qwen3-4b-instruct-2507");
    expect(switching.health).toBe("warn");
    const failed = modelView(withModel(model({ state: "failed", target: "qwen3-4b-instruct-2507" })))!;
    expect(failed.selected).toBe("gemma-4-e4b-it-qat");
    expect(failed.disabled).toBe(false);
    expect(failed.message).toContain("失敗");
  });
});

const MODEL = "a59cb814-0083-4369-8542-f51a29e72af7";
const SPEAKER = "e756b8e4-b606-4e15-99b1-3f9c6a1b2317";

const voice = (over: Record<string, unknown> = {}) => ({
  backend: "local",
  model_uuid: null,
  model_name: null,
  speaker_uuid: null,
  style_id: null,
  tuning: { speaking_rate: 1, pitch: 0, volume: 1, emotional_intensity: 1 },
  credit: null,
  key: { set: false, source: null, check: "unchecked" },
  last_error: null,
  save_error: null,
  preview_text: "こんにちは",
  ...over,
});

const withVoice = (v: unknown) =>
  state({
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      voice: v,
    },
  });

describe("voice state", () => {
  test("a state without voice settings has no voice view", () => {
    expect(state()!.status.voice).toBeNull();
    expect(voiceView(state())).toBeNull();
    expect(voiceView(null)).toBeNull();
  });

  test("the local voice list shows why a voice cannot be chosen and drops a malformed list", () => {
    const local = {
      active: "chibi-yamato",
      reader: "mecari",
      loading: null,
      voices: [
        { id: "supertonic", unavailable: "not_configured" },
        { id: "chibi-yamato", unavailable: null },
        { id: "chibi-mio", unavailable: null },
      ],
      readers: [
        { id: "yomi", unavailable: "missing_files" },
        { id: "mecari", unavailable: null },
      ],
      error: "files_changed",
    };
    const parsed = parseVoiceState({ ...voice(), local })!;
    expect(parsed.local?.active).toBe("chibi-yamato");
    const view = localVoiceView({ status: { voice: parsed } } as never)!;
    expect(view.voices[0]).toMatchObject({ disabled: true, checked: false });
    expect(view.voices[0]!.label).toContain("設定されていません");
    expect(view.voices[1]).toMatchObject({ checked: true, disabled: false });
    expect(view.readers?.map((r) => r.disabled)).toEqual([true, false]);
    expect(view.health).toBe("warn");
    const loading = localVoiceView({ status: { voice: parseVoiceState({ ...voice(), local: { ...local, loading: "supertonic" } })! } } as never)!;
    expect(loading.status).toContain("読み込んでいます");
    expect(loading.voices.every((v) => v.disabled)).toBe(true);
    // A stopped sidecar leaves Supertonic unchecked, so choosing it is a change.
    const stopped = localVoiceView({ status: { voice: parseVoiceState({ ...voice(), local: { ...local, active: "supertonic", error: "sidecar_exited" } })! } } as never)!;
    expect(stopped.voices.some((v) => v.checked)).toBe(false);
    expect(stopped.status).toBe("Supertonic が停止しました。もう一度選ぶと起動し直します");
    for (const bad of [{ ...local, active: "/path" }, { ...local, voices: [{ id: "x", unavailable: null }] }, 3]) {
      const state = parseVoiceState({ ...voice(), local: bad })!;
      expect(state.backend).toBe("local");
      expect(state.local).toBeUndefined();
    }
  });

  test("the voice engine is picked before the voice, following the one in use", () => {
    const local = { active: "chibi-mio", reader: "yomi", loading: null, voices: [], readers: [], error: null };
    const state = (over: object) => ({ status: { voice: parseVoiceState(voice(over))! } }) as never;
    const followed = voiceEngineView(state({ local }), null)!;
    expect(followed.engines.map((e) => e.id)).toEqual(["supertonic", "chibi", "aivis"]);
    expect(followed.shown).toBe("chibi");
    expect(followed.engines[1]!.label).toBe("chibi(使用中)");
    // Picking only changes what is shown, not what is marked as in use.
    const picked = voiceEngineView(state({ local }), "aivis")!;
    expect(picked.shown).toBe("aivis");
    expect(picked.engines[1]!.label).toBe("chibi(使用中)");
    expect(voiceEngineView(state({ local, backend: "aivis" }), null)!.shown).toBe("aivis");
    // Without local switching there is one local entry, and a stale pick is ignored.
    const plain = voiceEngineView(state({}), "chibi")!;
    expect(plain.engines.map((e) => e.id)).toEqual(["local", "aivis"]);
    expect(plain.shown).toBe("local");
    expect(voiceEngineView(null, null)).toBeNull();
  });

  test("parseVoiceState accepts exactly the documented shape", () => {
    expect(parseVoiceState(voice())?.backend).toBe("local");
    expect(
      parseVoiceState(
        voice({ backend: "aivis", model_uuid: MODEL, model_name: "まお", speaker_uuid: SPEAKER, style_id: 2, key: { set: true, source: "file", check: "valid" } }),
      )?.style_id,
    ).toBe(2);
    for (const bad of [
      null,
      "x",
      voice({ backend: "cloud" }),
      voice({ model_uuid: "../x" }),
      voice({ speaker_uuid: "nope" }),
      voice({ style_id: 32 }),
      voice({ style_id: 1.5 }),
      voice({ credit: "x".repeat(MAX_CREDIT_CHARS + 1) }),
      voice({ tuning: { speaking_rate: 2.5, pitch: 0, volume: 1, emotional_intensity: 1 } }),
      voice({ tuning: { speaking_rate: 1, pitch: -1.5, volume: 1, emotional_intensity: 1 } }),
      voice({ tuning: { speaking_rate: 1, pitch: 0, volume: 1, emotional_intensity: Number.NaN } }),
      voice({ key: { set: true, source: "somewhere", check: "valid" } }),
      voice({ key: { set: true, source: "file", check: "great" } }),
      voice({ key: { set: "yes", source: "file", check: "valid" } }),
      voice({ preview_text: "x".repeat(201) }),
    ]) {
      expect(parseVoiceState(bad)).toBeNull();
    }
  });

  test("a malformed voice block is dropped without rejecting the whole state", () => {
    const s = withVoice({ backend: "<script>" });
    expect(s).not.toBeNull();
    expect(s!.status.voice).toBeNull();
    expect(voiceView(s)).toBeNull();
  });

  test("the view says which voice speaks, where the key comes from and what failed", () => {
    const local = voiceView(withVoice(voice()))!;
    expect(local.summary).toContain("ローカル");
    expect(local.keyText).toBe("未設定");
    expect(local.canEnable).toBe(false);
    expect(local.live).toBe(false);
    expect(local.error).toBeNull();
    const aivis = voiceView(
      withVoice(
        voice({ backend: "aivis", model_uuid: MODEL, model_name: "まお", style_id: 2, key: { set: true, source: "environment", check: "rejected" }, last_error: "aivis-cloud: HTTP 401" }),
      ),
    )!;
    expect(aivis.summary).toContain("Aivis Cloud");
    expect(aivis.summary).toContain("まお");
    expect(aivis.summary).toContain("送信");
    expect(aivis.keyText).toContain("AIVIS_API");
    expect(aivis.keyText).toContain("拒否");
    expect(aivis.keyHealth).toBe("warn");
    expect(aivis.health).toBe("warn");
    expect(aivis.canEnable && aivis.live).toBe(true);
    expect(aivis.error).toContain("HTTP 401");
    expect(keyCheckLabel("valid")).toBe("有効");
    expect(keyCheckLabel("network_error")).toContain("ネットワーク");
    expect(keyCheckLabel("unchecked")).toBe("未確認");
  });
});

const wireModel = (over: Record<string, unknown> = {}) => ({
  uuid: MODEL,
  name: "まお",
  description: "いたずらっ子な小悪魔ボイス。\nクレジットは「AivisSpeech: まお」",
  category: "OriginalCharacter",
  voice_timbre: "YouthfulFemale",
  licenses: ["ACML 1.0"],
  speakers: [{ uuid: SPEAKER, name: "まお", styles: [{ name: "ノーマル", style_id: 0 }, { name: "あまあま", style_id: 3 }] }],
  ...over,
});

const searchBody = (models: unknown[], over: Record<string, unknown> = {}) => ({
  ok: true,
  detail: "",
  id: null,
  page: { total: models.length, page: 1, models },
  ...over,
});

describe("model search", () => {
  test("parses the typed page and keeps markup as plain strings", () => {
    const page = parseSearchPage(searchBody([wireModel({ name: "<img src=x onerror=alert(1)>" })]))!;
    expect(page.models).toHaveLength(1);
    expect(page.models[0].name).toBe("<img src=x onerror=alert(1)>");
    expect(page.models[0].speakers[0].styles.map((s) => s.style_id)).toEqual([0, 3]);
    expect(page.models[0].licenses).toEqual(["ACML 1.0"]);
  });

  test("a model that is not the documented shape is dropped, the page is not", () => {
    const page = parseSearchPage(
      searchBody([
        wireModel(),
        wireModel({ uuid: "not-a-uuid" }),
        wireModel({ name: "  " }),
        wireModel({ description: "x".repeat(401) }),
        wireModel({ licenses: "ACML" }),
        wireModel({ speakers: [{ uuid: "bad", name: "x", styles: [] }, { uuid: SPEAKER, name: "ok", styles: [{ name: "s", style_id: 32 }, { name: "t", style_id: 31 }] }] }),
        "x",
        null,
      ]),
    )!;
    expect(page.models).toHaveLength(2);
    expect(page.models[1].speakers.map((s) => s.name)).toEqual(["ok"]);
    expect(page.models[1].speakers[0].styles).toEqual([{ name: "t", style_id: 31 }]);
  });

  test("the page is bounded and a malformed answer is null", () => {
    const many = Array.from({ length: SEARCH_PAGE_SIZE + 10 }, (_, i) => wireModel({ uuid: `00000000-0000-0000-0000-${String(i).padStart(12, "0")}` }));
    expect(parseSearchPage(searchBody(many))!.models).toHaveLength(SEARCH_PAGE_SIZE);
    for (const bad of [
      null,
      "x",
      {},
      { page: null },
      searchBody([], { page: { total: -1, page: 1, models: [] } }),
      searchBody([], { page: { total: 1, page: 0, models: [] } }),
      searchBody([], { page: { total: 1, page: 1, models: "x" } }),
    ]) {
      expect(parseSearchPage(bad)).toBeNull();
    }
    expect(searchPageCount(0)).toBe(1);
    expect(searchPageCount(24)).toBe(1);
    expect(searchPageCount(25)).toBe(2);
    expect(searchPageCount(77)).toBe(4);
  });
});

describe("voice inputs", () => {
  test("the credit line is prefilled from the model name, bounded, plain text", () => {
    expect(creditFor("まお")).toBe("AivisSpeech: まお");
    expect(creditFor("  まお ")).toBe("AivisSpeech: まお");
    expect([...creditFor("あ".repeat(500))]).toHaveLength(MAX_CREDIT_CHARS);
    expect(checkCredit(" AivisSpeech: まお ")).toEqual({ ok: true, text: "AivisSpeech: まお" });
    expect(checkCredit("   ").ok).toBe(false);
    expect(checkCredit("a\nb").ok).toBe(false);
    expect(checkCredit("あ".repeat(MAX_CREDIT_CHARS)).ok).toBe(true);
    expect(checkCredit("あ".repeat(MAX_CREDIT_CHARS + 1)).ok).toBe(false);
  });

  test("the key is trimmed and refuses whitespace, control characters and length", () => {
    expect(checkKey("  sk-abc  ")).toEqual({ ok: true, key: "sk-abc" });
    expect(checkKey("").ok).toBe(false);
    expect(checkKey("two words").ok).toBe(false);
    expect(checkKey("a\u0007b").ok).toBe(false);
    expect(checkKey("k".repeat(MAX_KEY_CHARS)).ok).toBe(true);
    expect(checkKey("k".repeat(MAX_KEY_CHARS + 1)).ok).toBe(false);
  });

  test("the keyword may be empty, not long, not controlled", () => {
    expect(checkKeyword("  ")).toEqual({ ok: true, keyword: "" });
    expect(checkKeyword("ツンデレ")).toEqual({ ok: true, keyword: "ツンデレ" });
    expect(checkKeyword("a".repeat(65)).ok).toBe(false);
    expect(checkKeyword("a\nb").ok).toBe(false);
  });

  test("tuning values are clamped to the API's bounds and rounded", () => {
    expect(clampTuning("speaking_rate", 0.1)).toBe(0.5);
    expect(clampTuning("speaking_rate", 3)).toBe(2);
    expect(clampTuning("pitch", -2)).toBe(-1);
    expect(clampTuning("pitch", 0.30000000000000004)).toBe(0.3);
    expect(clampTuning("volume", -1)).toBe(0);
    expect(clampTuning("emotional_intensity", 9)).toBe(2);
    expect(clampTuning("pitch", Number.NaN)).toBe(0);
    expect(clampTuning("volume", Number.NaN)).toBe(1);
    expect(tuningPatch("pitch", 5)).toEqual({ pitch: 1 });
  });

  test("the enable patch carries the whole choice and the egress confirmation", () => {
    const model: VoiceModel = parseSearchPage(searchBody([wireModel()]))!.models[0];
    expect(defaultSelection(model)).toEqual({ speakerUuid: SPEAKER, styleId: 0 });
    expect(defaultSelection({ ...model, speakers: [] })).toEqual({ speakerUuid: null, styleId: null });
    const patch = enablePatch({ model, speakerUuid: SPEAKER, styleId: 3, credit: "AivisSpeech: まお", confirmEgress: true });
    expect(patch).toEqual({
      backend: "aivis",
      model_uuid: MODEL,
      model_name: "まお",
      speaker_uuid: SPEAKER,
      style_id: 3,
      credit: "AivisSpeech: まお",
      confirm_egress: true,
    });
    // There is no key field in a patch.
    expect(Object.keys(patch).some((k) => /key/i.test(k))).toBe(false);
  });
});

// ---- Stream chat connections (#361) ----

const platformState = (over: Record<string, unknown> = {}) => ({
  state: "disconnected",
  target: null,
  saved_target: null,
  sidecar_found: true,
  messages_accepted: 0,
  messages_dropped: 0,
  dropped_queue_full: 0,
  dropped_refused: 0,
  messages_per_minute: 0,
  restarts: 0,
  last_error: null,
  ...over,
});

const ingress = (over: Record<string, unknown> = {}) => ({
  twitch: platformState(),
  youtube: platformState(),
  youtube_key: { set: false, source: null },
  save_error: null,
  ...over,
});

const withIngress = (value: unknown) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      chat_ingress: value,
    },
    replies: [],
    avatar_url: null,
  });

describe("chat connection state", () => {
  test("absent or malformed state hides the card instead of failing the page", () => {
    expect(chatIngressView(state())).toBeNull();
    expect(chatIngressView(null)).toBeNull();
    for (const bad of [
      null,
      "x",
      {},
      ingress({ twitch: platformState({ state: "exploded" }) }),
      ingress({ youtube: platformState({ messages_accepted: -1 }) }),
      ingress({ youtube: platformState({ messages_dropped: 1.5 }) }),
      ingress({ twitch: platformState({ target: 5 }) }),
      ingress({ youtube_key: { set: "yes", source: null } }),
      ingress({ youtube_key: { set: true, source: "registry" } }),
      ingress({ save_error: 7 }),
    ]) {
      expect(chatIngressView(withIngress(bad))).toBeNull();
    }
    expect(parseChatIngressState(ingress())).not.toBeNull();
  });

  test("a connected channel shows its counters and the last choice is only offered", () => {
    const s = withIngress(
      ingress({
        twitch: platformState({ state: "connected", target: "somechannel", saved_target: "somechannel", messages_accepted: 12, messages_dropped: 3, messages_per_minute: 40 }),
        youtube: platformState({ saved_target: "dQw4w9WgXcQ" }),
      }),
    );
    const view = chatIngressView(s)!;
    expect(view.twitch.stateText).toBe("接続済み");
    expect(view.twitch.detail).toBe("#somechannel — 受理 12 件 / 破棄 3 件 / 直近1分 40 件");
    expect(view.twitch.canDisconnect).toBe(true);
    expect(view.twitch.health).toBe("ok");
    // Not connected, but the saved video is offered to prefill (never auto-connected).
    expect(view.youtube.stateText).toBe("未接続");
    expect(view.youtube.prefill).toBe("dQw4w9WgXcQ");
    expect(view.youtube.canDisconnect).toBe(false);
  });

  test("YouTube needs a key and a missing sidecar blocks connecting", () => {
    const noKey = chatIngressView(withIngress(ingress()))!;
    expect(noKey.twitch.canConnect).toBe(true);
    expect(noKey.youtube.canConnect).toBe(false);
    expect(noKey.youtube.blocked).toContain("APIキー");
    expect(noKey.keyText).toBe("未設定");
    const keyed = chatIngressView(withIngress(ingress({ youtube_key: { set: true, source: "file" } })))!;
    expect(keyed.youtube.canConnect).toBe(true);
    expect(keyed.keyText).toContain("ファイル");
    const env = chatIngressView(withIngress(ingress({ youtube_key: { set: true, source: "environment" } })))!;
    expect(env.keyText).toContain("YOUTUBE_API_KEY");
    const missing = chatIngressView(withIngress(ingress({ twitch: platformState({ sidecar_found: false }) })))!;
    expect(missing.twitch.canConnect).toBe(false);
    expect(missing.twitch.blocked).toContain("twitch-chat-ingress");
  });

  test("backoff and failure are warnings that can be disconnected", () => {
    const view = chatIngressView(
      withIngress(
        ingress({
          twitch: platformState({ state: "backoff", target: "abc", restarts: 2, last_error: "the sidecar stopped (exit code 1)" }),
          youtube: platformState({ state: "failed", target: "dQw4w9WgXcQ", last_error: "the key was rejected" }),
        }),
      ),
    )!;
    expect(view.twitch.health).toBe("warn");
    expect(view.twitch.stateText).toContain("再起動 2 回");
    expect(view.twitch.canDisconnect).toBe(true);
    expect(view.youtube.health).toBe("warn");
    expect(view.youtube.error).toBe("the key was rejected");
    expect(view.youtube.canDisconnect).toBe(true);
  });
});

describe("chat connection inputs", () => {
  test("a Twitch channel is lowercased and strict, like the app", () => {
    expect(checkTwitchChannel("  Some_Channel1 ")).toEqual({ ok: true, target: "some_channel1" });
    for (const bad of ["", "ab", "#abc", "a b", "ab-c", "https://twitch.tv/abc", "a".repeat(26), "日本語です"]) {
      expect(checkTwitchChannel(bad).ok).toBe(false);
    }
  });

  test("a YouTube video id or one of the three link shapes is accepted", () => {
    for (const ok of [
      "dQw4w9WgXcQ",
      " dQw4w9WgXcQ ",
      "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
      "https://youtube.com/watch?v=dQw4w9WgXcQ&t=10s",
      "http://m.youtube.com/watch?feature=share&v=dQw4w9WgXcQ",
      "https://www.youtube.com/live/dQw4w9WgXcQ",
      "https://www.youtube.com/live/dQw4w9WgXcQ?feature=share",
      "https://youtu.be/dQw4w9WgXcQ",
    ]) {
      expect(checkYoutubeVideo(ok)).toEqual({ ok: true, target: "dQw4w9WgXcQ" });
    }
    for (const bad of [
      "",
      "short",
      "dQw4w9WgXcQ1",
      "https://example.com/watch?v=dQw4w9WgXcQ",
      "https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ",
      "https://user:pw@www.youtube.com/watch?v=dQw4w9WgXcQ",
      "https://www.youtube.com:8443/watch?v=dQw4w9WgXcQ",
      "javascript:alert(1)",
      "https://www.youtube.com/channel/UC1234567890123456789012",
      "https://www.youtube.com/watch",
      "https://www.youtube.com/watch/extra?v=dQw4w9WgXcQ",
      "https://youtu.be/",
      "x".repeat(MAX_CHAT_TARGET_CHARS + 1),
    ]) {
      expect(checkYoutubeVideo(bad).ok).toBe(false);
    }
  });

  test("the connect body carries a platform and the normalized target only", () => {
    expect(connectBody("twitch", " Abc ")).toEqual({ ok: true, body: { platform: "twitch", target: "abc" } });
    expect(connectBody("youtube", "https://youtu.be/dQw4w9WgXcQ")).toEqual({
      ok: true,
      body: { platform: "youtube", target: "dQw4w9WgXcQ" },
    });
    expect(connectBody("youtube", "nope").ok).toBe(false);
    expect(CHAT_PLATFORMS).toEqual(["twitch", "youtube"]);
  });
});

// ---- VRM avatar choice (#362) ----

const H1 = "1".repeat(64);
const H2 = "2".repeat(64);
const H3 = "3".repeat(64);

const avMeta = (over: Record<string, unknown> = {}) => ({
  spec: "vrm1",
  name: "Test Girl",
  version: "1.0",
  authors: ["Ann"],
  copyright: null,
  contact: null,
  license_url: "https://vrm.dev/licenses/1.0/",
  other_license_url: null,
  license_name: null,
  avatar_permission: "everyone",
  commercial_usage: "corporation",
  allow_redistribution: false,
  modification: "prohibited",
  credit_notation: "unnecessary",
  allow_violent_usage: false,
  allow_sexual_usage: false,
  allow_political_or_religious_usage: true,
  allow_antisocial_or_hate_usage: false,
  warnings: [],
  credit: null,
  ...over,
});

const avModel = (id: string, over: Record<string, unknown> = {}, metaOver: Record<string, unknown> | null = {}) => ({
  id,
  size: 1024 * 1024,
  name: "Test Girl",
  warnings: [],
  meta: metaOver === null ? null : avMeta(metaOver),
  ...over,
});

const avatar = (over: Record<string, unknown> = {}) => ({
  active: "sample",
  active_id: H1,
  credit: null,
  sample: avModel(H1, { name: "Sample" }, { name: "Sample" }),
  models: [] as unknown[],
  pending: null,
  max_models: 5,
  max_upload_bytes: MAX_VRM_BYTES,
  renderer_model: H1,
  last_error: null,
  save_error: null,
  ...over,
});

const avatarState = (over: Record<string, unknown> = {}) =>
  state({ status: { ...state()!.status, avatar_model: avatar(over) } });

describe("avatar state", () => {
  test("a state without the avatar store has no avatar view", () => {
    expect(avatarView(state())).toBeNull();
    expect(avatarView(null)).toBeNull();
  });

  test("parseAvatarState accepts exactly the documented shape", () => {
    expect(parseAvatarState(avatar())).not.toBeNull();
    for (const bad of [
      null,
      "x",
      avatar({ active: "../model.vrm" }),
      avatar({ active: "ABCDEF" }),
      avatar({ active_id: "nope" }),
      avatar({ renderer_model: 7 }),
      avatar({ models: "x" }),
      avatar({ models: [avModel("short")] }),
      avatar({ models: [avModel(H2), avModel(H2)] }),
      avatar({ pending: avModel(H2, { warnings: ["made_up"] }) }),
      avatar({ pending: avModel(H2, {}, { spec: "vrm2" }) }),
      avatar({ pending: avModel(H2, {}, { authors: "Ann" }) }),
      avatar({ pending: avModel(H2, {}, { authors: Array(9).fill("a") }) }),
      avatar({ pending: avModel(H2, {}, { name: "あ".repeat(301) }) }),
      avatar({ pending: avModel(H2, {}, { allow_redistribution: "yes" }) }),
      avatar({ pending: avModel(H2, { size: -1 }) }),
      avatar({ max_models: -1 }),
      avatar({ last_error: 7 }),
    ]) {
      expect(parseAvatarState(bad)).toBeNull();
    }
  });

  test("a malformed avatar block is dropped without rejecting the whole state", () => {
    const s = state({ status: { ...state()!.status, avatar_model: { active: 7 } } });
    expect(s).not.toBeNull();
    expect(s!.status.avatar_model).toBeNull();
    expect(avatarView(s)).toBeNull();
  });
});

describe("avatar view", () => {
  test("local choices use opaque ids, actual hashes and cannot be deleted", () => {
    const local = { choice: H2, name: "aka.inx", hash: H3, size: 1024 };
    const fields = { active: H2, active_id: H3, renderer_model: H3, local_models: [local] };
    const view = avatarView(avatarState(fields))!;
    expect(view.summary).toBe("使用中: aka.inx");
    expect(view.choices.find(c => c.id === H2)).toMatchObject({ active: true, deletable: false });
    expect(view.mismatch).toBe(false);
    expect(avatarView(avatarState({...fields, renderer_model: H1}))!.mismatch).toBe(true);
    for (const row of [{...local, name:"../aka.inx"}, {...local, name:"aka.vrm"}, {...local, size:MAX_VRM_BYTES+1}, {...local, hash:"bad"}]) {
      expect(parseAvatarState(avatar({local_models:[row]}))).toBeNull();
    }
    expect(parseAvatarState(avatar({local_models:[local, local]}))).toBeNull();
    expect(parseAvatarState(avatar({local_models:Array(9).fill(local)}))).toBeNull();
  });
  test("the sample is active at first, with its licence and nothing to delete", () => {
    const view = avatarView(avatarState())!;
    expect(view.summary).toBe("使用中: サンプル — Sample");
    expect(view.health).toBe("ok");
    expect(view.choices).toHaveLength(1);
    expect(view.choices[0]).toMatchObject({ id: "sample", active: true, deletable: false });
    expect(view.pending).toBeNull();
    expect(view.mismatch).toBe(false);
    expect(view.activeRows.find(([l]) => l === "作者")?.[1]).toBe("Ann");
  });

  test("a pending model shows its licence and warns when the use may not be allowed", () => {
    const pending = avModel(
      H2,
      { name: "Restricted", warnings: ["author_only", "non_commercial_only", "credit_required"] },
      {
        name: "Restricted",
        avatar_permission: "onlyAuthor",
        commercial_usage: "personalNonProfit",
        credit_notation: "required",
        credit: "Restricted / Ann",
        warnings: ["author_only", "non_commercial_only", "credit_required"],
      },
    );
    const view = avatarView(avatarState({ pending }))!;
    expect(view.pending).not.toBeNull();
    const p = view.pending!;
    expect(p.id).toBe(H2);
    expect(p.title).toBe("Restricted");
    expect(p.restrictive).toBe(true);
    expect(p.warnings).toEqual([
      AVATAR_WARNING_TEXT.author_only,
      AVATAR_WARNING_TEXT.non_commercial_only,
      AVATAR_WARNING_TEXT.credit_required,
    ]);
    expect(p.credit).toBe("Restricted / Ann");
    expect(p.rows.find(([l]) => l === "アバターを使える人")?.[1]).toBe("作者のみ(onlyAuthor)");
    expect(p.rows.find(([l]) => l === "営利利用")?.[1]).toBe("個人・非営利のみ(personalNonProfit)");
    expect(p.question).toContain("最終的な判断はあなたに任されています");
  });

  test("a credit duty alone is not a restriction", () => {
    const pending = avModel(H2, { warnings: ["credit_required"] }, { warnings: ["credit_required"], credit: "X / Y" });
    expect(avatarView(avatarState({ pending }))!.pending!.restrictive).toBe(false);
  });

  test("stored models can be selected, the active one cannot be deleted", () => {
    const view = avatarView(
      avatarState({
        active: H2,
        active_id: H2,
        models: [avModel(H2, { name: "Two" }), avModel(H3, { name: "Three", warnings: ["licence_not_stated"] }, null)],
      }),
    )!;
    expect(view.summary).toBe("使用中: Two");
    const two = view.choices.find((c) => c.id === H2)!;
    const three = view.choices.find((c) => c.id === H3)!;
    const sample = view.choices.find((c) => c.id === "sample")!;
    expect([two.active, two.deletable]).toEqual([true, false]);
    expect([three.active, three.deletable]).toEqual([false, true]);
    expect(sample.active).toBe(false);
    expect(three.warnings).toEqual([AVATAR_WARNING_TEXT.licence_not_stated]);
    // Hash prefixes in the label let two models of one name be told apart.
    expect(two.label).toContain(H2.slice(0, 8));
  });

  test("a restrictive active model is a warning health", () => {
    const view = avatarView(
      avatarState({
        active: H2,
        active_id: H2,
        models: [avModel(H2, { warnings: ["licensed_persons_only"] }, { warnings: ["licensed_persons_only"] })],
      }),
    )!;
    expect(view.health).toBe("warn");
    expect(view.activeWarnings).toEqual([AVATAR_WARNING_TEXT.licensed_persons_only]);
  });

  test("a page that shows another model than the active one is reported", () => {
    expect(avatarView(avatarState({ renderer_model: H2 }))!.mismatch).toBe(true);
    expect(avatarView(avatarState({ renderer_model: null }))!.mismatch).toBe(false);
    expect(avatarView(avatarState({ active_id: null, renderer_model: H2 }))!.mismatch).toBe(false);
  });

  test("errors are shown, the last request's first", () => {
    expect(avatarView(avatarState({ last_error: "refused: not_glb" }))!.error).toBe("refused: not_glb");
    expect(avatarView(avatarState({ save_error: "disk full" }))!.error).toContain("disk full");
    expect(avatarView(avatarState())!.error).toBeNull();
  });

  test("model text stays plain strings and is never turned into markup or a link", () => {
    const evil = "<img src=x onerror=alert(1)>";
    const view = avatarView(
      avatarState({ pending: avModel(H2, { name: evil }, { name: evil, license_url: "javascript:alert(1)", authors: [evil] }) }),
    )!;
    const p = view.pending!;
    expect(p.title).toBe(evil);
    expect(p.rows.find(([l]) => l === "ライセンスURL")?.[1]).toBe("javascript:alert(1)");
    expect(p.rows.find(([l]) => l === "作者")?.[1]).toBe(evil);
  });
});

describe("licence rows", () => {
  test("VRM 0.x spellings and unknown values are shown as the file wrote them", () => {
    const rows = licenceRows(
      avMeta({
        spec: "vrm0",
        avatar_permission: "OnlyAuthor",
        commercial_usage: "Disallow",
        license_name: "CC_BY_NC",
        modification: null,
        credit_notation: null,
        allow_redistribution: null,
      }) as never,
    );
    expect(rows.find(([l]) => l === "規格")?.[1]).toBe("VRM 0.x");
    expect(rows.find(([l]) => l === "アバターを使える人")?.[1]).toBe("作者のみ(OnlyAuthor)");
    expect(rows.find(([l]) => l === "営利利用")?.[1]).toBe("営利利用不可(Disallow)");
    expect(rows.find(([l]) => l === "ライセンス名")?.[1]).toBe("CC_BY_NC");
    expect(rows.find(([l]) => l === "改変")?.[1]).toBe("(記載なし)");
    expect(valueLabel("commercial_usage", "somethingNew")).toBe("somethingNew");
    expect(valueLabel("commercial_usage", null)).toBe("(記載なし)");
  });
});

describe("avatar file check", () => {
  const glb = new Uint8Array([0x67, 0x6c, 0x54, 0x46, 2, 0, 0, 0, 0, 0, 0, 0]);
  test("a glTF binary of a sane size passes", () => {
    expect(checkVrmFile({ name: "a.vrm", size: 1000 }, glb)).toEqual({ ok: true });
    expect(checkVrmFile({ name: "a.vrm", size: MAX_VRM_BYTES }, glb)).toEqual({ ok: true });
  });

  test("an empty, oversized or renamed file is refused with a reason", () => {
    expect(checkVrmFile({ name: "a.vrm", size: 0 }, glb).ok).toBe(false);
    const big = checkVrmFile({ name: "a.vrm", size: MAX_VRM_BYTES + 1 }, glb);
    expect(big.ok).toBe(false);
    const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
    const renamed = checkVrmFile({ name: "avatar.vrm", size: 5000 }, png);
    expect(renamed.ok).toBe(false);
    expect(checkVrmFile({ name: "a.vrm", size: 5000 }, new Uint8Array([0x67, 0x6c])).ok).toBe(false);
  });
});

const usage = (over: Record<string, unknown> = {}) => ({
  prompt_tokens: 1000,
  completion_tokens: 234,
  cost_micro_usd: 12_340,
  turns_with_usage: 3,
  turns_unknown_usage: 0,
  turns_cost_reported: 3,
  cap_micro_usd: null,
  cap_tripped: false,
  suspended_calls: 0,
  ...over,
});

const withUsage = (u: unknown) =>
  state({
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      thinking_usage: u,
    },
  });

describe("thinking usage (#367)", () => {
  test("no meter means no usage card", () => {
    expect(usageView(state())).toBeNull();
    expect(usageView(null)).toBeNull();
    expect(usageView(withUsage({ prompt_tokens: "many" }))).toBeNull();
    expect(parseUsageState(usage({ cost_micro_usd: -1 }))).toBeNull();
    expect(parseUsageState(usage({ cap_tripped: "yes" }))).toBeNull();
  });

  test("shows the session tokens and cost", () => {
    const view = usageView(withUsage(usage()))!;
    expect(view.summary).toBe("今回の配信: 1,234 トークン · $0.0123");
    expect(view.cap).toBe("");
    expect(view.health).toBe("ok");
  });

  test("an unreported cost is unknown, never $0", () => {
    const tokensOnly = usageView(withUsage(usage({ cost_micro_usd: null, turns_cost_reported: 0 })))!;
    expect(tokensOnly.summary).toBe("今回の配信: 1,234 トークン · 金額は不明");
    expect(tokensOnly.summary).not.toContain("$0");
    const none = usageView(withUsage(usage({ prompt_tokens: 0, completion_tokens: 0, cost_micro_usd: null, turns_with_usage: 0, turns_unknown_usage: 2, turns_cost_reported: 0 })))!;
    expect(none.summary).toContain("不明");
    expect(none.summary).not.toContain("$");
    const idle = usageView(withUsage(usage({ prompt_tokens: 0, completion_tokens: 0, cost_micro_usd: null, turns_with_usage: 0, turns_cost_reported: 0 })))!;
    expect(idle.summary).toContain("まだ応答がありません");
  });

  test("a partly reported cost is a lower bound", () => {
    const view = usageView(withUsage(usage({ turns_with_usage: 3, turns_unknown_usage: 1, turns_cost_reported: 2 })))!;
    expect(view.summary).toBe("今回の配信: 1,234 トークン · $0.0123 以上(2回分は金額不明)");
  });

  test("shows the cap, and that it tripped", () => {
    const armed = usageView(withUsage(usage({ cap_micro_usd: 5_000_000 })))!;
    expect(armed.cap).toContain("上限 $5.0000");
    expect(armed.health).toBe("ok");
    const tripped = usageView(withUsage(usage({ cap_micro_usd: 12_000, cap_tripped: true, suspended_calls: 2 })))!;
    expect(tripped.cap).toContain("上限 $0.0120 に達したため");
    expect(tripped.cap).toContain("定型の返し");
    expect(tripped.health).toBe("warn");
  });
});

// ---- First-run wording (#384) ----
describe("reasonText", () => {
  test("maps the avatar renderer states the host reports", () => {
    expect(reasonText("Unavailable: local avatar renderer is Disconnected")).toBe("アバター画面が開かれていません");
    expect(reasonText("Unavailable: local avatar renderer is Handshaking")).toContain("接続しています");
    expect(reasonText("Unavailable: local avatar renderer is Degraded")).toContain("遅れ");
    expect(avatarLinkState("Unavailable: local avatar renderer is Disconnected")).toBe("disconnected");
    expect(avatarLinkState("Unavailable: local avatar renderer is Ready")).toBe("none");
    expect(avatarLinkState(null)).toBe("none");
  });
  test("maps the stable audio messages", () => {
    expect(reasonText("Unavailable: audio output busy ending playback")).toContain("音声を止めている");
    expect(reasonText("audio stop did not complete within its bound")).toContain("確認できません");
  });
  test("unknown text passes through, empty stays empty, long text is bounded", () => {
    expect(reasonText("ffplay missing")).toBe("ffplay missing");
    expect(reasonText("")).toBe("");
    expect(reasonText(null)).toBe("");
    const long = reasonText("x".repeat(50_000));
    expect(long.length).toBeLessThanOrEqual(MAX_HOST_TEXT_CHARS + 1);
    expect(avatarLinkState("y".repeat(50_000) + "local avatar renderer is Disconnected")).toBe("none");
  });
  test("statusRows translates the avatar row and keeps the raw text", () => {
    const row = statusRows(
      state({ status: { ...state()!.status, avatar_error: "Unavailable: local avatar renderer is Disconnected" } })!,
    ).find((r) => r.label === "アバター");
    expect(row?.value).toBe("アバター画面が開かれていません");
    expect(row?.raw).toBe("Unavailable: local avatar renderer is Disconnected");
    expect(row?.health).toBe("warn");
  });
});

describe("controlResultText", () => {
  test("stop with audio and avatar detail", () => {
    const r = controlResultText("stop", true, "stopped 2 items; audio_stop=hard_stopped avatar_reset=ok", 200);
    expect(r.text).toBe("停止しました(2件の発話を止めました、音声を止めました、アバターを戻しました)");
    expect(r.raw).toBe("stopped 2 items; audio_stop=hard_stopped avatar_reset=ok");
  });
  test("each audio token and a failed reset", () => {
    expect(controlResultText("stop", true, "stopped 0 items; audio_stop=nothing_playing avatar_reset=failed", 200).text).toBe(
      "停止しました(止める発話はありませんでした、再生中の音声はありませんでした、アバターを戻せませんでした)",
    );
    expect(controlResultText("stop", true, "stopped 1 items; audio_stop=faded_40ms avatar_reset=ok", 200).text).toContain("フェード");
    expect(controlResultText("stop", true, "stopped 1 items; audio_stop=unsupported avatar_reset=ok", 200).text).toContain("対応していません");
    expect(controlResultText("stop", true, "stopped 1 items; audio_stop=unconfirmed avatar_reset=ok", 200).text).toContain("確認できません");
  });
  test("mute, unknown token and unknown detail", () => {
    expect(controlResultText("mute", true, "muted; audio_stop=hard_stopped avatar_reset=ok", 200).text).toBe(
      "ミュートしました(音声を止めました、アバターを戻しました)",
    );
    expect(controlResultText("mute", true, "muted", 200).text).toBe("ミュートしました");
    expect(controlResultText("stop", true, "stopped 1 items; audio_stop=weird avatar_reset=ok", 200).text).toContain("音声: weird");
    expect(controlResultText("stop", true, "something new", 200).text).toBe("停止しました: something new");
    expect(controlResultText("stop", true, "stopped 1 items; audio_stop=__proto__ avatar_reset=ok", 200).text).toContain("音声: __proto__");
  });
  test("failure, missing and oversized detail never throw", () => {
    expect(controlResultText("stop", false, "rejected: nope", 200).text).toBe("失敗しました: rejected: nope");
    expect(controlResultText("stop", false, undefined, 500).text).toBe("失敗しました (500)");
    expect(controlResultText("stop", true, 42, 200).text).toBe("停止しました");
    expect(controlResultText("stop", true, "z".repeat(100_000), 200).text.length).toBeLessThan(MAX_HOST_TEXT_CHARS + 20);
  });
});

describe("connectionText", () => {
  test("connected, connecting and lost are distinct", () => {
    const texts = (["connecting", "connected", "reconnecting", "lost", "no-token", "mismatch"] as const).map((kind) => connectionText({ kind }));
    expect(new Set(texts).size).toBe(texts.length);
    expect(connectionText({ kind: "connected" })).toBe("接続済み");
    expect(connectionText({ kind: "reconnecting" })).toContain("再接続中");
    expect(connectionText({ kind: "lost" })).toContain("切断されました");
    expect(connectionText({ kind: "http-error", status: 502 })).toContain("502");
    expect(connectionText({ kind: "http-error", status: Number.NaN })).toContain("0");
  });
});

describe("shutdown (#449)", () => {
  test("an accepted shutdown shows the ended message, never reconnecting", () => {
    const r = shutdownResultText(true, "shutting down; stopped 1 items; audio_stop=hard_stopped avatar_reset=ok", 200);
    expect(r.ended).toBe(true);
    expect(r.text).toBe(SHUTDOWN_ENDED_TEXT);
    expect(r.text).toContain("aivtuber-setup start");
    expect(r.text).not.toContain("再接続");
    expect(connectionText({ kind: "ended" })).not.toContain("再接続");
    expect(connectionText({ kind: "ended" })).toContain("終了");
  });
  test("a refusal keeps the page live and says the app is still running", () => {
    const r = shutdownResultText(false, "authentication failed", 409);
    expect(r.ended).toBe(false);
    expect(r.text).toBe("終了できませんでした: authentication failed");
    expect(shutdownResultText(true, "x", 500).ended).toBe(false);
    expect(shutdownResultText(false, undefined, 503).text).toBe("終了できませんでした (503)");
  });
  test("the confirm text warns that a running stream stops", () => {
    expect(SHUTDOWN_CONFIRM_TEXT).toBe("配信中なら止まります。アプリを終了しますか?");
  });
});

describe("shouldReloadForHash", () => {
  test("reloads only for a well-formed token fragment", () => {
    expect(shouldReloadForHash("#token=" + "cd".repeat(32))).toBe(true);
    expect(shouldReloadForHash("")).toBe(false);
    expect(shouldReloadForHash("#")).toBe(false);
    expect(shouldReloadForHash("#token=")).toBe(false);
    expect(shouldReloadForHash("#token=short")).toBe(false);
    expect(shouldReloadForHash("#x=1&token=" + "cd".repeat(32))).toBe(false);
  });
});

// ---- voice input (#400) ----

const voiceInput = (over: Record<string, unknown> = {}) => ({
  composed: true,
  state: "off",
  thinking_remote: false,
  ...over,
});

const withVoiceInput = (value: unknown) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      ...(value === undefined ? {} : { voice_input: value }),
    },
    replies: [],
    avatar_url: null,
  });

describe("voice input device and duplex (#396)", () => {
  test("the card shows the open device, the reported names and the remembered choice", () => {
    const view = voiceInputView(
      withVoiceInput(
        voiceInput({
          state: "on",
          device: "Line (YAMAHA AG06/AG03)",
          selected_device: "Line (YAMAHA AG06/AG03)",
          devices: ["Mic A", "Line (YAMAHA AG06/AG03)"],
          duplex: "half",
          dropped_during_playback: 3,
        }),
      ),
    )!;
    expect(view.deviceText).toBe("使用中のマイク: Line (YAMAHA AG06/AG03)");
    expect(view.deviceOptions.map((o) => o.value)).toEqual(["", "Mic A", "Line (YAMAHA AG06/AG03)"]);
    expect(view.deviceSelected).toBe("Line (YAMAHA AG06/AG03)");
    expect(view.headset).toBe(false);
    expect(view.droppedText).toContain("3");
    // A remembered name the microphone did not list is still offered, so the
    // select never silently shows another device.
    const unlisted = voiceInputView(withVoiceInput(voiceInput({ selected_device: "Gone", devices: ["Mic A"] })))!;
    expect(unlisted.deviceOptions.map((o) => o.value)).toEqual(["", "Mic A", "Gone"]);
    expect(unlisted.deviceText).toBe("マイク: Gone");
    const plain = voiceInputView(withVoiceInput(voiceInput()))!;
    expect(plain.deviceSelected).toBe("");
    expect(plain.droppedText).toBeNull();
    expect(voiceInputView(withVoiceInput(voiceInput({ duplex: "full" })))!.headset).toBe(true);
  });

  test("malformed device fields drop the state", () => {
    for (const bad of [
      voiceInput({ device: 3 }),
      voiceInput({ selected_device: "" }),
      voiceInput({ devices: "Mic" }),
      voiceInput({ devices: [1] }),
      voiceInput({ devices: Array.from({ length: 33 }, (_, i) => `d${i}`) }),
      voiceInput({ devices: ["x".repeat(129)] }),
      voiceInput({ duplex: "both" }),
      voiceInput({ dropped_during_playback: -1 }),
    ]) {
      expect(voiceInputView(withVoiceInput(bad))).toBeNull();
    }
  });

  test("the request bodies carry only the choice", () => {
    expect(voiceInputDeviceBody("")).toEqual({ device: null });
    expect(voiceInputDeviceBody("Mic A")).toEqual({ device: "Mic A" });
    expect(voiceInputDuplexBody(true)).toEqual({ duplex: "full" });
    expect(voiceInputDuplexBody(false)).toEqual({ duplex: "half" });
    expect(voiceInputChoiceResultText("マイク", true, "x", 200)).toBe("マイクを変更しました");
    expect(voiceInputChoiceResultText("マイク", false, "refused", 409)).toContain("refused");
  });
});

describe("voice input state", () => {
  test("a host that does not send the field hides the toggle", () => {
    // An older app: no `voice_input` key at all.
    const older = withVoiceInput(undefined);
    expect(older).not.toBeNull();
    expect(older!.status.voice_input ?? null).toBeNull();
    expect(voiceInputView(older)).toBeNull();
    expect(voiceInputView(null)).toBeNull();
    expect(voiceInputView(state())).toBeNull();
  });

  test("anything but the documented shape is dropped, not fatal", () => {
    for (const bad of [
      null,
      "on",
      7,
      [],
      {},
      voiceInput({ composed: "yes" }),
      voiceInput({ composed: undefined }),
      voiceInput({ state: "listening" }),
      voiceInput({ state: 1 }),
      voiceInput({ thinking_remote: "no" }),
      voiceInput({ thinking_remote: undefined }),
      voiceInput({ state: "failed", reason: 3 }),
      voiceInput({ state: "failed", reason: "x".repeat(MAX_VOICE_INPUT_REASON_CHARS + 1) }),
    ]) {
      expect(parseVoiceInputState(bad)).toBeNull();
      const parsed = withVoiceInput(bad);
      expect(parsed).not.toBeNull();
      expect(voiceInputView(parsed)).toBeNull();
    }
    expect(parseVoiceInputState(voiceInput())).toEqual({
      composed: true,
      state: "off",
      reason: null,
      thinking_remote: false,
      device: null,
      selected_device: null,
      devices: [],
      duplex: "full",
      dropped_during_playback: 0,
      level: null,
      speech_prob: null,
    });
    // The host omits `reason` unless failed; null and the longest reason are fine.
    expect(parseVoiceInputState(voiceInput({ state: "failed", reason: null }))!.reason).toBeNull();
    const longest = "あ".repeat(MAX_VOICE_INPUT_REASON_CHARS);
    expect(parseVoiceInputState(voiceInput({ state: "failed", reason: longest }))!.reason).toBe(longest);
  });

  test("a state that is not composed stays hidden", () => {
    expect(voiceInputView(withVoiceInput(voiceInput({ composed: false })))).toBeNull();
    expect(voiceInputView(withVoiceInput(voiceInput({ composed: false, state: "on" })))).toBeNull();
  });

  test("the three states in Japanese, with the buttons each one allows", () => {
    const off = voiceInputView(withVoiceInput(voiceInput()))!;
    expect(off.stateText).toBe("オフ");
    expect(off.health).toBe("ok");
    expect(off.explanation).toBe(VOICE_INPUT_EXPLANATION);
    expect(off.explanation).toBe("オンにすると、マイクで聞き取った音声に返事をします");
    expect([off.canEnable, off.canDisable, off.enableLabel]).toEqual([true, false, "オンにする"]);

    const on = voiceInputView(withVoiceInput(voiceInput({ state: "on" })))!;
    expect(on.stateText).toBe("聞き取り中");
    expect(on.health).toBe("ok");
    expect([on.canEnable, on.canDisable]).toEqual([false, true]);

    const failed = voiceInputView(
      withVoiceInput(voiceInput({ state: "failed", reason: "sidecar exited (exit code: 3)" })),
    )!;
    expect(failed.stateText).toBe("失敗: sidecar exited (exit code: 3)");
    expect(failed.health).toBe("warn");
    expect([failed.canEnable, failed.canDisable, failed.enableLabel]).toEqual([true, true, "もう一度オンにする"]);
    const noReason = voiceInputView(withVoiceInput(voiceInput({ state: "failed" })))!;
    expect(noReason.stateText).toBe("失敗");
  });

  test("the cloud sentence shows in every state exactly when Thinking is remote", () => {
    for (const s of ["off", "on", "failed"]) {
      const local = voiceInputView(withVoiceInput(voiceInput({ state: s, thinking_remote: false })))!;
      expect(local.cloudNote).toBeNull();
      const remote = voiceInputView(withVoiceInput(voiceInput({ state: s, thinking_remote: true })))!;
      expect(remote.cloudNote).toBe(VOICE_INPUT_CLOUD_NOTE);
    }
    // Before the first turn-on, while off.
    const before = voiceInputView(withVoiceInput(voiceInput({ thinking_remote: true })))!;
    expect(before.canEnable && before.cloudNote !== null).toBe(true);
    expect(VOICE_INPUT_CLOUD_NOTE).toContain("クラウド");
  });

  test("the host's failure text is data: carried as is for textContent, never interpreted", () => {
    const hostile = "<img src=x onerror=alert(1)> &amp; `x`";
    const view = voiceInputView(withVoiceInput(voiceInput({ state: "failed", reason: hostile })))!;
    expect(view.stateText).toBe(`失敗: ${hostile}`);
  });
});

describe("voice input request", () => {
  test("the body is a boolean and nothing else", () => {
    expect(voiceInputBody(true)).toEqual({ enabled: true });
    expect(voiceInputBody(false)).toEqual({ enabled: false });
    expect(Object.keys(voiceInputBody(true))).toEqual(["enabled"]);
    expect(JSON.stringify(voiceInputBody(false))).toBe('{"enabled":false}');
  });

  test("the result line", () => {
    expect(voiceInputResultText(true, true, "voice input is on", 200)).toBe("音声入力をオンにしました");
    expect(voiceInputResultText(false, true, "voice input is off", 200)).toBe("音声入力をオフにしました");
    expect(voiceInputResultText(true, false, "voice input could not start: entity not found", 200)).toBe(
      "オンにすることができませんでした: voice input could not start: entity not found",
    );
    expect(voiceInputResultText(false, false, undefined, 503)).toBe("オフにすることができませんでした (503)");
    // A 200 whose body says not ok is a failure; so is an ok body with a bad status.
    expect(voiceInputResultText(true, true, "x", 500)).toContain("できませんでした");
    // Host text stays bounded.
    expect(voiceInputResultText(true, false, "x".repeat(5000), 200).length).toBeLessThan(MAX_HOST_TEXT_CHARS + 60);
  });
});

// ---- character sheet (#401) ----

const personaEditor = (over: Record<string, unknown> = {}) => ({
  persisted: true,
  thinking_remote: false,
  ...over,
});

const withPersonaEditor = (value: unknown) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      ...(value === undefined ? {} : { persona_editor: value }),
    },
    replies: [],
    avatar_url: null,
  });

describe("character sheet editor state", () => {
  test("a host that does not send the field hides the editor", () => {
    const older = withPersonaEditor(undefined);
    expect(older).not.toBeNull();
    expect(older!.status.persona_editor ?? null).toBeNull();
    expect(personaView(older, "")).toBeNull();
    expect(personaView(null, "")).toBeNull();
    expect(personaView(state(), "")).toBeNull();
  });

  test("anything but the documented shape is dropped, not fatal", () => {
    for (const bad of [
      null,
      "on",
      7,
      [],
      {},
      personaEditor({ persisted: "yes" }),
      personaEditor({ persisted: undefined }),
      personaEditor({ thinking_remote: 1 }),
      personaEditor({ thinking_remote: undefined }),
    ]) {
      expect(parsePersonaEditorState(bad)).toBeNull();
      const parsed = withPersonaEditor(bad);
      expect(parsed).not.toBeNull();
      expect(personaView(parsed, "")).toBeNull();
    }
    expect(parsePersonaEditorState(personaEditor())).toEqual({ persisted: true, thinking_remote: false });
  });
});

describe("character sheet view", () => {
  test("the counter measures UTF-8 bytes the way the host normalises", () => {
    expect(personaBytes("")).toBe(0);
    expect(personaBytes("abc")).toBe(3);
    expect(personaBytes("ミコト")).toBe(9);
    // CRLF and lone CR count as one byte, trailing whitespace is not counted.
    expect(personaBytes("a\r\nb\rc\n\n  ")).toBe(5);
    expect(personaBytes("あ".repeat(1000))).toBe(MAX_PERSONA_BYTES);
    const view = personaView(withPersonaEditor(personaEditor()), "ミコト")!;
    expect(view.counterText).toBe("9 / 3,000 バイト");
    expect(view.health).toBe("ok");
    expect(view.canSave).toBe(true);
  });

  test("over the limit warns and cannot be saved; exactly at the limit can", () => {
    const state = withPersonaEditor(personaEditor());
    const at = personaView(state, "あ".repeat(1000))!;
    expect([at.health, at.canSave]).toEqual(["ok", true]);
    const over = personaView(state, "あ".repeat(1000) + "a")!;
    expect([over.health, over.canSave]).toEqual(["warn", false]);
    expect(over.counterText).toBe("3,001 / 3,000 バイト");
    // Empty is allowed: it clears the sheet.
    expect(personaView(state, "")!.canSave).toBe(true);
  });

  test("the cloud sentence shows exactly when Thinking is remote", () => {
    const local = personaView(withPersonaEditor(personaEditor({ thinking_remote: false })), "x")!;
    expect(local.cloudNote).toBeNull();
    const remote = personaView(withPersonaEditor(personaEditor({ thinking_remote: true })), "x")!;
    expect(remote.cloudNote).toBe(PERSONA_CLOUD_NOTE);
    expect(PERSONA_CLOUD_NOTE).toContain("クラウドのモデルへ送信されます");
    expect(PERSONA_CLOUD_NOTE).toContain("sent to the cloud model with every reply");
  });

  test("a save that is not written to a file says it will be lost on restart", () => {
    const kept = personaView(withPersonaEditor(personaEditor({ persisted: true })), "x")!;
    expect(kept.memoryOnlyNote).toBeNull();
    const memory = personaView(withPersonaEditor(personaEditor({ persisted: false })), "x")!;
    expect(memory.memoryOnlyNote).toBe(PERSONA_MEMORY_ONLY_NOTE);
    expect(kept.explanation).toBe(PERSONA_EXPLANATION);
  });
});

describe("character sheet requests", () => {
  test("the set body is the text and nothing else; get is an empty object", () => {
    expect(personaSetBody("名前: ミコト\n")).toEqual({ text: "名前: ミコト\n" });
    expect(Object.keys(personaSetBody("x"))).toEqual(["text"]);
    expect(JSON.stringify(personaSetBody("a\"b\\c\n"))).toBe('{"text":"a\\"b\\\\c\\n"}');
    expect(JSON.stringify(personaGetBody())).toBe("{}");
  });

  test("the text of a get answer is taken only when it is a string within the bound", () => {
    expect(personaTextFrom({ ok: true, text: "名前: ミコト" })).toBe("名前: ミコト");
    expect(personaTextFrom({ ok: true, text: "" })).toBe("");
    for (const bad of [null, "x", 7, {}, { text: 3 }, { text: null }, { text: "あ".repeat(1001) }]) {
      expect(personaTextFrom(bad)).toBeNull();
    }
  });

  test("the result lines", () => {
    expect(personaResultText("save", true, "x", 200)).toBe("保存しました。次の返答から反映されます");
    expect(personaResultText("reload", true, "x", 200)).toBe("読み込みました");
    expect(personaResultText("save", false, "persona not changed: larger than 3000 bytes", 409)).toBe(
      "保存できませんでした: persona not changed: larger than 3000 bytes",
    );
    expect(personaResultText("reload", false, undefined, 503)).toBe("読み込みできませんでした (503)");
    expect(personaResultText("save", true, "x", 500)).toContain("できませんでした");
    expect(personaResultText("save", false, "x".repeat(5000), 409).length).toBeLessThan(MAX_HOST_TEXT_CHARS + 60);
  });
});

// ---- memory seed (#402) ----

const seedEditor = (over: Record<string, unknown> = {}) => ({
  persisted: true,
  thinking_remote: false,
  entries: 2,
  content_hash: "ab".repeat(32),
  ...over,
});

const withSeedEditor = (value: unknown) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      ...(value === undefined ? {} : { memory_seed_editor: value }),
    },
    replies: [],
    avatar_url: null,
  });

const seedEntry = (claim: string, kind: SeedKind = "persona-fact") => ({ kind, claim });

describe("memory seed editor state", () => {
  test("a host that does not send the field hides the card", () => {
    const older = withSeedEditor(undefined);
    expect(older).not.toBeNull();
    expect(older!.status.memory_seed_editor ?? null).toBeNull();
    expect(seedView(older, [])).toBeNull();
    expect(seedView(null, [])).toBeNull();
  });

  test("anything but the documented shape is dropped, not fatal", () => {
    for (const bad of [
      null,
      "on",
      7,
      [],
      {},
      seedEditor({ persisted: "yes" }),
      seedEditor({ thinking_remote: undefined }),
      seedEditor({ entries: -1 }),
      seedEditor({ entries: 1.5 }),
      seedEditor({ entries: "2" }),
      seedEditor({ content_hash: 3 }),
    ]) {
      expect(parseMemorySeedEditorState(bad)).toBeNull();
      const parsed = withSeedEditor(bad);
      expect(parsed).not.toBeNull();
      expect(seedView(parsed, [])).toBeNull();
    }
    expect(parseMemorySeedEditorState(seedEditor())).toEqual(seedEditor());
  });
});

describe("memory seed document", () => {
  const doc = (over: Record<string, unknown> = {}) =>
    JSON.stringify({
      schema_version: "0.1.0",
      seed_id: "s",
      revision: "1",
      entries: [seedEntry("ミコトは猫が好き"), seedEntry("冷蔵庫はいつも空", "running-joke")],
      ...over,
    });

  test("a get answer is taken only when it is exactly the seed shape within the bounds", () => {
    const parsed = parseSeedDocument(doc());
    expect(parsed?.entries.length).toBe(2);
    expect(parsed?.seed_id).toBe("s");
    for (const bad of [
      null,
      7,
      "",
      "not json",
      "[]",
      "null",
      doc({ schema_version: "9.9.9" }),
      doc({ seed_id: 3 }),
      doc({ entries: "x" }),
      doc({ entries: [seedEntry("a", "viewer-fact" as SeedKind)] }),
      doc({ entries: [{ kind: "persona-fact" }] }),
      doc({ entries: Array.from({ length: MAX_SEED_ENTRIES + 1 }, (_, i) => seedEntry(`c${i}`)) }),
      doc({ entries: [seedEntry("a".repeat(MAX_SEED_FILE_BYTES))] }),
    ]) {
      expect(parseSeedDocument(bad)).toBeNull();
    }
    expect(seedTextFrom({ ok: true, text: "x" })).toBe("x");
    for (const bad of [null, "x", 7, {}, { text: 3 }, { text: null }]) expect(seedTextFrom(bad)).toBeNull();
  });

  test("the set body is the whole document with trimmed claims and nothing else", () => {
    const body = seedSetBody({ seed_id: "s", revision: "1" }, [seedEntry("  ミコト  "), seedEntry("b", "commitment")]);
    expect(Object.keys(body)).toEqual(["schema_version", "seed_id", "revision", "entries"]);
    expect(body).toEqual({
      schema_version: "0.1.0",
      seed_id: "s",
      revision: "1",
      entries: [seedEntry("ミコト"), seedEntry("b", "commitment")],
    });
    expect(Object.keys(body.entries[0]!)).toEqual(["kind", "claim"]);
    expect(JSON.stringify(seedGetBody())).toBe("{}");
    // What the card sends is what the card accepts back.
    expect(parseSeedDocument(JSON.stringify(body))).toEqual(body);
  });
});

describe("memory seed view", () => {
  const state = (over: Record<string, unknown> = {}) => withSeedEditor(seedEditor(over));

  test("the claim counter measures UTF-8 bytes of the trimmed claim", () => {
    expect(seedClaimBytes("")).toBe(0);
    expect(seedClaimBytes("abc")).toBe(3);
    expect(seedClaimBytes("ミコト")).toBe(9);
    expect(seedClaimBytes("  ミコト \t")).toBe(9);
    const view = seedView(state(), [seedEntry("ミコト")])!;
    expect(view.rows[0]!.bytesText).toBe("9 / 240 バイト");
    expect(view.rows[0]!.kindLabel).toBe("人物設定");
    expect(view.countText).toBe("1 / 128 件");
    expect(view.canSave && view.canAdd).toBe(true);
  });

  test("a claim at exactly 240 bytes saves; one byte more does not", () => {
    const at = seedView(state(), [seedEntry("あ".repeat(80))])!;
    expect([at.rows[0]!.health, at.canSave]).toEqual(["ok", true]);
    const over = seedView(state(), [seedEntry("あ".repeat(80) + "a")])!;
    expect([over.rows[0]!.health, over.canSave]).toEqual(["warn", false]);
    expect(over.rows[0]!.problem).toContain("240");
    expect(over.rows[0]!.bytesText).toBe("241 / 240 バイト");
  });

  test("empty, multi-line and repeated claims block saving, with the reason on the row", () => {
    expect(seedView(state(), [seedEntry("  ")])!.rows[0]!.problem).toContain("空");
    expect(seedView(state(), [seedEntry("a\nb")])!.rows[0]!.problem).toContain("改行");
    expect(seedView(state(), [seedEntry("a\u0000b")])!.canSave).toBe(false);
    const repeated = seedView(state(), [seedEntry("Same  claim"), seedEntry("same CLAIM", "commitment")])!;
    expect(repeated.rows[0]!.problem).toBeNull();
    expect(repeated.rows[1]!.problem).toContain("同じ内容");
    expect(repeated.canSave).toBe(false);
    // The empty seed is a valid document (it clears the memory).
    expect(seedView(state(), [])!.canSave).toBe(true);
  });

  test("the entry limit stops adding and saving", () => {
    const full = Array.from({ length: MAX_SEED_ENTRIES }, (_, i) => seedEntry(`claim ${i}`));
    const atLimit = seedView(state(), full)!;
    expect([atLimit.canAdd, atLimit.canSave, atLimit.health]).toEqual([false, true, "ok"]);
    const over = seedView(state(), [...full, seedEntry("one more")])!;
    expect([over.canSave, over.health]).toEqual([false, "warn"]);
    expect(over.countText).toBe("129 / 128 件");
  });

  test("the cloud sentence shows exactly when Thinking is remote", () => {
    expect(seedView(state({ thinking_remote: false }), [])!.cloudNote).toBeNull();
    const remote = seedView(state({ thinking_remote: true }), [])!;
    expect(remote.cloudNote).toBe(SEED_CLOUD_NOTE);
    expect(SEED_CLOUD_NOTE).toContain("関連する項目は返答のたびにクラウドのモデルへ送信されます");
    expect(SEED_CLOUD_NOTE).toContain("relevant entries are sent to the cloud model");
  });

  test("a save that is not written to a file says it will be lost on restart", () => {
    expect(seedView(state({ persisted: true }), [])!.memoryOnlyNote).toBeNull();
    expect(seedView(state({ persisted: false }), [])!.memoryOnlyNote).toBe(SEED_MEMORY_ONLY_NOTE);
    expect(seedView(state(), [])!.explanation).toBe(SEED_EXPLANATION);
  });

  test("the kind labels cover exactly the four schema kinds", () => {
    expect(SEED_KINDS.map((k) => k.kind)).toEqual(["persona-fact", "running-joke", "commitment", "segment-summary"]);
  });

  test("the result lines", () => {
    expect(seedResultText("save", true, "x", 200)).toBe("保存しました。次の返答から反映されます");
    expect(seedResultText("reload", true, "x", 200)).toBe("読み込みました");
    expect(seedResultText("save", false, "memory seed not changed: shorten it", 409)).toBe(
      "保存できませんでした: memory seed not changed: shorten it",
    );
    expect(seedResultText("reload", false, undefined, 503)).toBe("読み込みできませんでした (503)");
    expect(seedResultText("save", true, "x", 500)).toContain("できませんでした");
    expect(seedResultText("save", false, "x".repeat(5000), 409).length).toBeLessThan(MAX_HOST_TEXT_CHARS + 60);
  });
});

// ---- live input meter and speaking indicator (#440) ----

describe("voice input level meter", () => {
  test("the host level and speech probability are kept only as 0..100 integers", () => {
    const parsed = parseVoiceInputState(voiceInput({ state: "on", level: 42, speech_prob: 97 }))!;
    expect([parsed.level, parsed.speech_prob]).toEqual([42, 97]);
    expect([parseVoiceInputState(voiceInput())!.level, parseVoiceInputState(voiceInput())!.speech_prob]).toEqual([null, null]);
    // Display data: a bad value is no signal, never a reason to hide the card.
    for (const bad of [-1, 101, 1.5, "40", null, Number.NaN, {}]) {
      const state = parseVoiceInputState(voiceInput({ state: "on", level: bad, speech_prob: bad }));
      expect(state).not.toBeNull();
      expect([state!.level, state!.speech_prob]).toEqual([null, null]);
    }
  });

  test("lit segments follow the level and the highlight follows the speech probability", () => {
    expect(voiceMeterView(0, 0)).toMatchObject({ lit: 0, speech: false, noSignal: false });
    expect(voiceMeterView(1, 0).lit).toBe(1);
    expect(voiceMeterView(50, 10).lit).toBe(METER_SEGMENTS / 2);
    expect(voiceMeterView(100, 10).lit).toBe(METER_SEGMENTS);
    expect(voiceMeterView(250, 10).lit).toBe(METER_SEGMENTS);
    expect(voiceMeterView(40, 49).speech).toBe(false);
    const talking = voiceMeterView(40, 50);
    expect(talking.speech).toBe(true);
    expect(talking.text).toBe("話し声を検出");
    expect(voiceMeterView(40, null).speech).toBe(false);
  });

  test("no level is shown as no signal, not as silence", () => {
    const none = voiceMeterView(null, 90);
    expect(none).toMatchObject({ lit: 0, speech: false, noSignal: true, value: 0 });
    expect(none.text).toContain("信号なし");
    expect(voiceMeterView(0, 0).noSignal).toBe(false);
  });

  test("the card shows the meter only while voice input is on", () => {
    const on = voiceInputView(withVoiceInput(voiceInput({ state: "on", level: 60, speech_prob: 80 })))!;
    expect(on.meter).toMatchObject({ lit: 12, speech: true, noSignal: false });
    expect(voiceInputView(withVoiceInput(voiceInput({ state: "on" })))!.meter!.noSignal).toBe(true);
    expect(voiceInputView(withVoiceInput(voiceInput({ state: "off", level: 60 })))!.meter).toBeNull();
    expect(voiceInputView(withVoiceInput(voiceInput({ state: "failed", level: 60 })))!.meter).toBeNull();
  });
});

describe("speaking indicator", () => {
  const withSpeaking = (speaking: unknown) => state({ status: { ...state()!.status, speaking } })!;

  test("the status card says the performer is speaking", () => {
    const row = statusRows(withSpeaking(true)).find((r) => r.key === "speaking")!;
    expect(row.value).toBe(SPEAKING_TEXT);
    expect(row.health).toBe("ok");
    expect(statusRows(withSpeaking(false)).find((r) => r.key === "speaking")!.value).toBe("話していません");
  });

  test("an older host without the field shows no row, and a non-boolean is ignored", () => {
    expect(statusRows(state()!).some((r) => r.key === "speaking")).toBe(false);
    expect(statusRows(withSpeaking("yes")).some((r) => r.key === "speaking")).toBe(false);
  });
});

describe("memory chips (#402)", () => {
  test("a short claim is shown whole with kind, title and aria label", () => {
    const v = seedChipView(seedEntry("  配信は週3回  ", "commitment"), 1);
    expect(v.kindLabel).toBe("約束");
    expect(v.text).toBe("配信は週3回");
    expect(v.title).toBe("配信は週3回");
    expect(v.ariaLabel).toContain("項目 2");
    expect(v.ariaLabel).toContain("約束");
  });

  test("a long claim is cut by code point with an ellipsis; title keeps it all", () => {
    const long = "😀".repeat(SEED_CHIP_MAX_CHARS + 5);
    const v = seedChipView(seedEntry(long), 0);
    expect(v.text).toBe("😀".repeat(SEED_CHIP_MAX_CHARS) + "…");
    expect(v.title).toBe(long);
    expect(seedChipView(seedEntry("a".repeat(SEED_CHIP_MAX_CHARS)), 0).text).toBe("a".repeat(SEED_CHIP_MAX_CHARS));
  });

  test("an empty claim shows the placeholder and no title", () => {
    const v = seedChipView(seedEntry("   "), 0);
    expect(v.text).toBe(SEED_EMPTY_CHIP_TEXT);
    expect(v.title).toBe("");
  });

  test("which editor is open after add, delete and open", () => {
    expect(seedOpenAfterAdd(4)).toBe(3);
    expect(seedOpenAfterDelete(2, 2)).toBeNull();
    expect(seedOpenAfterDelete(3, 1)).toBe(2);
    expect(seedOpenAfterDelete(0, 1)).toBe(0);
    expect(seedOpenAfterDelete(null, 1)).toBeNull();
    expect(seedOpenAfterOpen(0, 2, 3)).toBe(2);
    expect(seedOpenAfterOpen(1, 5, 3)).toBe(1);
  });
});

// ---- idle initiative (#87) ----

const initiative = (over: Record<string, unknown> = {}) => ({
  enabled: true,
  idle_secs: 45,
  pending: false,
  fired: 3,
  completed: 2,
  failed: 1,
  preempted_chat: 1,
  preempted_speech: 0,
  preempted_stop: 0,
  suppressed_total: 4,
  suppressed: [
    ["floor_held", 1],
    ["budget_gap", 3],
  ],
  ...over,
});

const withInitiative = (value: unknown) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      ...(value === undefined ? {} : { initiative: value }),
    },
    replies: [],
    avatar_url: null,
  });

describe("idle initiative switch (#87)", () => {
  test("the card is hidden unless the host composed it, and a malformed state drops it", () => {
    expect(initiativeView(withInitiative(undefined))).toBeNull();
    expect(initiativeView(withInitiative(null))).toBeNull();
    for (const bad of [
      initiative({ enabled: "yes" }),
      initiative({ fired: -1 }),
      initiative({ idle_secs: 1.5 }),
      initiative({ suppressed: [["<b>x</b>", 1]] }),
      initiative({ suppressed: [["floor_held"]] }),
      initiative({ suppressed: Array.from({ length: 17 }, () => ["muted", 1]) }),
      "text",
    ]) {
      expect(parseInitiativeState(bad)).toBeNull();
      expect(initiativeView(withInitiative(bad))).toBeNull();
    }
  });

  test("the switch shows the label, the idle time and text-free counters", () => {
    const view = initiativeView(withInitiative(initiative()))!;
    expect(view.label).toBe("沈黙時に自分から話す");
    expect(view.checked).toBe(true);
    expect(view.hint).toContain("45 秒");
    expect(view.summary).toContain("話しかけた回数 3");
    expect(view.summary).toContain("失敗 1");
    expect(view.summary).toContain("譲った回数 1");
    expect(view.summary).toContain("相手が話し中 1");
    expect(view.summary).toContain("間隔の上限 3");
    expect(initiativeView(withInitiative(initiative({ enabled: false, suppressed_total: 0, suppressed: [] })))!.checked).toBe(false);
    expect(initiativeView(withInitiative(initiative({ suppressed_total: 0, suppressed: [] })))!.summary).not.toContain("見送り");
  });

  test("an unknown reason name is shown as other, never as host text", () => {
    const view = initiativeView(withInitiative(initiative({ suppressed: [["brand_new", 2]] })))!;
    expect(view.summary).toContain("その他 2");
    expect(view.summary).not.toContain("brand_new");
  });

  test("the request body is a boolean and nothing else, and the result line is short", () => {
    expect(initiativeBody(true)).toEqual({ enabled: true });
    expect(Object.keys(initiativeBody(false))).toEqual(["enabled"]);
    expect(initiativeResultText(true, true, "initiative on", 200)).toBe("自分から話すようにしました");
    expect(initiativeResultText(false, true, "", 200)).toBe("自分からは話さないようにしました");
    expect(initiativeResultText(true, false, "initiative is not configured", 200)).toContain("initiative is not configured");
    expect(initiativeResultText(true, false, undefined, 503)).toContain("503");
  });
});

// ---- operator topic list (#87 S2) ----

const topicsState = (over: Record<string, unknown> = {}) => ({
  count: 3,
  persisted: true,
  thinking_remote: false,
  used: 4,
  without_topic: 1,
  ...over,
});

describe("operator topic list (#87 S2)", () => {
  test("the topic card needs the topics object; a malformed one drops the card, not the switch", () => {
    expect(topicsView(withInitiative(initiative()), "a")).toBeNull();
    for (const bad of [
      topicsState({ persisted: "yes" }),
      topicsState({ thinking_remote: undefined }),
      topicsState({ count: -1 }),
      topicsState({ used: 1.5 }),
      topicsState({ without_topic: "1" }),
      "x",
      7,
    ]) {
      expect(parseTopicsState(bad)).toBeNull();
      const parsed = withInitiative(initiative({ topics: bad }));
      expect(initiativeView(parsed)).not.toBeNull();
      expect(topicsView(parsed, "a")).toBeNull();
    }
    expect(parseTopicsState(topicsState())).toEqual({ count: 3, persisted: true, thinking_remote: false, used: 4, without_topic: 1 });
    expect(topicsView(null, "")).toBeNull();
  });

  test("lines are counted as the host counts them", () => {
    expect(topicLines("a\r\n\r\n b \nb\n\u3000c\u3000\r")).toEqual(["a", "b", "c"]);
    const state = withInitiative(initiative({ topics: topicsState() }));
    expect(topicsView(state, "")!.counterText).toBe("0 / 32 個");
    expect(topicsView(state, "a\nb")!.counterText).toBe("2 / 32 個");
    expect(topicsView(state, "a\na\n\n")!.counterText).toBe("1 / 32 個");
  });

  test("the bounds disable saving by code points, not UTF-16 units", () => {
    const state = withInitiative(initiative({ topics: topicsState() }));
    const atCount = Array.from({ length: MAX_TOPICS }, (_, i) => "t" + i).join("\n");
    expect(topicsView(state, atCount)!.canSave).toBe(true);
    const over = topicsView(state, atCount + "\nextra")!;
    expect(over.canSave).toBe(false);
    expect(over.health).toBe("warn");
    expect(over.problem).toContain("32");
    // 80 four-byte characters are 160 UTF-16 units but 80 characters: allowed.
    expect(topicsView(state, "\u{1F600}".repeat(MAX_TOPIC_CHARS))!.canSave).toBe(true);
    const long = topicsView(state, "\u{1F600}".repeat(MAX_TOPIC_CHARS + 1))!;
    expect(long.canSave).toBe(false);
    expect(long.problem).toContain("80");
    expect(topicsView(state, "a\n" + "あ".repeat(81))!.canSave).toBe(false);
  });

  test("the notes follow the host's facts and the summary is counters only", () => {
    const local = topicsView(withInitiative(initiative({ topics: topicsState({ thinking_remote: false, persisted: true }) })), "x")!;
    expect(local.cloudNote).toBeNull();
    expect(local.memoryOnlyNote).toBeNull();
    expect(local.explanation).toBe(TOPICS_EXPLANATION);
    expect(local.summary).toBe("話題を使った回数 4 · 話題なしで話した回数 1");
    const remote = topicsView(withInitiative(initiative({ topics: topicsState({ thinking_remote: true, persisted: false }) })), "x")!;
    expect(remote.cloudNote).toBe(TOPICS_CLOUD_NOTE);
    expect(TOPICS_CLOUD_NOTE).toContain("クラウドのモデルへ送信されます");
    expect(TOPICS_CLOUD_NOTE).toContain("sent to the cloud model");
    expect(remote.memoryOnlyNote).toBe(TOPICS_MEMORY_ONLY_NOTE);
  });

  test("the bodies carry only the text, and answers are bounded", () => {
    expect(topicsSetBody("a\nb")).toEqual({ text: "a\nb" });
    expect(Object.keys(topicsSetBody("x"))).toEqual(["text"]);
    expect(JSON.stringify(topicsGetBody())).toBe("{}");
    expect(topicsTextFrom({ ok: true, text: "a\nb" })).toBe("a\nb");
    expect(topicsTextFrom({ ok: true, text: "" })).toBe("");
    for (const bad of [null, {}, { text: 3 }, { text: "x".repeat(16 * 1024 + 1) }]) {
      expect(topicsTextFrom(bad)).toBeNull();
    }
    expect(topicsResultText("save", true, "x", 200)).toContain("保存しました");
    expect(topicsResultText("reload", true, "x", 200)).toBe("読み込みました");
    expect(topicsResultText("save", false, "topics not changed: more than 32 topics", 409)).toContain("more than 32 topics");
    expect(topicsResultText("reload", false, undefined, 503)).toContain("503");
  });
});

describe("speak a chosen topic now (#595)", () => {
  test("the body carries only the position, never the text", () => {
    expect(topicSpeakBody(2)).toEqual({ index: 2 });
    expect(Object.keys(topicSpeakBody(0))).toEqual(["index"]);
    expect(JSON.stringify(topicSpeakBody(3))).toBe('{"index":3}');
  });

  test("each saved topic gets a row whose position is its place in the list", () => {
    const rows = topicSpeakRows(["a", "b", "c"]);
    expect(rows.map((row) => row.index)).toEqual([0, 1, 2]);
    expect(rows.map((row) => row.label)).toEqual(["#1", "#2", "#3"]);
    expect(topicSpeakRows([])).toEqual([]);
  });

  test("the result line shows the fixed host phrase or the status", () => {
    expect(topicSpeakResultText(true, "speaking about topic #2", 200)).toContain("#2");
    expect(topicSpeakResultText(false, "not speaking: the performer is busy", 409)).toContain("busy");
    expect(topicSpeakResultText(false, undefined, 503)).toContain("503");
  });
});

// ---- session conversation log (#463) ----

const sessionLog = (over: Record<string, unknown> = {}) => ({
  enabled: true,
  location: "C:\\aivtuber\\logs\\sessions",
  max_file_bytes: 5242880,
  retain_sessions: 20,
  files_kept: 3,
  lines_written: 120,
  bytes_written: 40000,
  dropped_queue_full: 0,
  dropped_file_full: 0,
  write_errors: 0,
  capped: false,
  settings_save_failed: false,
  ...over,
});

const withSessionLog = (value: unknown) =>
  parseState({
    schema: "local-panel/1",
    uptime_ms: 5,
    status: {
      muted: false,
      audio_error: null,
      avatar_error: null,
      stream_error: null,
      content_queue: 0,
      scheduler_items: 0,
      generation_active: false,
      ...(value === undefined ? {} : { session_log: value }),
    },
    replies: [],
    avatar_url: null,
  });

const viewerNames = (over: Record<string, unknown> = {}) => ({
  enabled: false,
  thinking_remote: false,
  settings_save_failed: false,
  given: 0,
  left_out: 0,
  ...over,
});

const withViewerNames = (value: unknown) => {
  const state = withSessionLog(undefined)!;
  return parseState({ ...state, status: { ...state.status, viewer_names: value } });
};

describe("viewer name switch (#633)", () => {
  test("the card is hidden unless the host composed it, and a malformed state drops it", () => {
    expect(viewerNamesView(withViewerNames(undefined))).toBeNull();
    for (const bad of [viewerNames({ enabled: 1 }), viewerNames({ thinking_remote: "no" }), viewerNames({ given: -1 }), "text"]) {
      expect(parseViewerNamesState(bad)).toBeNull();
      expect(viewerNamesView(withViewerNames(bad))).toBeNull();
    }
  });

  test("a cloud model is announced while the switch is still off, and only then", () => {
    const cloud = viewerNamesView(withViewerNames(viewerNames({ thinking_remote: true })))!;
    expect(cloud.checked).toBe(false);
    expect(cloud.cloudNote).toContain("クラウド");
    const local = viewerNamesView(withViewerNames(viewerNames({ enabled: true })))!;
    expect(local.checked).toBe(true);
    expect(local.cloudNote).toBeNull();
    expect(local.warning).toBe("");
    expect(viewerNamesView(withViewerNames(viewerNames({ settings_save_failed: true })))!.warning).toContain("保存できません");
  });

  test("the request body is a boolean and nothing else, and the result line is short", () => {
    expect(viewerNamesBody(true)).toEqual({ enabled: true });
    expect(viewerNamesResultText(true, true, "viewer names on", 200)).toBe("名前をAIに伝えるようにしました");
    expect(viewerNamesResultText(false, true, "", 200)).toBe("名前をAIに伝えないようにしました");
    expect(viewerNamesResultText(true, false, undefined, 503)).toContain("503");
  });
});

describe("session conversation log switch (#463)", () => {
  test("the card is hidden unless the host composed it, and a malformed state drops it", () => {
    expect(sessionLogView(withSessionLog(undefined))).toBeNull();
    expect(sessionLogView(withSessionLog(null))).toBeNull();
    for (const bad of [
      sessionLog({ enabled: "yes" }),
      sessionLog({ files_kept: -1 }),
      sessionLog({ write_errors: 1.5 }),
      sessionLog({ capped: 0 }),
      sessionLog({ location: 5 }),
      sessionLog({ location: "x".repeat(513) }),
      "text",
    ]) {
      expect(parseSessionLogState(bad)).toBeNull();
      expect(sessionLogView(withSessionLog(bad))).toBeNull();
    }
  });

  test("the card says plainly what is stored and where, and what is not", () => {
    const view = sessionLogView(withSessionLog(sessionLog()))!;
    expect(view.label).toBe("配信ログを保存");
    expect(view.checked).toBe(true);
    expect(view.hint).toContain("C:\\aivtuber\\logs\\sessions");
    expect(view.hint).toContain("viewer-01");
    expect(view.hint).toContain("音声");
    expect(view.hint).toContain("外部には送りません");
    expect(view.hint).toContain("20 回分");
    expect(view.summary).toContain("保存済みファイル 3");
    expect(view.warning).toBe("");
    expect(view.canDelete).toBe(true);
    expect(sessionLogView(withSessionLog(sessionLog({ enabled: false })))!.checked).toBe(false);
  });

  test("delete is offered only when something is saved", () => {
    expect(sessionLogView(withSessionLog(sessionLog({ files_kept: 0 })))!.canDelete).toBe(false);
  });

  test("failures are reported, never hidden", () => {
    const view = sessionLogView(
      withSessionLog(
        sessionLog({ capped: true, write_errors: 2, dropped_queue_full: 4, settings_save_failed: true }),
      ),
    )!;
    expect(view.warning).toContain("上限(5 MB)");
    expect(view.warning).toContain("書き込みに失敗した回数 2");
    expect(view.warning).toContain("見送った行 4");
    expect(view.warning).toContain("設定を保存できませんでした");
  });

  test("a host without a location still says where in general terms", () => {
    const view = sessionLogView(withSessionLog(sessionLog({ location: null })))!;
    expect(view.hint).toContain("このPCの中");
  });

  test("the request bodies carry nothing but the choice, and the result lines are short", () => {
    expect(sessionLogBody(true)).toEqual({ enabled: true });
    expect(Object.keys(sessionLogBody(false))).toEqual(["enabled"]);
    expect(sessionLogDeleteBody()).toEqual({});
    expect(SESSION_LOG_DELETE_CONFIRM_TEXT).toContain("元に戻せません");
    expect(sessionLogResultText(true, true, "session log on", 200)).toBe("配信ログを保存するようにしました");
    expect(sessionLogResultText(false, true, "", 200)).toBe("配信ログを保存しないようにしました");
    expect(sessionLogResultText(true, false, "session log is not configured", 200)).toContain("not configured");
    expect(sessionLogDeleteResultText(true, "session logs deleted", 200)).toBe("保存した配信ログを削除しました");
    expect(sessionLogDeleteResultText(false, undefined, 503)).toContain("503");
  });
});

describe("OBS avatar URL copy (#458)", () => {
  const url = "http://127.0.0.1:8765/?token=" + "a".repeat(64);
  test("copies the URL through the clipboard API", async () => {
    let written = "";
    const result = await copyText(url, { writeText: async (t) => void (written = t) });
    expect(result).toBe("copied");
    expect(written).toBe(url);
  });
  test("falls back to manual selection when the clipboard is missing or refuses", async () => {
    expect(await copyText(url, undefined)).toBe("manual");
    expect(await copyText(url, { writeText: () => Promise.reject(new Error("denied")) })).toBe("manual");
  });
  test("feedback texts never carry the URL or token", () => {
    for (const t of [OBS_COPY_DONE, OBS_COPY_MANUAL]) {
      expect(t).not.toContain("token");
      expect(t).not.toContain("127.0.0.1");
    }
  });
  test("the panel page has the button and the OBS hint", () => {
    const html = readFileSync(new URL("../panel.html", import.meta.url), "utf8");
    expect(html).toContain('id="obs-url-copy"');
    expect(html).toContain('id="obs-framing-link"');
    expect(html).toContain("OBS 用の URL をコピー");
    expect(html).toContain("非表示のときにソースをシャットダウン");
    expect(html).toContain("他のタブ");
    expect(html).toContain("構図調整のプレビューは同時に開けます");
    expect(html).toMatch(/id="obs-url-field"[^>]*readonly/);
  });
});

describe("folded settings cards", () => {
  const withStatus = (over: Record<string, unknown>) => {
    const base = state()!;
    return parseState({ ...base, status: { ...base.status, ...over } });
  };

  test("a card without state has no summary", () => {
    expect(cardSummaries(null)).toEqual({});
    expect(cardSummaries(state())).toEqual({});
  });

  test("the chat card names both connections and warns on a failure", () => {
    const chat = (twitch: Record<string, unknown>) =>
      withStatus({
        chat_ingress: { twitch: platformState(twitch), youtube: platformState(), youtube_key: { set: false, source: null }, save_error: null },
      });
    expect(cardSummaries(chat({ state: "connected", target: "ch" })).ingress).toEqual({ text: "Twitch: 接続済み / YouTube: 未接続", health: "ok" });
    expect(cardSummaries(chat({ state: "failed" })).ingress?.health).toBe("warn");
  });

  test("memory and topics show how many are saved", () => {
    const seed = { persisted: true, thinking_remote: false, entries: 3, content_hash: "x" };
    expect(cardSummaries(withStatus({ memory_seed_editor: seed })).memory).toEqual({ text: "3 件", health: "ok" });
    expect(cardSummaries(withInitiative(initiative({ topics: topicsState({ count: 2 }) }))).topics).toEqual({ text: "2 個", health: "ok" });
  });

  test("the model card follows a switch", () => {
    const model = (over: Record<string, unknown>) =>
      cardSummaries(
        withStatus({
          thinking_model: {
            active: "a",
            active_version: "1",
            state: "ready",
            target: null,
            available: [
              { alias: "a", version: "1" },
              { alias: "b", version: "1" },
            ],
            ...over,
          },
        }),
      ).model;
    expect(model({})).toEqual({ text: "a", health: "ok" });
    expect(model({ state: "switching", target: "b" })).toEqual({ text: "b(切り替え中)", health: "warn" });
    expect(model({ state: "failed", target: "b" })).toEqual({ text: "a(切り替えに失敗)", health: "warn" });
  });
});

describe("conversation log scrolling", () => {
  test("the end counts with a small slack, a scrolled-up log does not", () => {
    expect(atLogEnd(700, 300, 1000)).toBe(true);
    expect(atLogEnd(700 - LOG_END_SLACK_PX, 300, 1000)).toBe(true);
    expect(atLogEnd(700 - LOG_END_SLACK_PX - 1, 300, 1000)).toBe(false);
    expect(atLogEnd(0, 300, 200)).toBe(true);
  });
});

describe("unsaved text", () => {
  test("the questions name what would be lost", () => {
    expect(discardConfirmText("記憶")).toContain("記憶に未保存の変更");
    expect(reloadConfirmText(["記憶"])).toContain("記憶に未保存の変更");
    expect(shutdownConfirmText([])).toBe(SHUTDOWN_CONFIRM_TEXT);
    const text = shutdownConfirmText(["キャラクター設定", "雑談ネタ"]);
    expect(text).toContain("キャラクター設定・雑談ネタ");
    expect(text).toContain(SHUTDOWN_CONFIRM_TEXT);
  });
});

describe("panel page layout", () => {
  test("stop and mute are in the sticky header, apart from quit", () => {
    const html = readFileSync(new URL("../panel.html", import.meta.url), "utf8");
    const header = html.slice(html.indexOf("<header"), html.indexOf("</header>"));
    expect(header).toContain('id="stop"');
    expect(header).toContain('id="mute"');
    expect(header).toContain('id="control-result"');
    expect(header).not.toContain('id="shutdown"');
  });
});

describe("subtitle switch (#631)", () => {
  const base = {
    active: "sample", active_id: null, credit: null, sample: null, models: [], pending: null,
    max_models: 5, max_upload_bytes: 1024, renderer_model: null, last_error: null, save_error: null,
  };
  test("is passed on as a boolean, absent for an older app, refused otherwise", () => {
    expect(parseAvatarState({ ...base, captions: false })!.captions).toBe(false);
    expect("captions" in parseAvatarState(base)!).toBe(false);
    expect(parseAvatarState({ ...base, captions: "off" })).toBeNull();
  });
  test("says what happened, and when the choice was not saved", () => {
    expect(captionsResultText(true, true, "captions on", 200)).toBe("字幕を表示します");
    expect(captionsResultText(false, true, "captions off", 200)).toBe("字幕を消しました");
    expect(captionsResultText(false, true, "captions off (the choice could not be saved)", 200)).toContain("保存できなかった");
    expect(captionsResultText(true, false, undefined, 503)).toContain("503");
  });
});
