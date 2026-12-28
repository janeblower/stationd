import type { JSX } from "@solidjs/web";
import { createSignal, For, Show, onCleanup, onSettled, snapshot } from "solid-js";
import { apiJson, errorMessage } from "./api.ts";
import { say } from "./dialog.tsx";
import { Check, ListEditor, More, Num } from "./fields.tsx";
import { cfg, edit, prune, setPath } from "./state.ts";
import type { FillerCategory, FillerPickValue, FillerStatus, JsonValue } from "./types.ts";

export const FILLER_CATEGORIES: ReadonlyArray<FillerCategory> = ["search", "music", "action", "generic"];
export const FILLER_LABELS: Record<FillerPickValue, string> = {
  search: "Поиск",
  music: "Музыка",
  action: "Действие",
  generic: "Общие",
  none: "Без фразы",
};
const POLL_MS = 5000;

const setFiller = (path: string, value: JsonValue | undefined): void =>
  edit((c) => {
    setPath(c, `fillers.${path}`, value);
    prune(c, `fillers.${path}`);
  });
const fillersEnabled = (): boolean => cfg.fillers?.enabled !== false;
const fillersCustom = (): boolean => Boolean(cfg.fillers?.phrases);

/** Filler phrases: which are said, and whether their audio is ready in the current voice. */
export function Fillers(): JSX.Element {
  const [status, setStatus] = createSignal<FillerStatus | null>(null);
  const load = async (): Promise<void> => {
    try {
      setStatus(await apiJson<FillerStatus>("/api/fillers"));
    } catch (error) {
      say({ bad: true, text: errorMessage(error) });
    }
  };
  onSettled(() => {
    void load();
  });
  const timer = setInterval(() => {
    if (status()?.generating) {
      void load();
    }
  }, POLL_MS);
  onCleanup(() => clearInterval(timer));
  const regenerate = async (): Promise<void> => {
    try {
      setStatus(await apiJson<FillerStatus>("/api/fillers/regenerate", {}));
      say({ text: "Фразы озвучиваются заново, по одной в несколько секунд." });
    } catch (error) {
      say({ bad: true, text: errorMessage(error) });
    }
  };

  const standard = (): Partial<Record<FillerCategory, Array<string>>> => status()?.standard ?? {};
  const phrases = (c: FillerCategory): Array<string> => (fillersCustom() ? cfg.fillers?.phrases?.[c] : standard()[c]) ?? [];
  const ready = (c: FillerCategory, text: string): boolean | undefined => status()?.categories?.[c]?.find((p) => p.text === text)?.ready;
  const counts = (): readonly [number, number] => {
    const items = Object.values(status()?.categories ?? {}).flat();
    return [items.filter((p) => p.ready).length, items.length];
  };

  const sampleLine = (): string => {
    const some = [...phrases("search"), ...phrases("generic")].filter((p) => Boolean(p.trim())).slice(0, 2);
    return [some.map((p) => `«${p}»`).join(", "), `после ${((cfg.fillers?.watchdog_ms ?? 1200) / 1000).toLocaleString("ru-RU")} с тишины`]
      .filter(Boolean)
      .join(" — ");
  };

  return (
    <section class="card">
      <div class="bar">
        <div class="grow">
          <h2>Фразы, пока модель думает</h2>
          <p class="hint">{fillersEnabled() ? sampleLine() : "выключены"}</p>
        </div>
        <Check label="Говорить" value={fillersEnabled()} onValue={(on) => setFiller("enabled", on ? undefined : false)} />
      </div>
      <details class="sub">
        <summary>Изменить фразы</summary>
        <div class="fill-body">
          <div class="grid">
            <Check
              label="Стандартные фразы"
              value={!fillersCustom()}
              onValue={(on) => setFiller("phrases", on ? undefined : structuredClone(snapshot(standard())))}
            />
            <Num
              label="Тишина до общей фразы, мс"
              placeholder="1200"
              value={cfg.fillers?.watchdog_ms}
              onValue={(v) => setFiller("watchdog_ms", v)}
            />
          </div>
          <For each={FILLER_CATEGORIES}>
            {(c) => (
              <Show
                when={fillersCustom()}
                fallback={
                  <div class="f wide" role="group" aria-label={FILLER_LABELS[c]}>
                    <span>{FILLER_LABELS[c]}</span>
                    <div class="chips">
                      <For each={phrases(c)}>{(p) => <Phrase text={p} ready={ready(c, p)} />}</For>
                    </div>
                  </div>
                }
              >
                <ListEditor
                  label={FILLER_LABELS[c]}
                  add="Фраза"
                  value={phrases(c)}
                  onValue={(v) =>
                    edit((cf) => {
                      cf.fillers ??= {};
                      cf.fillers.phrases ??= {};
                      cf.fillers.phrases[c] = v ?? [];
                    })
                  }
                />
                <div class="chips">
                  <For each={phrases(c).filter((p) => Boolean(p.trim()))}>{(p) => <Phrase text={p} ready={ready(c, p)} />}</For>
                </div>
              </Show>
            )}
          </For>
          <div class="bar">
            <span class="hint grow">
              <Show when={status()} fallback="Озвучка: состояние неизвестно.">
                {(st) => (
                  <>
                    Озвучено {counts()[0]} из {counts()[1]} · голос {st().voice ?? "не задан"}
                    {st().generating ? " · идёт озвучка" : ""}
                    {st().error ? ` · ошибка: ${st().error}` : ""}
                  </>
                )}
              </Show>
            </span>
            <button type="button" onClick={() => void load()}>
              Обновить
            </button>
            <button type="button" onClick={() => void regenerate()}>
              Озвучить заново
            </button>
          </div>
          <More>
            Звучат при поиске, музыке, долгом инструменте или молчании. Озвучены заранее основным голосом; при другом голосе ответа не
            звучат. Новые фразы озвучиваются после сохранения.
          </More>
        </div>
      </details>
    </section>
  );
}

function Phrase(props: { text: string; ready?: boolean }): JSX.Element {
  return (
    <span class={["badge", props.ready ? "ok" : "warn"]} title={props.ready ? "озвучена" : "не озвучена"}>
      {props.text}
      <span class="sr">{props.ready ? ", озвучена" : ", не озвучена"}</span>
    </span>
  );
}
