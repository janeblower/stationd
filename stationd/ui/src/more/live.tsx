import type { JSX } from "@solidjs/web";
import { Area, Check, Num, SaveBar, Select, Text } from "../fields.tsx";
import { providerTitle } from "../models.tsx";
import { cfg, createDraft, patch, saved } from "../state.ts";

const WORDS = ["yandex", "alisa"] as const;
const WORD_TITLES = { yandex: "Яндекс", alisa: "Алиса" };
const VOICES = ["Aoede", "Puck", "Charon", "Kore", "Fenrir", "Leda", "Orus", "Zephyr"];

export function LivePage(): JSX.Element {
  const draft = createDraft(() => ({ ...cfg().live, key: "" }));
  const v = draft.value;
  const set = (part: Partial<ReturnType<typeof v>>): void => draft.set({ ...v(), ...part });
  const providers = (): Array<string> => [...new Set(["gemini", ...Object.keys(cfg().providers), v().provider])];
  const hasKey = (): boolean => saved()?.secrets.includes(`providers/${v().provider}`) ?? false;

  const save = (): Promise<void> => {
    const { key, ...live } = v();
    const change = {
      live: {
        ...live,
        wake: live.wake || null,
        url: live.url?.trim() || null,
        model: live.model.trim(),
        voice: live.voice || null,
        prompt: live.prompt?.trim() || null,
      },
      ...(live.provider in cfg().providers ? null : { providers: { [live.provider]: {} } }),
    };
    return patch(change, key.trim() ? { secrets: { [`providers/${live.provider}`]: key.trim() } } : {});
  };

  return (
    <>
      <section class="card">
        <h2>Живой разговор</h2>
        <p class="hint">
          После своего слова активации колонка говорит голосом Gemini, слушает без остановки и не ждёт слова перед каждой фразой. Весь
          разговор, до 10 минут, звук с микрофона уходит в Google.
        </p>
        <Select
          label="Слово активации"
          empty="Выключено"
          options={WORDS}
          labels={WORD_TITLES}
          value={WORDS.find((w) => w === v().wake)}
          onValue={(w) => set({ wake: w || null })}
        />
        <Select
          label="Сервис"
          options={providers()}
          labels={Object.fromEntries(providers().map((id) => [id, providerTitle(id)]))}
          value={v().provider}
          onValue={(provider) => set({ provider })}
        />
        <Text
          type="password"
          label="Ключ"
          placeholder={hasKey() ? "Сохранён" : ""}
          help={
            <a href="https://aistudio.google.com/apikey" target="_blank" rel="noreferrer">
              Получить ключ Google
            </a>
          }
          value={v().key}
          onValue={(key) => set({ key })}
        />
        <Text
          label="Свой адрес"
          placeholder="wss://"
          help="Прокси или совместимый сервис. Без него — Google."
          value={v().url ?? ""}
          onValue={(url) => set({ url })}
        />
        <Text label="Модель" value={v().model} onValue={(model) => set({ model })} />
        <Select
          label="Голос"
          empty="Обычный"
          options={VOICES}
          labels={{}}
          value={v().voice ?? ""}
          onValue={(voice) => set({ voice: voice || null })}
        />
        <Num
          label="Закончить после тишины, секунд"
          min={5}
          max={300}
          help="Ещё разговор заканчивают слово «пока» и кнопка."
          value={v().idle_timeout_s}
          onValue={(n) => set({ idle_timeout_s: n ?? 30 })}
        />
        <Check label="Искать в Google" value={v().search} onValue={(search) => set({ search })} />
        <Check label="Пользоваться навыками колонки" value={v().tools} onValue={(tools) => set({ tools })} />
        <Check label="Можно перебивать голосом" value={v().barge_in} onValue={(barge_in) => set({ barge_in })} />
        <Area
          label="Свой характер"
          placeholder="Общий, из раздела «Характер»"
          value={v().prompt ?? ""}
          onValue={(prompt) => set({ prompt })}
        />
      </section>
      <SaveBar draft={draft} onSave={save} />
    </>
  );
}
