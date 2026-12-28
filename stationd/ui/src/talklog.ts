import { parseJson } from "./api.ts";
import { cfg } from "./state.ts";
import type { JsonValue } from "./types.ts";

export type TalkStage = "hear" | "route" | "model" | "local" | "tool" | "voice" | "other";

export type TokenUsage = {
  input: number;
  output: number;
  cached?: number;
};

export type TalkStep = {
  stage: TalkStage;
  title: string;
  sub?: string;
  quote?: string;
  alt?: string;
  bad?: boolean;
  filler?: boolean;
  count?: number;
  tokens?: TokenUsage;
  at: number;
};

export type Conversation = {
  id: string;
  stamp: string;
  lines: Array<string>;
  steps: Array<TalkStep>;
  text: string;
  failed: string | null;
  total: number | null;
  outcome?: string;
  hear?: number;
  route?: number;
  routeName?: string;
  llm?: number;
  local?: number;
  firstSentence?: number;
  firstAudio?: number;
  model: boolean;
  stages: Array<readonly [TalkStage, number]>;
};

type LogEntry = {
  raw: string;
  stamp?: string;
  ms?: number;
  head: string;
  body: string;
  lines: Array<string>;
};

type ConversationDraft = {
  id: string;
  stamp: string;
  lines: Array<string>;
  steps: Array<TalkStep>;
  notes: Array<string>;
  text: string;
  failed: string | null;
  total: number | null;
  outcome?: string;
  hear?: number;
  route?: number;
  routeName?: string;
  llm?: number;
  local?: number;
  firstSentence?: number;
  firstAudio?: number;
  voiceStep?: TalkStep & { count: number };
  tokens?: TokenUsage;
  sttTokens?: TokenUsage;
  routeTokens?: TokenUsage;
  offline?: { text: string; score: string };
};

type StepDraft = Omit<TalkStep, "at">;
type EventParser = readonly [RegExp, (c: ConversationDraft, m: RegExpExecArray) => StepDraft | undefined];

// stationd stamps lines with UTC time (jiff Timestamp), `HH:MM:SS.mmm <id>: <event>`.
const STAMP = /^(\d\d):(\d\d):(\d\d)\.(\d{3}) (.*)$/;
const DAY_MS = 86_400_000;
// Events that only a request logs; a head like "ui" or "fillers" never has one of these after it.
const PHRASE_EVENT =
  /^(player |typed: |stt |local phrase |no local phrase|dropped silently|noisy and unsure|route |llm |reply |tool |tts |first audio|cancelled$|done in |saying |voice|utterance |speaker answered |\S+ phrase failed)/;
const PEER = /:\d+$/;

/** A log line split into its stamp, its head (a request id, a peer, "balance x"…) and the rest. */
function split(raw: string): Omit<LogEntry, "lines"> | null {
  const m = STAMP.exec(raw);
  if (!m) {
    return null;
  }
  const h = m[1] ?? "0";
  const mi = m[2] ?? "0";
  const s = m[3] ?? "0";
  const ms = m[4] ?? "0";
  const msg = m[5] ?? "";
  const at = msg.indexOf(": ");
  return {
    raw,
    stamp: `${h}:${mi}:${s}`,
    ms: ((+h * 60 + +mi) * 60 + +s) * 1000 + +ms,
    head: at > 0 ? msg.slice(0, at) : "",
    body: at > 0 ? msg.slice(at + 2) : msg,
  };
}

const routeName = (r: string, stage: string): string => r.replace(new RegExp(`^${stage} `), "");
const failedRoutes = (after: string | undefined): string => (after ? `не ответили: ${after}` : "");

export const ROUTE_TITLES: Record<string, string> = {
  home: "Умный дом",
  music: "Музыка",
  search: "Поиск",
  device: "Колонка",
  weather: "Погода",
  chat: "Разговор",
  news: "Новости",
  lists: "Списки",
  phone: "Телефон",
  alice: "Спросить Алису",
  "@alice": "Алиса первой",
};

const routeTitle = (n: string): string =>
  n
    .split("+")
    .map((r) => ROUTE_TITLES[r] ?? r)
    .join(" + ");

const join = (...parts: ReadonlyArray<string | false | undefined | null>): string => parts.filter(Boolean).join(" · ");

