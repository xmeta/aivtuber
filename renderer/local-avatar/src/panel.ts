// Local operation panel page (issue #335). Plain DOM, no framework. It talks
// to the same origin only, holds the per-launch secret in memory (received once
// in the URL fragment), and renders every server string with textContent.
import { framingPreviewUrl } from "./framing";
import { copyText, OBS_COPY_DONE, OBS_COPY_MANUAL } from "./obs-clipboard";
import {
  type ChatEntry,
  type ChatPlatform,
  type ChatPlatformView,
  type PanelState,
  type TuningKey,
  type VoiceModel,
  type VoiceSearchPage,
  TUNING_RANGES,
  avatarView,
  checkChat,
  checkVrmFile,
  type ConnectionKind,
  avatarLinkState,
  connectionText,
  shutdownConfirmText,
  discardConfirmText,
  reloadConfirmText,
  type EditorName,
  cardSummaries,
  atLogEnd,
  shutdownResultText,
  controlResultText,
  chatIngressView,
  connectBody,
  checkCredit,
  checkKey,
  checkKeyword,
  clampTuning,
  creditFor,
  defaultSelection,
  enablePatch,
  modelView,
  usageView,
  personaGetBody,
  topicsGetBody,
  topicsResultText,
  topicLines,
  topicsSetBody,
  topicSpeakBody,
  topicSpeakResultText,
  topicSpeakRows,
  TOPIC_SPEAK_LABEL,
  topicsTextFrom,
  topicsView,
  personaResultText,
  personaSetBody,
  personaTextFrom,
  personaView,
  seedGetBody,
  seedResultText,
  seedSetBody,
  seedTextFrom,
  seedView,
  parseSeedDocument,
  SEED_KINDS,
  seedChipView,
  seedOpenAfterAdd,
  seedOpenAfterDelete,
  seedOpenAfterOpen,
  type SeedDocument,
  type SeedEntry,
  type SeedKind,
  initiativeBody,
  captionsResultText,
  sessionLogBody,
  sessionLogDeleteBody,
  sessionLogDeleteResultText,
  sessionLogResultText,
  sessionLogView,
  viewerNamesBody,
  viewerNamesResultText,
  viewerNamesView,
  SESSION_LOG_DELETE_CONFIRM_TEXT,
  initiativeResultText,
  initiativeView,
  voiceInputBody,
  voiceInputChoiceResultText,
  voiceInputDeviceBody,
  voiceInputDuplexBody,
  voiceInputResultText,
  voiceInputView,
  METER_SEGMENTS,
  type VoiceMeterView,
  parseSearchPage,
  parseState,
  pushChat,
  conversation,
  conversationLog,
  type Speaker,
  voiceEntries,
  chatEndNote,
  firstSeen,
  bubbleMeta,
  repliesFor,
  safeAvatarUrl,
  searchPageCount,
  shouldReloadForHash,
  statusRows,
  tokenFromHash,
  tuningPatch,
  voiceView,
  localVoiceView,
  voiceEngineView,
  engineOf,
  type VoiceEngine,
} from "./panel-core";

const POLL_MS = 1000;
// While the voice-input meter is on screen the state is read faster so it moves
// smoothly (the host publishes it every 200 ms then); everything else is still
// redrawn at POLL_MS.
const FAST_POLL_MS = 250;
const REQUEST_TIMEOUT_MS = 6000;

// The secret lives only in this variable: not in storage, not in a cookie, and
// the fragment is removed from the address bar right away.
const token = tokenFromHash(location.hash);
history.replaceState(null, "", location.pathname);

let state: PanelState | null = null;
let chat: ChatEntry[] = [];
const replySeen = new Map<string, number>();
/** When this page first saw each microphone turn (#571); display only, bounded like `replySeen`. */
const voiceSeen = new Map<number, number>();
let connection: ConnectionKind = { kind: "connecting" };
let focusedChat = false;
let connectionLost = false;
let pollTimer: ReturnType<typeof setInterval> | undefined;

const $ = <T extends HTMLElement>(id: string): T => {
  const el = document.getElementById(id);
  if (el === null) throw new Error(`missing #${id}`);
  return el as T;
};

async function api(path: string, init?: { method: "POST"; body?: string }): Promise<{ status: number; json: unknown }> {
  if (token === null) throw new Error("no token");
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS);
  try {
    const response = await fetch(path, {
      method: init?.method ?? "GET",
      headers: { "X-Panel-Token": token, ...(init ? { "Content-Type": "application/json" } : {}) },
      body: init?.body,
      cache: "no-store",
      credentials: "omit",
      referrerPolicy: "no-referrer",
      signal: controller.signal,
    });
    let json: unknown = null;
    try {
      json = await response.json();
    } catch {
      // an empty body (401, 403) carries no JSON
    }
    return { status: response.status, json };
  } finally {
    clearTimeout(timer);
  }
}

// A settings section that reports a problem or waits for a decision opens once;
// after that the operator's own open/close choice is respected.
const autoOpened = new Set<string>();
function openForAttention(): void {
  const needs: [string, string[]][] = [
    ["avatar-section", ["avatar-error", "avatar-mismatch"]],
    ["voice-section", ["voice-error"]],
    ["ingress-section", ["ingress-error"]],
    ["session-log-section", ["session-log-warning"]],
  ];
  for (const [id, errors] of needs) {
    const section = $<HTMLDetailsElement>(id);
    const attention = errors.some((e) => $(e).textContent !== "") || (id === "avatar-section" && !$("avatar-pending").hidden);
    if (attention && !section.hidden && !autoOpened.has(id)) {
      autoOpened.add(id);
      section.open = true;
    }
  }
}

function render(): void {
  const conn = $("connection");
  conn.textContent = connectionText(connection);
  conn.className = `conn ${connection.kind === "connected" ? "ok" : connection.kind === "connecting" || connection.kind === "reconnecting" || connection.kind === "http-error" ? "warn" : "bad"}`;
  const rows = $("status");
  rows.classList.toggle("stale", connection.kind !== "connected");
  rows.replaceChildren();
  if (state !== null) {
    for (const row of statusRows(state)) {
      const item = document.createElement("div");
      item.className = `row ${row.health}`;
      if (row.key !== undefined) item.dataset.key = row.key;
      const label = document.createElement("span");
      label.className = "label";
      label.textContent = row.label;
      const value = document.createElement("span");
      value.className = "value";
      value.textContent = row.value;
      if (row.raw !== undefined) value.title = row.raw;
      item.append(label, value);
      rows.append(item);
    }
  }
  renderModel();
  renderUsage();
  renderVoiceInput();
  renderInitiative();
  renderViewerNames();
  renderSessionLog();
  renderPersona();
  renderTopics();
  renderMemory();
  renderVoice();
  renderIngress();
  renderAvatar();
  renderCaptions();
  const link = $<HTMLAnchorElement>("avatar-link");
  const url = safeAvatarUrl(state?.avatar_url);
  // Renderer not connected yet: the first step gets a prominent button near the top.
  const needsAvatar = url !== null && avatarLinkState(state?.status.avatar_error) === "disconnected";
  link.hidden = url === null || needsAvatar;
  if (url !== null) link.href = url;
  const cta = $<HTMLAnchorElement>("avatar-cta");
  $("avatar-cta-wrap").hidden = !needsAvatar;
  if (url !== null) cta.href = url;
  renderObsUrl(url);
  renderCardSummaries();
  $<HTMLButtonElement>("mute").textContent = state?.status.muted === true ? "ミュート中" : "ミュート";
  openForAttention();
  if (!focusedChat && connection.kind === "connected") {
    // First connected render: the chat box is the first thing a new user needs.
    focusedChat = true;
    $("chat-input").focus();
  }

  renderLog();
}

/** What the log shows now; it is rebuilt only when this changes, so a poll keeps
 * a text selection and does not make a screen reader read everything again. */
let logShown = "";
/** The operator is reading the newest line, so new ones keep the log at its end. */
let logFollowing = true;
/** The first element of every line and reply on screen, oldest first. */
let logMarks: { key: string; el: HTMLElement }[] = [];

/** Equal lines cannot be told apart, so they are no anchor. */
function uniqueMarks(): { key: string; el: HTMLElement }[] {
  const times = new Map<string, number>();
  for (const { key } of logMarks) times.set(key, (times.get(key) ?? 0) + 1);
  return logMarks.filter(({ key }) => times.get(key) === 1);
}

function renderLog(): void {
  const now = Date.now();
  const voice = voiceEntries(state, (seq) => firstSeen(voiceSeen, seq, now));
  const items = conversationLog(state, conversation(chat, voice), (id) => firstSeen(replySeen, id, now));
  const notes = items.map((item) => (item.kind === "line" && item.replies.length === 0 ? (chatEndNote(state, item.entry.id) ?? item.entry.note) : null));
  const shown = JSON.stringify([items, notes]);
  if (shown === logShown) return;
  logShown = shown;
  const log = $("chat-log");
  // Old lines drop out at the top, so a reader is kept at the line they see, not at a scroll offset.
  const top = log.scrollTop;
  // The first line on screen comes first, then later ones, then the nearest one above.
  const marks = uniqueMarks().map(({ key, el }) => ({ key, offset: el.offsetTop - top, below: el.offsetTop + el.offsetHeight > top }));
  const seen = [...marks.filter((m) => m.below), ...marks.filter((m) => !m.below).reverse()];
  const known = new Set(logMarks.map(({ key }) => key));
  logMarks = [];
  log.replaceChildren();
  if (items.length === 0) {
    const empty = document.createElement("p");
    empty.className = "log-empty";
    empty.textContent = "まだ会話はありません。下の欄から話しかけてみてください";
    log.append(empty);
    return;
  }
  const meta = (who: Speaker, ms: number): HTMLElement => {
    const m = bubbleMeta(who, ms);
    const el = document.createElement("div");
    el.className = `meta ${who === "operator" || who === "voice" ? "mine" : "reply"}`;
    const label = document.createElement("span");
    label.textContent = m.label;
    const time = document.createElement("time");
    time.textContent = m.time;
    el.append(label, time);
    return el;
  };
  const block = (className: string, text: string): void => {
    const el = document.createElement("div");
    el.className = className;
    el.textContent = text;
    log.append(el);
  };
  const reply = (who: Speaker, at: number, text: string): void => {
    const head = meta(who, at);
    logMarks.push({ key: JSON.stringify([who, at, text]), el: head });
    log.append(head);
    block("bubble reply", text);
  };
  items.forEach((item, index) => {
    if (item.kind === "reply") {
      reply(item.speaker, item.at, item.text);
      return;
    }
    const head = meta(item.entry.voice ? "voice" : "operator", item.entry.sentAt);
    logMarks.push({ key: JSON.stringify(["line", item.at, item.entry.text]), el: head });
    log.append(head);
    block("bubble mine", item.entry.text);
    const note = notes[index];
    if (note != null) block("note", note);
    for (const r of item.replies) reply("ai", r.at, r.text);
  });
  if (logFollowing) {
    log.scrollTop = log.scrollHeight;
    return;
  }
  const placed = new Map(uniqueMarks().map(({ key, el }) => [key, el]));
  const anchor = seen.find(({ key }) => placed.has(key));
  log.scrollTop = anchor === undefined ? top : placed.get(anchor.key)!.offsetTop - anchor.offset;
  if (logMarks.some(({ key }) => !known.has(key))) $("chat-latest").hidden = false;
}

