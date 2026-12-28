import { createSignal, For, Match, Show, Switch, snapshot } from "solid-js";
import { api } from "./api.js";
import { Check, Json, Lines, Num, Pairs, Pick, Text } from "./fields.jsx";
import { aliceNative, cfg, connectionIds, kindOf, serves } from "./state.js";

export const KINDS = {
  openai: "OpenAI-совместимый API",
  wyoming: "Wyoming (Piper, faster-whisper)",
  home_assistant: "Home Assistant",
  websocket: "WebSocket (Vosk, sherpa-onnx)",
  http: "HTTP по шаблону",
  alice: "Алиса Яндекса (встроенный)",
};

export const KIND_HINTS = {
  openai: "OpenRouter, OpenAI, speaches, LocalAI, openedai-speech: распознавание, модели и голоса.",
  wyoming: "Сервер Wyoming из Home Assistant или Rhasspy: wyoming-piper, wyoming-faster-whisper и другие. Ключ не нужен.",
  home_assistant: "Распознавание и синтез, настроенные в Home Assistant. Используется токен подключения к HA.",
  websocket: "Потоковое распознавание: vosk-server или сервер sherpa-onnx (в том числе GigaAM). Только распознавание.",
  http: "Любой HTTP API по шаблону запроса. Секрет и разрешённые хосты берутся из HTTP-подключения.",
  alice:
    "Настоящая Алиса через облако Яндекса с учётными данными колонки: слух, текст, голос, источник поиска и ответы на вопросы модели.",
};

const IP = /^(\d{1,3}(\.\d{1,3}){3}|[0-9a-fA-F:]+)$/;

const PROTOCOLS = { vosk: "vosk-server", sherpa: "sherpa-onnx, потоковый", sherpa_offline: "sherpa-onnx, офлайн (GigaAM, Whisper)" };
const UPLOADS = { multipart: "multipart, файл в поле", raw: "файл — всё тело запроса" };
const STT_AUDIO = { wav: "WAV 16 кГц", ogg_opus: "Ogg/Opus как есть" };
const RESPONSES = { audio: "звук в теле ответа", base64: "base64 в JSON", url: "ссылка на звук в JSON" };
const FORMATS = { wav: "WAV", pcm: "PCM 16 бит (частота из голоса)", ogg_opus: "Ogg/Opus" };
const METHODS = ["POST", "GET", "PUT"];

/** A fresh provider of `kind`, with what its form needs filled in. */
export function freshProvider(kind, name) {
  switch (kind) {
    case "wyoming":
      return { kind, address: "192.168.1.10:10300" };
    case "home_assistant":
      return { kind, connection: connectionIds("home_assistant")[0] ?? "home_assistant" };
    case "websocket":
      return { kind, url: "ws://192.168.1.10:2700", protocol: "vosk" };
    case "http":
      return { kind, connection: connectionIds("http")[0] ?? "", stt: { url: "/v1/asr", transcript: "/text" } };
    case "alice":
      return { kind, enabled: false };
    default:
      return { kind: "openai", base_url: "https://openrouter.ai/api/v1", key_file: `keys/${name}` };
  }
}

/** What is missing for the provider to work, or "". */
export function providerProblem(p) {
  switch (kindOf(p)) {
    case "openai":
      return /^https?:\/\/[^/\s]+/.test(p.base_url ?? "") ? "" : "Нужен адрес вида https://сервер/v1";
    case "wyoming":
      return /^[^\s:]+:\d+$/.test(p.address ?? "") ? "" : "Нужен адрес вида хост:порт";
    case "home_assistant":
      return connectionIds("home_assistant").includes(p.connection) ? "" : "Сначала добавьте подключение к Home Assistant.";
    case "websocket":
      return /^wss?:\/\/\S+/.test(p.url ?? "") ? "" : "Нужен адрес вида ws://сервер:порт";
    case "http":
      if (!connectionIds("http").includes(p.connection)) return "Выберите HTTP-подключение: в нём адрес, секрет и разрешённые хосты.";
      if (!p.stt && !p.tts) return "Включите распознавание, синтез или оба.";
      if (p.tts && p.tts.response && p.tts.response !== "audio" && !p.tts.pointer) return "Для ответа в JSON нужен указатель.";
      return "";
    case "alice":
      if (p.url && !p.url.startsWith("wss://")) return "Адрес — только wss://";
      return (p.addresses ?? ["213.180.193.76"]).every((a) => IP.test(a)) ? "" : "Адреса — только IP: имена Яндекса на колонке закрыты.";
  }
  return "";
}

