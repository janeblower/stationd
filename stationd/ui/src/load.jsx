import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";

const POLL_MS = 2000;
const W = 300;
const H = 60;

const num = (n) => n.toLocaleString("ru-RU", { maximumFractionDigits: 1 });
const clock = (ms) => new Date(ms).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" });

// Newest sample at the right edge; a missing sample breaks the line.
function paths(values, kept, max) {
  const x = (i) => (((kept - values.length + i) / (kept - 1)) * W).toFixed(1);
  const y = (v) => (H - (Math.min(v, max) / max) * H).toFixed(1);
  const runs = [];
  values.forEach((v, i) => {
    if (v == null) return;
    if (values[i - 1] == null) runs.push([]);
    runs.at(-1).push([x(i), y(v)]);
  });
  const line = runs.map((r) => `M${r.map((p) => p.join(",")).join("L")}`).join("");
  const area = runs.map((r) => `M${r[0][0]},${H}L${r.map((p) => p.join(",")).join("L")}L${r.at(-1)[0]},${H}Z`).join("");
  return { line, area };
}

// Static, so the cards and their hover survive each poll.
const CHARTS = [
  { kind: "cpu", title: "Процессор", unit: "%", values: (l) => l.cpu, max: () => 100 },
  {
    kind: "ram",
    title: "Память",
    unit: "МБ",
    values: (l) => l.ram_mb,
    // Until the first sample the total is unknown; any positive scale will do.
    max: (l) => l.mem_total_mb || 1,
    of: (l) => l.mem_total_mb,
  },
  {
    kind: "npu",
    title: "NPU",
    unit: "%",
    values: (l) => l.npu,
    max: () => 100,
    about:
      "Оценка занятости NPU: запуски сетей в секунду (по прерываниям galcore) × 60 мс — столько NPU считает " +
      "один кусок распознавания. 100% ≈ 16 запусков в секунду. Проверка «Алисы» (~8 мс) считается с запасом.",
  },
];

function Chart(props) {
  const values = () => props.values(props.load);
  const max = () => props.max(props.load);
  const kept = () => props.load.kept;
  const span = () => Math.round((kept() * props.load.interval_s) / 60);
  const shape = () => paths(values(), kept(), max());
  const last = () => values().at(-1);
  const [slot, setSlot] = createSignal(null);
  const move = (e) => {
    const r = e.currentTarget.getBoundingClientRect();
    if (r.width) setSlot(Math.max(0, Math.min(kept() - 1, Math.round(((e.clientX - r.left) / r.width) * (kept() - 1)))));
  };
  // The hovered sample, or nothing where the history has not reached yet.
  const hover = () => {
    const s = slot();
    if (s == null) return null;
    const n = values().length;
    const i = s - (kept() - n);
    const v = values()[i];
    if (v == null) return null;
    const x = (s / (kept() - 1)) * 100;
    const left = s < kept() / 2;
    return {
      x: `${x}%`,
      y: `${(1 - Math.min(v, max()) / max()) * 100}%`,
      left,
      off: `calc(${left ? x : 100 - x}% + 8px)`,
      time: clock(props.load.at - (n - 1 - i) * props.load.interval_s * 1000),
      value: `${num(v)} ${props.unit}`,
    };
  };
  return (
    <section class={["card", "load-card", props.kind]} aria-label={props.title} title={props.about}>
      <div class="load-head">
        <h2>{props.title}</h2>
        <Show when={last() != null}>
          <b>{num(last())}</b>
          <Show when={props.of?.(props.load)}>
            <span class="of">/ {num(props.of(props.load))}</span>
          </Show>
          <span class="hint">{props.unit}</span>
        </Show>
      </div>
      <div class="load-plot" aria-hidden="true">
        <div class="y">
          <span style={{ top: "0" }}>{num(max())}</span>
          <span style={{ top: "50%" }}>{num(max() / 2)}</span>
          <span style={{ top: "100%" }}>0</span>
        </div>
        <div class="area" onPointerMove={move} onPointerLeave={() => setSlot(null)}>
          <svg class="spark" viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none">
            <line class="grid" x1="0" y1="0" x2={W} y2="0" />
            <line class="grid" x1="0" y1={H / 2} x2={W} y2={H / 2} />
            <line class="grid mid" x1={W / 2} y1="0" x2={W / 2} y2={H} />
            <path class="fill" d={shape().area} />
            <path class="line" d={shape().line} />
          </svg>
          <Show when={!values().some((v) => v != null)}>
            <p class="hint load-empty">нет данных</p>
          </Show>
          <Show when={hover()}>
            {(h) => (
              <>
                <div class="cursor" style={{ left: h().x }} />
                <div class="point" style={{ left: h().x, top: h().y }} />
                <div class="tip" style={h().left ? { left: h().off } : { right: h().off }}>
                  <span>{h().time}</span>
                  <b>{h().value}</b>
                </div>
              </>
            )}
          </Show>
        </div>
        <div />
        <div class="x">
          <span>−{span()}м</span>
          <span>−{span() / 2}м</span>
          <span>сейчас</span>
        </div>
      </div>
    </section>
  );
}

export function LoadCharts() {
  const [load, setLoad] = createSignal(null);
  // Errors show up through the rest of the page; a missed poll just leaves a gap.
  const poll = () =>
    api("/api/load")
      .then((r) => r.json())
      .then((l) => setLoad({ ...l, at: Date.now() }), () => {});
  onSettled(() => {
    poll();
    const timer = setInterval(poll, POLL_MS);
    return () => clearInterval(timer);
  });

  return (
    <Show when={load()}>
      <div class="load-row">
        <For each={CHARTS}>{(c) => <Chart {...c} load={load()} />}</For>
      </div>
    </Show>
  );
}
