import { parseJson } from "../src/api.ts";
import type { Choice, Field, Integration, LoadResponse, Model, Preset, Skill, Turn } from "../src/types.ts";

const preset = (id: string, title: string, hint: string, stages: Preset["stages"], recommended: string | null = null): Preset => ({
  id,
  title,
  hint,
  key_url: `https://${id}.example/keys`,
  needs: ["key"],
  stages,
  recommended,
});

export const presets: Array<Preset> = [
  preset(
    "openrouter",
    "OpenRouter",
    "Сотни моделей по одному ключу",
    ["models", "hearing", "voices", "decisions"],
    "deepseek/deepseek-v4.1-flash",
  ),
  preset("commandcode", "CommandCode", "Подписка на модели", ["models", "decisions"]),
  preset("openai", "OpenAI", "GPT", ["models", "hearing", "voices"]),
  preset("anthropic", "Anthropic", "Claude", ["models"]),
  preset("gemini", "Google Gemini", "Есть бесплатный лимит", ["models"]),
  preset("deepseek", "DeepSeek", "Недорого", ["models"]),
  preset("groq", "Groq", "Очень быстро", ["models", "hearing"]),
  preset("mistral", "Mistral", "Европейские модели", ["models", "hearing"]),
  preset("xai", "xAI", "Grok", ["models"]),
  {
    ...preset("openai-compatible", "Свой сервер", "Ollama, LM Studio и другие", ["models", "hearing", "voices"]),
    key_url: "",
    needs: ["url"],
  },
  { ...preset("wyoming", "Wyoming", "Распознавание и голос дома", ["hearing", "voices"]), key_url: "", needs: ["url"] },
];

const model = (id: string, name: string, hint: string, more: Partial<Model> = {}): Model => ({
  id,
  name,
  context: 128_000,
  price_in: 0.1,
  price_out: 0.4,
  voices: [],
  hint,
  recommended: false,
  ...more,
});
export const models: Array<Model> = [
  model("deepseek/deepseek-v4.1-flash", "DeepSeek V4.1 Flash", "128k · $0,10 / $0,40", {
    recommended: true,
    extra: { reasoning: { enabled: false } },
  }),
  model("qwen/qwen3.5-32b", "Qwen 3.5 32B", "64k · $0,05 / $0,20"),
  model("google/gemini-3-flash", "Gemini 3 Flash", "1M · $0,15 / $0,60"),
  model("acme/slow-one", "Slow One", "не отвечает, для проверки"),
  ...Array.from({ length: 240 }, (_, i) => model(`vendor/model-${i + 1}`, `Vendor Model ${i + 1}`, `${(i % 8) * 16 + 16}k`)),
];
export const voices = [model("fish-audio/s3-pro", "Fish Audio S3 Pro", "бесплатно", { voices: ["anna", "boris", "vera"] })];
export const ears = [model("openai/gpt-transcribe", "GPT Transcribe", "$0,006 за минуту")];
export const nameOf = (id: string): string => models.find((m) => m.id === id)?.name ?? id;

export const defaults = {
  providers: {},
  models: [],
  hearing: [],
  voices: [],
  alice: { enabled: true, voice: "shitova.us" },
  prompt: "Ты голосовой помощник в умной колонке. Отвечай по-русски, коротко, как в разговоре.",
  skills: {},
  integrations: {},
  router: { models: null, rules: [], alice_first: [] },
  fillers: {
    enabled: true,
    phrases: { search: ["Сейчас поищу."], music: ["Включаю."], action: ["Секунду."], generic: ["Дайте подумать."] },
  },
  user_voice: { whisper: true, noise: true, tempo: true },
  record_phrases: false,
  speaker: { wake: ["alisa"], led_color: null, wifi_country: "RU" },
};
export const config = {
  providers: { openrouter: {}, home: { preset: "openai-compatible", url: "http://192.168.1.10:11434/v1" }, groq: {} },
  models: [
    { provider: "openrouter", model: "deepseek/deepseek-v4.1-flash", extra: { reasoning: { enabled: false } } },
    { provider: "home", model: "qwen3:8b" },
  ],
  hearing: [{ provider: "groq", model: "whisper-large-v3" }],
  voices: [{ provider: "openrouter", model: "fish-audio/s3-pro", voice: "anna", rate: 44_100 }],
  timezone: "Asia/Krasnoyarsk",
  router: { rules: [{ match: "^я дома$", tool: "ha_call", say: "С возвращением!" }] },
  integrations: {
    home_assistant: { url: "http://192.168.1.10:8123" },
    weather: { place: { name: "Красноярск", latitude: 56, longitude: 92.9 } },
  },
};

