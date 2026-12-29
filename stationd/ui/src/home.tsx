import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";
import { Balances } from "./balances.tsx";
import { LoadCharts } from "./load.tsx";
import { href } from "./nav.ts";
import { cfg, home } from "./state.ts";
import type { AliceState, Home, Turn } from "./types.ts";
import { seconds, zoned } from "./util.ts";

const ALICE: Record<AliceState, string> = {
  off: "Алиса выключена",
  connecting: "Алиса подключается",
  ok: "Алиса на связи",
  no_account: "Колонка не привязана к аккаунту Яндекса",
  refused: "Яндекс не пустил колонку",
  offline: "Алиса не отвечает",
};

/** Whether Alice can answer now, in words. */
export const aliceText = (a: Home["alice"]): string => a.text || ALICE[a.state];
export const aliceDot = (state: AliceState): string => (state === "ok" ? "ok" : state === "off" ? "off" : "warn");

const OUTCOMES: Record<Turn["outcome"], string> = { ok: "", failed: "не получилось", cancelled: "прервано", dropped: "не к колонке" };

/** One phrase of a list: what was said, the answer, and how it went. */
export function TurnRow(props: { turn: Turn; selected?: boolean }): JSX.Element {
  const t = (): Turn => props.turn;
  return (
    <a class={["li talk", { sel: props.selected, bad: t().outcome === "failed" }]} href={href("more", "talks", t().id)}>
      <span class="talk-top">
        <b class="ell grow">{t().text || "Без текста"}</b>
        <span class="hint">{zoned(t().at, { hour: "2-digit", minute: "2-digit" }, cfg().timezone)}</span>
      </span>
      <span class="talk-top hint">
        <span class="grow clamp">{t().outcome === "ok" ? t().answer || "Сделано" : t().error || OUTCOMES[t().outcome]}</span>
        <Show when={t().outcome === "ok"}>
          <span>{seconds(t().ms)}</span>
        </Show>
      </span>
    </a>
  );
}

export function HomePage(): JSX.Element {
  return (
    <Show when={home()}>
      {(h) => (
        <section>
          <h1>Главная</h1>
          <For each={h().problems} keyed={(p) => p.id}>
            {(p) => (
              <div class={["alert bar", p().level]} role={p().level === "bad" ? "alert" : "status"}>
                <span class="grow">{p().text}</span>
                <Show when={p().fix}>
                  {(fix) => (
                    <a class="button" href={fix().go}>
                      {fix().title}
                    </a>
                  )}
                </Show>
              </div>
            )}
          </For>
          <section class="card hero">
            <div class="grow">
              <p class="hint">Отвечает</p>
              <p class="big">{h().answers.title}</p>
              <p class="hint">
                <Show when={h().answers.own} fallback={aliceText(h().alice)}>
                  {h().answers.provider}
                  {h().alice.state === "off" ? "" : ". Запасная — Алиса"}
                </Show>
              </p>
            </div>
            <Show
              when={h().answers.own}
              fallback={
                <a class="button primary" href="#models/add">
                  Подключить свою модель
                </a>
              }
            >
              <a class="button" href="#models">
                Сменить модель
              </a>
            </Show>
          </section>
          <LoadCharts />
          <div class="home-cols">
            <section class="card flush">
              <header>
                <h2>Последние фразы</h2>
                <Show when={h().talks.length > 0}>
                  <a href="#more/talks">Все</a>
                </Show>
              </header>
              <For each={h().talks} keyed={(t) => t.id} fallback={<p class="empty">Скажите «Алиса» и спросите что-нибудь.</p>}>
                {(t) => <TurnRow turn={t()} />}
              </For>
            </section>
            <Balances />
          </div>
          <footer class="hint about">
            <span>
              {h().device.name || h().device.title}
              {h().device.name && h().device.name !== h().device.title ? ` (${h().device.title})` : ""}
            </span>
            <Show when={h().wifi} fallback={<span>Без Wi-Fi</span>}>
              {(w) => (
                <a href="#more/wifi">
                  Wi-Fi «{w().ssid}», {w().quality}%, {w().ip}
                </a>
              )}
            </Show>
            <span>stationd {h().version}</span>
          </footer>
        </section>
      )}
    </Show>
  );
}
