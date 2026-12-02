import { createSignal, For, onSettled } from "solid-js";
import { api } from "./api.js";

const POLL_MS = 3000;

export function Log() {
  const [lines, setLines] = createSignal([]);
  const [query, setQuery] = createSignal("");
  const [paused, setPaused] = createSignal(false);
  const [state, setState] = createSignal("Загружаем журнал…");
  let box;

  const load = async () => {
    if (paused() || document.hidden) return;
    try {
      const { log } = await (await api("/api/log")).json();
      const atEnd = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
      setLines(log);
      setState(`Обновлено в ${new Date().toLocaleTimeString("ru-RU")}. Новые строки появляются сами.`);
      // The new lines reach the DOM only after this tick.
      if (atEnd) requestAnimationFrame(() => (box.scrollTop = box.scrollHeight));
    } catch (e) {
      setState(`${e.message}. Панель попробует снова.`);
    }
  };
  onSettled(() => {
    load();
    const timer = setInterval(load, POLL_MS);
    return () => clearInterval(timer);
  });

  const shown = () => {
    const q = query().trim().toLocaleLowerCase("ru-RU");
    return q ? lines().filter((l) => l.toLocaleLowerCase("ru-RU").includes(q)) : lines();
  };
  const download = () => {
    const url = URL.createObjectURL(new Blob([lines().join("\n") + "\n"], { type: "text/plain" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `stationd-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, "-")}.txt`;
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <section>
      <div class="bar">
        <input
          type="search"
          class="grow"
          placeholder="Найти событие, ошибку или фразу"
          value={query()}
          onInput={(e) => setQuery(e.currentTarget.value)}
        />
        <button aria-pressed={paused()} onClick={() => setPaused(!paused())}>
          {paused() ? "Продолжить обновление" : "Приостановить"}
        </button>
        <button onClick={download}>Скачать .txt</button>
      </div>
      <p class="hint" role="status">
        {paused() ? "Обновление приостановлено." : state()}
      </p>
      <div class="log" ref={box} tabindex="0" aria-label="Журнал stationd">
        <For each={shown()} fallback={<p class="hint">{lines().length ? "Ничего не найдено." : "Строк пока нет."}</p>}>
          {(l) => <div>{l}</div>}
        </For>
      </div>
      <p class="hint">Здесь последние строки с запуска stationd; полный журнал остаётся на колонке.</p>
    </section>
  );
}
