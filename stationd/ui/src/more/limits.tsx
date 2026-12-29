import type { JSX } from "@solidjs/web";
import { createSignal, For, onSettled, Show } from "solid-js";
import { ask, say } from "../dialog.tsx";
import { KeyDialog } from "../models.tsx";
import { cfg, guard, loadModels, models, patch } from "../state.ts";
import type { LimitWindow, Provider, ProviderLimits } from "../types.ts";
import { money, zoned } from "../util.ts";

// Below this share of what is left a meter warns; the router then puts free models last.
const FREE_LOW = 0.1;

const date = (iso: string | undefined): string => (iso ? new Date(iso).toLocaleDateString("ru-RU") : "");

// Within a day the time says it; further off, the date.
const resetAt = (ms: number): string => {
  const zone = cfg().timezone;
  return ms - Date.now() < 86_400_000
    ? `сброс в ${zoned(ms, { hour: "2-digit", minute: "2-digit" }, zone)}`
    : `сброс ${zoned(ms, { day: "2-digit", month: "2-digit" }, zone)}`;
};

const freeLow = (l: ProviderLimits | undefined): boolean => {
  const f = l?.free_model_daily_requests;
  return Boolean(f?.limit) && (f?.remaining ?? 0) / (f?.limit ?? 1) < FREE_LOW;
};

// OpenRouter counts free requests per UTC day; the speaker's clock is what the user knows.
function utcMidnightHere(): number {
  const midnight = new Date();
  midnight.setUTCHours(24, 0, 0, 0);
  return midnight.getTime();
}

type MeterProps = {
  label: string;
  value: number;
  max: number;
  warn?: boolean;
  text: string;
  note?: string | false;
  title?: string;
};

function Meter(props: MeterProps): JSX.Element {
  const share = (): number => (props.max > 0 ? Math.min(1, Math.max(0, props.value / props.max)) : 0);
  return (
    <div class={["gauge", { warn: props.warn }]} title={props.title}>
      <div class="gauge-head">
        <span class="grow">{props.label}</span>
        <b>{props.text}</b>
      </div>
      <div class="gauge-bar" role="meter" aria-label={props.label} aria-valuemin={0} aria-valuemax={props.max} aria-valuenow={props.value}>
        <span style={{ width: `${share() * 100}%` }} />
      </div>
      <Show when={props.note}>
        <span class="hint">{props.note}</span>
      </Show>
    </div>
  );
}

function Window(props: { label: string; window: LimitWindow }): JSX.Element {
  const w = (): LimitWindow => props.window;
  return (
    <Meter
      label={props.label}
      value={w().used}
      max={w().cap}
      warn={w().exceeded || (w().cap > 0 && 1 - w().used / w().cap < FREE_LOW)}
      text={`${money(w().used)} из ${money(w().cap)}`}
      note={w().resetAt > 0 && resetAt(w().resetAt)}
      title="Потрачено в долларах; окно открывается с первого запроса"
    />
  );
}

/** Provider limits: a CommandCode subscription's windows, or OpenRouter's from `GET /key`. */
function Limits(props: { limits: ProviderLimits | null }): JSX.Element {
  return (
    <Show when={props.limits}>
      {(l) => {
        const free = () => l().free_model_daily_requests;
        const limit = () => l().limit;
        const limitRemaining = () => l().limit_remaining;
        return (
          <div class="gauges">
            <Show when={l().five_hour}>{(win) => <Window label="5 ч" window={win()} />}</Show>
            <Show when={l().weekly}>{(win) => <Window label="Неделя" window={win()} />}</Show>
            <Show when={free()}>
              {(f) => (
                <Meter
                  label="Бесплатные"
                  value={f().used}
                  max={f().limit}
                  warn={freeLow(l())}
                  text={`${f().used} из ${f().limit}`}
                  note={resetAt(utcMidnightHere())}
                  title="Бесплатные запросы за сутки, счётчик обнуляется в 00:00 UTC"
                />
              )}
            </Show>
            <Show when={typeof limit() === "number"}>
              <Meter
                label="Бюджет"
                value={(limit() ?? 0) - (limitRemaining() ?? limit() ?? 0)}
                max={limit() ?? 0}
                warn={(limitRemaining() ?? 0) / (limit() || 1) < FREE_LOW}
                text={`${money((limit() ?? 0) - (limitRemaining() ?? limit() ?? 0))} из ${money(limit())}`}
                note={l().resets_at ? `сброс ${date(l().resets_at)}` : false}
                title={`Бюджет ключа в долларах. Потрачено: за день ${money(l().usage_daily)}, за неделю ${money(l().usage_weekly)}, за месяц ${money(l().usage_monthly)}`}
              />
            </Show>
          </div>
        );
      }}
    </Show>
  );
}

const used = (id: string): boolean =>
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
                <button
                  type="button"
                  class="small ghost danger"
                  disabled={used(p().id)}
                  title={used(p().id) ? "Сначала уберите его модели и голоса" : undefined}
                  onClick={() => void remove(p())}
                >
                  Удалить
                </button>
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