const skill = (id: string, title: string, about: string, examples: Array<string>, on = true): Skill => ({ id, title, about, examples, on });
type Folder = Omit<Integration, "values" | "secrets">;
const folder = (id: string, title: string, about: string, fields: Array<Field>, skills: Array<Skill>, tools: Array<string>): Folder => ({
  id,
  title,
  about,
  source: "builtin",
  newer_builtin: false,
  state: "ok",
  text: "",
  errors: [],
  fields,
  skills,
  tools: tools.map((name) => ({ name, about: `${name}: what it does` })),
  uses: [],
});
export const integrations: Array<Folder> = [
  folder(
    "home_assistant",
    "Умный дом",
    "Свет, розетки, датчики и сценарии из Home Assistant.",
    [
      {
        key: "url",
        type: "url",
        title: "Адрес Home Assistant",
        required: true,
        help: "IP-адрес: имена вида homeassistant.local колонка не узнаёт",
      },
      {
        key: "token",
        type: "secret",
        title: "Токен",
        required: true,
        help: "В Home Assistant: ваш профиль, «Безопасность», «Долгосрочные токены»",
      },
      { key: "wait_for", type: "multi", title: "Дожидаться ответа от", options_from: "entities" },
    ],
    [
      skill("light", "Свет", "Включает, выключает, меняет яркость и цвет.", ["Включи свет на кухне", "Сделай потеплее"]),
      skill("scene", "Сценарии", "Запускает сцены и скрипты.", ["Я ушёл"]),
      skill("lists", "Списки", "Покупки и дела.", ["Добавь молоко в покупки"], false),
    ],
    ["ha_find", "ha_state", "ha_call"],
  ),
  folder(
    "weather",
    "Погода",
    "Прогноз погоды.",
    [{ key: "place", type: "place", title: "Где вы живёте", help: "Без него город надо называть каждый раз" }],
    [skill("weather", "Погода", "Сейчас и на неделю.", ["Какая завтра погода?"])],
    ["get_weather"],
  ),
  folder(
    "search",
    "Поиск и вопросы",
    "Свежие факты из интернета и вопросы Алисе.",
    [
      { key: "key", type: "secret", title: "Ключ Tavily", help: "tavily.com, 1000 запросов в месяц бесплатно" },
      {
        key: "sources",
        type: "multi",
        title: "Где искать, по порядку",
        options: [
          { value: "tavily", title: "Tavily" },
          { value: "model", title: "Модель с поиском" },
          { value: "alice", title: "Алиса" },
        ],
        default: ["tavily", "model", "alice"],
      },
      { key: "model", type: "model", title: "Модель с поиском" },
    ],
    [
      skill("search", "Поиск в интернете", "", ["Сколько стоит биткоин?", "Кто выиграл матч?"]),
      skill("alice", "Спросить Алису", "", ["Спроси у Алисы, что идёт в кино"]),
    ],
    ["web_search", "ask_alice"],
  ),
  folder(
    "timers",
    "Таймеры и будильники",
    "",
    [],
    [skill("timers", "Таймеры", "", ["Таймер на 10 минут"]), skill("alarms", "Будильники", "", ["Разбуди в семь"])],
    ["set_timer"],
  ),
  folder(
    "radio",
    "Радио",
    "Станции из интернета.",
    [
      { key: "stations", type: "map", title: "Станции", default: { Джаз: "https://radio.example/jazz" } },
      { key: "default", type: "text", title: "Какую включать без названия", default: "Джаз" },
    ],
    [skill("radio", "Радио", "", ["Включи радио"])],
    ["play_radio"],
  ),
  folder(
    "night",
    "Ночной режим",
    "Ночью колонка говорит тише.",
    [
      { key: "start", type: "time", title: "С", default: "23:00" },
      { key: "end", type: "time", title: "До", default: "07:00" },
      { key: "max_level", type: "number", title: "Громкость не выше", default: 3, min: 0, max: 10 },
      { key: "whisper", type: "bool", title: "Говорить шёпотом", default: true },
    ],
    [skill("night", "Ночной режим", "", [], false)],
    [],
  ),
  {
    ...folder(
      "music",
      "Музыка",
      "Своя музыка через Music Assistant.",
      [
        { key: "url", type: "url", title: "Адрес Music Assistant", required: true },
        { key: "token", type: "secret", title: "Токен", required: true },
      ],
      [skill("music", "Музыка", "", ["Включи Кино"])],
      ["play_music"],
    ),
    state: "down",
    text: "Не отвечает",
  },
];

