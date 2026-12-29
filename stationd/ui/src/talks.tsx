import type { JSX } from "@solidjs/web";
import { createSignal, For, onSettled, Show } from "solid-js";
import { apiJson, errorMessage } from "./api.ts";
import { TurnRow } from "./home.tsx";
import { route } from "./nav.ts";
import { cfg } from "./state.ts";
import type { LogResponse, Step, StepStage, TalksResponse, Turn } from "./types.ts";
import { download, seconds, zoned } from "./util.ts";

const POLL_MS = 3000;
const PAGE = 15;
const LOG = "log";

const STAGES: Record<StepStage, string> = {
  wake: "Слово",
  hear: "Слух",
  route: "Маршрут",
  model: "Модель",
  tool: "Инструмент",
  voice: "Голос",
};
const BY: Record<Turn["by"], string> = { alice: "Алиса", model: "модель", rule: "правило", clip: "готовая фраза" };

/** Reloads every few seconds while the page is on screen; an error is shown until the next answer. */
function poll(load: () => Promise<void>): () => string {
  const [error, setError] = createSignal("");
  const step = (): void => {
    if (!document.hidden) {
      void load().then(
        () => setError(""),
        (error: unknown) => setError(errorMessage(error)),
      );
    }
  };
  onSettled(() => {
    step();
    const timer = setInterval(step, POLL_MS);
    return () => clearInterval(timer);
  });
  return error;
}

export function Talks(): JSX.Element {
  return (
    <>
      <nav class="seg" aria-label="Вид">
        <a href="#more/talks" aria-current={route().rest[1] === LOG ? undefined : "page"}>
          Разговоры
        </a>
        <a href="#more/talks/log" aria-current={route().rest[1] === LOG ? "page" : undefined}>
          Журнал
        </a>
      </nav>
      <Show when={route().rest[1] === LOG} fallback={<List />}>
        <Log />
      </Show>
    </>
  );
}

const picked = (): string | undefined => route().rest[1];

function List(): JSX.Element {
  const [page, setPage] = createSignal<TalksResponse | null>(null, { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) });
  // The cursors of the pages opened so far; the first page has none.
  const [cursors, setCursors] = createSignal<Array<string>>([]);
  const [query, setQuery] = createSignal("");
  const [failedOnly, setFailedOnly] = createSignal(false);
  const load = async (): Promise<void> => {
    const before = cursors().at(-1);
    const answer = await apiJson<TalksResponse>(`/api/talks?n=${PAGE}${before ? `&before=${encodeURIComponent(before)}` : ""}`);
    if (before === cursors().at(-1)) {
      setPage(answer);
    }
  };
  const error = poll(load);
  const turn = (next: Array<string>): void => {
    setCursors(next);
    setPage(null);
    setTimeout(() => void load().catch(() => {}));
  };
  const shown = (): Array<Turn> =>
    (page()?.talks ?? []).filter(
      (t) => (!failedOnly() || t.outcome === "failed") && `${t.text}\n${t.answer}`.toLowerCase().includes(query().trim().toLowerCase()),
    );
  const selected = (): Turn | undefined => (picked() ? page()?.talks.find((t) => t.id === picked()) : shown()[0]);
  return (
    <div class={["talks", { picked: Boolean(picked()) }]}>
      <section class="card flush" aria-label="Список фраз">
        <div class="bar tools">
          <input
            type="search"
            class="grow"
            placeholder="Найти на странице"
            aria-label="Найти на странице"
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
          />
          <button type="button" aria-pressed={failedOnly() ? "true" : "false"} onClick={() => setFailedOnly(!failedOnly())}>
            Сбои
          </button>
        </div>
        <Show when={error()}>
          <p class="empty bad">{error()}</p>
        </Show>
        <For each={shown()} keyed={(t) => t.id} fallback={<p class="empty">{page() ? "Фраз нет." : "Загрузка…"}</p>}>
          {(t) => <TurnRow turn={t()} selected={selected()?.id === t().id} />}
        </For>
        <div class="bar tools">
          <button type="button" class="ghost" disabled={cursors().length === 0} onClick={() => turn(cursors().slice(0, -1))}>
            Позже
          </button>
          <span class="grow" />
          <button
            type="button"
            class="ghost"
            disabled={!page()?.older}
            onClick={() => {
              const older = page()?.older;
              if (older) {
                turn([...cursors(), older]);
              }
            }}
          >
            Раньше
          </button>
        </div>
      </section>
      <Show when={selected()} fallback={<p class="hint detail">{picked() && page() ? "Этой фразы нет на странице." : ""}</p>}>
        {(t) => <Detail turn={t()} />}
      </Show>
    </div>
  );
}