/** The fields of a provider of any kind; `set(path)` changes one, by dotted path. */
export function KindFields(props) {
  const p = () => props.value ?? {};
  const set = props.set;
  return (
    <Switch>
      <Match when={kindOf(p()) === "openai"}>
        <Text class="wide" label="Адрес API" value={p().base_url} error={props.error} onValue={set("base_url")} />
        <Check label="Следить за балансом" value={p().balance_check} onValue={set("balance_check")} />
      </Match>
      <Match when={kindOf(p()) === "wyoming"}>
        <Text class="wide" label="Адрес, хост:порт" placeholder="192.168.1.10:10300" value={p().address} error={props.error} onValue={set("address")} />
      </Match>
      <Match when={kindOf(p()) === "home_assistant"}>
        <Pick label="Подключение к HA" options={connectionIds("home_assistant")} empty="не выбрано" value={p().connection} onValue={set("connection")} />
        <Show when={props.error}>
          <p class="bad wide">{props.error}</p>
        </Show>
      </Match>
      <Match when={kindOf(p()) === "websocket"}>
        <Text class="wide" label="Адрес" placeholder="ws://192.168.1.10:2700" value={p().url} error={props.error} onValue={set("url")} />
        <Pick label="Сервер" options={Object.keys(PROTOCOLS)} labels={PROTOCOLS} value={p().protocol ?? "vosk"} onValue={set("protocol")} />
        <Num label="Частота, Гц" placeholder="16000" value={p().sample_rate} onValue={set("sample_rate")} />
      </Match>
      <Match when={kindOf(p()) === "http"}>
        <HttpFields value={p()} set={set} error={props.error} />
      </Match>
      <Match when={kindOf(p()) === "alice"}>
        <AliceFields value={p()} set={set} error={props.error} />
      </Match>
    </Switch>
  );
}

const ALICE = {
  url: "wss://uniproxy.alice.yandex.net/uni.ws",
  addresses: ["213.180.193.76", "213.180.204.80"],
  mark: 6001,
};

const hex = (mark) => `0x${(mark ?? ALICE.mark).toString(16)}`;

/** What the provider opens, for the side of its card. */
export function AliceSummary(props) {
  const p = () => props.value ?? {};
  const addresses = () => p().addresses ?? ALICE.addresses;
  return (
    <div class="f">
      <div class="bar">
        <span class={["badge", p().enabled ? "warn" : "ok"]}>{p().enabled ? "включён" : "выключен"}</span>
      </div>
      <Show when={aliceNative()}>
        <p class="hint">
          Соединение — через аккаунт колонки (раздел <code>yandex</code> конфига): stationd держит его сам, aliced не нужен.
          {p().enabled ? " Всё, что уходит в Алису, Яндекс связывает с этим аккаунтом." : " Оно есть и при выключенном провайдере, но фразы в него не идут."}
        </p>
      </Show>
      <Show when={!aliceNative() && !p().enabled}>
        <p class="hint">Колонка отрезана от Яндекса полностью: исключений в файрволе нет, соединений нет.</p>
      </Show>
      <Show when={!aliceNative() && p().enabled}>
        <p class="hint">
          Открыто только для stationd: TCP 443 к {addresses().join(", ")}, соединение с меткой {hex(p().mark)}. Остальные процессы колонки от Яндекса
          отрезаны, имена Яндекса не резолвятся.
        </p>
        <p class="hint">Учётные данные берутся у aliced и хранятся только в памяти. Всё, что уходит в Алису, Яндекс связывает с аккаунтом колонки.</p>
      </Show>
    </div>
  );
}

