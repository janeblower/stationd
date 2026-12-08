import { createSignal, For, Show, onSettled } from "solid-js";
import "./overview.css";
import { api } from "./api.js";
import { POLICY_MODES } from "./chains.jsx";
import { ProviderLimits, freeLow } from "./limits.jsx";
import { LoadCharts } from "./load.jsx";
import { CONNECTION_STATES, all, connectionState, health, healthError, loadHealth, skillState, toolsUsing } from "./model.js";
import { href } from "./nav.js";
import { cfg } from "./state.js";
import { STAGES, localTime, parseLog, plural, seconds } from "./talklog.js";

const TICK_MS = 1000;
const RECENT = 5;
const DOTS = { up: "ok", down: "bad", off: "off", unknown: "" };

const routeName = (r) => r?.model || r?.provider || "не задано";
const spares = (list) => {
  const n = (list?.length ?? 0) - 1;
  return n > 0 ? `+${n} ${plural(n, "запасной", "запасных", "запасных")}` : "без запасных";
};
// Cooldown labels as stationd names its routes in each chain.
const LABELS = {
  stt: (r) => `stt ${r.provider}/${r.model ?? ""}`,
  router: (r) => `router ${r.provider}/${r.model ?? ""}`,
  llm: (r) => `llm ${r.provider}/${r.model ?? ""}`,
  tts: (r) => `tts ${r.name}`,
};
const CHAIN_STAGE = { stt: "Слух", router: "Маршрут", llm: "Модель", tts: "Голос" };
const chain = (list) => (list === "router" ? (cfg.router?.backends ?? []) : (cfg[list] ?? []));

