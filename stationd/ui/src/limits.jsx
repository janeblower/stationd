import { Show } from "solid-js";
import { cfg } from "./state.js";
import "./overview.css";

// Below this share of free requests left, the router puts free decision models last.
export const FREE_LOW = 0.1;
const money = (v) =>
  typeof v === "number" ? `$${v.toLocaleString("ru-RU", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}` : "—";
const date = (iso) => (iso ? new Date(iso).toLocaleDateString("ru-RU") : "");
const zoned = (d, opts) => {
  try {
    return d.toLocaleString("ru-RU", { ...opts, timeZone: cfg.timezone || undefined });
  } catch {
    return d.toLocaleString("ru-RU", opts);
  }
};
const clock = (d) => zoned(d, { hour: "2-digit", minute: "2-digit" });
// Within a day the time says it; further off, the date.
const resetAt = (ms) => {
  const d = new Date(ms);
  return d - Date.now() < 86_400_000 ? `сброс в ${clock(d)}` : `сброс ${zoned(d, { day: "2-digit", month: "2-digit" })}`;
};

export const freeLow = (l) => {
  const f = l?.free_model_daily_requests;
  return !!f?.limit && f.remaining / f.limit < FREE_LOW;
};

// OpenRouter counts free requests per UTC day; the speaker's clock is what the user knows.
function utcMidnightHere() {
  const midnight = new Date();
  midnight.setUTCHours(24, 0, 0, 0);
  return midnight.getTime();
}

function Meter(props) {
  const share = () => (props.max > 0 ? Math.min(1, Math.max(0, props.value / props.max)) : 0);
  return (
    <div class={["gauge", { warn: props.warn }]} title={props.title}>
      <div class="gauge-head">
        <span class="grow">{props.label}</span>
        <b>{props.text}</b>
      </div>
      <div class="gauge-bar" role="meter" aria-label={props.label} aria-valuemin="0" aria-valuemax={props.max} aria-valuenow={props.value}>
        <span style={{ width: `${share() * 100}%` }} />
      </div>
      <Show when={props.note}>
        <span class="hint">{props.note}</span>
      </Show>
    </div>
  );
}

function Window(props) {
  const w = () => props.window;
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
export function Limits(props) {
  const l = () => props.limits;
  const free = () => l()?.free_model_daily_requests;
  return (
    <Show when={l()}>
      <div class="gauges">
        <Show when={l().five_hour}>
          <Window label="5 ч" window={l().five_hour} />
        </Show>
        <Show when={l().weekly}>
          <Window label="Неделя" window={l().weekly} />
        </Show>
        <Show when={free()}>
          <Meter
            label="Бесплатные"
            value={free().used}
            max={free().limit}
            warn={freeLow(l())}
            text={`${free().used} из ${free().limit}`}
            note={resetAt(utcMidnightHere())}
            title="Бесплатные запросы за сутки, счётчик обнуляется в 00:00 UTC"
          />
        </Show>
        <Show when={!props.quiet && freeLow(l())}>
          <p class="alert warn">Бесплатных запросов меньше 10%: маршрутизатор сначала спрашивает платные модели.</p>
        </Show>
        <Show when={typeof l().limit === "number"}>
          <Meter
            label="Бюджет"
            value={l().limit - (l().limit_remaining ?? l().limit)}
            max={l().limit}
            warn={l().limit_remaining / l().limit < FREE_LOW}
            text={`${money(l().limit - (l().limit_remaining ?? l().limit))} из ${money(l().limit)}`}
            note={l().resets_at && `сброс ${date(l().resets_at)}`}
            title={`Бюджет ключа в долларах. Потрачено: за день ${money(l().usage_daily)}, за неделю ${money(l().usage_weekly)}, за месяц ${money(l().usage_monthly)}`}
          />
        </Show>
      </div>
    </Show>
  );
}

/** One provider's column: name, balance, subscription end and its limits. */
export function ProviderLimits(props) {
  const b = () => props.balance;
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
        <Show when={b().limits?.period_end}>
          <div class="hint small">до {date(b().limits.period_end)}</div>
        </Show>
      </div>
      <Limits limits={b().limits} quiet={props.quiet} />
    </div>
  );
}
