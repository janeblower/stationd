import { randomUUID } from "node:crypto";
import type { Plugin } from "vite";
import {
  config as sample,
  defaults,
  ears,
  filesOf,
  integrations as builtins,
  load,
  log,
  models,
  nameOf,
  options,
  presets,
  seen,
  turns,
  userFolder,
  voices,
  wifi,
} from "./data.ts";
import { errorMessage, parseJson } from "../src/api.ts";
import type { JsonObject, JsonValue } from "../src/types.ts";
import { isObject } from "../src/util.ts";

type Answer = JsonValue | object;
type Refusal = Error & { status: number; field?: string; errors?: Array<object> };
const refused = (status: number, message: string, more?: { field?: string; errors?: Array<object> }): Refusal =>
  Object.assign(new Error(message), { status, ...more });
const isRefusal = (e: unknown): e is Refusal => typeof e === "object" && e !== null && "status" in e;

const text = (v: unknown): string => (typeof v === "string" ? v : "");
const list = (v: unknown): Array<JsonObject> => (Array.isArray(v) ? v.filter(isObject) : []);
const at = (v: unknown, key: string): JsonObject => (isObject(v) && isObject(v[key]) ? v[key] : {});

function merge(base: JsonObject, patch: JsonObject): JsonObject {
  const out = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) {
      delete out[k];
    } else {
      out[k] = isObject(v) ? merge(isObject(out[k]) ? out[k] : {}, v) : v;
    }
  }
  return out;
}

const fresh = process.env.MOCK === "fresh";
const now = Date.now();
let config: JsonObject = fresh ? {} : sample;
let revision = randomUUID();
let secrets = new Set(fresh ? [] : ["providers/openrouter", "integrations/home_assistant/token"]);
let folders = new Map(builtins.map((i) => [i.id, i]));
let files = new Map(builtins.map((i) => [i.id, filesOf(i)]));

const presetOf = (id: string): string => text(at(at(config, "providers"), id).preset) || id;
const titleOf = (id: string): string => presets.find((p) => p.id === presetOf(id))?.title ?? id;
const service = (id: string): string => (presetOf(id) === "openai-compatible" ? "Домашний сервер" : titleOf(id));

function save(patch: JsonObject, replace = false): void {
  config = replace ? patch : merge(config, patch);
  revision = randomUUID();
}

function putSecrets(more: unknown): void {
  for (const [id, value] of Object.entries(isObject(more) ? more : {})) {
    secrets = new Set(value === null ? [...secrets].filter((s) => s !== id) : [...secrets, id]);
  }
}

function checkKey(ask: JsonObject): void {
  if (text(ask.key).startsWith("bad")) {
    throw refused(422, "Сервис не принял ключ", { field: "key" });
  }
}

const talks = (): Array<JsonObject> => turns(now);
const alice = { state: "ok", text: "" };

function home(): JsonObject {
  const first = list(config.models)[0];
  return {
    boot: "b7",
    version: "0.5.1",
    device: { model: "cucumber", title: "Станция Миди", name: "Кухня", verified: true },
    answers: first
      ? { title: nameOf(text(first.model)), provider: service(text(first.provider)), own: true }
      : { title: "Алиса", provider: "Яндекс", own: false },
    alice,
    wifi: { ssid: "Дом", quality: 84, ip: "192.168.1.40" },
    problems: fresh
      ? []
      : [
          { id: "key:groq", level: "bad", text: "Ключ Groq не подходит.", fix: { title: "Заменить ключ", go: "#models/key/groq" } },
          { id: "skill:music", level: "warn", text: "Music Assistant не отвечает.", fix: { title: "Проверить", go: "#skills/music" } },
        ],
    talks: talks().slice(0, 5),
  };
}

function modelsView(): JsonObject {
  return {
    models: list(config.models).map((r, i) => ({
      provider: r.provider,
      provider_title: service(text(r.provider)),
      model: r.model,
      state: r.provider === "groq" ? "bad_key" : i === 1 ? "resting" : "ok",
      text: "",
      rest_s: i === 1 ? 24 : 0,
    })),
    alice,
    providers: Object.entries(at(config, "providers")).map(([id, p]) => ({
      id,
      preset: presetOf(id),
      title: service(id),
      url: isObject(p) ? text(p.url) : "",
      key: secrets.has(`providers/${id}`),
      balance: id === "openrouter" ? 4.2 : null,
      limits:
        id === "openrouter"
          ? { free_model_daily_requests: { used: 930, limit: 1000, remaining: 70 }, limit: 20, limit_remaining: 11.4 }
          : null,
      checked_s: 120,
    })),
    presets,
    local: { golos: true, tiny: true },
  };
}

const integrations = (): Array<JsonObject> =>
  [...folders.values()].map((i) => {
    const values = at(at(config, "integrations"), i.id);
    const has = Object.fromEntries(
      i.fields.flatMap((f) => (f.type === "secret" ? [[f.key, secrets.has(`integrations/${i.id}/${f.key}`)]] : [])),
    );
    const missing = i.fields.some((f) => f.required && !(f.type === "secret" ? has[f.key] : values[f.key]));
    const on = at(config, "skills");
    return {
      ...i,
      state: missing ? "setup" : i.state,
      values,
      secrets: has,
      skills: i.skills.map((s) => ({ ...s, on: on[s.id] ?? s.on })),
    };
  });

const routes = (): Array<object> =>
  [...folders.values()].map((i) => ({
    id: i.id,
    about: i.about || i.title,
    folder: i.id,
    skills: i.skills.map((x) => x.id),
    rules: [{ match: `^${i.title.toLowerCase()}`, route: i.id }],
  }));