// stationd prints the score as a Rust Option: `Some(-5.12677)` or `None`.
const score = (s: string): string => {
  const n = Number(/^Some\((.*)\)$/.exec(s)?.[1] ?? s);
  return Number.isFinite(n) ? n.toFixed(2).replace(".", ",") : "";
};

const RESULT_MAX = 160;
const clip = (s: string): string => (s.length > RESULT_MAX ? `${s.slice(0, RESULT_MAX).trimEnd()}…` : s);

// A tool result is JSON; its readable part is an answer or text field when there is one.
function readable(result: string): string {
  try {
    const v = parseJson<JsonValue>(result);
    if (typeof v === "string") {
      return clip(v);
    }
    if (typeof v === "object" && v !== null && !Array.isArray(v)) {
      const text = v.answer ?? v.text ?? v.result;
      if (typeof text === "string") {
        return clip(text);
      }
      if (v.ok === true) {
        return "готово";
      }
    }
  } catch {
    // stationd cuts long results mid-JSON; the answer text is still readable up to the cut.
    const text = /"(?:answer|text|result)":\s*"((?:[^"\\]|\\.)*)/.exec(result)?.[1];
    if (text) {
      return clip(text.replaceAll(/\\(.)/g, "$1"));
    }
  }
  return clip(result);
}

function args(json: string): string {
  try {
    const v = parseJson<JsonValue>(json);
    if (typeof v !== "object" || v === null || Array.isArray(v)) {
      return "";
    }
    return Object.values(v)
      .filter((x) => typeof x === "string" || typeof x === "number")
      .join(", ");
  } catch {
    return "";
  }
}

function fail(c: ConversationDraft, stage: TalkStage, title: string, why: string): StepDraft {
  c.failed ??= title;
  return { stage, title, sub: why, bad: true };
}