function AliceFields(props) {
  const p = () => props.value;
  const set = props.set;
  return (
    <>
      <Check class="wide" label="Провайдер включён" value={!!p().enabled} onValue={set("enabled", true)} />
      <p class="hint wide">Включённый провайдер ничего не делает сам: что из применений включено и где каждое переключается — в списке «Где используется Алиса».</p>
      <Show when={props.error}>
        <p class="bad wide">{props.error}</p>
      </Show>
      <Show when={!aliceNative()}>
        <details class="sub wide">
          <summary>Сеть</summary>
          <div class="grid">
            <Text class="wide" label="Адрес Uniproxy" placeholder={ALICE.url} value={p().url} onValue={set("url")} />
            <Lines label="IP-адреса, по одному в строке" rows={2} placeholder={ALICE.addresses.join("\n")} value={p().addresses} onValue={set("addresses")} />
            <Num label={`Метка соединения, ${hex(p().mark)}`} placeholder={String(ALICE.mark)} value={p().mark} onValue={set("mark")} />
          </div>
        </details>
      </Show>
      <details class="sub wide">
        <summary>Речь</summary>
        <div class="grid">
          <Text label="Язык" placeholder="ru-RU" value={p().lang} onValue={set("lang")} />
          <Text label="Тема распознавания" placeholder="quasar-general" value={p().topic} onValue={set("topic")} />
          <Text label="Эмоция голоса" placeholder="neutral" value={p().emotion} onValue={set("emotion")} />
          <p class="hint wide">Голос и скорость задаются в цепочке синтеза; по умолчанию shitova.us — голос Алисы.</p>
        </div>
      </details>
      <details class="sub wide">
        <summary>Ответы Алисы</summary>
        <div class="grid">
          <Lines
            label="Отказы: такой ответ уходит следующей модели"
            rows={3}
            placeholder={"не умею\nне могу\nу вас нет"}
            value={p().declines}
            onValue={set("declines")}
          />
          <Lines
            label="Директивы, которые только сопровождают речь"
            rows={2}
            placeholder={"tts_play_placeholder\ndraw_animation_directive"}
            value={p().speech_directives}
            onValue={set("speech_directives")}
          />
          <Json
            class="wide"
            label="Директивы → наши инструменты"
            placeholder={'{"set_timer": {"tool": "set_timer", "args": {"seconds": "{/duration}"}}}'}
            value={p().directives}
            onValue={set("directives")}
          />
          <p class="hint wide">
            «{"{/путь}"}» берёт значение из директивы. Директива без сопоставления, отказ или ошибка инструмента — фраза уходит следующей модели, так
            колонка не скажет «готово», если ничего не сделано.
          </p>
          <Num label="Ждать отложенный ответ, мс" placeholder="3000" value={p().deferred_ms} onValue={set("deferred_ms")} />
        </div>
      </details>
    </>
  );
}

function HttpFields(props) {
  const p = () => props.value;
  const set = props.set;
  return (
    <>
      <Pick class="wide" label="HTTP-подключение" options={connectionIds("http")} empty="не выбрано" value={p().connection} onValue={set("connection")} />
      <Show when={props.error}>
        <p class="bad wide">{props.error}</p>
      </Show>
      <p class="hint wide">
        В адресе, заголовках и полях можно писать {"{text}"}, {"{voice}"}, {"{lang}"} и {"{model}"}. Адрес — путь от адреса подключения
        или полный адрес на разрешённом хосте.
      </p>
      <Check
        class="wide"
        label="Распознавание"
        value={!!p().stt}
        onValue={(on) => set("stt")(on ? { url: "/v1/asr", transcript: "/text" } : undefined)}
      />
      <Show when={p().stt}>
        <Pick label="Метод" options={METHODS} value={p().stt.method ?? "POST"} onValue={set("stt.method")} />
        <Text class="wide" label="Адрес" value={p().stt.url} onValue={set("stt.url")} />
        <Pick label="Как отправлять" options={Object.keys(UPLOADS)} labels={UPLOADS} value={p().stt.upload ?? "multipart"} onValue={set("stt.upload")} />
        <Pick label="Звук" options={Object.keys(STT_AUDIO)} labels={STT_AUDIO} value={p().stt.audio ?? "wav"} onValue={set("stt.audio")} />
        <Show when={(p().stt.upload ?? "multipart") === "multipart"}>
          <Text label="Поле файла" placeholder="file" value={p().stt.file_field} onValue={set("stt.file_field")} />
          <Pairs class="wide" label="Другие поля формы" placeholder="language = {lang}" what="поле = значение" value={p().stt.fields} onValue={set("stt.fields")} />
        </Show>
        <Check
          label="Ответ — простой текст"
          value={p().stt.transcript === ""}
          onValue={(plain) => set("stt.transcript", true)(plain ? "" : "/text")}
        />
        <Show when={p().stt.transcript !== ""}>
          <Text label="Текст в ответе (JSON pointer)" placeholder="/text" value={p().stt.transcript} onValue={set("stt.transcript")} />
        </Show>
        <Pairs class="wide" label="Заголовки распознавания" what="заголовок = значение" value={p().stt.headers} onValue={set("stt.headers")} />
      </Show>
      <Check
        class="wide"
        label="Синтез"
        value={!!p().tts}
        onValue={(on) => set("tts")(on ? { url: "/v1/tts", body: { text: "{text}", voice: "{voice}" } } : undefined)}
      />
      <Show when={p().tts}>
        <Pick label="Метод" options={METHODS} value={p().tts.method ?? "POST"} onValue={set("tts.method")} />
        <Text class="wide" label="Адрес" value={p().tts.url} onValue={set("tts.url")} />
        <Json class="wide" label="Тело запроса (JSON; строка — простой текст)" value={p().tts.body} onValue={set("tts.body")} />
        <Pick label="Ответ" options={Object.keys(RESPONSES)} labels={RESPONSES} value={p().tts.response ?? "audio"} onValue={set("tts.response")} />
        <Show when={(p().tts.response ?? "audio") !== "audio"}>
          <Text label="Где в JSON (pointer)" placeholder="/audio" value={p().tts.pointer} onValue={set("tts.pointer")} />
        </Show>
        <Pick label="Формат звука" options={Object.keys(FORMATS)} labels={FORMATS} value={p().tts.format ?? "wav"} onValue={set("tts.format")} />
        <Num label="Предел ответа, байт" placeholder="16777216" value={p().tts.max_bytes} onValue={set("tts.max_bytes")} />
        <Pairs class="wide" label="Заголовки синтеза" what="заголовок = значение" value={p().tts.headers} onValue={set("tts.headers")} />
      </Show>
    </>
  );
}

