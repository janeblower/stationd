import "./path.css";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";
import { Hear, Models, Voices } from "./chains.tsx";
import { Fillers } from "./fillers.tsx";
import { href, route } from "./nav.ts";
import { Router } from "./router.tsx";
import { aliceTakesPhrases, cfg } from "./state.ts";
import { UserVoice } from "./uservoice.tsx";

type PathStage = "hear" | "route" | "model" | "voice";

const DAY_FROM_MONDAY = (): number => (new Date().getDay() + 6) % 7;

const plural = (n: number, [one, few, many]: readonly [string, string, string]): string => {
  const d = n % 10;
  const t = n % 100;
  return `${n} ${d === 1 && t !== 11 ? one : d >= 2 && d <= 4 && (t < 12 || t > 14) ? few : many}`;
};

const short = (r: { model?: string; provider: string } | undefined): string => (r ? r.model?.split("/").at(-1) || r.provider : "");
const spares = (list: ReadonlyArray<unknown> | undefined): string =>
  (list?.length ?? 0) > 1 ? `, +${(list?.length ?? 0) - 1} ${list?.length === 2 ? "запасная" : "запасных"}` : "";

function firstVoice(): string | undefined {
  const p = cfg.voice_policy;
  if (p?.mode === "fixed") {
    return p.voice;
  }
  if (p?.mode === "weekdays") {
    return p.days?.[DAY_FROM_MONDAY()];
  }
  if (p?.mode === "random") {
    return "случайный голос";
  }
  if (p?.mode === "daily") {
    return "новый голос каждый день";
  }
  return cfg.tts?.[0]?.name;
}

const STAGES: ReadonlyArray<readonly [PathStage, string, () => string]> = [
  [
    "hear",
    "Слух",
    () => {
      const first = short(cfg.stt?.[0]);
      return cfg.local_asr ? `офлайн, затем ${first || "облако"}` : first || "не задан";
    },
  ],
  [
    "route",
    "Маршрут",
    () => {
      const r = cfg.router;
      if (!r?.enabled) {
        return "выключен";
      }
      const by = short(r.backends?.[0]);
      return [plural(r.rules?.length ?? 0, ["правило", "правила", "правил"]), by ? `затем ${by}` : false].filter(Boolean).join(", ");
    },
  ],
  ["model", "Модель", () => (cfg.llm?.length ? short(cfg.llm[0]) + spares(cfg.llm) : "не задана")],
  [
    "voice",
    "Голос",
    () => [firstVoice() || "не задан", cfg.user_voice?.whisper_at_night ? "ночью шёпотом" : false].filter(Boolean).join(", "),
  ],
];

export function Path(): JSX.Element {
  const stage = (): PathStage => {
    const candidate = route().rest[0];
    const found = STAGES.find(([id]) => id === candidate);
    return found ? found[0] : "model";
  };
  return (
    <section class={["stage", stage()]}>
      <div class="head">
        <h1>Путь фразы</h1>
      </div>
      <Show when={aliceTakesPhrases()}>
        <p class="alert warn">
          Включён раздел <code>yandex</code>, а одна из цепочек пуста: Алиса забирает фразу целиком, стадии ниже не работают. Чтобы они
          работали, заполните «Слух», «Модель» и «Голос» — там можно выбрать и Алису.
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
