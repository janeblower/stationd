import { cfg } from "./state.js";

// stationd stamps lines with UTC time (jiff Timestamp), `HH:MM:SS.mmm <id>: <event>`.
const STAMP = /^(\d\d):(\d\d):(\d\d)\.(\d{3}) (.*)$/;
const DAY_MS = 86_400_000;
// Events that only a request logs; a head like "ui" or "fillers" never has one of these after it.
const PHRASE_EVENT =
  /^(player |typed: |stt |local phrase |no local phrase|dropped silently|noisy and unsure|route |llm |reply |tool |tts |first audio|cancelled$|done in |saying |voice|utterance |speaker answered |\S+ phrase failed)/;
const PEER = /:\d+$/;

/** A log line split into its stamp, its head (a request id, a peer, "balance x"…) and the rest. */
function split(raw) {
  const m = STAMP.exec(raw);
  if (!m) return null;
  const [, h, mi, s, ms, msg] = m;
  const at = msg.indexOf(": ");
  return {
    raw,
    stamp: `${h}:${mi}:${s}`,
    ms: ((+h * 60 + +mi) * 60 + +s) * 1000 + +ms,
    head: at > 0 ? msg.slice(0, at) : "",
    body: at > 0 ? msg.slice(at + 2) : msg,
  };
}

const routeName = (r, stage) => r.replace(new RegExp(`^${stage} `), "");
const failedRoutes = (after) => (after ? `не ответили: ${after}` : "");
export const ROUTE_TITLES = { home: "Умный дом", music: "Музыка", search: "Поиск", device: "Колонка", weather: "Погода", chat: "Разговор", news: "Новости", lists: "Списки", phone: "Телефон", alice: "Спросить Алису", "@alice": "Алиса первой" };
const routeTitle = (n) => n.split("+").map((r) => ROUTE_TITLES[r] ?? r).join(" + ");
const join = (...parts) => parts.filter(Boolean).join(" · ");
// stationd prints the score as a Rust Option: `Some(-5.12677)` or `None`.
const score = (s) => {
  const n = Number(/^Some\((.*)\)$/.exec(s)?.[1] ?? s);
  return Number.isFinite(n) ? n.toFixed(2).replace(".", ",") : "";
};
const RESULT_MAX = 160;
const clip = (s) => (s.length > RESULT_MAX ? `${s.slice(0, RESULT_MAX).trimEnd()}…` : s);
// A tool result is JSON; its readable part is an answer or text field when there is one.
function readable(result) {
  try {
    const v = JSON.parse(result);
    if (typeof v === "string") return clip(v);
    const text = v?.answer ?? v?.text ?? v?.result;
    if (typeof text === "string") return clip(text);
    if (v?.ok === true) return "готово";
  } catch {
    // stationd cuts long results mid-JSON; the answer text is still readable up to the cut.
    const text = /"(?:answer|text|result)":\s*"((?:[^"\\]|\\.)*)/.exec(result)?.[1];
    if (text) return clip(text.replace(/\\(.)/g, "$1"));
  }
  return clip(result);
}
function args(json) {
  try {
    const v = JSON.parse(json);
    return Object.values(v)
      .filter((x) => typeof x === "string" || typeof x === "number")
      .join(", ");
  } catch {
    return "";
  }
}

