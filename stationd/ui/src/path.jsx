import "./path.css";
import { For, Match, Show, Switch } from "solid-js";
import { Hear, Models, Voices } from "./chains.jsx";
import { Fillers } from "./fillers.jsx";
import { href, route } from "./nav.js";
import { Router } from "./router.jsx";
import { aliceTakesPhrases, cfg } from "./state.js";
import { UserVoice } from "./uservoice.jsx";

const DAY_FROM_MONDAY = () => (new Date().getDay() + 6) % 7;
const plural = (n, [one, few, many]) => {
  const d = n % 10;
  const t = n % 100;
  return `${n} ${d === 1 && t !== 11 ? one : d >= 2 && d <= 4 && (t < 12 || t > 14) ? few : many}`;
};
const short = (r) => (r ? r.model?.split("/").at(-1) || r.provider : "");
const spares = (list) => (list?.length > 1 ? `, +${list.length - 1} ${list.length === 2 ? "запасная" : "запасных"}` : "");

function firstVoice() {
  const p = cfg.voice_policy;
  if (p?.mode === "fixed") return p.voice;
  if (p?.mode === "weekdays") return p.days?.[DAY_FROM_MONDAY()];
  if (p?.mode === "random") return "случайный голос";
  if (p?.mode === "daily") return "новый голос каждый день";
  return cfg.tts?.[0]?.name;
}

const STAGES = [
  ["hear", "Слух", () => {
    const first = short(cfg.stt?.[0]);
    return cfg.local_asr ? `офлайн, затем ${first || "облако"}` : first || "не задан";
  }],
  ["route", "Маршрут", () => {
    const r = cfg.router;
    if (!r?.enabled) return "выключен";
    const by = short(r.backends?.[0]);
    return [plural(r.rules?.length ?? 0, ["правило", "правила", "правил"]), by && `затем ${by}`].filter(Boolean).join(", ");
  }],
  ["model", "Модель", () => (cfg.llm?.length ? short(cfg.llm[0]) + spares(cfg.llm) : "не задана")],
  ["voice", "Голос", () => [firstVoice() || "не задан", cfg.user_voice?.whisper_at_night && "ночью шёпотом"].filter(Boolean).join(", ")],
];

export function Path() {
  const stage = () => (STAGES.some(([id]) => id === route().rest[0]) ? route().rest[0] : "model");
  return (
    <section class={["stage", stage()]}>
      <div class="head">
        <h1>Путь фразы</h1>
      </div>
      <Show when={aliceTakesPhrases()}>
        <p class="alert warn">
          Включён раздел <code>yandex</code>, а одна из цепочек пуста: Алиса забирает фразу целиком, стадии ниже не работают. Чтобы они работали,
          заполните «Слух», «Модель» и «Голос» — там можно выбрать и Алису.
        </p>
      </Show>
      <nav class="stages" aria-label="Стадии">
        <For each={STAGES}>
          {([id, name, summary]) => (
            <a href={href("path", id)} class={id} aria-current={stage() === id ? "page" : undefined}>
              <span class="line" aria-hidden="true" />
              <b>{name}</b>
              <span class="hint ell">{summary()}</span>
            </a>
          )}
        </For>
      </nav>
      <Switch>
        <Match when={stage() === "hear"}>
          <Hear />
        </Match>
        <Match when={stage() === "route"}>
          <Router />
        </Match>
        <Match when={stage() === "model"}>
          <Models />
          <Fillers />
        </Match>
        <Match when={stage() === "voice"}>
          <Voices />
          <UserVoice />
        </Match>
      </Switch>
    </section>
  );
}