export const filesOf = (i: Folder): Record<string, string> => ({
  "manifest.json": JSON.stringify(
    {
      title: i.title,
      description: i.about,
      fields: i.fields,
      routes: { [i.id]: { about: i.about || i.title, skills: i.skills.map((s) => s.id), rules: [{ match: `^${i.title.toLowerCase()}` }] } },
    },
    null,
    2,
  ),
  ...Object.fromEntries(
    i.tools.map((t) => [
      `${t.name}.rhai`,
      `// ${t.about}\nlet r = http("${i.id}", "GET", "/", #{}, ());\nif r.status != 200 { throw "не ответил"; }\nr.body\n`,
    ]),
  ),
});
export function userFolder(id: string, manifest: string): Folder {
  const m = parseJson<{ title?: string; fields?: Array<Field> }>(manifest);
  const title = m.title ?? id;
  return { ...folder(id, title, "", m.fields ?? [], [skill(id, title, "", [])], [id]), source: "user" };
}

export const options: Array<Choice> = [
  { value: { name: "Красноярск", latitude: 56, longitude: 92.9 }, title: "Красноярск", hint: "Россия" },
  { value: { name: "Москва", latitude: 55.7, longitude: 37.6 }, title: "Москва", hint: "Россия" },
];

const MINUTE = 60_000;
export const turns = (now: number): Array<Turn> => [
  {
    id: "t1",
    at: now - 2 * MINUTE,
    text: "Какая завтра погода?",
    answer: "Завтра минус семь, небольшой снег. Ветер слабый.",
    ms: 1840,
    outcome: "ok",
    by: "model",
    error: "",
    steps: [
      { stage: "wake", title: "Алиса", at_ms: 0, ms: 0, text: "" },
      { stage: "hear", title: "На колонке", at_ms: 40, ms: 310, text: "какая завтра погода" },
      { stage: "route", title: "weather", at_ms: 360, ms: 240, text: "" },
      {
        stage: "model",
        title: "DeepSeek V4.1 Flash",
        at_ms: 610,
        ms: 520,
        text: "",
        tokens: { in: 900, out: 12, cached: 640 },
        failed: ["groq/llama: 401"],
      },
      { stage: "tool", title: "get_weather", at_ms: 1130, ms: 180, text: '{"day": "завтра"}' },
      { stage: "voice", title: "anna", at_ms: 1400, ms: 440, text: "" },
    ],
  },
  {
    id: "t2",
    at: now - 9 * MINUTE,
    text: "Включи свет на кухне",
    answer: "Включила.",
    ms: 720,
    outcome: "ok",
    by: "rule",
    error: "",
    steps: [],
  },
  {
    id: "t3",
    at: now - 40 * MINUTE,
    text: "Поставь Кино",
    answer: "",
    ms: 4100,
    outcome: "failed",
    by: "model",
    error: "Music Assistant не ответил",
    steps: [],
  },
  {
    id: "t4",
    at: now - 65 * MINUTE,
    text: "Таймер на десять минут",
    answer: "Поставила таймер на десять минут.",
    ms: 640,
    outcome: "ok",
    by: "rule",
    error: "",
    steps: [],
  },
  {
    id: "t5",
    at: now - 90 * MINUTE,
    text: "Расскажи про Байкал",
    answer: "Байкал — самое глубокое озеро в мире: 1642 метра. В нём пятая часть пресной воды планеты.",
    ms: 2200,
    outcome: "ok",
    by: "alice",
    error: "",
    steps: [],
  },
];
export const log = Array.from({ length: 60 }, (_, i) => `12:${String(i).padStart(2, "0")}:00 wake: «алиса» 0.${90 + (i % 9)}`);

const KEPT = 150;
export const load = (now: number): LoadResponse => {
  const wave = (base: number, size: number): Array<number> =>
    Array.from({ length: KEPT }, (_, i) => base + size * Math.abs(Math.sin((now / 2000 + i) / 9)));
  return {
    kept: KEPT,
    interval_s: 2,
    mem_total_mb: 987,
    cpu: wave(8, 30),
    ram_mb: wave(420, 20),
    npu: wave(0, 40),
  };
};

export const wifi = {
  status: { ssid: "Дом", ip: "192.168.1.40", state: "COMPLETED" },
  quality: 84,
  signal: -52,
  state: { mode: "client" },
  setup: { ssid: "stationd-1234", password: "12345678", address: "192.168.4.1" },
  networks: [
    { id: 0, ssid: "Дом", priority: 10, secured: true, current: true, disabled: false },
    { id: 1, ssid: "Дача", priority: 5, secured: true, current: false, disabled: false },
  ],
};
export const seen = [
  { ssid: "Дом", freq: 5180, quality: 84, signal: -52, secured: true },
  { ssid: "Кафе", freq: 2437, quality: 40, signal: -71, secured: false },
];
