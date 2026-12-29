import type { JSX } from "@solidjs/web";
import { createSignal, For, Show, onSettled } from "solid-js";
import { apiJson } from "./api.ts";
import type { LoadResponse } from "./types.ts";

const POLL_MS = 2000;
const W = 300;
const H = 60;

type TimedLoad = LoadResponse & { at: number };

const num = (n: number): string => n.toLocaleString("ru-RU", { maximumFractionDigits: 1 });
const clock = (ms: number): string => new Date(ms).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" });

// Newest sample at the right edge; a missing sample breaks the line.
function paths(values: ReadonlyArray<number | null>, kept: number, max: number): { line: string; area: string } {
  const x = (i: number): string => (((kept - values.length + i) / (kept - 1)) * W).toFixed(1);
  const y = (v: number): string => (H - (Math.min(v, max) / max) * H).toFixed(1);
  let line = "";
  let area = "";
  values.forEach((v, i) => {
    if (v === null) {
      return;
    }
    const starts = (values[i - 1] ?? null) === null;
    const ends = (values[i + 1] ?? null) === null;
    line += `${starts ? "M" : "L"}${x(i)},${y(v)}`;
    area += `${starts ? `M${x(i)},${H}` : ""}L${x(i)},${y(v)}${ends ? `L${x(i)},${H}Z` : ""}`;
  });
  return { line, area };
}

type ChartDef = {
  kind: "cpu" | "ram" | "npu";
  title: string;
  unit: string;
  values: (l: TimedLoad) => Array<number | null>;
  max: (l: TimedLoad) => number;
  of?: (l: TimedLoad) => number;
  about?: string;
};

// Static, so the cards and their hover survive each poll.
const CHARTS: ReadonlyArray<ChartDef> = [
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

function Chart(props: ChartDef & { load: TimedLoad }): JSX.Element {
  const values = (): Array<number | null> => props.values(props.load);
  const max = (): number => props.max(props.load);
  const kept = (): number => props.load.kept;
  const span = (): number => Math.round((kept() * props.load.interval_s) / 60);
  const shape = () => paths(values(), kept(), max());
  const last = (): number | null | undefined => values().at(-1);
  const [slot, setSlot] = createSignal<number | null>(null);
  const move = (e: PointerEvent & { currentTarget: HTMLDivElement }): void => {
    const r = e.currentTarget.getBoundingClientRect();
    if (r.width) {
      setSlot(Math.max(0, Math.min(kept() - 1, Math.round(((e.clientX - r.left) / r.width) * (kept() - 1)))));
    }
  };
  // The hovered sample, or nothing where the history has not reached yet.
  const hover = () => {
    const s = slot();
    const i = (s ?? 0) - (kept() - values().length);
    const v = values()[i];
    if (s === null || v === null || v === undefined) {
      return null;
    }
    const x = (s / (kept() - 1)) * 100;
    const left = x < 50;
    return {
      x: `${x}%`,
      y: `${(1 - Math.min(v, max()) / max()) * 100}%`,
      // The tip opens to the side with more room.
      tip: { [left ? "left" : "right"]: `calc(${left ? x : 100 - x}% + 8px)` },
      time: clock(props.load.at - (values().length - 1 - i) * props.load.interval_s * 1000),
      value: `${num(v)} ${props.unit}`,
    };
  };
  return (
    <section class={["card", "load-card", props.kind]} aria-label={props.title} title={props.about}>
      <div class="load-head">
        <h2>{props.title}</h2>
        <Show when={last() !== null && last() !== undefined}>
          <b>{num(last() ?? 0)}</b>
          <Show when={props.of?.(props.load)}>{(total) => <span class="of">/ {num(total())}</span>}</Show>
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
          <Show when={!values().some((v) => v !== null)}>
            <p class="hint load-empty">нет данных</p>
          </Show>
          <Show when={hover()}>
            {(h) => (
              <>
                <div class="cursor" style={{ left: h().x }} />
                <div class="point" style={{ left: h().x, top: h().y }} />
                <div class="tip" style={h().tip}>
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
          <span>−{num(span() / 2)}м</span>
          <span>сейчас</span>
        </div>
      </div>
    </section>
  );
}

export function LoadCharts(): JSX.Element {
  const [load, setLoad] = createSignal<TimedLoad | null>(null);
  // Errors show up through the rest of the page; a missed poll just leaves a gap.
  const poll = (): void => {
    void apiJson<LoadResponse>("/api/load").then(
      (l) => setLoad({ ...l, at: Date.now() }),
      () => {},
    );
  };
  onSettled(() => {
    poll();
    const timer = setInterval(poll, POLL_MS);
    return () => clearInterval(timer);
  });

  return (
    <Show when={load()}>
      {(current) => (
        <div class="load-row">
          <For each={CHARTS}>{(c) => <Chart {...c} load={current()} />}</For>
        </div>
      )}
    </Show>
  );
}
