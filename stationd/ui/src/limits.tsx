import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { cfg } from "./state.ts";
import type { BalanceEntry, LimitWindow, ProviderLimitsData } from "./types.ts";
import "./overview.css";

// Below this share of free requests left, the router puts free decision models last.
export const FREE_LOW = 0.1;

const money = (v: number | undefined): string =>
  typeof v === "number" ? `$${v.toLocaleString("ru-RU", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}` : "—";

const date = (iso: string | undefined): string => (iso ? new Date(iso).toLocaleDateString("ru-RU") : "");

const zoned = (d: Date, opts: Intl.DateTimeFormatOptions): string => {
  try {
    return d.toLocaleString("ru-RU", { ...opts, timeZone: cfg.timezone || undefined });
  } catch {
    return d.toLocaleString("ru-RU", opts);
  }
};

const clock = (d: Date): string => zoned(d, { hour: "2-digit", minute: "2-digit" });

// Within a day the time says it; further off, the date.
const resetAt = (ms: number): string => {
  const d = new Date(ms);
  return d.getTime() - Date.now() < 86_400_000 ? `сброс в ${clock(d)}` : `сброс ${zoned(d, { day: "2-digit", month: "2-digit" })}`;
};

export const freeLow = (l: ProviderLimitsData | undefined): boolean => {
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
export function Limits(props: { limits?: ProviderLimitsData; quiet?: boolean }): JSX.Element {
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
            <Show when={!props.quiet && freeLow(l())}>
              <p class="alert warn">Бесплатных запросов меньше 10%: маршрутизатор сначала спрашивает платные модели.</p>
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

/** One provider's column: name, balance, subscription end and its limits. */
export function ProviderLimits(props: { balance: BalanceEntry; quiet?: boolean }): JSX.Element {
  const b = (): BalanceEntry => props.balance;
  return (
    <div class="purse">
      <div>
        <div class="hint">{b().provider}</div>
        {b().error ? (
          <div class="bad" title={b().error}>
            баланс не узнать
          </div>
        ) : (
          <div class="sum">{money(b().balance)}</div>
        )}
        <Show when={b().limits?.period_end}>{(end) => <div class="hint small">до {date(end())}</div>}</Show>
      </div>
      <Limits limits={b().limits} quiet={props.quiet} />
    </div>
  );
}
