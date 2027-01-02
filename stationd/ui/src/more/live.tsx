import type { JSX } from "@solidjs/web";
import { createSignal, Show } from "solid-js";
import { Area, Check, Num, SaveBar, Select, Text } from "../fields.tsx";
import { cfg, createDraft, patch, saved } from "../state.ts";
import type { JsonObject, LiveConfig } from "../types.ts";

const WAKE_WORDS = ["yandex", "alisa"] as const;
const WAKE_LABELS = { yandex: "Яндекс", alisa: "Алиса" };

const VOICES = ["Aoede", "Puck", "Charon", "Kore", "Fenrir", "Leda", "Orus", "Zephyr"] as const;
const VOICE_LABELS: Record<(typeof VOICES)[number], string> = {
  Aoede: "Aoede",
  Puck: "Puck",
  Charon: "Charon",
  Kore: "Kore",
  Fenrir: "Fenrir",
  Leda: "Leda",
  Orus: "Orus",
  Zephyr: "Zephyr",
};

export function LivePage(): JSX.Element {
  const draft = createDraft<LiveConfig>(() => cfg().live);
  const [apiKey, setApiKey] = createSignal("");
  const set = (part: Partial<LiveConfig>): void => draft.set({ ...draft.value(), ...part });

  const providerIds = (): Array<string> => {
    const ids = new Set<string>(["gemini", ...Object.keys(cfg().providers)]);
    if (draft.value().provider) {
      ids.add(draft.value().provider);
    }
    return [...ids];
  };

  const providerLabels = (): Record<string, string> => Object.fromEntries(providerIds().map((id) => [id, id]));

  const hasSavedKey = (): boolean => {
    const id = draft.value().provider;
    return Boolean(id && saved()?.secrets.includes(`providers/${id}`));
  };

  const save = async (): Promise<void> => {
    const v = draft.value();
    const wake = v.wake || null;
    const provider = v.provider.trim() || "gemini";
    const live: JsonObject = {
      wake,
      provider,
      url: v.url?.trim() || null,
      model: v.model.trim(),
      voice: v.voice || null,
      prompt: v.prompt?.trim() || null,
      search: v.search,
      tools: v.tools,
      barge_in: v.barge_in,
      idle_timeout_s: v.idle_timeout_s,
    };
    const change: JsonObject = { live };
    if (wake && !cfg().speaker.wake.includes(wake)) {
      change.speaker = { wake: [...cfg().speaker.wake, wake] };
    }
    if (wake && !Object.hasOwn(cfg().providers, provider)) {
      change.providers = { [provider]: {} };
    }
    const typedKey = apiKey().trim();
    const secrets = typedKey ? { [`providers/${provider}`]: typedKey } : undefined;
    await patch(change, secrets ? { secrets } : undefined);
    setApiKey("");
  };

  return (
    <>
      <section class="card">
        <h2>Живой голосовой разговор (Gemini Live)</h2>
        <p class="hint">
          Отдельное слово активации запускает непрерывный голосовой диалог по WebSocket: колонка говорит нативным голосом Gemini, слышит
          перебивания и не требует повторять слово перед каждой фразой. «Алиса» продолжает работать как обычно.
        </p>
        <div class="grid">
          <Select
            label="Слово активации"
            empty="Выключено"
            options={WAKE_WORDS}
            labels={WAKE_LABELS}
            value={WAKE_WORDS.find((w) => w === draft.value().wake)}
            onValue={(w) => set({ wake: w || null })}
          />
          <Select
            label="Сервис (ключ)"
            options={providerIds()}
            labels={providerLabels()}
            value={draft.value().provider}
            onValue={(p) => set({ provider: p || "gemini" })}
          />
        </div>
        <Text
          type="password"
          label={`Ключ для «${draft.value().provider}»${hasSavedKey() ? " (сохранён)" : ""}`}
          placeholder={hasSavedKey() ? "Оставьте пустым, чтобы не менять" : "AIza..."}
          help={
            <Show when={draft.value().provider === "gemini"} fallback="Хранится в keys/providers/<сервис> и не попадает в config.json.">
              <>
                Ключ Google AI Studio:{" "}
                <a href="https://aistudio.google.com/apikey" target="_blank" rel="noreferrer">
                  aistudio.google.com/apikey
                </a>
              </>
            </Show>
          }
          value={apiKey()}
          onValue={(k) => {
            setApiKey(k);
            if (!draft.dirty()) {
              set({});
            }
          }}
        />
        <Text
          label="Свой адрес (endpoint, необязательно)"
          placeholder="wss://generativelanguage.googleapis.com/ws/..."
          help="Оставьте пустым для официального Google Gemini Live. Можно указать wss:// или https:// прокси / совместимый шлюз."
          value={draft.value().url ?? ""}
          onValue={(u) => set({ url: u.trim() || null })}
        />
        <div class="grid">
          <Text label="Модель" placeholder="gemini-live-1" value={draft.value().model} onValue={(m) => set({ model: m })} />
          <Select
            label="Голос"
            empty="По умолчанию"
            options={VOICES}
            labels={VOICE_LABELS}
            value={VOICES.find((v) => v === draft.value().voice)}
            onValue={(v) => set({ voice: v || null })}
          />
        </div>
        <Num
          label="Пауза до завершения, сек"
          min={5}
          help="Через сколько секунд тишины после ответа закрыть разговор. Также можно сказать «пока», «стоп» или нажать кнопку."
          value={draft.value().idle_timeout_s}
          onValue={(n) => set({ idle_timeout_s: n ?? 30 })}
        />
        <Check label="Поиск в интернете (Google Search)" value={draft.value().search} onValue={(search) => set({ search })} />
        <Check
          label="Навыки и инструменты колонки (таймеры, умный дом, громкость)"
          value={draft.value().tools}
          onValue={(tools) => set({ tools })}
        />
        <Check
          label="Перебивание голосом (полнодуплексный режим, как на телефоне)"
          value={draft.value().barge_in}
          onValue={(barge_in) => set({ barge_in })}
        />
        <Area
          label="Свой характер для Gemini Live (необязательно)"
          placeholder="Если пусто — используется общий характер из раздела «Характер»."
          rows={3}
          value={draft.value().prompt ?? ""}
          onValue={(p) => set({ prompt: p.trim() ? p : null })}
        />
      </section>
      <SaveBar draft={draft} onSave={save} />
    </>
  );
}
