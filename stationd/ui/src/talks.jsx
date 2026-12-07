import { createMemo, createSignal, For, Show, onSettled } from "solid-js";
import "./overview.css";
import { api } from "./api.js";
import { href, route } from "./nav.js";
import { STAGES, count, localTime, offset, outcome, parseLog, plural, seconds } from "./talklog.js";

const POLL_MS = 3000;
const PAGE_TALKS = 15;
const RAW = "log";
const FILTERS = {
  all: ["Все", () => true],
  bad: ["Сбои", (t) => t.failed],
  plain: ["Без модели", (t) => !t.model],
};
const lower = (s) => s.toLocaleLowerCase("ru-RU");

function Tokens(props) {
  const title = () => `токены: ↑ вход, ↓ выход${props.t.cached ? `; серым — ${props.t.cached} из кэша` : ""}`;
  return (
    <span title={title()}>
      ↑{count(props.t.input)}
      <Show when={props.t.cached}>
        <span class="cached">·{count(props.t.cached)}</span>
      </Show>{" "}
      ↓{count(props.t.output)}
    </span>
  );
}

export function Talks() {
  const [lines, setLines] = createSignal(null);
  const [query, setQuery] = createSignal("");
  const [filter, setFilter] = createSignal("all");
  const [systemOnly, setSystemOnly] = createSignal(false);
  const [paused, setPaused] = createSignal(false);
  const [error, setError] = createSignal("");
  // The server sends this much of the log's tail; «Показать раньше» asks for more.
  const [kb, setKb] = createSignal(256);
  const [more, setMore] = createSignal(false);
  // The history goes a page of talks at a time: the cursors of the pages before this one.
  const [talkLines, setTalkLines] = createSignal(null);
  const [pages, setPages] = createSignal([]);
  const [older, setOlder] = createSignal(null);
  let box;
  const same = (was, now) => was && was.length === now.length && was.at(-1) === now.at(-1);

  const load = async () => {
    if (paused() || document.hidden) return;
    try {
      const before = pages().at(-1);
      const query = `n=${PAGE_TALKS}${before ? `&before=${encodeURIComponent(before)}` : ""}`;
      const [talks, full] = await Promise.all([
        api(`/api/talks?${query}`).then((r) => r.json()),
        raw() ? api(`/api/log?kb=${kb()}`).then((r) => r.json()) : null,
      ]);
      setError("");
      setOlder(talks.older ?? null);
      // Same lines: keep the DOM, so open details and the scroll stay put.
      if (!same(talkLines(), talks.log)) setTalkLines(talks.log);
      if (!full) return;
      const { log, more: earlier } = full;
      setMore(!!earlier);
      if (same(lines(), log)) return;
      const atEnd = !box || box.scrollHeight - box.scrollTop - box.clientHeight < 40;
      setLines(log);
      // The new lines reach the DOM only after this tick.
      if (atEnd) requestAnimationFrame(() => box && (box.scrollTop = box.scrollHeight));
    } catch (e) {
      setError(`${e.message}. Панель попробует снова.`);
    }
  };
  onSettled(() => {
    load();
    const timer = setInterval(load, POLL_MS);
    return () => clearInterval(timer);
  });

  const parsed = createMemo(() => parseLog(talkLines() ?? []));
  const rawParsed = createMemo(() => parseLog(lines() ?? []));
  const raw = () => route().rest[0] === RAW;
  const picked = () => (raw() ? "" : (route().rest[0] ?? ""));
  const matches = (text) => {
    const q = lower(query().trim());
    return !q || lower(text).includes(q);
  };
  const searched = () => parsed().talks.filter((t) => matches(`${t.text}\n${t.lines.join("\n")}`));
  const shown = () => searched().filter(FILTERS[filter()][1]);
  const count = (key) => searched().filter(FILTERS[key][1]).length;
  const selected = () => parsed().talks.find((t) => t.id === picked()) ?? (picked() ? null : shown()[0]);
  const rawShown = () => (systemOnly() ? rawParsed().system : (lines() ?? [])).filter(matches);

  const download = () => {
    const url = URL.createObjectURL(new Blob([(lines() ?? talkLines() ?? []).join("\n") + "\n"], { type: "text/plain" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `stationd-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-")}.txt`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const earlier = () => {
    setKb(kb() * 4);
    load();
  };
  const turn = (next) => {
    setPages(next);
    setTalkLines(null);
    load();
  };

  const search = (placeholder) => (
    <input type="search" placeholder={placeholder} aria-label={placeholder} value={query()} onInput={(e) => setQuery(e.currentTarget.value)} />
  );

  return (
    <section class="talks-page">
      <div class="head">
        <h1>Разговоры</h1>
        <nav class="seg" aria-label="Вид">
          <a href={href("talks")} aria-current={raw() ? undefined : "page"}>
            Разговоры
          </a>
          <a href={href("talks", RAW)} aria-current={raw() ? "page" : undefined} onClick={() => setTimeout(load)}>
            Журнал
          </a>
        </nav>
        <button class="ghost" aria-pressed={paused()} onClick={() => setPaused(!paused())}>
          {paused() ? "Продолжить обновление" : "Приостановить"}
        </button>
        <button onClick={download} disabled={!(lines() ?? talkLines())?.length}>
          Скачать журнал
        </button>
      </div>
      <Show when={error() || paused()}>
        <p class={error() ? "alert warn" : "hint"} role="status">
          {paused() ? "Обновление приостановлено." : error()}
        </p>
      </Show>

      <Show
        when={!raw()}
        fallback={
          <section class="card" aria-label="Журнал stationd">
            <div class="bar">
              {search("Найти строку")}
              <div class="seg" role="tablist" aria-label="Строки">
                <button role="tab" aria-selected={!systemOnly()} onClick={() => setSystemOnly(false)}>
                  Все · {lines()?.length ?? 0}
                </button>
                <button role="tab" aria-selected={systemOnly()} onClick={() => setSystemOnly(true)}>
                  Система · {rawParsed().system.length}
                </button>
              </div>
            </div>
            <div class="rawlog" ref={(el) => ((box = el), requestAnimationFrame(() => (el.scrollTop = el.scrollHeight)))} tabindex="0" aria-label="Строки журнала">
              <For each={rawShown()} fallback={<p class="hint">{lines() ? (lines().length ? "Ничего не найдено." : "Строк пока нет.") : "Загружаем журнал…"}</p>}>
                {(l) => <div>{l}</div>}
              </For>
            </div>
            <p class="hint">
              Журнал с последней перезагрузки колонки, время UTC.{" "}
              <Show when={more()}>
                <button class="ghost" onClick={earlier}>
                  Показать раньше
                </button>
              </Show>
            </p>
          </section>
        }
      >
        <div class={["talks", { picked: picked() }]}>
          <section class="card flush talk-list" aria-label="Список фраз">
            <div class="talk-tools">
              {search("Поиск по разговорам")}
              <div class="seg" role="tablist" aria-label="Фильтр">
                <For each={Object.keys(FILTERS)}>
                  {(key) => (
                    <button role="tab" aria-selected={filter() === key} class={{ bad: key === "bad" && count("bad") }} onClick={() => setFilter(key)}>
                      {FILTERS[key][0]} · {count(key)}
                    </button>
                  )}
                </For>
              </div>
            </div>
            <For
              each={shown()}
              fallback={
                <p class="empty">
                  {!talkLines() ? "Загружаем журнал…" : parsed().talks.length ? "Ничего не найдено." : "Фраз пока не было."}
                </p>
              }
            >
              {(t) => (
                <a
                  class={["li talk", { sel: selected()?.id === t.id, bad: t.failed }]}
                  href={href("talks", t.id)}
                  aria-current={selected()?.id === t.id ? "true" : undefined}
                >
                  <span class="talk-top">
                    <b class="ell grow">{t.text || "без текста"}</b>
                    <span class="hint">{localTime(t.stamp)}</span>
                  </span>
                  <span class="hint talk-out">{outcome(t)}</span>
                </a>
              )}
            </For>
            <nav class="pager" aria-label="Страницы разговоров">
              <button class="ghost" disabled={!pages().length} onClick={() => turn(pages().slice(0, -1))}>
                Позже
              </button>
              <span class="hint">страница {pages().length + 1}</span>
              <button class="ghost" disabled={!older()} onClick={() => turn([...pages(), older()])}>
                Раньше
              </button>
            </nav>
          </section>

          <Show
            when={selected()}
            fallback={
              <section class="card talk-detail">
                <a class="crumbs back" href={href("talks")}>
                  Все разговоры
                </a>
                <p class="hint">{picked() ? "Этого разговора нет на этой странице." : "Выберите разговор."}</p>
              </section>
            }
          >
            <Detail talk={selected()} />
          </Show>
        </div>
      </Show>
    </section>
  );
}

function Detail(props) {
  const t = () => props.talk;
  return (
    <section class="card talk-detail" aria-labelledby="talk-h">
      <a class="crumbs back" href={href("talks")}>
        Все разговоры
      </a>
      <div class="talk-title">
        <div class="grow">
          <h2 id="talk-h">{t().text ? `«${t().text}»` : "Без текста"}</h2>
          <p class="hint">
            {localTime(t().stamp)}
            {t().total != null ? ` · ${seconds(t().total)}` : ""}
          </p>
        </div>
        <Show when={t().failed || t().outcome}>
          <span class={["badge", { bad: t().failed }]}>{t().failed ? "Без ответа" : t().outcome}</span>
        </Show>
      </div>
      <Show when={t().steps.length} fallback={<p class="hint">Шагов в журнале нет, только строки ниже.</p>}>
        <ol class="steps">
          <For each={t().steps}>
            {(s) => (
              <li class={["step", s.stage, { bad: s.bad }]}>
                <span class="at">{offset(s.at)}</span>
                <span class="rail" aria-hidden="true" />
                <div>
                  <div class="hint">{STAGES[s.stage]}</div>
                  <b>{s.title}</b>
                  <Show when={s.sub || s.count > 1 || s.tokens}>
                    <div class="hint sub">
                      {[s.count > 1 && `предложений: ${s.count}`, s.sub].filter(Boolean).join(" · ")}
                      <Show when={s.tokens}>
                        {(s.sub || s.count > 1) && " · "}
                        <Tokens t={s.tokens} />
                      </Show>
                    </div>
                  </Show>
                  <Show when={s.quote}>
                    <div class="hint quote">«{s.quote}»</div>
                  </Show>
                  <Show when={s.alt}>
                    <div class="hint alt">{s.alt}</div>
                  </Show>
                </div>
              </li>
            )}
          </For>
        </ol>
      </Show>
      <details class="talk-lines">
        <summary>Журнал · {t().lines.length} {plural(t().lines.length, "строка", "строки", "строк")}</summary>
        <pre>{t().lines.join("\n")}</pre>
      </details>
    </section>
  );
}
