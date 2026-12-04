import { Show } from "solid-js";
import { cfg } from "./state.js";

// Below this share of free requests left, the router puts free decision models last.
export const FREE_LOW = 0.1;
const money = (v) => (typeof v === "number" ? `$${v.toFixed(2)}` : "—");
const date = (iso) => (iso ? new Date(iso).toLocaleDateString("ru-RU") : "");
const BUDGET_RESETS = { daily: "сброс каждый день", weekly: "сброс по понедельникам", monthly: "сброс 1-го числа" };

export const freeLow = (l) => {
  const f = l?.free_model_daily_requests;
  return !!f?.limit && f.remaining / f.limit < FREE_LOW;
};

// OpenRouter counts free requests per UTC day; the speaker's clock is what the user knows.
function utcMidnightHere() {
  const midnight = new Date();
  midnight.setUTCHours(24, 0, 0, 0);
  const at = (timeZone) => midnight.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", timeZone });
  try {
    return at(cfg.timezone || undefined);
  } catch {
    return at(undefined);
  }
}

function Meter(props) {
  const share = () => (props.max > 0 ? Math.min(1, Math.max(0, props.value / props.max)) : 0);
  return (
    <div class="limit">
      <div class="bar">
        <span class="grow">{props.label}</span>
        <b class={{ warn: props.warn }}>{props.text}</b>
      </div>
      <div class={["meter", { warn: props.warn }]} role="meter" aria-label={props.label} aria-valuemin="0" aria-valuemax={props.max} aria-valuenow={props.value}>
        <span style={{ width: `${share() * 100}%` }} />
      </div>
      <Show when={props.note}>
        <span class="hint">{props.note}</span>
      </Show>
    </div>
  );
}

const when = (ms) =>
  new Date(ms).toLocaleString("ru-RU", { day: "numeric", month: "numeric", hour: "2-digit", minute: "2-digit", timeZone: cfg.timezone || undefined });

function Window(props) {
  const w = () => props.window;
  const warn = () => w().exceeded || (w().cap > 0 && 1 - w().used / w().cap < FREE_LOW);
  return (
    <Meter
      label={props.label}
      value={w().used}
      max={w().cap}
      warn={warn()}
      text={`потрачено ${money(w().used)} из ${money(w().cap)}`}
      note={w().resetAt > 0 ? `Сброс ${when(w().resetAt)}.` : "Окно откроется с первого запроса."}
    />
  );
}

/** CommandCode subscription: the 5-hour and weekly windows and when the period ends. */
function SubscriptionLimits(props) {
  const l = () => props.limits;
  return (
    <div class="limits wide">
      <Show when={l().five_hour}>
        <Window label="Окно 5 часов" window={l().five_hour} />
      </Show>
      <Show when={l().weekly}>
        <Window label="Окно недели" window={l().weekly} />
      </Show>
      <Show when={l().period_end}>
        <p class="hint">
          Подписка {l().plan ?? ""} {l().status === "active" ? "действует" : `(${l().status})`} до {date(l().period_end)}.
        </p>
      </Show>
    </div>
  );
}

/** Provider limits: OpenRouter's from `GET /key`, or a CommandCode subscription's. */
export function Limits(props) {
  return (
    <Show when={props.limits}>
      <Show when={props.limits.five_hour || props.limits.weekly || props.limits.period_end} fallback={<KeyLimits limits={props.limits} />}>
        <SubscriptionLimits limits={props.limits} />
      </Show>
    </Show>
  );
}

/** OpenRouter key limits from `GET /key`: free requests today, the key budget and spending. */
function KeyLimits(props) {
  const l = () => props.limits;
  const free = () => l()?.free_model_daily_requests;
  const budgetReset = () =>
    [BUDGET_RESETS[l().limit_reset] ?? (l().limit_reset ? `сброс: ${l().limit_reset}` : "без сброса"), l().resets_at && `(${date(l().resets_at)})`]
      .filter(Boolean)
      .join(" ");
  return (
    <Show when={l()}>
      <div class="limits wide">
        <Show when={free()}>
          <Meter
            label="Бесплатные запросы за сутки"
            value={free().used}
            max={free().limit}
            warn={freeLow(l())}
            text={`использовано ${free().used} из ${free().limit}`}
            note={`Счётчик обнуляется каждый день в ${utcMidnightHere()} (00:00 UTC).`}
          />
          <Show when={freeLow(l())}>
            <p class="alert warn">Бесплатных запросов меньше 10%: маршрутизатор сначала спрашивает платные модели.</p>
          </Show>
        </Show>
        <Show when={typeof l().limit === "number"}>
          <Meter
            label="Бюджет ключа, $"
            value={l().limit - (l().limit_remaining ?? l().limit)}
            max={l().limit}
            warn={l().limit_remaining / l().limit < FREE_LOW}
            text={`потрачено ${money(l().limit - (l().limit_remaining ?? l().limit))} из ${money(l().limit)}`}
            note={`Сумма в долларах, ${budgetReset()}.`}
          />
        </Show>
        <p class="hint">
          Потрачено: за день {money(l().usage_daily)}, за неделю {money(l().usage_weekly)}, за месяц {money(l().usage_monthly)}.
        </p>
      </div>
    </Show>
  );
}