// One parser per event that shows in the step line; the rest stays in the raw lines only.
const EVENTS = [
  [/^typed: (.*)$/, (c, [, text]) => {
    c.text = text;
    return { stage: "hear", title: "Текстом", sub: "из приложения или от самой колонки" };
  }],
  [/^stt (\d+) ms via (.+?)(?: after \[(.*)\])?: (.*)$/, (c, [, ms, route, after, text]) => {
    c.hear = +ms;
    c.text = text;
    const local = /^local asr, score (.+)$/.exec(route);
    const off = c.offline;
    return {
      stage: "hear",
      title: local ? "офлайн" : routeName(route, "stt"),
      sub: join(local && `оценка ${score(local[1])}`, c.notes.splice(0).join(", "), failedRoutes(after)),
      // An unsure offline guess next to what the cloud heard shows how far off it was.
      quote: off ? text : undefined,
      alt: off ? join(`офлайн: «${off.text}»`, off.score && `оценка ${off.score}`) : undefined,
    };
  }],
  [/^speaker answered \[(.*)\] score (.*?): (.*)$/, (c, [, text, s, directives]) => {
    c.text = text;
    c.outcome = "колонка сама";
    return { stage: "hear", title: "Колонка сама", sub: join(`оценка ${score(s)}`, directives) };
  }],
  [/^local phrase \[(.*)\] score (.*) not used$/, (c, [, text, s]) => void (c.offline = { text, score: score(s) })],
  [/^stt tokens (\d+) in, (\d+) out$/, (c, [, input, output]) => void (c.sttTokens = { input: +input, output: +output })],
  [/^route tokens (\d+) in, (\d+) out$/, (c, [, input, output]) => void (c.routeTokens = { input: +input, output: +output })],
  [/^no local phrase$/, (c) => void c.notes.push("офлайн не услышала")],
  [/^stt failed: (.*)$/, (c, [, why]) => fail(c, "hear", "Не расслышала", why)],
  [/^dropped silently \((.*?)\): (.*)$/, (c, [, why, text]) => {
    c.text = text;
    c.outcome = "отброшена";
    return { stage: "hear", title: "Отброшена", sub: why };
  }],
  [/^noisy and unsure of \[(.*)\], asking again$/, (c, [, text]) => {
    c.text = text;
    c.outcome = "переспросила";
    return { stage: "voice", title: "Переспросила", sub: "шумно, фраза неуверенная" };
  }],
  [/^route (\S+) by (.+?)(?: ([\d.]+))? in (\d+) ms$/, (c, [, name, by, sure, ms]) => {
    c.route = +ms;
    c.routeName = name;
    return { stage: "route", title: routeTitle(name), sub: join(by.replace(/^router (?:.*\/)?/, "выбрала ").replace(/^rule/, "по правилу").replace(/^volume$/, "громкость"), sure && `${Math.round(+sure * 100)}%`) };
  }],
  [/^llm first sentence after (\d+) ms$/, (c, [, ms]) => void (c.firstSentence = +ms)],
  [/^llm tokens (\d+) in, (\d+) out(?:, (\d+) cached)?$/, (c, [, input, output, cached]) => void (c.tokens = { input: +input, output: +output, cached: cached && +cached })],
  [/^tool ([^\s{]+)(\{.*?\})? (\d+) ms(?: \(([^)]*)\))?: (.*)$/, (c, [, name, json, ms, via, result]) => ({
    stage: "tool",
    title: name,
    sub: join(json && args(json), +ms < 1000 ? `${ms} мс` : seconds(+ms), via),
    quote: readable(result),
  })],
  [/^tool (.*)$/, (c, [, call]) => {
    const name = /^[^\s{]+/.exec(call)?.[0] ?? call;
    return { stage: "tool", title: name, sub: clip(call.slice(name.length).trim()) };
  }],
  // Older logs wrote a rule's answer as `llm … via rule`.
  [/^(?:reply|llm) (\d+) ms via (rule): (.*)$/, (c, [, ms, , reply]) => {
    c.local = +ms;
    return { stage: "local", title: "Правило", sub: "без модели", quote: reply };
  }],
  [/^llm (\d+) ms via (.+?)(?: after \[(.*)\])?: (.*)$/, (c, [, ms, route, after, reply]) => {
    c.llm = +ms;
    return {
      stage: "model",
      title: routeName(route, "llm"),
      sub: join(c.firstSentence != null && `первое предложение через ${seconds(c.firstSentence)}`, failedRoutes(after)),
      quote: reply,
    };
  }],
  [/^llm broke off: (.*)$/, (c, [, why]) => fail(c, "model", "Модель оборвала ответ", why)],
  [/^llm failed: (.*)$/, (c, [, why]) => fail(c, "model", "Модель не ответила", why)],
  [/^tts (\d+) (\d+) ms via (.+?)(?: after \[(.*)\])?: (\d+) bytes$/, (c, [, , , route, after]) => {
    const filler = /^(?:tts )?filler (\S+)(?: «(.*)»)?$/.exec(route);
    if (filler) return { stage: "voice", filler: true, title: "Фраза-заполнитель", sub: filler[1], quote: filler[2] };
    if (c.voiceStep) {
      c.voiceStep.count++;
      if (after) c.voiceStep.sub = join(c.voiceStep.sub, failedRoutes(after));
      return;
    }
    c.voiceStep = { stage: "voice", title: routeName(route, "tts"), sub: failedRoutes(after), count: 1 };
    return c.voiceStep;
  }],
  [/^first audio after (\d+) ms$/, (c, [, ms]) => void (c.firstAudio = +ms)],
  [/^tts failed: (.*)$/, (c, [, why]) => fail(c, "voice", "Ответ не озвучен", why)],
  [/^tts stopped after (\d+) sentences: (.*)$/, (c, [, n, why]) => fail(c, "voice", "Голос оборвался", join(`сказано предложений: ${n}`, why))],
  [/^(\S+) phrase failed: (.*)$/, (c, [, , why]) => fail(c, "voice", "Фраза об ошибке не сыграна", why)],
  [/^cancelled$/, (c) => {
    c.outcome = "отменена";
    return { stage: "other", title: "Отменена", sub: "пришла новая фраза или колонка прервала запрос" };
  }],
  [/^done in (\d+) ms$/, (c, [, ms]) => void (c.total = +ms)],
  [/^saying (.*)$/, (c, [, text]) => {
    c.text = text;
    c.outcome = "напоминание";
    return { stage: "voice", title: "Напоминание" };
  }],
];

export const count = (n) => {
  if (n < 1000) return String(n);
  const k = n / 1000;
  return `${k.toLocaleString("ru-RU", { maximumFractionDigits: k < 10 ? 1 : 0 })}к`;
};
/** Tokens in and out, short: «↑1,8к ↓72». */

// The log writes tools and the model's line when the answer is done, after speech has begun,
// so the step line follows the order things mean, not the order they were written.
const ORDER = { hear: 0, route: 1, filler: 2, tool: 3, model: 4, local: 4, voice: 5, other: 6 };
const rank = (s) => ORDER[s.filler ? "filler" : s.stage] ?? ORDER.other;

function fail(c, stage, title, why) {
  c.failed ??= title;
  return { stage, title, sub: why, bad: true };
}

function conversation(id, entries) {
  const t0 = entries[0].ms;
  const c = { id, stamp: entries[0].stamp, lines: [], steps: [], notes: [], text: "", failed: null, total: null };
  let spokeAt = null;
  for (const e of entries) {
    c.lines.push(...e.lines);
    const at = (e.ms - t0 + DAY_MS) % DAY_MS;
    if (/^tts \d+ \d+ ms via (?!filler )/.test(e.body)) spokeAt = at;
    for (const [re, take] of EVENTS) {
      const m = re.exec(e.body);
      if (!m) continue;
      const step = take(c, m);
      if (step) c.steps.push(Object.assign(step, { at }));
      break;
    }
  }
  // The voice step ends with the last sentence spoken, which is when the answer is heard in full.
  if (c.voiceStep && spokeAt != null) c.voiceStep.at = spokeAt;
  const hear = c.steps.find((s) => s.stage === "hear" && !s.bad);
  if (hear && c.sttTokens) hear.tokens = c.sttTokens;
  const routeStep = c.steps.find((s) => s.stage === "route");
  if (routeStep && c.routeTokens) routeStep.tokens = c.routeTokens;
  const model = c.steps.findLast((s) => s.stage === "model");
  const answer = c.steps.findLast((s) => s.stage === "model" || s.stage === "local");
  // Speech APIs report no tokens; what they bill by and what is known is the text spoken.
  if (c.voiceStep && answer?.quote) c.voiceStep.sub = join(c.voiceStep.sub, `${answer.quote.length} симв`);
  if (model && c.tokens) model.tokens = c.tokens;
  c.steps.sort((a, b) => rank(a) - rank(b));
  c.model = c.llm != null;
  c.stages = stages(c);
  delete c.notes;
  delete c.voiceStep;
  delete c.tokens;
  delete c.sttTokens;
  delete c.routeTokens;
  delete c.offline;
  return c;
}

// Wall-clock phases that add up to the whole request: the router runs inside the model's time,
// and speech overlaps the model, so «голос» is what is left after the model.
function stages(c) {
  const out = [];
  if (c.hear != null) out.push(["hear", c.hear]);
  if (c.route != null) out.push(["route", c.route]);
  if (c.llm != null) out.push(["model", Math.max(0, c.llm - (c.route ?? 0))]);
  if (c.local != null) out.push(["local", Math.max(0, c.local - (c.route ?? 0))]);
  if (c.total != null && c.hear != null) {
    const rest = c.total - c.hear - (c.llm ?? c.local ?? c.route ?? 0);
    if (rest > 0) out.push(["voice", rest]);
  }
  return out;
}

/**
 * Splits log lines into conversations (one per request id, newest first) and
 * the lines that belong to none: startup, balances, connections.
 */
export function parseLog(lines) {
  const entries = [];
  for (const raw of lines) {
    const e = split(raw);
    // A message that spans lines continues the entry before it.
    if (!e && entries.length) entries.at(-1).lines.push(raw);
    else entries.push(e ? { ...e, lines: [raw] } : { raw, head: "", body: raw, lines: [raw] });
  }
  const groups = new Map();
  for (const e of entries) {
    if (!e.head || /\s/.test(e.head) || PEER.test(e.head)) continue;
    if (!groups.has(e.head)) groups.set(e.head, []);
    groups.get(e.head).push(e);
  }
  const ids = new Set([...groups].filter(([, es]) => es.some((e) => e.ms != null && PHRASE_EVENT.test(e.body))).map(([id]) => id));
  const talks = [...ids].map((id) => conversation(id, groups.get(id))).reverse();
  const system = entries.filter((e) => !ids.has(e.head)).flatMap((e) => e.lines);
  return { talks, system };
}

export const seconds = (ms) => `${(ms / 1000).toLocaleString("ru-RU", { minimumFractionDigits: 1, maximumFractionDigits: 1 })} с`;
export const offset = (ms) => `+${(ms / 1000).toLocaleString("ru-RU", { minimumFractionDigits: 2, maximumFractionDigits: 2 })} с`;

/** A log stamp (UTC) as the speaker's local HH:MM. */
export function localTime(stamp) {
  const [h, m, s] = stamp.split(":").map(Number);
  const d = new Date();
  d.setUTCHours(h, m, s, 0);
  if (d - Date.now() > 60_000) d.setTime(d - DAY_MS);
  const opts = { hour: "2-digit", minute: "2-digit" };
  try {
    return d.toLocaleTimeString("ru-RU", { ...opts, timeZone: cfg.timezone || undefined });
  } catch {
    return d.toLocaleTimeString("ru-RU", opts);
  }
}

/** The short outcome a list shows: why it failed, or which way it went and how long it took. */
export const outcome = (c) =>
  c.failed ?? join(c.outcome ?? (c.routeName && routeTitle(c.routeName)) ?? (c.model ? "модель" : ""), c.total != null && seconds(c.total));

export const plural = (n, one, few, many) => {
  const d = n % 10, h = n % 100;
  return d === 1 && h !== 11 ? one : d >= 2 && d <= 4 && (h < 12 || h > 14) ? few : many;
};

export const STAGES = { hear: "Слух", route: "Маршрут", model: "Модель", local: "Локально", tool: "Инструмент", voice: "Голос", other: "Запрос" };
