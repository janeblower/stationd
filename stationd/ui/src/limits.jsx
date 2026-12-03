import { Show } from "solid-js";

// Below this share of free requests left, the router puts free decision models last.
export const FREE_LOW = 0.1;
const money = (v) => (typeof v === "number" ? `$${v.toFixed(2)}` : "—");
const date = (iso) => (iso ? new Date(iso).toLocaleDateString("ru-RU") : "");

export const freeLow = (l) => {
  const f = l?.free_model_daily_requests;
  return !!f?.limit && f.remaining / f.limit < FREE_LOW;
};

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
    </div>
  );
}

/** OpenRouter key limits from `GET /key`: free requests today, the key budget and spending. */
export function Limits(props) {
  const l = () => props.limits;
  const free = () => l()?.free_model_daily_requests;
  return (
    <Show when={l()}>
      <div class="limits wide">
        <Show when={free()}>
          <Meter
            label="Бесплатные запросы сегодня"
            value={free().used}
            max={free().limit}
            warn={freeLow(l())}
            text={`осталось ${free().remaining} из ${free().limit}`}
          />
          <Show when={freeLow(l())}>
            <p class="alert warn">Бесплатных запросов меньше 10%: маршрутизатор сначала спрашивает платные модели.</p>
          </Show>
        </Show>
        <Show when={typeof l().limit === "number"}>
          <Meter
            label={`Бюджет ключа${l().limit_reset ? `, сброс ${l().limit_reset === "monthly" ? "ежемесячно" : l().limit_reset}` : ""}${l().resets_at ? ` (${date(l().resets_at)})` : ""}`}
            value={l().limit - (l().limit_remaining ?? l().limit)}
            max={l().limit}
            warn={l().limit_remaining / l().limit < FREE_LOW}
            text={`осталось ${money(l().limit_remaining)} из ${money(l().limit)}`}
          />
        </Show>
        <p class="hint">
          Потрачено: за день {money(l().usage_daily)}, за неделю {money(l().usage_weekly)}, за месяц {money(l().usage_monthly)}.
        </p>
      </div>
    </Show>
  );
}