export function Overview(props) {
  const [status, setStatus] = createSignal(null);
  const [talks, setTalks] = createSignal(null);
  const [checked, setChecked] = createSignal("");
  const [now, setNow] = createSignal(Date.now());
  const refresh = () =>
    props.guard(async () => {
      const [s, l] = await Promise.all([
        api("/api/status").then((r) => r.json()),
        api("/api/talks?n=15").then((r) => r.json()),
        loadHealth(),
      ]);
      setStatus({ ...s, at: Date.now() });
      setTalks(parseLog(l.log).talks);
      setChecked(new Date().toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" }));
    });
  onSettled(() => {
    refresh();
    const timer = setInterval(() => setNow(Date.now()), TICK_MS);
    return () => clearInterval(timer);
  });

  const cooling = () => {
    const s = status();
    return (s?.cooldowns ?? [])
      .map((c) => ({ ...c, left: Math.ceil((c.remaining_ms - (now() - s.at)) / 1000) }))
      .filter((c) => c.left > 0);
  };
  const pausedIn = (list) => {
    const labels = chain(list).map(LABELS[list]);
    return cooling().filter((c) => labels.includes(c.route)).length;
  };

  const connections = () => all(cfg, "connections").filter((c) => c.type !== "device");
  const skills = () => all(cfg, "skills");

  const alerts = () => {
    const out = [];
    for (const c of connections()) {
      if (connectionState(cfg, c.id) !== "down") continue;
      const tools = toolsUsing(cfg, c.id).map((t) => t.name);
      const hit = skills().filter((s) => s.enabled && s.tools.some((t) => tools.includes(t))).map((s) => s.title);
      const why = healthError(health()[c.id]?.error);
      out.push({
        level: "bad",
        title: !hit.length
          ? `${c.title}: нет связи`
          : hit.length === 1
            ? `Не работает «${hit[0]}»`
            : `Не работают ${hit.length} ${plural(hit.length, "навык", "навыка", "навыков")}`,
        detail: [c.title, why].filter(Boolean).join(" · "),
        hint: hit.length > 1 ? hit.join(", ") : "",
        href: href("connections", c.id),
        link: "Подключение",
      });
    }
    const byList = {};
    for (const c of cooling()) (byList[c.route.split(" ")[0]] ??= []).push(c);
    for (const [list, paused] of Object.entries(byList)) {
      const names = paused.map((c) => c.route.slice(list.length + 1).split("/").at(-1));
      const primary = paused.some((c) => chain(list)[0] && LABELS[list]?.(chain(list)[0]) === c.route);
      out.push({
        level: "warn",
        title: `${CHAIN_STAGE[list] ?? "Маршрут"}: ${
          paused.length > 1 ? `${paused.length} на паузе` : primary ? "основной на паузе" : "запасной на паузе"
        }${primary && paused.length > 1 ? ", включая основной" : ""}`,
        detail: `${names.join(", ")} · ещё до ${Math.max(...paused.map((c) => c.left))} с`,
        href: href("path", { router: "route", stt: "hear", llm: "model", tts: "voice" }[list]),
        link: "Путь фразы",
      });
    }
    for (const b of status()?.balances ?? []) {
      const f = b.limits?.free_model_daily_requests;
      if (!freeLow(b.limits)) continue;
      out.push({
        level: "warn",
        title: "Бесплатные запросы кончаются: сначала спрашиваются платные модели",
        detail: `${b.provider} · ${f.used} из ${f.limit}`,
        href: href("providers"),
        link: "Провайдер",
      });
    }
    return out;
  };

  const stations = () => {
    const stt = cfg.stt ?? [];
    const router = cfg.router && cfg.router.enabled !== false ? cfg.router : null;
    const rules = router?.rules?.length ?? 0;
    return [
      {
        stage: "hear",
        title: cfg.local_asr ? "офлайн" : routeName(stt[0]),
        sub: cfg.local_asr ? (stt.length ? `затем ${routeName(stt[0])}` : "без облака") : spares(stt),
        paused: pausedIn("stt"),
      },
      {
        stage: "route",
        title: router ? (rules ? `${rules} ${plural(rules, "правило", "правила", "правил")}` : "без правил") : "выключен",
        sub: router ? (router.backends?.length ? `затем ${routeName(router.backends[0])}` : "без модели выбора") : "всё идёт в модель",
        paused: pausedIn("router"),
      },
      { stage: "model", title: routeName(cfg.llm?.[0]), sub: spares(cfg.llm), paused: pausedIn("llm") },
      {
        stage: "voice",
        title: cfg.voice_policy?.voice ?? cfg.tts?.[0]?.name ?? "не задан",
        sub: POLICY_MODES[cfg.voice_policy?.mode ?? ""] ?? spares(cfg.tts),
        paused: pausedIn("tts"),
      },
    ];
  };

  const recent = () => (talks() ?? []).slice(0, RECENT);
  const widest = () => Math.max(1, ...recent().map((t) => t.stages.reduce((sum, [, ms]) => sum + ms, 0)));
  const skillsOk = () => skills().filter((s) => skillState(cfg, s) === "ok").length;

  return (
    <section class="overview">
      <div class="head">
        <h1>Сводка</h1>
        <span class="hint">
          stationd {status()?.version ?? ""}
          {checked() && ` · проверено в ${checked()}`}
        </span>
        <button onClick={refresh}>
          <span class="with-icon">
            <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
              <path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7" />
            </svg>
            Обновить
          </span>
        </button>
      </div>

      <LoadCharts />

      <Show when={alerts().length}>
        <section class="alerts" aria-label="Требует внимания">
          <For each={alerts()}>
            {(a) => (
              <div class={["alert", a.level]}>
                <svg class="icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path d="M12 3l9.5 17h-19zM12 10v4M12 17.5v.01" />
                </svg>
                <div class="grow">
                  <b title={a.hint || undefined}>{a.title}</b> <span class="small">{a.detail}</span>
                </div>
                <a href={a.href}>{a.link}</a>
              </div>
            )}
          </For>
        </section>
      </Show>

      <section class="card path-card" aria-labelledby="path-h">
        <div class="card-head">
          <h2 id="path-h">Путь фразы</h2>
          <a href={href("path")}>Настроить</a>
        </div>
        <ol class="stations">
          <For each={stations()}>
            {(s) => (
              <li class={["station", s.stage]}>
                <span class="rail" aria-hidden="true" />
                <div>
                  <div class="hint">{STAGES[s.stage]}</div>
                  <b>{s.title}</b>
                  <div class="hint sub">
                    {s.sub}
                    <Show when={s.paused}>
                      <span class="badge warn">{s.paused} на паузе</span>
                    </Show>
                  </div>
                </div>
              </li>
            )}
          </For>
        </ol>
      </section>

      <div class="ov-cols">
        <section class="card flush" aria-labelledby="last-h">
          <header>
            <h2 id="last-h">Последние фразы</h2>
            <a href={href("talks")}>Все</a>
          </header>
          <Show when={talks()} fallback={<p class="empty">Загружаем журнал…</p>}>
            <For each={recent()} fallback={<p class="empty">Фраз с запуска stationd пока не было.</p>}>
              {(t) => (
                <a class={["phrase-row", { bad: t.failed }]} href={href("talks", t.id)}>
                  <span class="hint">{localTime(t.stamp)}</span>
                  <span class="ell">{t.text || "без текста"}</span>
                  <span class="bars" title={t.stages.map(([st, ms]) => `${STAGES[st]} ${seconds(ms)}`).join(", ")}>
                    <For each={t.stages}>
                      {([st, ms]) => <span class={["bar-seg", st]} style={{ width: `${(ms / widest()) * 100}%` }} />}
                    </For>
                    <Show when={t.failed}>
                      <span class="fail-dot" />
                      <span class="sr">{t.failed}</span>
                    </Show>
                  </span>
                  <span class="num">{t.total != null ? seconds(t.total) : ""}</span>
                </a>
              )}
            </For>
            <Show when={recent().length}>
              <p class="legend">
                <For each={["hear", "route", "model", "voice"]}>
                  {(st) => (
                    <span>
                      <span class={["bar-seg", st]} /> {STAGES[st].toLowerCase()}
                    </span>
                  )}
                </For>
              </p>
            </Show>
          </Show>
        </section>

        <div class="ov-side">
          <Show when={status()?.balances?.length}>
            <section class="card" aria-labelledby="money-h">
              <div class="card-head">
                <h2 id="money-h">Баланс</h2>
                <a href={href("providers")}>Все</a>
              </div>
              <div class="purses">
                <For each={status().balances}>{(b) => <ProviderLimits balance={b} quiet />}</For>
              </div>
            </section>
          </Show>

          <section class="card" aria-labelledby="conn-h">
            <div class="card-head">
              <h2 id="conn-h">Подключения</h2>
              <a href={href("connections")}>Все</a>
            </div>
            <Show when={connections().length} fallback={<p class="hint">Подключений нет.</p>}>
              <ul class="ov-conns">
                <For each={connections()}>
                  {(c) => {
                    const state = () => connectionState(cfg, c.id);
                    return (
                      <li class={state() === "down" ? "bad" : state() === "off" ? "off" : ""} title={health()[c.id]?.error ?? CONNECTION_STATES[state()]}>
                        <span class={["dot", DOTS[state()]]} />
                        <span class="ell">
                          {c.title}
                          {state() === "off" ? " · выкл" : ""}
                        </span>
                        <span class="sr">{CONNECTION_STATES[state()]}</span>
                      </li>
                    );
                  }}
                </For>
              </ul>
            </Show>
            <a class="skills-line" href={href("skills")}>
              Навыки: <b>{skillsOk()} из {skills().length}</b> работают
            </a>
          </section>
        </div>
      </div>
    </section>
  );
}
