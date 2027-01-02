import type { JSX } from "@solidjs/web";
import { createSignal, For, onSettled, Show } from "solid-js";
import { date, Limits } from "../balances.tsx";
import { ask, say } from "../dialog.tsx";
import { KeyDialog } from "../models.tsx";
import { cfg, guard, loadModels, models, patch } from "../state.ts";
import type { Provider } from "../types.ts";
import { money } from "../util.ts";

const used = (id: string): boolean =>
  (Boolean(cfg().live.wake) && cfg().live.provider === id) ||
  [...cfg().models, ...cfg().hearing, ...cfg().voices, ...(cfg().router.models ?? [])].some((r) => r.provider === id);

const remove = async (p: Provider): Promise<void> => {
  if (!(await ask({ title: `Удалить «${p.title}»?`, text: "Адрес и ключ сотрутся с колонки.", action: "Удалить" }))) {
    return;
  }
  void guard(async () => {
    await patch({ providers: { [p.id]: null } }, { secrets: p.key ? { [`providers/${p.id}`]: null } : {} });
    say({ text: `«${p.title}» удалён.` });
  });
};

export function LimitsPage(): JSX.Element {
  const [replacing, setReplacing] = createSignal<string | null>(null);
  onSettled(() => {
    void guard(loadModels);
  });
  return (
    <>
      <div class="purses">
        <For
          each={models()?.providers ?? []}
          keyed={(p) => p.id}
          fallback={<p class="hint">{models() ? "Сервисов с ключами нет: отвечает Алиса." : "Загрузка…"}</p>}
        >
          {(p) => (
            <section class="card">
              <div class="bar">
                <h2 class="grow">{p().title}</h2>
                <Show when={p().balance !== null}>
                  <b class="big">{money(p().balance)}</b>
                </Show>
              </div>
              <Show when={p().url}>
                <code>{p().url}</code>
              </Show>
              <Limits limits={p().limits} />
              <Show when={p().limits?.period_end}>{(end) => <p class="hint">Подписка до {date(end())}</p>}</Show>
              <Show when={p().checked_s !== null}>
                <p class="hint">Проверено {Math.round((p().checked_s ?? 0) / 60)} мин назад</p>
              </Show>
              <div class="bar end">
                <button type="button" class="small" onClick={() => setReplacing(p().id)}>
                  {p().key ? "Заменить ключ" : "Задать ключ"}
                </button>
                <Show when={!used(p().id)} fallback={<span class="hint">Используется</span>}>
                  <button type="button" class="small ghost danger" onClick={() => void remove(p())}>
                    Удалить
                  </button>
                </Show>
              </div>
            </section>
          )}
        </For>
      </div>
      <Show when={replacing()} keyed>
        {(id) => <KeyDialog provider={id} onClose={() => setReplacing(null)} />}
      </Show>
    </>
  );
}
