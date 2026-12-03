import { createSignal, For, Show, onCleanup, onSettled, snapshot } from "solid-js";
import { api } from "./api.js";
import { say } from "./dialog.jsx";
import { Check, ListEditor, More, Num } from "./fields.jsx";
import { cfg, edit, prune, setPath } from "./state.js";

export const FILLER_CATEGORIES = ["search", "music", "action", "generic"];
export const FILLER_LABELS = { search: "Поиск", music: "Музыка", action: "Действие", generic: "Общие", none: "Без фразы" };
const POLL_MS = 5000;

/** Filler phrases: which are said, and whether their audio is ready in the current voice. */
export function Fillers() {
  const [status, setStatus] = createSignal(null);
  const load = async () => {
    try {
      setStatus(await (await api("/api/fillers")).json());
    } catch (e) {
      say({ bad: true, text: e.message });
    }
  };
  onSettled(() => {
    load();
  });
  const timer = setInterval(() => status()?.generating && load(), POLL_MS);
  onCleanup(() => clearInterval(timer));
  const regenerate = async () => {
    try {
      setStatus(await (await api("/api/fillers/regenerate", {})).json());
      say({ text: "Фразы озвучиваются заново, по одной в несколько секунд." });
    } catch (e) {
      say({ bad: true, text: e.message });
    }
  };

  const set = (path, value) =>
    edit((c) => {
      setPath(c, `fillers.${path}`, value);
      prune(c, `fillers.${path}`);
    });
  const enabled = () => cfg.fillers?.enabled !== false;
  const custom = () => !!cfg.fillers?.phrases;
  const standard = () => status()?.standard ?? {};
  const phrases = (c) => (custom() ? cfg.fillers.phrases[c] : standard()[c]) ?? [];
  const ready = (c, text) => status()?.categories?.[c]?.find((p) => p.text === text)?.ready;
  const counts = () => {
    const all = Object.values(status()?.categories ?? {}).flat();
    return [all.filter((p) => p.ready).length, all.length];
  };

  return (
    <details class="group" open>
      <summary>Фразы-заполнители</summary>
      <div class="pad">
      <p class="hint">Звучат сразу после вопроса, пока готовится медленный ответ.</p>
      <More>
        Поиск, музыка, долгий инструмент или долгое молчание. Фразы озвучиваются заранее основным голосом и звучат без
        задержки; при другом голосе ответа не звучат.
      </More>
      <div class="grid">
        <Check label="Говорить фразы-заполнители" value={enabled()} onValue={(on) => set("enabled", on ? undefined : false)} />
        <Check
          label="Стандартные фразы"
          value={!custom()}
          onValue={(on) => set("phrases", on ? undefined : structuredClone(snapshot(standard())))}
        />
        <Num
          label="Тишина до общей фразы, мс"
          placeholder="1200"
          value={cfg.fillers?.watchdog_ms}
          onValue={(v) => set("watchdog_ms", v)}
        />
      </div>
      <For each={FILLER_CATEGORIES}>
        {(c) => (
          <Show
            when={custom()}
            fallback={
              <div class="f wide">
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
              onValue={(v) => edit((cf) => void (cf.fillers.phrases[c] = v ?? []))}
            />
            <div class="chips">
              <For each={phrases(c).filter((p) => p.trim())}>{(p) => <Phrase text={p} ready={ready(c, p)} />}</For>
            </div>
          </Show>
        )}
      </For>
      <div class="bar">
        <span class="hint grow">
          <Show when={status()} fallback="Состояние озвучки неизвестно.">
            Голос {status().voice ?? "не задан"}: озвучено {counts()[0]} из {counts()[1]}
            {status().generating ? ", идёт озвучка" : ""}
            {status().error ? `. Ошибка: ${status().error}` : ""}. Новые и изменённые фразы озвучиваются после сохранения.
          </Show>
        </span>
        <button onClick={load}>Обновить</button>
        <button onClick={regenerate}>Озвучить заново</button>
      </div>
      </div>
    </details>
  );
}

function Phrase(props) {
  return (
    <span class={["badge", { warn: !props.ready }]} title={props.ready ? "озвучена" : "нет звука в текущем голосе"}>
      {props.text} {props.ready ? "✓" : "…"}
    </span>
  );
}
