import type { JSX } from "@solidjs/web";
import { For, onSettled, Show } from "solid-js";
import { cfg, loadModels, models } from "./state.ts";
import type { LimitWindow, Provider, ProviderLimits } from "./types.ts";
import { money, zoned } from "./util.ts";

const POLL_MS = 60_000;

// Below this share of what is left a meter warns; the router then puts free models last.
const FREE_LOW = 0.1;

export const date = (iso: string | undefined): string => (iso ? new Date(iso).toLocaleDateString("ru-RU") : "");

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
export function Limits(props: { limits: ProviderLimits | null }): JSX.Element {
  return (
    <Show when={props.limits}>
      {(l) => {
        const free = () => l().free_model_daily_requests;
        const limit = (): number => l().limit ?? 0;
        const remaining = (): number => l().limit_remaining ?? limit();
        return (
          <div class="gauges">
            <Show when={l().five_hour}>{(win) => <Window label="За 5 часов" window={win()} />}</Show>
            <Show when={l().weekly}>{(win) => <Window label="За неделю" window={win()} />}</Show>
            <Show when={free()}>
              {(f) => (
                <Meter
                  label="Бесплатные запросы"
                  value={f().used}
                  max={f().limit}
                  warn={freeLow(l())}
                  text={`${f().used} из ${f().limit}`}
                  note={resetAt(utcMidnightHere())}
                  title="Бесплатные запросы за сутки, счётчик обнуляется в 00:00 UTC"
                />
              )}
            </Show>
            <Show when={limit() > 0}>
              <Meter
                label="Бюджет ключа"
                value={limit() - remaining()}
                max={limit()}
                warn={remaining() / limit() < FREE_LOW}
                text={`${money(limit() - remaining())} из ${money(limit())}`}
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

// A missed poll keeps the last numbers.
const poll = (): void => void loadModels().catch(() => {});

const told = (): Array<Provider> => (models()?.providers ?? []).filter((p) => p.balance !== null || Object.keys(p.limits ?? {}).length > 0);

/** What is left at the services that tell it; nothing without one. */
export function Balances(): JSX.Element {
  onSettled(() => {
    poll();
    const timer = setInterval(poll, POLL_MS);
    return () => clearInterval(timer);
  });
  return (
    <Show when={told().length > 0}>
      <section class="card balances">
        <header class="bar">
          <h2 class="grow">Балансы</h2>
          <a href="#more/limits">Подробнее</a>
        </header>
        <For each={told()} keyed={(p) => p.id}>
          {(p) => (
            <div class="stack">
              <div class="bar">
                <span class="grow">{p().title}</span>
                <Show when={p().balance !== null}>
                  <b class="big">{money(p().balance)}</b>
                </Show>
              </div>
              <Limits limits={p().limits} />
            </div>
          )}
        </For>
      </section>
    </Show>
  );
}