/**
 * «Проверить»: recognizes the built-in clip and synthesizes a short phrase
 * with `provider` as it is in `config()`, saved or not.
 */
export function CheckProvider(props) {
  const [busy, setBusy] = createSignal(false);
  const [lines, setLines] = createSignal([]);
  const p = () => props.config().providers?.[props.name];
  const run = async () => {
    setBusy(true);
    setLines([]);
    const out = [];
    for (const stage of ["stt", "tts"].filter((s) => serves(p(), s))) {
      try {
        const r = await (await api("/api/speech/check", { config: props.config(), provider: props.name, stage })).json();
        out.push(
          stage === "stt"
            ? { ok: true, text: `Распознано за ${r.ms} мс: «${r.text}» (на записи: «${r.expected}»)` }
            : { ok: true, text: `Синтез за ${r.ms} мс: ${(r.duration_ms / 1000).toFixed(1)} с, ${r.format}` },
        );
      } catch (e) {
        out.push({ ok: false, text: `${stage === "stt" ? "Распознавание" : "Синтез"}: ${e.message}` });
      }
      setLines([...out]);
    }
    setBusy(false);
  };
  return (
    <div class="wide">
      <div class="bar">
        <span class="hint grow">
          {kindOf(p()) === "openai"
            ? "Распознаёт короткую запись и синтезирует фразу сохранённым ключом."
            : "Распознаёт короткую встроенную запись и синтезирует фразу."}
        </span>
        <button type="button" disabled={busy()} onClick={run}>
          {busy() ? "Проверяю…" : "Проверить"}
        </button>
      </div>
      <For each={lines()}>{(l) => <p class={l.ok ? "ok" : "bad"}>{l.text}</p>}</For>
    </div>
  );
}

/** The config being edited, with `name` set to `provider`. */
export const withProvider = (name, provider) => {
  const config = structuredClone(snapshot(cfg));
  config.providers = { ...(config.providers ?? {}), [name]: provider };
  return config;
};

/** Picks a Home Assistant STT or TTS entity for a route's model. */
export function HaEntity(props) {
  const [found, setFound] = createSignal(null);
  const [error, setError] = createSignal("");
  const load = async () => {
    setError("");
    try {
      const connection = cfg.providers?.[props.provider]?.connection;
      const r = await (await api("/api/speech/ha", { config: snapshot(cfg), connection })).json();
      setFound(r[props.stage]);
    } catch (e) {
      setError(e.message);
    }
  };
  const options = () => [...new Set([...(found() ?? []).map((e) => e.id), ...(props.value ? [props.value] : [])])];
  return (
    <div class="f wide">
      <Show
        when={found()}
        fallback={
          <Text label={props.stage === "stt" ? "Сущность STT" : "Сущность TTS"} placeholder={props.stage === "stt" ? "stt.faster_whisper" : "tts.piper"} value={props.value} onValue={props.onValue} />
        }
      >
        <Pick
          label={props.stage === "stt" ? "Сущность STT" : "Сущность TTS"}
          options={options()}
          labels={Object.fromEntries((found() ?? []).map((e) => [e.id, `${e.name} (${e.id})`]))}
          empty="не выбрано"
          value={props.value}
          onValue={props.onValue}
        />
      </Show>
      <div class="bar">
        <button type="button" class="small" onClick={load}>
          Загрузить список из Home Assistant
        </button>
        <Show when={error()}>
          <span class="bad">{error()}</span>
        </Show>
      </div>
    </div>
  );
}