function addModel(ask: JsonObject): JsonObject {
  checkKey(ask);
  const id = text(ask.provider) || (ask.preset === "openai-compatible" ? "server" : text(ask.preset));
  const model = at(ask, "model");
  if (text(model.id).includes("slow") && !ask.unchecked) {
    throw refused(502, "Сервис не ответил за 15 секунд");
  }
  if (ask.key) {
    putSecrets({ [`providers/${id}`]: ask.key });
  }
  const route = { provider: id, model: model.id, ...(model.extra ? { extra: model.extra } : null) };
  const provider = { ...(ask.preset && id !== ask.preset ? { preset: ask.preset } : null), ...(ask.url ? { url: ask.url } : null) };
  save({ providers: { [id]: provider }, models: ask.first === false ? [...list(config.models), route] : [route, ...list(config.models)] });
  return { revision, said: "Привет! Я на связи.", ms: 740 };
}

function writeFiles(ask: JsonObject): JsonObject {
  const id = text(ask.id);
  const builtin = builtins.find((i) => i.id === id);
  if (ask.files === null) {
    folders = new Map([...folders].flatMap(([k, v]) => (k === id ? (builtin ? [[k, builtin] as const] : []) : [[k, v] as const])));
    files = new Map([...files, [id, builtin ? filesOf(builtin) : {}]]);
    return {};
  }
  const all = Object.fromEntries(
    Object.entries({ ...files.get(id), ...at(ask, "files") }).flatMap(([k, v]) => (v === null ? [] : [[k, text(v)]])),
  );
  const broken = Object.entries(all).find(([, v]) => v.includes("boom"));
  if (broken) {
    throw Object.assign(refused(422, "В файлах есть ошибки"), {
      errors: [{ file: broken[0], line: 2, error: "Unknown function 'boom'" }],
    });
  }
  files = new Map([...files, [id, all]]);
  folders = new Map([
    ...folders,
    [id, { ...(folders.get(id) ?? userFolder(id, all["manifest.json"] ?? "{}")), source: builtin ? "override" : "user" }],
  ]);
  return {};
}

function answer(path: string, query: URLSearchParams, ask: JsonObject): Answer {
  switch (path) {
    case "/api/login":
      if (ask.password === "bad") {
        throw refused(401, "Неверный пароль");
      }
      return {};
    case "/api/home":
      return home();
    case "/api/config":
      return { revision, config, defaults, secrets: [...secrets] };
    case "/api/config/save":
      if (ask.revision && ask.revision !== revision) {
        throw refused(409, "Настройки изменились");
      }
      save(at(ask, "patch"), ask.replace === true);
      putSecrets(ask.secrets);
      return { revision };
    case "/api/models":
      return modelsView();
    case "/api/models/list":
      checkKey(ask);
      return { models: ask.stage === "voices" ? voices : ask.stage === "hearing" ? ears : models, stale: false };
    case "/api/models/add":
      return addModel(ask);
    case "/api/integrations":
      return { integrations: integrations(), routes: routes() };
    case "/api/integrations/check":
      return Object.values(at(ask, "secrets")).some((s) => text(s).startsWith("bad"))
        ? { ok: false, text: "Home Assistant не принял токен" }
        : { ok: true, text: "На связи, 143 устройства" };
    case "/api/integrations/options":
      return { options: options.filter((o) => o.title.toLowerCase().includes(text(ask.query).toLowerCase())) };
    case "/api/integrations/files":
      return {
        id: query.get("id"),
        source: folders.get(query.get("id") ?? "")?.source ?? "builtin",
        files: files.get(query.get("id") ?? "") ?? {},
      };
    case "/api/integrations/files/save":
      return writeFiles(ask);
    case "/api/integrations/try":
      return { result: { temperature: -7, text: "снег" }, logs: ["http weather 200"], ms: 85 };
    case "/api/talks":
      return query.get("before") ? { talks: talks().slice(3), older: null } : { talks: talks(), older: "older" };
    case "/api/log":
      return { log, more: query.get("kb") === "256" };
    case "/api/load":
      return load(Date.now());
    case "/api/speech/check":
      return { text: "Включи свет на кухне", expected: "Включи свет на кухне", ms: 310 };
    case "/api/wifi":
      return wifi;
    case "/api/wifi/scan":
      return { seen };
    case "/api/logout":
    case "/api/wifi/change":
    case "/api/wifi/setup":
      return {};
    default:
      throw refused(404, "Нет такого адреса");
  }
}

/** Answers the panel's API with made-up data, so the page opens without a speaker. `MOCK=fresh` starts with an empty config. */
export const mock = (): Plugin => ({
  name: "stationd-mock",
  configureServer(server) {
    server.middlewares.use((req, res, next) => {
      const url = new URL(req.url ?? "/", "http://mock");
      if (!url.pathname.startsWith("/api/")) {
        next();
        return;
      }
      const chunks: Array<Buffer> = [];
      req.on("data", (c: Buffer) => chunks.push(c));
      req.on("end", () => {
        const post = req.method === "POST";
        const two = ["/api/config", "/api/integrations/files"].includes(url.pathname);
        let status = 200;
        let body: Answer;
        try {
          const ask: JsonValue = chunks.length > 0 ? parseJson<JsonValue>(Buffer.concat(chunks).toString()) : {};
          body = answer(post && two ? `${url.pathname}/save` : url.pathname, url.searchParams, isObject(ask) ? ask : {});
        } catch (error) {
          status = isRefusal(error) ? error.status : 500;
          body = {
            field: isRefusal(error) ? error.field : undefined,
            errors: isRefusal(error) ? error.errors : undefined,
            error: errorMessage(error),
          };
        }
        setTimeout(() => {
          res.statusCode = status;
          res.setHeader("Content-Type", "application/json");
          res.end(JSON.stringify(body));
        }, 150);
      });
    });
  },
});