function showLatest(): void {
  const log = $("chat-log");
  logFollowing = true;
  log.scrollTop = log.scrollHeight;
  $("chat-latest").hidden = true;
}

function readLogPosition(): void {
  const log = $("chat-log");
  logFollowing = atLogEnd(log.scrollTop, log.clientHeight, log.scrollHeight);
  if (logFollowing) $("chat-latest").hidden = true;
}

/** The current value beside each folded card's title. */
function renderCardSummaries(): void {
  for (const [card, { text, health }] of Object.entries(cardSummaries(state))) {
    const sub = $(`${card}-sub`);
    sub.textContent = text;
    sub.title = text;
    sub.classList.toggle("warn", health === "warn");
  }
}

// Unsaved text in the three editors: `null` until the host's copy is loaded.
let personaBase: string | null = null;
let topicsBase: string | null = null;
let memoryBase: string | null = null;
const memoryText = (): string => JSON.stringify(memoryEntries);

function unsavedEditors(): EditorName[] {
  const out: EditorName[] = [];
  if (personaBase !== null && $<HTMLTextAreaElement>("persona-text").value !== personaBase) out.push("キャラクター設定");
  if (memoryBase !== null && memoryText() !== memoryBase) out.push("記憶");
  if (topicsBase !== null && $<HTMLTextAreaElement>("topics-text").value !== topicsBase) out.push("雑談ネタ");
  return out;
}

/** Marks an editor with unsaved text on its save button, below the text and on its folded card. */
function renderUnsaved(id: "persona" | "topics" | "memory", name: EditorName): void {
  const unsaved = unsavedEditors().includes(name);
  $(`${id}-unsaved`).hidden = !unsaved;
  $(`${id}-save`).classList.toggle("primary", unsaved);
  $(`${id}-section`).classList.toggle("unsaved-card", unsaved);
}

/** The button is disabled while loading, which drops the keyboard focus: give it back. */
async function reloadEditor(buttonId: string, load: () => Promise<void>): Promise<void> {
  const button = $<HTMLButtonElement>(buttonId);
  const focused = document.activeElement === button;
  await load();
  if (focused && (document.activeElement === document.body || document.activeElement === null)) button.focus();
}

function confirmDiscard(name: EditorName): boolean {
  return !unsavedEditors().includes(name) || window.confirm(discardConfirmText(name));
}

/** Voice input (#400): hidden unless the app composed live switching. Every
 * string, the host's failure reason included, goes in with textContent. */
function renderVoiceInput(): void {
  const view = voiceInputView(state);
  $("voice-input-section").hidden = view === null;
  if (view === null) return;
  const stateLine = $("voice-input-state");
  stateLine.textContent = view.stateText;
  stateLine.className = view.health === "warn" ? "error" : "";
  $("voice-input-explanation").textContent = view.explanation;
  renderMeter(view.meter);
  const cloud = $("voice-input-cloud");
  cloud.textContent = view.cloudNote ?? "";
  cloud.hidden = view.cloudNote === null;
  // #396: the open device, the dropdown and the headset switch. Names are
  // host text (operator-local): textContent / option text only, never HTML.
  $("voice-input-device-line").textContent = view.deviceText;
  // A microphone that failed is usually fixed by choosing another one.
  const mic = $<HTMLDetailsElement>("voice-input-mic");
  if (view.health === "warn" && !micOpened) mic.open = true;
  micOpened = view.health === "warn";
  const select = $<HTMLSelectElement>("voice-input-device");
  const wanted = JSON.stringify([view.deviceOptions, view.deviceSelected]);
  if (select.dataset.shown !== wanted) {
    select.dataset.shown = wanted;
    select.replaceChildren(
      ...view.deviceOptions.map((option) => {
        const el = document.createElement("option");
        el.value = option.value;
        el.textContent = option.label;
        return el;
      }),
    );
    select.value = view.deviceSelected;
  }
  select.disabled = connectionLost || voiceInputBusy;
  const headset = $<HTMLInputElement>("voice-input-headset");
  headset.checked = view.headset;
  headset.disabled = connectionLost || voiceInputBusy;
  $("voice-input-headset-label").textContent = view.headsetLabel;
  $("voice-input-headset-hint").textContent = view.headsetHint;
  const dropped = $("voice-input-dropped");
  dropped.textContent = view.droppedText ?? "";
  dropped.hidden = view.droppedText === null;
  const enable = $<HTMLButtonElement>("voice-input-on");
  enable.textContent = view.enableLabel;
  enable.hidden = !view.canEnable;
  enable.disabled = connectionLost || voiceInputBusy;
  const disable = $<HTMLButtonElement>("voice-input-off");
  disable.hidden = !view.canDisable;
  disable.disabled = connectionLost || voiceInputBusy;
}

let voiceInputBusy = false;
/** The current failure already opened the microphone settings once. */
let micOpened = false;

let initiativeBusy = false;

/** The idle-initiative switch (#87): hidden unless the app composed it. Counters only. */
function renderInitiative(): void {
  const view = initiativeView(state);
  $("initiative-section").hidden = view === null;
  if (view === null) return;
  $("initiative-label").textContent = view.label;
  $("initiative-hint").textContent = view.hint;
  $("initiative-summary").textContent = view.summary;
  const toggle = $<HTMLInputElement>("initiative-toggle");
  toggle.checked = view.checked;
  toggle.disabled = connectionLost || initiativeBusy;
}