// One parser per event that shows in the step line; the rest stays in the raw lines only.
const EVENTS: ReadonlyArray<EventParser> = [
  [
    /^typed: (.*)$/,
    (c, m) => {
      c.text = m[1] ?? "";
      return { stage: "hear", title: "Текстом", sub: "из приложения или от самой колонки" };
    },
  ],
  [
    /^stt (\d+) ms via (.+?)(?: after \[(.*)\])?: (.*)$/,
    (c, m) => {
      const ms = m[1] ?? "0";
      const route = m[2] ?? "";
      const after = m[3];
      const text = m[4] ?? "";
      c.hear = +ms;
      c.text = text;
      const local = /^local asr, score (.+)$/.exec(route);
      const off = c.offline;
      return {
        stage: "hear",
        title: local ? "офлайн" : routeName(route, "stt"),
        sub: join(local ? `оценка ${score(local[1] ?? "")}` : "", c.notes.splice(0).join(", "), failedRoutes(after)),
        // An unsure offline guess next to what the cloud heard shows how far off it was.
        quote: off ? text : undefined,
        alt: off ? join(`офлайн: «${off.text}»`, off.score && `оценка ${off.score}`) : undefined,
      };
    },
  ],
  [
    /^speaker answered \[(.*)\] score (.*?): (.*)$/,
    (c, m) => {
      const text = m[1] ?? "";
      const s = m[2] ?? "";
      const directives = m[3] ?? "";
      c.text = text;
      c.outcome = "колонка сама";
      return { stage: "hear", title: "Колонка сама", sub: join(`оценка ${score(s)}`, directives) };
    },
  ],
  [
    /^local phrase \[(.*)\] score (.*) not used$/,
    (c, m) => {
      c.offline = { text: m[1] ?? "", score: score(m[2] ?? "") };
      return undefined;
    },
  ],
  [
    /^stt tokens (\d+) in, (\d+) out$/,
    (c, m) => {
      c.sttTokens = { input: +(m[1] ?? "0"), output: +(m[2] ?? "0") };
      return undefined;
    },
  ],
  [
    /^route tokens (\d+) in, (\d+) out$/,
    (c, m) => {
      c.routeTokens = { input: +(m[1] ?? "0"), output: +(m[2] ?? "0") };
      return undefined;
    },
  ],
  [
    /^no local phrase$/,
    (c) => {
      c.notes.push("офлайн не услышала");
      return undefined;
    },
  ],
  [/^stt failed: (.*)$/, (c, m) => fail(c, "hear", "Не расслышала", m[1] ?? "")],
  [
    /^dropped silently \((.*?)\): (.*)$/,
    (c, m) => {
      c.text = m[2] ?? "";
      c.outcome = "отброшена";
      return { stage: "hear", title: "Отброшена", sub: m[1] ?? "" };
    },
  ],
  [
    /^noisy and unsure of \[(.*)\], asking again$/,
    (c, m) => {
      c.text = m[1] ?? "";
      c.outcome = "переспросила";
      return { stage: "voice", title: "Переспросила", sub: "шумно, фраза неуверенная" };
    },
  ],
  [
    /^route (\S+) by (.+?)(?: ([\d.]+))? in (\d+) ms$/,
    (c, m) => {
      const name = m[1] ?? "";
      const by = m[2] ?? "";
      const sure = m[3];
      const ms = m[4] ?? "0";
      c.route = +ms;
      c.routeName = name;
      return {
        stage: "route",
        title: routeTitle(name),
        sub: join(
          by
            .replace(/^router (?:.*\/)?/, "выбрала ")
            .replace(/^rule/, "по правилу")
            .replace(/^volume$/, "громкость"),
          sure ? `${Math.round(+sure * 100)}%` : "",
        ),
      };
    },
  ],
  [
    /^llm first sentence after (\d+) ms$/,
    (c, m) => {
      c.firstSentence = +(m[1] ?? "0");
      return undefined;
    },
  ],
  [
    /^llm tokens (\d+) in, (\d+) out(?:, (\d+) cached)?$/,
    (c, m) => {
      const cached = m[3];
      c.tokens = { input: +(m[1] ?? "0"), output: +(m[2] ?? "0"), cached: cached ? +cached : undefined };
      return undefined;
    },
  ],
  [
    /^tool ([^\s{]+)(\{.*?\})? (\d+) ms(?: \(([^)]*)\))?: (.*)$/,
    (_c, m) => {
      const name = m[1] ?? "";
      const json = m[2];
      const ms = m[3] ?? "0";
      const via = m[4];
      const result = m[5] ?? "";
      return {
        stage: "tool",
        title: name,
        sub: join(json ? args(json) : "", +ms < 1000 ? `${ms} мс` : seconds(+ms), via),
        quote: readable(result),
      };
    },
  ],
  [
    /^tool (.*)$/,
    (_c, m) => {
      const call = m[1] ?? "";
      const name = /^[^\s{]+/.exec(call)?.[0] ?? call;
      return { stage: "tool", title: name, sub: clip(call.slice(name.length).trim()) };
    },
  ],
  // Older logs wrote a rule's answer as `llm … via rule`.
  [
    /^(?:reply|llm) (\d+) ms via (rule): (.*)$/,
    (c, m) => {
      c.local = +(m[1] ?? "0");
      return { stage: "local", title: "Правило", sub: "без модели", quote: m[3] ?? "" };
    },
  ],
  [
    /^llm (\d+) ms via (.+?)(?: after \[(.*)\])?: (.*)$/,
    (c, m) => {
      const ms = m[1] ?? "0";
      const route = m[2] ?? "";
      const after = m[3];
      const reply = m[4] ?? "";
      c.llm = +ms;
      return {
        stage: "model",
        title: routeName(route, "llm"),
        sub: join(c.firstSentence !== undefined && `первое предложение через ${seconds(c.firstSentence)}`, failedRoutes(after)),
        quote: reply,
      };
    },
  ],
  [/^llm broke off: (.*)$/, (c, m) => fail(c, "model", "Модель оборвала ответ", m[1] ?? "")],
  [/^llm failed: (.*)$/, (c, m) => fail(c, "model", "Модель не ответила", m[1] ?? "")],
  [
    /^tts (\d+) (\d+) ms via (.+?)(?: after \[(.*)\])?: (\d+) bytes$/,
    (c, m) => {
      const route = m[3] ?? "";
      const after = m[4];
      const filler = /^(?:tts )?filler (\S+)(?: «(.*)»)?$/.exec(route);
      if (filler) {
        return { stage: "voice", filler: true, title: "Фраза-заполнитель", sub: filler[1], quote: filler[2] };
      }
      if (c.voiceStep) {
        c.voiceStep.count++;
        if (after) {
          c.voiceStep.sub = join(c.voiceStep.sub, failedRoutes(after));
        }
        return undefined;
      }
      const step: TalkStep & { count: number } = {
        stage: "voice",
        title: routeName(route, "tts"),
        sub: failedRoutes(after),
        count: 1,
        at: 0,
      };
      c.voiceStep = step;
      return step;
    },
  ],
  [
    /^first audio after (\d+) ms$/,
    (c, m) => {
      c.firstAudio = +(m[1] ?? "0");
      return undefined;
    },
  ],
  [/^tts failed: (.*)$/, (c, m) => fail(c, "voice", "Ответ не озвучен", m[1] ?? "")],
  [
    /^tts stopped after (\d+) sentences: (.*)$/,
    (c, m) => fail(c, "voice", "Голос оборвался", join(`сказано предложений: ${m[1] ?? ""}`, m[2] ?? "")),
  ],
  [/^(\S+) phrase failed: (.*)$/, (c, m) => fail(c, "voice", "Фраза об ошибке не сыграна", m[2] ?? "")],
  [
    /^cancelled$/,
    (c) => {
      c.outcome = "отменена";
      return { stage: "other", title: "Отменена", sub: "пришла новая фраза или колонка прервала запрос" };
    },
  ],
  [
    /^done in (\d+) ms$/,
    (c, m) => {
      c.total = +(m[1] ?? "0");
      return undefined;
    },
  ],
  [
    /^saying (.*)$/,
    (c, m) => {
      c.text = m[1] ?? "";
      c.outcome = "напоминание";
      return { stage: "voice", title: "Напоминание" };
    },
  ],
];

export const count = (n: number): string => {
  if (n < 1000) {
    return String(n);
  }
  const k = n / 1000;
  return `${k.toLocaleString("ru-RU", { maximumFractionDigits: k < 10 ? 1 : 0 })}к`;
};

// The log writes tools and the model's line when the answer is done, after speech has begun,
// so the step line follows the order things mean, not the order they were written.
const ORDER: Record<TalkStage | "filler", number> = { hear: 0, route: 1, filler: 2, tool: 3, model: 4, local: 4, voice: 5, other: 6 };
const rank = (s: TalkStep): number => ORDER[s.filler ? "filler" : s.stage];

function conversation(id: string, entries: ReadonlyArray<LogEntry>): Conversation {
  const first = entries[0];
  const t0 = first?.ms ?? 0;
  const c: ConversationDraft = {
    id,
    stamp: first?.stamp ?? "00:00:00",
    lines: [],
    steps: [],
    notes: [],
    text: "",
    failed: null,
    total: null,
  };
  let spokeAt: number | null = null;
  for (const e of entries) {
    c.lines.push(...e.lines);
    const at = ((e.ms ?? t0) - t0 + DAY_MS) % DAY_MS;
    if (/^tts \d+ \d+ ms via (?!filler )/.test(e.body)) {
      spokeAt = at;
    }
    for (const [re, take] of EVENTS) {
      const m = re.exec(e.body);
      if (!m) {
        continue;
      }
      const step = take(c, m);
      if (step) {
        c.steps.push(Object.assign(step, { at }));
      }
      break;
    }
  }
  // The voice step ends with the last sentence spoken, which is when the answer is heard in full.
  if (c.voiceStep && spokeAt !== null) {
    c.voiceStep.at = spokeAt;
  }
  const hear = c.steps.find((s) => s.stage === "hear" && !s.bad);
  if (hear && c.sttTokens) {
    hear.tokens = c.sttTokens;
  }
  const routeStep = c.steps.find((s) => s.stage === "route");
  if (routeStep && c.routeTokens) {
    routeStep.tokens = c.routeTokens;
  }
  const model = c.steps.findLast((s) => s.stage === "model");
  const answer = c.steps.findLast((s) => s.stage === "model" || s.stage === "local");
  // Speech APIs report no tokens; what they bill by and what is known is the text spoken.
  if (c.voiceStep && answer?.quote) {
    c.voiceStep.sub = join(c.voiceStep.sub, `${answer.quote.length} симв`);
  }
  if (model && c.tokens) {
    model.tokens = c.tokens;
  }
  c.steps.sort((a, b) => rank(a) - rank(b));
  return {
    id: c.id,
    stamp: c.stamp,
    lines: c.lines,
    steps: c.steps,
    text: c.text,
    failed: c.failed,
    total: c.total,
    outcome: c.outcome,
    hear: c.hear,
    route: c.route,
    routeName: c.routeName,
    llm: c.llm,
    local: c.local,
    firstSentence: c.firstSentence,
    firstAudio: c.firstAudio,
    model: c.llm !== undefined,
    stages: stages(c),
  };
}

// Wall-clock phases that add up to the whole request: the router runs inside the model's time,
// and speech overlaps the model, so «голос» is what is left after the model.
function stages(c: ConversationDraft): Array<readonly [TalkStage, number]> {
  const out: Array<readonly [TalkStage, number]> = [];
  if (c.hear !== undefined) {
    out.push(["hear", c.hear]);
  }
  if (c.route !== undefined) {
    out.push(["route", c.route]);
  }
  if (c.llm !== undefined) {
    out.push(["model", Math.max(0, c.llm - (c.route ?? 0))]);
  }
  if (c.local !== undefined) {
    out.push(["local", Math.max(0, c.local - (c.route ?? 0))]);
  }
  if (c.total !== null && c.hear !== undefined) {
    const rest = c.total - c.hear - (c.llm ?? c.local ?? c.route ?? 0);
    if (rest > 0) {
      out.push(["voice", rest]);
    }
  }
  return out;
}

/**
 * Splits log lines into conversations (one per request id, newest first) and
 * the lines that belong to none: startup, balances, connections.
 */
export function parseLog(lines: ReadonlyArray<string>): { talks: Array<Conversation>; system: Array<string> } {
  const entries: Array<LogEntry> = [];
  for (const raw of lines) {
    const e = split(raw);
    const prev = entries.at(-1);
    // A message that spans lines continues the entry before it.
    if (!e && prev) {
      prev.lines.push(raw);
    } else {
      entries.push(e ? { ...e, lines: [raw] } : { raw, head: "", body: raw, lines: [raw] });
    }
  }
  const groups = new Map<string, Array<LogEntry>>();
  for (const e of entries) {
    if (!e.head || /\s/.test(e.head) || PEER.test(e.head)) {
      continue;
    }
    let group = groups.get(e.head);
    if (!group) {
      group = [];
      groups.set(e.head, group);
    }
    group.push(e);
  }
  const ids = new Set([...groups].flatMap(([id, es]) => (es.some((e) => e.ms !== undefined && PHRASE_EVENT.test(e.body)) ? [id] : [])));
  const talks = [...ids]
    .flatMap((id) => {
      const es = groups.get(id);
      return es ? [conversation(id, es)] : [];
    })
    .reverse();
  const system = entries.flatMap((e) => (ids.has(e.head) ? [] : e.lines));
  return { talks, system };
}

export const seconds = (ms: number): string =>
  `${(ms / 1000).toLocaleString("ru-RU", { minimumFractionDigits: 1, maximumFractionDigits: 1 })} с`;
export const offset = (ms: number): string =>
  `+${(ms / 1000).toLocaleString("ru-RU", { minimumFractionDigits: 2, maximumFractionDigits: 2 })} с`;

/** A log stamp (UTC) as the speaker's local HH:MM. */
export function localTime(stamp: string): string {
  const [h = 0, m = 0, s = 0] = stamp.split(":").map(Number);
  const d = new Date();
  d.setUTCHours(h, m, s, 0);
  if (d.getTime() - Date.now() > 60_000) {
    d.setTime(d.getTime() - DAY_MS);
  }
  const opts: Intl.DateTimeFormatOptions = { hour: "2-digit", minute: "2-digit" };
  try {
    return d.toLocaleTimeString("ru-RU", { ...opts, timeZone: cfg.timezone || undefined });
  } catch {
    return d.toLocaleTimeString("ru-RU", opts);
  }
}

/** The short outcome a list shows: why it failed, or which way it went and how long it took. */
export const outcome = (c: Conversation): string =>
  c.failed ??
  join(c.outcome ?? (c.routeName && routeTitle(c.routeName)) ?? (c.model ? "модель" : ""), c.total !== null && seconds(c.total));

export const plural = (n: number, one: string, few: string, many: string): string => {
  const d = n % 10;
  const h = n % 100;
  return d === 1 && h !== 11 ? one : d >= 2 && d <= 4 && (h < 12 || h > 14) ? few : many;
};

export const STAGES: Record<TalkStage, string> = {
  hear: "Слух",
  route: "Маршрут",
  model: "Модель",
  local: "Локально",
  tool: "Инструмент",
  voice: "Голос",
  other: "Запрос",
};