const about = (s: Step): string =>
  [s.ms > 0 && seconds(s.ms, 2), s.tokens && `токены: ${s.tokens.in} (из кэша ${s.tokens.cached}) → ${s.tokens.out}`]
    .filter(Boolean)
    .join(" · ");

function Detail(props: { turn: Turn }): JSX.Element {
  const t = (): Turn => props.turn;
  return (
    <section class="card detail">
      <a class="crumbs back" href="#more/talks">
        ← Все фразы
      </a>
      <h2>{t().text ? `«${t().text}»` : "Без текста"}</h2>
      <p class="hint">
        {zoned(t().at, { day: "numeric", month: "long", hour: "2-digit", minute: "2-digit", second: "2-digit" }, cfg().timezone)}
        {` · ${seconds(t().ms)} · ${BY[t().by]}`}
      </p>
      <Show when={t().answer}>
        <p>{t().answer}</p>
      </Show>
      <Show when={t().error}>
        <p class="alert bad">{t().error}</p>
      </Show>
      <ol class="steps">
        <For each={t().steps}>
          {(s) => (
            <li class={["step", s.stage]}>
              <span class="at">+{seconds(s.at_ms, 2)}</span>
              <span class="rail" aria-hidden="true" />
              <div>
                <div class="hint">{STAGES[s.stage]}</div>
                <b>{s.title}</b>
                <div class="hint">{about(s)}</div>
                <Show when={s.text}>
                  <div class="quote">{s.text}</div>
                </Show>
                <For each={s.failed ?? []}>{(f) => <div class="warn">{f}</div>}</For>
              </div>
            </li>
          )}
        </For>
      </ol>
    </section>
  );
}

function Log(): JSX.Element {
  const [log, setLog] = createSignal<LogResponse | null>(null, { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) });
  const [kb, setKb] = createSignal(256);
  const [query, setQuery] = createSignal("");
  let box: HTMLPreElement | undefined;
  const load = async (): Promise<void> => {
    const answer = await apiJson<LogResponse>(`/api/log?kb=${kb()}`);
    const atEnd = !log() || !box || box.scrollHeight - box.scrollTop - box.clientHeight < 40;
    setLog(answer);
    if (atEnd) {
      requestAnimationFrame(() => box?.scrollTo(0, box.scrollHeight));
    }
  };
  const error = poll(load);
  const text = (): string => (log()?.log ?? []).filter((l) => l.toLowerCase().includes(query().trim().toLowerCase())).join("\n");
  return (
    <section class="card">
      <div class="bar">
        <input
          type="search"
          class="grow"
          placeholder="Найти строку"
          aria-label="Найти строку"
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <button
          type="button"
          onClick={() => download(`stationd-${new Date().toISOString().slice(0, 10)}.txt`, (log()?.log ?? []).join("\n"))}
        >
          Скачать
        </button>
      </div>
      <Show when={error()}>
        <p class="alert warn">{error()}</p>
      </Show>
      <Show when={log()?.more}>
        <button
          type="button"
          class="ghost add"
          onClick={() => {
            setKb(kb() * 4);
            setTimeout(() => void load().catch(() => {}));
          }}
        >
          Показать раньше
        </button>
      </Show>
      <pre class="raw log" ref={box} tabindex="0" aria-label="Строки журнала">
        {text() || "Ничего не найдено"}
      </pre>
    </section>
  );
}
