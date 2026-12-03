import { createEffect, createMemo, createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";
import { corridor, edgesSvg, focus, unfocus } from "./graph.js";
import { cfg, keys, newKeys, providerNames } from "./state.js";

const DAYS_FROM_MONDAY = (d) => (d + 6) % 7;
const TICK_MS = 1000;

// Cooldowns as the running stationd reported them, counted down here between reloads.
const [status, setStatus] = createSignal(null);
const [now, setNow] = createSignal(Date.now());

export async function loadStatus() {
  const s = await (await api("/api/status")).json();
  setStatus({ ...s, at: Date.now() });
}

function cooling(label) {
  const s = status();
  const c = s?.cooldowns?.find((x) => x.route === label);
  const left = c ? c.remaining_ms - (now() - s.at) : 0;
  return left > 0 ? Math.ceil(left / 1000) : 0;
}

const seconds = (ms, dflt) => `${((ms ?? dflt) / 1000).toLocaleString("ru-RU")} с`;

// TTS tries the voice the policy picks first, then the others in list order.
function ttsOrder() {
  const list = (cfg.tts ?? []).map((r, i) => [r, i]);
  const p = cfg.voice_policy;
  const first = p?.mode === "fixed" ? p.voice : p?.mode === "weekdays" ? p.days?.[DAYS_FROM_MONDAY(new Date().getDay())] : null;
  const at = list.findIndex(([r]) => r.name === first);
  return at > 0 ? [list[at], ...list.filter((_, i) => i !== at)] : list;
}

const POLICY = { random: "случайный голос на разговор", daily: "новый голос каждый день", fixed: "один голос", weekdays: "голос по дню недели" };

function stages() {
  const route = (list, label, title, sub) => (r, i) => ({
    id: `${list}:${i}`,
    list,
    index: i,
    title: title(r),
    sub: sub(r),
    provider: r.provider,
    label: label(r),
    timeout: seconds(r.timeout_ms, list === "llm" ? 6000 : 4000),
  });
  const stt = route("stt", (r) => `stt ${r.provider}/${r.model}`, (r) => `${r.provider} · ${r.model}`, (r) => (r.language ? `язык ${r.language}` : "язык авто"));
  const llm = route("llm", (r) => `llm ${r.provider}/${r.model}`, (r) => `${r.provider} · ${r.model}`, (r) => (r.max_tokens ? `max_tokens ${r.max_tokens}` : ""));
  const tts = route("tts", (r) => `tts ${r.name}`, (r) => r.name, (r) => `${r.provider} · ${r.model}${r.voice ? ` · ${r.voice}` : ""}`);
  const pool = cfg.voice_policy?.pool;
  return [
    {
      list: "stt",
      name: "STT",
      entry: "Речь",
      note: cfg.local_asr ? "сначала офлайн-распознавание колонки" : "облачное распознавание",
      rows: (cfg.stt ?? []).map(stt),
    },
    { list: "llm", name: "LLM", entry: "Вопрос", note: "текст запроса и история", rows: (cfg.llm ?? []).map(llm) },
    {
      list: "tts",
      name: "TTS",
      entry: "Ответ",
      note: POLICY[cfg.voice_policy?.mode] ?? "голоса по порядку",
      rows: ttsOrder().map(([r, i]) => ({ ...tts(r, i), pooled: pool?.includes(r.name) })),
    },
  ];
}

/** Which way each route's edge is drawn: the first resting-free route is the one tried first. */
function kindOf(rows) {
  const first = rows.find((r) => !cooling(r.label));
  return (r) => (cooling(r.label) ? "warn" : r === first ? "sel" : "cand");
}

export function ChainsGraph(props) {
  let world;
  const data = createMemo(stages);
  const providers = createMemo(() => {
    const used = new Set(data().flatMap((s) => s.rows.map((r) => r.provider)));
    const known = providerNames();
    return [...known, ...[...used].filter((p) => !known.includes(p))].map((name) => ({
      name,
      missing: !known.includes(name),
      unused: !used.has(name),
      key: !!(keys[name] || newKeys[name]),
      url: cfg.providers?.[name]?.base_url ?? "",
      balance: status()?.balances?.find((b) => b.provider === name),
    }));
  });
  // Edges change only when a route starts or stops resting, not on every second.
  const shape = createMemo(() => JSON.stringify([data(), providers().map((p) => p.name), data().flatMap((s) => s.rows.map((r) => !!cooling(r.label)))]));

  const draw = () => {
    if (!world?.offsetWidth) return;
    world.querySelector("svg.gedges")?.remove();
    const base = world.getBoundingClientRect();
    const box = (el) => {
      const b = el.getBoundingClientRect();
      return { l: b.left - base.left, r: b.right - base.left, t: b.top - base.top, cy: (b.top + b.bottom) / 2 - base.top };
    };
    const node = (id) => world.querySelector(`[data-node="${CSS.escape(id)}"]`);
    const lines = [], hops = [];
    let blockR = 0, provL = Infinity;
    for (const s of data()) {
      const block = node(`block:${s.list}`), entry = node(`in:${s.list}`);
      if (!block) continue;
      blockR = Math.max(blockR, box(block).r);
      const kind = kindOf(s.rows);
      const first = s.rows.length && node(s.rows[0].id);
      if (entry && first) {
        const a = box(entry), b = box(first), x = (a.r + box(block).l) / 2;
        const pts = Math.abs(a.cy - b.cy) < 1 ? [[a.r, a.cy], [b.l - 2, b.cy]] : [[a.r, a.cy], [x, a.cy], [x, b.cy], [b.l - 2, b.cy]];
        lines.push({ bus: `in:${s.list}`, kind: "input", src: `in:${s.list}`, tgt: s.rows[0].id, pts });
      }
      for (const r of s.rows) {
        const row = node(r.id), prov = node(`p:${r.provider}`);
        if (!row || !prov) continue;
        const a = box(row), b = box(prov);
        provL = Math.min(provL, b.l);
        hops.push({ bus: `p:${r.provider}`, kind: kind(r), src: r.id, tgt: `p:${r.provider}`, sx: a.r + 4, sy: a.cy, tx: b.l - 2, ty: b.cy });
      }
    }
    const dots = hops.length ? corridor(hops, blockR + 18, provL - 20) : [];
    for (const h of hops) lines.push(h);
    world.prepend(edgesSvg(world.scrollWidth, world.scrollHeight, lines, dots));
  };

  onSettled(() => {
    const timer = setInterval(() => setNow(Date.now()), TICK_MS);
    const resize = new ResizeObserver(() => {
      requestAnimationFrame(draw);
    });
    resize.observe(world);
    loadStatus().catch(() => {});
    return () => {
      clearInterval(timer);
      resize.disconnect();
    };
  });
  createEffect(shape, () => {
    requestAnimationFrame(draw);
  });

  const hover = (e) => {
    const el = e.target.closest("[data-node]");
    if (el && !el.dataset.node.startsWith("block:")) focus(world, el.dataset.node);
    else unfocus(world);
  };
  const corridorWidth = () => `${Math.max(64, 32 + 12 * providers().filter((p) => !p.unused).length)}px`;

  return (
    <div class="tscroll">
      <div
        class="cgraph"
        ref={world}
        style={{ "grid-template-columns": `150px 48px minmax(300px, 380px) ${corridorWidth()} 190px` }}
        onMouseOver={hover}
        onMouseLeave={() => unfocus(world)}
        onFocusIn={hover}
        onFocusOut={() => unfocus(world)}
      >
        <span class="ghead" style={{ "grid-column": 1 }}>Вход</span>
        <span class="ghead" style={{ "grid-column": 3 }}>Маршруты по порядку</span>
        <span class="ghead" style={{ "grid-column": 5 }}>Провайдеры</span>
        <For each={data()}>
          {(s, i) => (
            <>
              <div class="gcard inbound" data-node={`in:${s.list}`} style={{ "grid-row": i() + 2, "grid-column": 1 }}>
                <b>{s.entry}</b>
                <span class="t">{s.name}</span>
                <Show when={s.list === "stt" && cfg.local_asr}>
                  <span class="chip on">офлайн-ASR</span>
                </Show>
              </div>
              <section class="gblock" data-node={`block:${s.list}`} style={{ "grid-row": i() + 2, "grid-column": 3 }}>
                <header>
                  <b>{s.name}</b>
                  <span>{s.note}</span>
                </header>
                <div class="groutes">
                  <For each={s.rows} fallback={<p class="gempty">Цепочка пуста: stationd не запустится.</p>}>
                    {(r, k) => {
                      const rest = () => cooling(r.label);
                      return (
                        <button
                          type="button"
                          class={["groute", `k-${kindOf(s.rows)(r)}`]}
                          data-node={r.id}
                          title={`${r.label}: изменить`}
                          onClick={() => props.onOpen(r.list, r.index)}
                        >
                          <span class="gi">{k() + 1}</span>
                          <span class="gc">
                            <b>{r.title}</b>
                            <Show when={r.sub}>
                              <span class="k">{r.sub}</span>
                            </Show>
                          </span>
                          <Show
                            when={rest()}
                            fallback={<span class="pill">{r.pooled ? "в ротации · " : ""}{r.timeout}</span>}
                          >
                            <span class="pill warn" title="После ошибки маршрут отдыхает и пробуется последним">
                              пауза {rest()} с
                            </span>
                          </Show>
                        </button>
                      );
                    }}
                  </For>
                </div>
              </section>
            </>
          )}
        </For>
        <div class="gprov" style={{ "grid-column": 5, "grid-row": `2 / span ${data().length}` }}>
          <For each={providers()}>
            {(p) => (
              <a
                href="#providers"
                class={["gcard", "leaf", { unused: p.unused, invalid: p.missing || !p.key }]}
                data-node={`p:${p.name}`}
              >
                <b>{p.name}</b>
                <span class="t ell">{p.missing ? "не найден в провайдерах" : p.url.replace(/^https?:\/\//, "")}</span>
                <span class="t">
                  <Show when={!p.missing && !p.key}>
                    <span class="bad">нет ключа</span>
                  </Show>
                  <Show when={p.key && p.balance}>
                    {p.balance.error ? <span class="bad">{p.balance.error}</span> : `баланс $${p.balance.balance.toFixed(2)}`}
                  </Show>
                  <Show when={p.unused && !p.missing}>не используется</Show>
                </span>
              </a>
            )}
          </For>
        </div>
      </div>
    </div>
  );
}

export function GraphLegend() {
  return (
    <p class="legend">
      <span class="lk sel">первым</span> маршрут, который пробуется первым · <span class="lk cand">запасные</span> — если
      предыдущий не ответил вовремя или с ошибкой · <span class="lk warn">пауза</span> — после ошибки маршрут отдыхает и
      пробуется последним. Нажмите на маршрут, чтобы изменить его.
    </p>
  );
}