async function setInitiative(enabled: boolean): Promise<void> {
  initiativeBusy = true;
  renderInitiative();
  const out = $("initiative-result");
  try {
    const { status, json } = await api("/api/initiative", { method: "POST", body: JSON.stringify(initiativeBody(enabled)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = initiativeResultText(enabled, status === 200 && body.ok === true, body.detail, status);
  } catch {
    out.textContent = "失敗しました(アプリに接続できません)";
  } finally {
    initiativeBusy = false;
    void poll();
  }
}

let viewerNamesBusy = false;

/** The viewer-name switch (#633): hidden unless the app composed it. Never shows a name. */
function renderViewerNames(): void {
  const view = viewerNamesView(state);
  $("viewer-names-section").hidden = view === null;
  if (view === null) return;
  $("viewer-names-label").textContent = view.label;
  $("viewer-names-hint").textContent = view.hint;
  $("viewer-names-warning").textContent = view.warning;
  const cloud = $("viewer-names-cloud");
  cloud.textContent = view.cloudNote ?? "";
  cloud.hidden = view.cloudNote === null;
  const toggle = $<HTMLInputElement>("viewer-names-toggle");
  toggle.checked = view.checked;
  toggle.disabled = connectionLost || viewerNamesBusy;
}

async function setViewerNames(enabled: boolean): Promise<void> {
  viewerNamesBusy = true;
  renderViewerNames();
  const out = $("viewer-names-result");
  try {
    const { status, json } = await api("/api/viewer-names", { method: "POST", body: JSON.stringify(viewerNamesBody(enabled)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = viewerNamesResultText(enabled, status === 200 && body.ok === true, body.detail, status);
  } catch {
    out.textContent = "失敗しました(アプリに接続できません)";
  } finally {
    viewerNamesBusy = false;
    void poll();
  }
}

let sessionLogBusy = false;

/** The session-log card (#463): hidden unless the app composed it. Counters and the location only. */
function renderSessionLog(): void {
  const view = sessionLogView(state);
  $("session-log-section").hidden = view === null;
  if (view === null) return;
  $("session-log-label").textContent = view.label;
  $("session-log-hint").textContent = view.hint;
  $("session-log-summary").textContent = view.summary;
  $("session-log-warning").textContent = view.warning;
  const toggle = $<HTMLInputElement>("session-log-toggle");
  toggle.checked = view.checked;
  toggle.disabled = connectionLost || sessionLogBusy;
  $<HTMLButtonElement>("session-log-delete").disabled = connectionLost || sessionLogBusy || !view.canDelete;
}

async function setSessionLog(enabled: boolean): Promise<void> {
  sessionLogBusy = true;
  renderSessionLog();
  const out = $("session-log-result");
  try {
    const { status, json } = await api("/api/session-log", { method: "POST", body: JSON.stringify(sessionLogBody(enabled)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = sessionLogResultText(enabled, status === 200 && body.ok === true, body.detail, status);
  } catch {
    out.textContent = "失敗しました(アプリに接続できません)";
  } finally {
    sessionLogBusy = false;
    void poll();
  }
}

async function deleteSessionLogs(): Promise<void> {
  if (!window.confirm(SESSION_LOG_DELETE_CONFIRM_TEXT)) return;
  sessionLogBusy = true;
  renderSessionLog();
  const out = $("session-log-result");
  try {
    const { status, json } = await api("/api/session-log/delete", { method: "POST", body: JSON.stringify(sessionLogDeleteBody()) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = sessionLogDeleteResultText(status === 200 && body.ok === true, body.detail, status);
  } catch {
    out.textContent = "失敗しました(アプリに接続できません)";
  } finally {
    sessionLogBusy = false;
    void poll();
  }
}

/** The segmented input meter (#440). Segments are built once and only toggled. */
function renderMeter(meter: VoiceMeterView | null): void {
  const wrap = $("voice-meter");
  wrap.hidden = meter === null;
  if (meter === null) return;
  const bar = $("voice-meter-bar");
  if (bar.childElementCount !== METER_SEGMENTS) {
    bar.replaceChildren(
      ...Array.from({ length: METER_SEGMENTS }, () => {
        const segment = document.createElement("span");
        segment.className = "seg";
        return segment;
      }),
    );
  }
  bar.classList.toggle("speech", meter.speech);
  bar.classList.toggle("nosignal", meter.noSignal);
  bar.setAttribute("aria-valuenow", String(meter.value));
  bar.setAttribute("aria-valuetext", meter.text);
  Array.from(bar.children).forEach((segment, i) => segment.classList.toggle("on", i < meter.lit));
  $("voice-meter-text").textContent = meter.text;
}

/** The meter is on screen and moving: voice input is on and its card is shown. */
function meterActive(): boolean {
  return !connectionLost && connection.kind === "connected" && document.visibilityState === "visible" && voiceInputView(state)?.meter != null;
}

/** Between full redraws: only what changes every few hundred ms. */
function renderLive(): void {
  renderMeter(voiceInputView(state)?.meter ?? null);
  const row = state === null ? undefined : statusRows(state).find((r) => r.key === "speaking");
  const value = document.querySelector(".row[data-key=speaking] .value");
  if (row !== undefined && value !== null) value.textContent = row.value;
}

async function setVoiceInput(enabled: boolean): Promise<void> {
  voiceInputBusy = true;
  renderVoiceInput();
  const out = $("voice-input-result");
  try {
    const { status, json } = await api("/api/speech-input", { method: "POST", body: JSON.stringify(voiceInputBody(enabled)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = voiceInputResultText(enabled, status === 200 && body.ok === true, body.detail, status);
  } catch {
    out.textContent = "失敗しました(アプリに接続できません)";
  } finally {
    voiceInputBusy = false;
    void poll();
  }
}

async function setVoiceInputChoice(path: string, body: unknown, what: "マイク" | "ヘッドセット設定"): Promise<void> {
  voiceInputBusy = true;
  renderVoiceInput();
  const out = $("voice-input-result");
  try {
    const { status, json } = await api(path, { method: "POST", body: JSON.stringify(body) });
    const reply = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = voiceInputChoiceResultText(what, status === 200 && reply.ok === true, reply.detail, status);
  } catch {
    out.textContent = "失敗しました(アプリに接続できません)";
  } finally {
    voiceInputBusy = false;
    void poll();
  }
}

/** Character sheet (#401): hidden unless the app composed live editing. The text
 * is loaded from the host once when the card first shows and again on "reload";
 * a poll never overwrites what is being typed. Every string goes in with
 * textContent or `.value`, never as HTML. */
let personaLoaded = false;
let personaTried = false;
let personaBusy = false;

function renderPersona(): void {
  const field = $<HTMLTextAreaElement>("persona-text");
  const view = personaView(state, field.value);
  $("persona-section").hidden = view === null;
  if (view === null) {
    personaLoaded = false;
    personaTried = false;
    return;
  }
  if (!personaLoaded && !personaBusy && !personaTried) {
    personaTried = true;
    void loadPersona();
  }
  $("persona-explanation").textContent = view.explanation;
  const cloud = $("persona-cloud");
  cloud.textContent = view.cloudNote ?? "";
  cloud.hidden = view.cloudNote === null;
  const memoryOnly = $("persona-memory-only");
  memoryOnly.textContent = view.memoryOnlyNote ?? "";
  memoryOnly.hidden = view.memoryOnlyNote === null;
  const counter = $("persona-counter");
  counter.textContent = view.counterText;
  counter.className = view.health === "warn" ? "error" : "hint";
  $<HTMLButtonElement>("persona-save").disabled = connectionLost || personaBusy || !view.canSave || !personaLoaded;
  $<HTMLButtonElement>("persona-reload").disabled = connectionLost || personaBusy;
  renderUnsaved("persona", "キャラクター設定");
}

async function loadPersona(): Promise<void> {
  if (personaBusy) return;
  personaBusy = true;
  renderPersona();
  // The answer replaces the text, so nothing can be typed until it is here.
  $<HTMLTextAreaElement>("persona-text").readOnly = true;
  const out = $("persona-result");
  try {
    const { status, json } = await api("/api/persona/get", { method: "POST", body: JSON.stringify(personaGetBody()) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const text = personaTextFrom(json);
    if (status === 200 && body.ok === true && text !== null) {
      $<HTMLTextAreaElement>("persona-text").value = text;
      personaBase = $<HTMLTextAreaElement>("persona-text").value;
      personaLoaded = true;
      out.textContent = "";
    } else {
      out.textContent = personaResultText("reload", false, body.detail, status);
    }
  } catch {
    out.textContent = "読み込めませんでした(アプリに接続できません)";
  } finally {
    $<HTMLTextAreaElement>("persona-text").readOnly = !personaLoaded;
    personaBusy = false;
    renderPersona();
  }
}

async function savePersona(): Promise<void> {
  personaBusy = true;
  renderPersona();
  const out = $("persona-result");
  try {
    const text = $<HTMLTextAreaElement>("persona-text").value;
    const { status, json } = await api("/api/persona/set", { method: "POST", body: JSON.stringify(personaSetBody(text)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const saved = status === 200 && body.ok === true;
    out.textContent = personaResultText("save", saved, body.detail, status);
    if (saved) personaBase = text;
  } catch {
    out.textContent = "保存できませんでした(アプリに接続できません)";
  } finally {
    personaBusy = false;
    void poll();
    renderPersona();
  }
}

/** Operator topic list (#87 S2): hidden unless the app composed live topic editing. Loaded from
 * the host once when the card first shows and again on "reload"; a poll never overwrites what
 * is being typed. Every string goes in with textContent or `.value`, never as HTML. */
let topicsLoaded = false;
let topicsTried = false;
let topicsBusy = false;
/** The list as the host last held it (read on load); the speak buttons send positions in it. */
let topicsSaved: string[] = [];
let topicSpeakBusy = false;

function renderTopics(): void {
  const field = $<HTMLTextAreaElement>("topics-text");
  const view = topicsView(state, field.value);
  $("topics-section").hidden = view === null;
  if (view === null) {
    topicsLoaded = false;
    topicsTried = false;
    return;
  }
  if (!topicsLoaded && !topicsBusy && !topicsTried) {
    topicsTried = true;
    void loadTopics();
  }
  $("topics-explanation").textContent = view.explanation;
  const cloud = $("topics-cloud");
  cloud.textContent = view.cloudNote ?? "";
  cloud.hidden = view.cloudNote === null;
  const memoryOnly = $("topics-memory-only");
  memoryOnly.textContent = view.memoryOnlyNote ?? "";
  memoryOnly.hidden = view.memoryOnlyNote === null;
  const counter = $("topics-counter");
  counter.textContent = view.problem === null ? view.counterText : `${view.counterText} · ${view.problem}`;
  counter.className = view.health === "warn" ? "error" : "hint";
  $("topics-summary").textContent = view.summary;
  renderSavedTopics();
  $<HTMLButtonElement>("topics-save").disabled = connectionLost || topicsBusy || !view.canSave || !topicsLoaded;
  $<HTMLButtonElement>("topics-reload").disabled = connectionLost || topicsBusy;
  renderUnsaved("topics", "雑談ネタ");
}

let topicsShown = "";

/** Rebuilt only when the saved list changes, so a poll keeps the keyboard focus. */
function renderSavedTopics(): void {
  const list = $("topics-saved");
  $("topics-speak").hidden = topicsSaved.length === 0;
  const shown = JSON.stringify(topicsSaved);
  if (shown !== topicsShown) {
    topicsShown = shown;
    list.replaceChildren(
      ...topicSpeakRows(topicsSaved).map((row) => {
        const item = document.createElement("li");
        const label = document.createElement("span");
        label.textContent = row.text;
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = TOPIC_SPEAK_LABEL;
        button.setAttribute("aria-label", `${TOPIC_SPEAK_LABEL}: ${row.text}`);
        button.addEventListener("click", () => void speakTopic(row.index));
        item.append(label, button);
        return item;
      }),
    );
  }
  for (const button of list.querySelectorAll("button")) button.disabled = connectionLost || topicSpeakBusy;
}

async function speakTopic(index: number): Promise<void> {
  topicSpeakBusy = true;
  renderSavedTopics();
  const out = $("topics-speak-result");
  try {
    const { status, json } = await api("/api/topics/speak", { method: "POST", body: JSON.stringify(topicSpeakBody(index)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    out.textContent = topicSpeakResultText(status === 200 && body.ok === true, body.detail, status);
  } catch {
    out.textContent = "話せませんでした(アプリに接続できません)";
  } finally {
    topicSpeakBusy = false;
    void poll();
    renderSavedTopics();
  }
}

async function loadTopics(): Promise<void> {
  if (topicsBusy) return;
  topicsBusy = true;
  renderTopics();
  // The answer replaces the text, so nothing can be typed until it is here.
  $<HTMLTextAreaElement>("topics-text").readOnly = true;
  const out = $("topics-result");
  try {
    const { status, json } = await api("/api/topics/get", { method: "POST", body: JSON.stringify(topicsGetBody()) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const text = topicsTextFrom(json);
    if (status === 200 && body.ok === true && text !== null) {
      $<HTMLTextAreaElement>("topics-text").value = text;
      topicsBase = $<HTMLTextAreaElement>("topics-text").value;
      topicsSaved = topicLines(text);
      topicsLoaded = true;
      out.textContent = "";
    } else {
      out.textContent = topicsResultText("reload", false, body.detail, status);
    }
  } catch {
    out.textContent = "読み込めませんでした(アプリに接続できません)";
  } finally {
    $<HTMLTextAreaElement>("topics-text").readOnly = !topicsLoaded;
    topicsBusy = false;
    renderTopics();
  }
}

async function saveTopics(): Promise<void> {
  topicsBusy = true;
  renderTopics();
  const out = $("topics-result");
  try {
    const text = $<HTMLTextAreaElement>("topics-text").value;
    const { status, json } = await api("/api/topics/set", { method: "POST", body: JSON.stringify(topicsSetBody(text)) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const saved = status === 200 && body.ok === true;
    out.textContent = topicsResultText("save", saved, body.detail, status);
    if (saved) {
      topicsSaved = topicLines(text);
      topicsBase = text;
    }
  } catch {
    out.textContent = "保存できませんでした(アプリに接続できません)";
  } finally {
    topicsBusy = false;
    void poll();
    renderTopics();
  }
}

/** Memory seed (#402): hidden unless the app composed live editing. The document is
 * loaded from the host once when the card first shows and again on "reload"; a
 * poll never rebuilds the rows being typed in. Save sends the whole document.
 * Every string goes in with textContent or `.value`, never as HTML. */
let memoryLoaded = false;
let memoryTried = false;
let memoryBusy = false;
/** The document's identity fields are kept as the host sent them. */
let memoryDocument: Pick<SeedDocument, "seed_id" | "revision"> = { seed_id: "local-memory-seed", revision: "1" };
let memoryEntries: SeedEntry[] = [];
/** Index of the one entry whose editor is open; the rest are chips. */
let memoryOpen: number | null = null;

function renderMemory(): void {
  const view = seedView(state, memoryEntries);
  $("memory-section").hidden = view === null;
  if (view === null) {
    memoryLoaded = false;
    memoryTried = false;
    return;
  }
  if (!memoryLoaded && !memoryBusy && !memoryTried) {
    memoryTried = true;
    void loadMemory();
  }
  $("memory-explanation").textContent = view.explanation;
  const cloud = $("memory-cloud");
  cloud.textContent = view.cloudNote ?? "";
  cloud.hidden = view.cloudNote === null;
  const memoryOnly = $("memory-memory-only");
  memoryOnly.textContent = view.memoryOnlyNote ?? "";
  memoryOnly.hidden = view.memoryOnlyNote === null;
  const count = $("memory-count");
  count.textContent = view.countText;
  count.className = view.health === "warn" ? "error" : "hint";
  // Counters and problems follow the rows without rebuilding them.
  const items = $("memory-list").children;
  view.rows.forEach((row, index) => {
    const item = items[index];
    if (!item) return;
    item.querySelector(".seed-chip")?.classList.toggle("warn", row.health === "warn");
    const bytes = item.querySelector(".seed-bytes");
    if (bytes) {
      bytes.textContent = row.bytesText;
      bytes.className = row.health === "warn" ? "seed-bytes error" : "seed-bytes hint";
    }
    const problem = item.querySelector<HTMLElement>(".seed-problem");
    if (problem) {
      problem.textContent = row.problem ?? "";
      problem.hidden = row.problem === null;
    }
  });
  $<HTMLButtonElement>("memory-add").disabled = connectionLost || memoryBusy || !memoryLoaded || !view.canAdd;
  $<HTMLButtonElement>("memory-save").disabled = connectionLost || memoryBusy || !memoryLoaded || !view.canSave;
  $<HTMLButtonElement>("memory-reload").disabled = connectionLost || memoryBusy;
  renderUnsaved("memory", "記憶");
}

/** Rebuild the list from `memoryEntries` (after a load, add, delete, open or close).
 * Only the open entry is an editor; typing never calls this, so focus stays put. */
function buildMemoryRows(focus: "claim" | { chip: number } | null = null): void {
  const list = $("memory-list");
  list.replaceChildren();
  let claimInput: HTMLInputElement | null = null;
  let chipToFocus: HTMLButtonElement | null = null;
  memoryEntries.forEach((entry, index) => {
    const li = document.createElement("li");
    if (index !== memoryOpen) {
      li.className = "seed-item";
      const view = seedChipView(entry, index);
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = "seed-chip";
      chip.title = view.title;
      chip.setAttribute("aria-label", view.ariaLabel);
      const kindLabel = document.createElement("span");
      kindLabel.className = "seed-chip-kind";
      kindLabel.textContent = view.kindLabel;
      const text = document.createElement("span");
      text.className = view.title === "" ? "seed-chip-text empty" : "seed-chip-text";
      text.textContent = view.text;
      chip.append(kindLabel, text);
      chip.addEventListener("click", () => {
        memoryOpen = seedOpenAfterOpen(memoryOpen, index, memoryEntries.length);
        buildMemoryRows("claim");
        renderMemory();
      });
      li.append(chip);
      if (typeof focus === "object" && focus !== null && focus.chip === index) chipToFocus = chip;
      list.append(li);
      return;
    }
    li.className = "seed-row";
    const kind = document.createElement("select");
    kind.setAttribute("aria-label", `項目 ${index + 1} の種類`);
    for (const { kind: value, label } of SEED_KINDS) {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = label;
      kind.append(option);
    }
    kind.value = entry.kind;
    kind.addEventListener("change", () => {
      entry.kind = kind.value as SeedKind;
      renderMemory();
    });
    const claim = document.createElement("input");
    claim.type = "text";
    claim.className = "seed-claim";
    claim.spellcheck = false;
    claim.setAttribute("aria-label", `項目 ${index + 1} の内容`);
    claim.value = entry.claim;
    claim.addEventListener("input", () => {
      entry.claim = claim.value;
      renderMemory();
    });
    claimInput = claim;
    const bytes = document.createElement("span");
    bytes.className = "seed-bytes hint";
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = "削除";
    remove.setAttribute("aria-label", `項目 ${index + 1} を削除`);
    remove.addEventListener("click", () => {
      memoryEntries.splice(index, 1);
      memoryOpen = seedOpenAfterDelete(memoryOpen, index);
      buildMemoryRows();
      renderMemory();
    });
    const done = document.createElement("button");
    done.type = "button";
    done.textContent = "完了";
    done.setAttribute("aria-label", `項目 ${index + 1} の編集を完了`);
    done.addEventListener("click", () => {
      memoryOpen = null;
      buildMemoryRows({ chip: index });
      renderMemory();
    });
    const problem = document.createElement("p");
    problem.className = "seed-problem error";
    problem.hidden = true;
    li.append(kind, claim, bytes, done, remove, problem);
    list.append(li);
  });
  if (focus === "claim") (claimInput as HTMLInputElement | null)?.focus();
  else (chipToFocus as HTMLButtonElement | null)?.focus();
}

async function loadMemory(): Promise<void> {
  if (memoryBusy) return;
  memoryBusy = true;
  renderMemory();
  // The answer replaces the entries, so none can be edited until it is here.
  $("memory-list").inert = true;
  const out = $("memory-result");
  try {
    const { status, json } = await api("/api/memory-seed/get", { method: "POST", body: JSON.stringify(seedGetBody()) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const loaded = parseSeedDocument(seedTextFrom(json));
    if (status === 200 && body.ok === true && loaded !== null) {
      memoryDocument = { seed_id: loaded.seed_id, revision: loaded.revision };
      memoryEntries = loaded.entries;
      memoryBase = memoryText();
      memoryOpen = null;
      memoryLoaded = true;
      buildMemoryRows();
      out.textContent = "";
    } else {
      out.textContent = seedResultText("reload", false, body.detail, status);
    }
  } catch {
    out.textContent = "読み込めませんでした(アプリに接続できません)";
  } finally {
    $("memory-list").inert = false;
    memoryBusy = false;
    renderMemory();
  }
}

async function saveMemory(): Promise<void> {
  memoryBusy = true;
  renderMemory();
  const out = $("memory-result");
  const sent = memoryText();
  try {
    const { status, json } = await api("/api/memory-seed/set", {
      method: "POST",
      body: JSON.stringify(seedSetBody(memoryDocument, memoryEntries)),
    });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const saved = status === 200 && body.ok === true;
    out.textContent = seedResultText("save", saved, body.detail, status);
    if (saved) memoryBase = sent;
  } catch {
    out.textContent = "保存できませんでした(アプリに接続できません)";
  } finally {
    memoryBusy = false;
    void poll();
    renderMemory();
  }
}

/** Session Thinking tokens/cost and the spend cap (#367). */
function renderUsage(): void {
  const view = usageView(state);
  $("usage-section").hidden = view === null;
  if (view === null) return;
  $("usage-summary").textContent = view.summary;
  const cap = $("usage-cap");
  cap.textContent = view.cap;
  cap.hidden = view.cap === "";
  cap.className = view.health === "warn" ? "error" : "hint";
}

let modelKey = "";

/** The model selector. Rebuilt only when the option list changes, so a poll
 * never closes a dropdown the streamer has open. */
function renderModel(): void {
  const view = modelView(state);
  $("model-section").hidden = view === null;
  if (view === null) return;
  const select = $<HTMLSelectElement>("model-select");
  const key = view.options.map((o) => o.alias).join("|");
  if (key !== modelKey) {
    modelKey = key;
    select.replaceChildren(
      ...view.options.map((o) => {
        const option = document.createElement("option");
        option.value = o.alias;
        option.textContent = o.label;
        return option;
      }),
    );
  }
  if (document.activeElement !== select || view.disabled) select.value = view.selected;
  select.disabled = view.disabled;
  $<HTMLButtonElement>("model-apply").disabled = view.disabled || connectionLost;
  const message = $("model-state");
  message.textContent = view.message;
  message.className = view.health === "warn" ? "error" : "";
}

async function selectModel(): Promise<void> {
  const alias = $<HTMLSelectElement>("model-select").value;
  if (state?.status.thinking_model?.active === alias) return;
  $<HTMLButtonElement>("model-apply").disabled = true;
  try {
    const { status, json } = await api("/api/model", { method: "POST", body: JSON.stringify({ model: alias }) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    $("model-state").textContent =
      status === 200 && body.ok ? `${body.detail}` : `切り替えできませんでした: ${body.detail ?? status}`;
  } catch {
    $("model-state").textContent = "切り替えできませんでした(アプリに接続できません)";
  } finally {
    void poll();
  }
}

// ---- VRM avatar (#362) ----

const UPLOAD_TIMEOUT_MS = 120_000;
/** The avatar page needs a few seconds to notice a switch; a longer difference is a failure. */
const MISMATCH_GRACE_MS = 8000;
let mismatchSince: number | null = null;

function fillRows(list: HTMLElement, rows: [string, string][]): void {
  list.replaceChildren();
  for (const [label, value] of rows) {
    const term = document.createElement("dt");
    term.textContent = label;
    const detail = document.createElement("dd");
    detail.textContent = value;
    list.append(term, detail);
  }
}

function fillWarnings(list: HTMLElement, warnings: string[]): void {
  list.replaceChildren();
  for (const text of warnings) {
    const item = document.createElement("li");
    item.textContent = text;
    list.append(item);
  }
}

/** The tokenised avatar URL for OBS (#458); held in memory only, never logged or sent anywhere. */
let obsUrl: string | null = null;

function renderObsUrl(url: string | null): void {
  obsUrl = url;
  $("obs-url").hidden = url === null;
  const link = $<HTMLAnchorElement>("obs-framing-link");
  if (url === null) {
    link.removeAttribute("href");
  } else {
    link.href = framingPreviewUrl(url);
  }
}

async function copyObsUrl(): Promise<void> {
  const stateEl = $("obs-url-state");
  const field = $<HTMLInputElement>("obs-url-field");
  if (obsUrl === null) return;
  if ((await copyText(obsUrl, navigator.clipboard)) === "copied") {
    field.hidden = true;
    stateEl.textContent = OBS_COPY_DONE;
    return;
  }
  // No clipboard permission (or no API): show the URL selected so Ctrl+C works.
  field.value = obsUrl;
  field.hidden = false;
  field.focus();
  field.select();
  stateEl.textContent = OBS_COPY_MANUAL;
}

$("obs-url-copy").addEventListener("click", () => void copyObsUrl());

let captionsBusy = false;

/** The subtitle switch (#631): hidden unless the app can switch them. */
function renderCaptions(): void {
  const captions = state?.status.avatar_model?.captions;
  $("captions-row").hidden = captions === undefined;
  const toggle = $<HTMLInputElement>("captions-toggle");
  if (captions !== undefined && !captionsBusy) toggle.checked = captions;
  toggle.disabled = connectionLost || captionsBusy;
}

async function setCaptions(enabled: boolean): Promise<void> {
  captionsBusy = true;
  renderCaptions();
  const out = $("captions-result");
  try {
    const { status, json } = await api("/api/avatar/captions", { method: "POST", body: JSON.stringify({ enabled }) });
    const reply = (json ?? {}) as { ok?: boolean; detail?: unknown };
    out.textContent = captionsResultText(enabled, status === 200 && reply.ok === true, reply.detail, status);
  } catch {
    out.textContent = "字幕を切り替えできませんでした(アプリに接続できません)";
  } finally {
    captionsBusy = false;
    void poll();
  }
}

$<HTMLInputElement>("captions-toggle").addEventListener(
  "change",
  (event) => void setCaptions((event.target as HTMLInputElement).checked),
);

/** The model list is rebuilt only when it changes, so a poll keeps the keyboard focus. */
let avatarModelsShown = "";

function renderAvatar(): void {
  const view = avatarView(state);
  $("avatar-section").hidden = view === null;
  if (view === null) return;
  const summary = $("avatar-summary");
  summary.textContent = view.summary;
  summary.className = view.health === "warn" ? "error" : "";
  $("avatar-credit").textContent = view.credit === null ? "" : `クレジット表記(配信の概要欄などに表示してください): ${view.credit}`;
  $("avatar-error").textContent = view.error ?? "";
  if (view.mismatch) {
    mismatchSince ??= Date.now();
  } else {
    mismatchSince = null;
  }
  $("avatar-mismatch").textContent =
    mismatchSince !== null && Date.now() - mismatchSince > MISMATCH_GRACE_MS
      ? "アバター画面が、選択中のモデルを読み込めずに別のモデルを表示しています。モデルファイルが壊れているか、対応していない可能性があります"
      : "";
  $<HTMLButtonElement>("avatar-choose").disabled = connectionLost;

  const pending = $("avatar-pending");
  pending.hidden = view.pending === null;
  if (view.pending !== null) {
    $("avatar-pending-name").textContent = view.pending.title;
    fillWarnings($("avatar-pending-warnings"), view.pending.warnings);
    fillRows($("avatar-pending-rows"), view.pending.rows);
    $("avatar-pending-credit").textContent = view.pending.credit === null ? "" : `クレジット表記: ${view.pending.credit}`;
    $<HTMLButtonElement>("avatar-confirm").disabled = connectionLost;
    $<HTMLButtonElement>("avatar-discard").disabled = connectionLost;
  }

  const list = $("avatar-models");
  const shown = JSON.stringify([view.choices, state?.status.avatar_model?.local_models, connectionLost]);
  const rebuild = shown !== avatarModelsShown;
  avatarModelsShown = shown;
  if (rebuild) list.replaceChildren();
  for (const choice of rebuild ? view.choices : []) {
    const item = document.createElement("li");
    item.className = `model-row${choice.active ? " active" : ""}`;
    const label = document.createElement("span");
    label.textContent = `${choice.active ? "● " : ""}${choice.label}`;
    for (const warning of choice.warnings) {
      const small = document.createElement("small");
      small.textContent = warning;
      label.append(small);
    }
    const use = document.createElement("button");
    use.type = "button";
    use.textContent = choice.active ? "使用中" : "使う";
    use.disabled = choice.active || connectionLost;
    use.addEventListener("click", () => void avatarPost("/api/avatar/select", { id: choice.id }));
    const remove = document.createElement("button");
    remove.type = "button";
    remove.textContent = "削除";
    remove.hidden = choice.id === "sample" || (state?.status.avatar_model?.local_models ?? []).some(m => m.choice === choice.id);
    remove.disabled = !choice.deletable || connectionLost;
    remove.addEventListener("click", () => {
      if (window.confirm("このモデルを保存先から削除します。よろしいですか?")) {
        void avatarPost("/api/avatar/delete", { id: choice.id });
      }
    });
    item.append(label, use, remove);
    list.append(item);
  }
  const max = state?.status.avatar_model?.max_models ?? 0;
  $("avatar-models-hint").textContent = `追加したVRMは最大 ${max} 個まで保存されます。超えると、最も長く使っていないVRMが自動で消えます(使用中のものは消えません)。ローカル2Dモデルは削除されません。追加・変更したファイルは再起動後に表示されます。`;
  fillWarnings($("avatar-active-warnings"), view.activeWarnings);
  fillRows($("avatar-active-rows"), view.activeRows);
}

async function avatarPost(path: string, body: unknown): Promise<boolean> {
  const out = $("avatar-result");
  try {
    const { status, json } = await api(path, { method: "POST", body: JSON.stringify(body) });
    const reply = (json ?? {}) as { ok?: boolean; detail?: string };
    const ok = status === 200 && reply.ok === true;
    out.textContent = ok ? (reply.detail ?? "") : `できませんでした: ${reply.detail ?? status}`;
    out.className = ok ? "" : "error";
    return ok;
  } catch {
    out.textContent = "できませんでした(アプリに接続できません)";
    out.className = "error";
    return false;
  } finally {
    void poll();
  }
}

/** Sends the chosen file's raw bytes. The page never reads it into memory whole. */
async function uploadAvatar(file: File): Promise<void> {
  const out = $("avatar-upload-state");
  const refuse = (text: string): void => {
    out.textContent = text;
    out.className = "error";
  };
  if (token === null) return refuse("トークンがありません");
  const head = new Uint8Array(await file.slice(0, 12).arrayBuffer());
  const checked = checkVrmFile(file, head);
  if (!checked.ok) return refuse(checked.reason);
  out.textContent = "アップロードして検査しています…";
  out.className = "";
  $<HTMLButtonElement>("avatar-choose").disabled = true;
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), UPLOAD_TIMEOUT_MS);
  try {
    const response = await fetch("/api/avatar/upload", {
      method: "POST",
      headers: { "X-Panel-Token": token, "Content-Type": "application/octet-stream" },
      body: file,
      cache: "no-store",
      credentials: "omit",
      referrerPolicy: "no-referrer",
      signal: controller.signal,
    });
    let reply: { ok?: boolean; detail?: string } = {};
    try {
      reply = (await response.json()) as typeof reply;
    } catch {
      // an empty body (401, 403) carries no JSON
    }
    if (response.status === 200 && reply.ok === true) {
      out.textContent = "検査に通りました。下のライセンスを確認してください";
      out.className = "";
    } else {
      refuse(`受け付けられませんでした: ${reply.detail ?? response.status}`);
    }
  } catch {
    refuse("アップロードできませんでした(アプリに接続できないか、時間がかかりすぎました)");
  } finally {
    clearTimeout(timer);
    $<HTMLButtonElement>("avatar-choose").disabled = connectionLost;
    void poll();
  }
}

function confirmAvatar(): void {
  const pending = avatarView(state)?.pending ?? null;
  if (pending === null) return;
  // A licence that may not allow the use asks once more: the operator decides.
  if (pending.restrictive && !window.confirm(`${pending.warnings.join("\n")}\n\n${pending.question}`)) return;
  void avatarPost("/api/avatar/confirm", { id: pending.id });
}

$("avatar-choose").addEventListener("click", () => $<HTMLInputElement>("avatar-file").click());
$("avatar-file").addEventListener("change", () => {
  const input = $<HTMLInputElement>("avatar-file");
  const file = input.files?.[0];
  input.value = "";
  if (file !== undefined) void uploadAvatar(file);
});
$("avatar-confirm").addEventListener("click", confirmAvatar);
$("avatar-discard").addEventListener("click", () => void avatarPost("/api/avatar/discard", {}));

// ---- stream chat connections (#361) ----

const PLATFORMS: ChatPlatform[] = ["twitch", "youtube"];

function renderIngressPlatform(platform: ChatPlatform, view: ChatPlatformView): void {
  const line = $(`ingress-${platform}-state`);
  line.textContent = `${view.label}: ${view.stateText}${view.detail === "" ? "" : ` — ${view.detail}`}${view.error === null ? "" : `(${view.error})`}${view.blocked === null ? "" : ` / ${view.blocked}`}`;
  line.className = view.health === "warn" || view.error !== null ? "error" : "";
  const input = $<HTMLInputElement>(`ingress-${platform}-target`);
  // The last choice is offered, never connected by itself; a field the
  // streamer has typed in (or is typing in) is left alone.
  if (input.value === "" && document.activeElement !== input && view.prefill !== "") input.value = view.prefill;
  $<HTMLButtonElement>(`ingress-${platform}-connect`).disabled = !view.canConnect || connectionLost;
  $<HTMLButtonElement>(`ingress-${platform}-disconnect`).disabled = !view.canDisconnect || connectionLost;
  $<HTMLButtonElement>(`ingress-${platform}-connect`).title = view.blocked ?? "";
}

function renderIngress(): void {
  const view = chatIngressView(state);
  $("ingress-section").hidden = view === null;
  if (view === null) return;
  $("ingress-error").textContent = view.saveError === null ? "" : `選択を保存できませんでした: ${view.saveError}`;
  renderIngressPlatform("twitch", view.twitch);
  renderIngressPlatform("youtube", view.youtube);
  $("ingress-key-state").textContent = `キー: ${view.keyText}`;
  $<HTMLButtonElement>("ingress-key-save").disabled = connectionLost;
  $<HTMLButtonElement>("ingress-key-remove").disabled = !(state?.status.chat_ingress?.youtube_key.set ?? false) || connectionLost;
}

async function ingressPost(platform: ChatPlatform | "key", path: string, body: unknown): Promise<boolean> {
  const out = $(`ingress-${platform === "key" ? "youtube" : platform}-result`);
  try {
    const { status, json } = await api(path, { method: "POST", body: JSON.stringify(body) });
    const reply = (json ?? {}) as { ok?: boolean; detail?: string };
    const ok = status === 200 && reply.ok === true;
    out.textContent = ok ? (reply.detail ?? "") : `できませんでした: ${reply.detail ?? status}`;
    out.className = ok ? "" : "error";
    return ok;
  } catch {
    out.textContent = "できませんでした(アプリに接続できません)";
    out.className = "error";
    return false;
  } finally {
    void poll();
  }
}

function connectPlatform(platform: ChatPlatform): void {
  const checked = connectBody(platform, $<HTMLInputElement>(`ingress-${platform}-target`).value);
  if (!checked.ok) {
    const out = $(`ingress-${platform}-result`);
    out.textContent = checked.reason;
    out.className = "error";
    return;
  }
  void ingressPost(platform, "/api/ingress/connect", checked.body);
}

async function saveIngressKey(): Promise<void> {
  const input = $<HTMLInputElement>("ingress-key");
  const checked = checkKey(input.value);
  if (!checked.ok) {
    const out = $("ingress-youtube-result");
    out.textContent = checked.reason;
    out.className = "error";
    return;
  }
  // The field is emptied before the request is answered and whatever the
  // answer: the page keeps no copy of the key.
  input.value = "";
  await ingressPost("key", "/api/ingress/key", { key: checked.key });
}

for (const platform of PLATFORMS) {
  $(`ingress-${platform}-connect`).addEventListener("click", () => connectPlatform(platform));
  $(`ingress-${platform}-target`).addEventListener("keydown", (event) => {
    if ((event as KeyboardEvent).key === "Enter") connectPlatform(platform);
  });
  $(`ingress-${platform}-disconnect`).addEventListener("click", () => void ingressPost(platform, "/api/ingress/disconnect", { platform }));
}
$("ingress-key-save").addEventListener("click", () => void saveIngressKey());
$("ingress-key-remove").addEventListener("click", () => {
  if (window.confirm("保存したYouTube APIキーを削除します。YouTubeに接続中の場合は切断されます。よろしいですか?")) {
    void ingressPost("key", "/api/ingress/key/remove", {});
  }
});

// ---- voice settings (#360) ----

const TUNING_KEYS: TuningKey[] = ["speaking_rate", "pitch", "volume", "emotional_intensity"];
let results: VoiceSearchPage | null = null;
let selected: VoiceModel | null = null;
let lastSearch = { keyword: "", sort: "download", page: 1 };
let searching = false;

/** The voice section. The sliders and selects are not touched while the
 * streamer is using them, so a poll never fights a drag or an open dropdown. */
function renderVoice(): void {
  const view = voiceView(state);
  $("voice-section").hidden = view === null;
  const voice = state?.status.voice ?? null;
  if (view === null || voice === null) return;
  const summary = $("voice-summary");
  summary.textContent = view.summary;
  summary.className = view.health === "warn" ? "error" : "";
  $("voice-error").textContent = view.error ?? "";
  const keyState = $("voice-key-state");
  keyState.textContent = `キー: ${view.keyText}`;
  keyState.className = view.keyHealth === "warn" ? "error" : "";
  $<HTMLButtonElement>("voice-key-check").disabled = !voice.key.set || connectionLost;
  $<HTMLButtonElement>("voice-key-remove").disabled = !voice.key.set || connectionLost;
  $<HTMLButtonElement>("voice-key-save").disabled = connectionLost;
  $<HTMLButtonElement>("voice-enable").disabled = selected === null || !view.canEnable || connectionLost;
  $("voice-local").hidden = voice.backend === "local";
  $<HTMLButtonElement>("voice-local").disabled = connectionLost;
  $<HTMLButtonElement>("voice-preview").disabled = connectionLost;
  renderVoiceEngine();
  for (const key of TUNING_KEYS) {
    const input = $<HTMLInputElement>(`tune-${key}`);
    if (document.activeElement !== input) input.value = String(voice.tuning[key]);
    $(`tune-${key}-out`).textContent = Number(input.value).toFixed(2);
  }
  // A model already chosen (from a previous run) is shown even before a search.
  if (selected === null && voice.model_uuid !== null && voice.model_name !== null) {
    showChoicePlaceholder(voice.model_name);
  }
}

/** The engine picked in the page; `null` follows the voice in use. */
let pickedEngine: VoiceEngine | null = null;
let enginesShown = "";

/** The engine choice comes first; only its details are shown below. */
function renderVoiceEngine(): void {
  const view = voiceEngineView(state, pickedEngine);
  if (view === null) return;
  const shown = JSON.stringify(view.engines);
  if (shown !== enginesShown) {
    enginesShown = shown;
    const focused = document.activeElement?.getAttribute("name") === "voice-engine";
    $("voice-engines").replaceChildren(
      ...view.engines.map((e) => {
        const label = document.createElement("label");
        label.className = "check";
        const radio = document.createElement("input");
        radio.type = "radio";
        radio.name = "voice-engine";
        radio.checked = e.selected;
        radio.addEventListener("change", () => {
          pickedEngine = e.id;
          renderVoiceEngine();
        });
        label.append(radio, ` ${e.label}`);
        return label;
      }),
    );
    if (focused) document.querySelector<HTMLInputElement>('input[name="voice-engine"]:checked')?.focus();
  }
  $("voice-aivis-box").hidden = view.shown !== "aivis";
  $("voice-local-only").hidden = view.shown !== "local";
  renderLocalVoices(view.shown);
}

/** The local voice list (#625). Rebuilt only when what it shows changes, so
 * a poll does not steal the keyboard focus. */
let localVoicesShown = "";
function renderLocalVoices(engine: VoiceEngine): void {
  const view = localVoiceView(state);
  $("voice-local-box").hidden = view === null || engine === "aivis";
  if (view === null) {
    $("voice-local-state").textContent = "";
    return;
  }
  const note = $("voice-local-state");
  note.textContent = view.status;
  note.className = view.health === "warn" ? "error" : "";
  const shown = JSON.stringify([view.voices, view.readers, engine, connectionLost]);
  if (shown === localVoicesShown) return;
  localVoicesShown = shown;
  $("voice-local-list").replaceChildren(
    ...view.voices.filter((v) => engineOf(v.id) === engine).map((v) => {
      const label = document.createElement("label");
      label.className = "check";
      const radio = document.createElement("input");
      radio.type = "radio";
      radio.name = "voice-local";
      radio.checked = v.checked;
      radio.disabled = v.disabled || connectionLost;
      radio.addEventListener("change", () => void selectLocalVoice({ local_voice: v.id }));
      label.append(radio, ` ${v.label}`);
      return label;
    }),
  );
  $("voice-reader-row").hidden = engine !== "chibi" || view.readers === null;
  $("voice-reader-hint").hidden = engine !== "chibi" || view.readers !== null;
  const select = $<HTMLSelectElement>("voice-reader");
  select.replaceChildren(
    ...(view.readers ?? []).map((r) => {
      const option = new Option(r.label, r.id, r.selected, r.selected);
      option.disabled = r.disabled;
      return option;
    }),
  );
  select.disabled = connectionLost || (view.readers ?? []).every((r) => r.disabled);
}

async function selectLocalVoice(choice: { local_voice: string } | { chibi_reader: string }): Promise<void> {
  // A refused change leaves the radio wrong: rebuild on the next state.
  localVoicesShown = "";
  await voicePost("/api/voice", { backend: "local", ...choice }, (detail) =>
    detail.startsWith("loading") ? "声の切り替えを受け付けました" : "声を選びました。次の発話から反映されます",
  );
}

function showChoicePlaceholder(name: string): void {
  if (!$("voice-choice").hidden) return;
  $("voice-choice-name").textContent = `選択中のモデル: ${name}(別のモデルは検索して選べます)`;
  $("voice-choice").hidden = false;
  for (const id of ["voice-speaker", "voice-style", "voice-enable"]) $<HTMLButtonElement>(id).disabled = true;
  const credit = state?.status.voice?.credit;
  if (credit) $<HTMLInputElement>("voice-credit").value = credit;
}

function renderResults(): void {
  const list = $("voice-results");
  list.replaceChildren();
  const hasPrev = results !== null && results.page > 1;
  const hasNext = results !== null && results.page < searchPageCount(results.total);
  $<HTMLButtonElement>("voice-prev").hidden = !hasPrev;
  $<HTMLButtonElement>("voice-next").hidden = !hasNext;
  if (results === null) return;
  for (const model of results.models) {
    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = model.name;
    const small = document.createElement("small");
    small.textContent = ` ${model.licenses.join(" / ")}${model.voice_timbre ? ` · ${model.voice_timbre}` : ""}`;
    button.append(small);
    button.addEventListener("click", () => chooseModel(model));
    item.append(button);
    list.append(item);
  }
  $("voice-search-state").textContent =
    results.models.length === 0 ? "見つかりませんでした" : `${results.total}件中 ${results.page}/${searchPageCount(results.total)}ページ`;
}

function fillSelect(select: HTMLSelectElement, options: { value: string; label: string }[], chosen: string | null): void {
  select.replaceChildren(
    ...options.map((o) => {
      const option = document.createElement("option");
      option.value = o.value;
      option.textContent = o.label;
      return option;
    }),
  );
  if (chosen !== null && options.some((o) => o.value === chosen)) select.value = chosen;
  select.disabled = options.length === 0;
}

function speakerOf(model: VoiceModel): string | null {
  const value = $<HTMLSelectElement>("voice-speaker").value;
  return model.speakers.some((sp) => sp.uuid === value) ? value : (model.speakers[0]?.uuid ?? null);
}

function fillStyles(model: VoiceModel, speakerUuid: string | null, styleId: number | null): void {
  const speaker = model.speakers.find((sp) => sp.uuid === speakerUuid);
  fillSelect(
    $<HTMLSelectElement>("voice-style"),
    (speaker?.styles ?? []).map((st) => ({ value: String(st.style_id), label: `${st.name} (${st.style_id})` })),
    styleId === null ? null : String(styleId),
  );
}

/** A model picked from the search results. Everything shown comes from the
 * typed DTO and goes in through textContent. */
function chooseModel(model: VoiceModel): void {
  selected = model;
  const voice = state?.status.voice ?? null;
  const same = voice !== null && voice.model_uuid === model.uuid;
  const first = defaultSelection(model);
  const speakerUuid = same && voice.speaker_uuid !== null ? voice.speaker_uuid : first.speakerUuid;
  $("voice-choice-name").textContent = model.name;
  $("voice-choice-license").textContent = `ライセンス: ${model.licenses.join(" / ") || "不明"}${model.category ? `  分類: ${model.category}` : ""}`;
  $("voice-choice-description").textContent = model.description;
  fillSelect(
    $<HTMLSelectElement>("voice-speaker"),
    model.speakers.map((sp) => ({ value: sp.uuid, label: sp.name })),
    speakerUuid,
  );
  fillStyles(model, speakerUuid, same ? voice.style_id : first.styleId);
  $<HTMLInputElement>("voice-credit").value = same && voice.credit ? voice.credit : creditFor(model.name);
  $("voice-choice").hidden = false;
  render();
}

async function voicePost(path: string, body: unknown, done: (detail: string) => string): Promise<boolean> {
  const out = $("voice-result");
  try {
    const { status, json } = await api(path, { method: "POST", body: JSON.stringify(body) });
    const reply = (json ?? {}) as { ok?: boolean; detail?: string };
    const ok = status === 200 && reply.ok === true;
    out.textContent = ok ? done(reply.detail ?? "") : `できませんでした: ${reply.detail ?? status}`;
    out.className = ok ? "" : "error";
    return ok;
  } catch {
    out.textContent = "できませんでした(アプリに接続できません)";
    out.className = "error";
    return false;
  } finally {
    void poll();
  }
}

async function searchModels(page: number): Promise<void> {
  if (searching) return;
  const checked = checkKeyword($<HTMLInputElement>("voice-keyword").value);
  const status = $("voice-search-state");
  if (!checked.ok) {
    status.textContent = checked.reason;
    return;
  }
  searching = true;
  $<HTMLButtonElement>("voice-search").disabled = true;
  status.textContent = "検索中…";
  lastSearch = { keyword: checked.keyword, sort: $<HTMLSelectElement>("voice-sort").value, page };
  try {
    const { status: code, json } = await api("/api/voice/search", { method: "POST", body: JSON.stringify(lastSearch) });
    const parsed = code === 200 ? parseSearchPage(json) : null;
    if (parsed === null) {
      const reply = (json ?? {}) as { detail?: string };
      status.textContent = `検索できませんでした: ${reply.detail ?? code}`;
    } else {
      results = parsed;
      renderResults();
    }
  } catch {
    status.textContent = "検索できませんでした(アプリに接続できません)";
  } finally {
    searching = false;
    $<HTMLButtonElement>("voice-search").disabled = false;
  }
}

async function enableAivis(): Promise<void> {
  const voice = state?.status.voice ?? null;
  if (selected === null || voice === null) return;
  const credit = checkCredit($<HTMLInputElement>("voice-credit").value);
  if (!credit.ok) {
    $("voice-result").textContent = credit.reason;
    return;
  }
  const confirm = $<HTMLInputElement>("voice-egress").checked;
  if (voice.backend !== "aivis" && !confirm) {
    $("voice-result").textContent = "返信テキストが外部に送信されることの確認にチェックを入れてください";
    return;
  }
  const styleValue = $<HTMLSelectElement>("voice-style").value;
  const patch = enablePatch({
    model: selected,
    speakerUuid: speakerOf(selected),
    styleId: styleValue === "" ? null : Number(styleValue),
    credit: credit.text,
    confirmEgress: confirm || voice.backend === "aivis",
  });
  await voicePost("/api/voice", patch, () => "Aivis Cloud の声に切り替えました。次の発話から反映されます");
}

/** A speaker or style change on the voice that is already speaking applies at
 * once; on another model it waits for "この声を使う". */
async function liveStyleChange(): Promise<void> {
  const voice = state?.status.voice ?? null;
  if (selected === null || voice === null) return;
  const speakerUuid = speakerOf(selected);
  fillStyles(selected, speakerUuid, null);
  const styleValue = $<HTMLSelectElement>("voice-style").value;
  if (voice.backend !== "aivis" || voice.model_uuid !== selected.uuid) return;
  await voicePost(
    "/api/voice",
    { speaker_uuid: speakerUuid, style_id: styleValue === "" ? null : Number(styleValue) },
    () => "スタイルを変えました。次の発話から反映されます",
  );
}

async function liveStyleOnly(): Promise<void> {
  const voice = state?.status.voice ?? null;
  if (selected === null || voice === null) return;
  if (voice.backend !== "aivis" || voice.model_uuid !== selected.uuid) return;
  const styleValue = $<HTMLSelectElement>("voice-style").value;
  await voicePost("/api/voice", { style_id: styleValue === "" ? null : Number(styleValue) }, () => "スタイルを変えました。次の発話から反映されます");
}

async function saveKey(): Promise<void> {
  const input = $<HTMLInputElement>("voice-key");
  const checked = checkKey(input.value);
  if (!checked.ok) {
    $("voice-result").textContent = checked.reason;
    return;
  }
  // The field is emptied before the request is answered and whatever the
  // answer: the page keeps no copy of the key.
  input.value = "";
  await voicePost("/api/voice/key", { key: checked.key }, (detail) => `キーを保存しました(${detail})`);
}

let polling = false;
let lastPoll = 0;
let lastFull = 0;

async function tick(): Promise<void> {
  if (polling) return;
  if (!meterActive() && Date.now() - lastPoll < POLL_MS - 100) return;
  await poll();
}

/** Quit was accepted: a request still in flight must not replace the ended message. */
const ended = (): boolean => connection.kind === "ended";

async function poll(): Promise<void> {
  if (ended()) return;
  polling = true;
  lastPoll = Date.now();
  try {
    const { status, json } = await api("/api/state");
    if (ended()) return;
    if (status === 401) {
      // The secret is per launch, so a 401 never heals: this page belongs to an
      // earlier run. Stop polling instead of filling the app log with refusals.
      clearInterval(pollTimer);
      connectionLost = true;
      lockControls();
      connection = { kind: "lost" };
    } else if (status === 200) {
      const next = parseState(json);
      if (next === null) {
        connection = { kind: "mismatch" };
      } else {
        state = next;
        connection = { kind: "connected" };
      }
    } else {
      connection = { kind: "http-error", status };
    }
  } catch {
    if (ended()) return;
    connection = { kind: "reconnecting" };
  }
  polling = false;
  if (meterActive() && Date.now() - lastFull < POLL_MS - 100) {
    renderLive();
    return;
  }
  lastFull = Date.now();
  render();
}

/** No app to talk to any more (a refused secret, or ended): every action is off for good. */
function lockControls(): void {
  for (const id of ["send", "stop", "mute", "shutdown"]) $<HTMLButtonElement>(id).disabled = true;
}

let sending = false;
/** The operator already agreed to lose unsaved text (quit, or a new launch URL). */
let leaveAccepted = false;

async function send(): Promise<void> {
  if (sending || connectionLost) return;
  const input = $<HTMLTextAreaElement>("chat-input");
  const sent = input.value;
  const checked = checkChat(sent);
  if (!checked.ok) {
    $("chat-error").textContent = checked.reason;
    return;
  }
  $("chat-error").textContent = "";
  // Only the send button: stop and mute stay usable while a line is in flight.
  sending = true;
  $<HTMLButtonElement>("send").disabled = true;
  try {
    const { status, json } = await api("/api/chat", { method: "POST", body: JSON.stringify({ text: checked.text }) });
    const body = (json ?? {}) as { ok?: boolean; detail?: string; id?: string | null };
    if (status === 200 && body.ok) {
      chat = pushChat(chat, { id: body.id ?? null, text: checked.text, sentAt: Date.now(), note: "返答を待っています…" });
      // Text typed while the line was on its way stays.
      if (input.value === sent) input.value = "";
      renderLog();
      showLatest();
    } else {
      $("chat-error").textContent = `送信できませんでした: ${body.detail ?? status}`;
    }
  } catch {
    $("chat-error").textContent = "送信できませんでした(アプリに接続できません)";
  } finally {
    sending = false;
    $<HTMLButtonElement>("send").disabled = connectionLost;
    render();
  }
}

async function control(action: "stop" | "mute"): Promise<void> {
  if (action === "mute" && !window.confirm("ミュートすると、アプリを再起動するまで解除できません。ミュートしますか?")) return;
  // Stop is never disabled by a pending request, so it can be pressed again.
  if (action === "mute") $<HTMLButtonElement>("mute").disabled = true;
  try {
    const { status, json } = await api(`/api/${action}`, { method: "POST", body: "{}" });
    if (ended()) return;
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const shown = controlResultText(action, status === 200 && body.ok === true, body.detail, status);
    const out = $("control-result");
    out.textContent = shown.text;
    out.title = shown.raw;
  } catch {
    if (ended()) return;
    $("control-result").textContent = "失敗しました(アプリに接続できません)";
    $("control-result").title = "";
  } finally {
    if (action === "mute") $<HTMLButtonElement>("mute").disabled = connectionLost;
    void poll();
  }
}

/**
 * End the whole app (#449). Confirmed first. After the host accepts, the page
 * shows the ended message and never polls or reconnects again.
 */
async function shutdownApp(): Promise<void> {
  if (!window.confirm(shutdownConfirmText(unsavedEditors()))) return;
  $<HTMLButtonElement>("shutdown").disabled = true;
  try {
    const { status, json } = await api("/api/shutdown", { method: "POST", body: "{}" });
    const body = (json ?? {}) as { ok?: boolean; detail?: string };
    const shown = shutdownResultText(status === 200 && body.ok === true, body.detail, status);
    const out = $("control-result");
    out.textContent = shown.text;
    out.title = shown.raw;
    if (shown.ended) {
      leaveAccepted = true;
      clearInterval(pollTimer);
      connectionLost = true;
      lockControls();
      connection = { kind: "ended" };
      render();
      return;
    }
  } catch {
    $("control-result").textContent = "失敗しました(アプリに接続できません)";
    $("control-result").title = "";
  }
  $<HTMLButtonElement>("shutdown").disabled = connectionLost;
  void poll();
}

// Pasting a new launch URL into this same tab only changes the fragment, so the
// browser would not reload and the old in-memory secret would stay. Reload so the
// one load path above reads the new token and scrubs the address bar again.
window.addEventListener("hashchange", () => {
  if (!shouldReloadForHash(location.hash)) return;
  // The new secret is not left in the address bar while the question is open, nor after a "no".
  const fragment = location.hash;
  history.replaceState(null, "", location.pathname);
  const unsaved = unsavedEditors();
  if (!leaveAccepted && unsaved.length > 0 && !window.confirm(reloadConfirmText(unsaved))) return;
  leaveAccepted = true;
  history.replaceState(null, "", location.pathname + fragment);
  location.reload();
});

// Closing or reloading the tab would drop unsaved text: let the browser ask.
window.addEventListener("beforeunload", (event) => {
  if (!leaveAccepted && unsavedEditors().length > 0) event.preventDefault();
});

// The header grows when a long message wraps; the side column sticks below it.
new ResizeObserver(() => {
  document.documentElement.style.setProperty("--header-h", `${$("page-header").offsetHeight}px`);
}).observe($("page-header"));

$("chat-latest").addEventListener("click", () => {
  showLatest();
  // The button hides itself: keep the keyboard focus in the log.
  $("chat-log").focus({ preventScroll: true });
});
$("chat-log").addEventListener("scroll", readLogPosition);
// The log's height follows the window: a resize is not the operator scrolling up.
new ResizeObserver(() => (logFollowing ? showLatest() : readLogPosition())).observe($("chat-log"));
$("send").addEventListener("click", () => void send());
$("chat-input").addEventListener("keydown", (event) => {
  const e = event as KeyboardEvent;
  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    void send();
  }
});
$("model-apply").addEventListener("click", () => void selectModel());
$("voice-search").addEventListener("click", () => void searchModels(1));
$("voice-keyword").addEventListener("keydown", (event) => {
  if ((event as KeyboardEvent).key === "Enter") void searchModels(1);
});
$("voice-prev").addEventListener("click", () => void searchModels(Math.max(1, lastSearch.page - 1)));
$("voice-next").addEventListener("click", () => void searchModels(lastSearch.page + 1));
$("voice-speaker").addEventListener("change", () => void liveStyleChange());
$("voice-style").addEventListener("change", () => void liveStyleOnly());
$("voice-enable").addEventListener("click", () => void enableAivis());
$("voice-reader").addEventListener("change", () => void selectLocalVoice({ chibi_reader: $<HTMLSelectElement>("voice-reader").value }));
$("voice-local").addEventListener("click", () => void voicePost("/api/voice", { backend: "local" }, () => "ローカルの声に戻しました。外部への送信は止まっています"));
$("voice-preview").addEventListener("click", () => void voicePost("/api/voice/preview", {}, () => "試し読みを再生します"));
$("voice-key-save").addEventListener("click", () => void saveKey());
$("voice-key-check").addEventListener("click", () => void voicePost("/api/voice/key/check", {}, () => "キーを確認しています"));
$("voice-key-remove").addEventListener("click", () => {
  if (window.confirm("保存したAPIキーを削除します。Aivis Cloud の声を使っている場合はローカルの声に戻ります。よろしいですか?")) {
    void voicePost("/api/voice/key/remove", {}, (detail) => detail);
  }
});
for (const key of TUNING_KEYS) {
  const input = $<HTMLInputElement>(`tune-${key}`);
  input.addEventListener("input", () => {
    $(`tune-${key}-out`).textContent = clampTuning(key, Number(input.value)).toFixed(2);
  });
  input.addEventListener("change", () => {
    const [low, high] = TUNING_RANGES[key];
    if (!(Number(input.value) >= low && Number(input.value) <= high)) return;
    void voicePost("/api/voice", tuningPatch(key, Number(input.value)), () => "調整しました。次の発話から反映されます");
  });
}
$("persona-text").addEventListener("input", () => renderPersona());
$("persona-save").addEventListener("click", () => void savePersona());
$("persona-reload").addEventListener("click", () => {
  if (confirmDiscard("キャラクター設定")) void reloadEditor("persona-reload", loadPersona);
});
$("topics-text").addEventListener("input", () => renderTopics());
$("topics-save").addEventListener("click", () => void saveTopics());
$("topics-reload").addEventListener("click", () => {
  if (confirmDiscard("雑談ネタ")) void reloadEditor("topics-reload", loadTopics);
});
$("memory-add").addEventListener("click", () => {
  memoryEntries.push({ kind: "persona-fact", claim: "" });
  memoryOpen = seedOpenAfterAdd(memoryEntries.length);
  buildMemoryRows("claim");
  renderMemory();
});
$("memory-save").addEventListener("click", () => void saveMemory());
$("memory-reload").addEventListener("click", () => {
  if (confirmDiscard("記憶")) void reloadEditor("memory-reload", loadMemory);
});
$<HTMLInputElement>("initiative-toggle").addEventListener(
  "change",
  (event) => void setInitiative((event.target as HTMLInputElement).checked),
);
$<HTMLInputElement>("viewer-names-toggle").addEventListener(
  "change",
  (event) => void setViewerNames((event.target as HTMLInputElement).checked),
);
$<HTMLInputElement>("session-log-toggle").addEventListener(
  "change",
  (event) => void setSessionLog((event.target as HTMLInputElement).checked),
);
$("session-log-delete").addEventListener("click", () => void deleteSessionLogs());
$("voice-input-on").addEventListener("click", () => void setVoiceInput(true));
$("voice-input-off").addEventListener("click", () => void setVoiceInput(false));
$<HTMLSelectElement>("voice-input-device").addEventListener(
  "change",
  (event) =>
    void setVoiceInputChoice("/api/speech-input/device", voiceInputDeviceBody((event.target as HTMLSelectElement).value), "マイク"),
);
$<HTMLInputElement>("voice-input-headset").addEventListener(
  "change",
  (event) =>
    void setVoiceInputChoice("/api/speech-input/duplex", voiceInputDuplexBody((event.target as HTMLInputElement).checked), "ヘッドセット設定"),
);
$("stop").addEventListener("click", () => void control("stop"));
// A held Enter would send dozens of stops a second into the host's request limit.
$("stop").addEventListener("keydown", (event) => {
  const e = event as KeyboardEvent;
  if (e.repeat && e.key === "Enter") e.preventDefault();
});
$("mute").addEventListener("click", () => void control("mute"));
$("shutdown").addEventListener("click", () => void shutdownApp());

if (token === null) {
  connection = { kind: "no-token" };
  connectionLost = true;
  lockControls();
  render();
} else {
  render();
  void poll();
  pollTimer = setInterval(() => void tick(), FAST_POLL_MS);
}
