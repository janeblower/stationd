import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";

const POLL_MS = 2000;
const W = 300;
const H = 60;

const num = (n) => n.toLocaleString("ru-RU", { maximumFractionDigits: 1 });
const peak = (values) => Math.max(0, ...values.filter((v) => v != null));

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

function Chart(props) {
  const shape = () => paths(props.values, props.kept, props.max);
  const last = () => props.values.at(-1);
  return (
    <section class={["card", "load-card", props.kind]} aria-label={props.title} title={props.about}>
      <div class="load-head">
        <h2>{props.title}</h2>
        <Show when={last() != null}>
          <b>{num(last())}</b>
          <span class="hint">{props.unit}</span>
        </Show>
      </div>
      <Show when={props.values.some((v) => v != null)} fallback={<p class="hint load-empty">нет данных</p>}>
        <svg class="spark" viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden="true">
          <path class="area" d={shape().area} />
          <path class="line" d={shape().line} />
        </svg>
      </Show>
      <div class="hint small">{props.foot}</div>
    </section>
  );
}

export function LoadCharts() {
  const [load, setLoad] = createSignal(null);
  // Errors show up through the rest of the page; a missed poll just leaves a gap.
  const poll = () =>
    api("/api/load")
      .then((r) => r.json())
      .then(setLoad, () => {});
  onSettled(() => {
    poll();
    const timer = setInterval(poll, POLL_MS);
    return () => clearInterval(timer);
  });

  const span = () => `${Math.round((load().kept * load().interval_s) / 60)} мин`;
  const charts = () => {
    const l = load();
    const totalMb = l.mem_total_kb && Math.round(l.mem_total_kb / 1024);
    const ram = l.ram.at(-1);
    return [
      {
        kind: "cpu",
        title: "Процессор",
        unit: "%",
        values: l.cpu,
        max: 100,
        foot: `все ядра · пик за ${span()}: ${num(peak(l.cpu))}%`,
      },
      {
        kind: "ram",
        title: "Память",
        unit: "%",
        values: l.ram,
        max: 100,
        foot: totalMb && ram != null ? `занято ${Math.round((ram / 100) * totalMb)} из ${totalMb} МБ` : "",
      },
      {
        kind: "npu",
        title: "NPU",
        unit: "запусков/с",
        values: l.npu,
        max: Math.max(4, Math.ceil(peak(l.npu))),
        foot: `запуски нейросетей · пик за ${span()}: ${num(peak(l.npu))}/с`,
        about:
          "Прерывания galcore: одно на запуск сети. Распознавание речи — 2–3 запуска в секунду по ~75 мс, " +
          "проверка слова-активатора — ~8 мс. Загрузку драйвера не показываем: она не падает в простое.",
      },
    ];
  };

  return (
    <Show when={load()}>
      <div class="load-row">
        <For each={charts()}>{(c) => <Chart {...c} kept={load().kept} />}</For>
      </div>
    </Show>
  );
}
