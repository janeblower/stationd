import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";
import { say } from "./dialog.jsx";
import { Check, More, Num, Pick } from "./fields.jsx";
import { cfg, edit, prune, setPath } from "./state.js";

const MODES = ["off", "log", "on"];
const MODE_LABELS = { off: "Выключено", log: "Только в журнал", on: "Включено" };
const FEATURES = [
  ["whisper", "Распознавать шёпот", "log", "Ответ шёпотом, когда пользователь шепчет."],
  ["filter", "Отсекать ложные срабатывания", "log", "Слишком короткая, тихая или беззвучная фраза заканчивается молча вместо «не поняла»."],
  ["noise", "Учитывать шум", "on", "В шуме — просьба к модели ответить короче; неуверенное распознавание — переспросить."],
  ["rate", "Подстраиваться под темп", "on", "Скорость речи ответа следует за темпом пользователя (0,9–1,15), быстрым — короче."],
];
const THRESHOLDS = [
  ["whisper_voiced_pct", "Шёпот: звонких кадров меньше, %", "20"],
  ["whisper_tilt_db", "Шёпот: наклон спектра выше обычного на, дБ", "8"],
  ["min_dur_ms", "Ложное: короче, мс", "300"],
  ["min_speech_ms", "Ложное: речи меньше, мс", "150"],
  ["min_voiced_pct", "Ложное: звонких кадров меньше, %", "1"],
  ["max_noise_db", "Шумно: шум громче, дБFS", "-45"],
  ["min_snr_db", "Шумно: сигнал/шум меньше, дБ", "10"],
  ["fast_rate", "Быстро: темп выше обычного в, раз", "1.25"],
  ["whisper_gain_percent", "Громкость шёпота, %", "70"],
];
const COLUMNS = [
  ["at", "Время"],
  ["dur_ms", "Длит., мс"],
  ["speech_ms", "Речь, мс"],
  ["voiced_pct", "Звонких, %"],
  ["tilt_db", "Наклон, дБ"],
  ["noise_db", "Шум, дБFS"],
  ["snr_db", "С/Ш, дБ"],
  ["rate", "Слогов/с"],
  ["took_ms", "Счёт, мс"],
];
const round = (v) => (typeof v === "number" ? (Number.isInteger(v) ? v : v.toFixed(1)) : v ?? "—");

/** The «Голос пользователя» settings: each feature's mode, thresholds, calibration and the latest measurements. */
export function UserVoice() {
  const [status, setStatus] = createSignal(null);
  const load = async () => {
    try {
      setStatus(await (await api("/api/voice")).json());
    } catch (e) {
      say({ bad: true, text: e.message });
    }
  };
  onSettled(() => {
    load();
  });
  const value = (key) => cfg.user_voice?.[key];
  const set = (key, v) =>
    edit((c) => {
      setPath(c, `user_voice.${key}`, v);
      prune(c, `user_voice.${key}`);
    });
  const medians = () => status()?.medians ?? {};

  return (
    <details class="group" open>
      <summary>Голос пользователя</summary>
      <div class="pad">
        <p class="hint">Как stationd учитывает шёпот, шум и темп речи пользователя.</p>
        <More>
          stationd меряет каждую фразу: длительность, долю звонких кадров, наклон спектра, шум до и после речи и темп.
          Шёпот и темп сравниваются с обычной речью этого пользователя (медиана последних фраз). Пока пороги не
          откалиброваны, шёпот и отсев ложных срабатываний только пишутся в журнал. Голосовые команды «говори шёпотом» и
          «выключи шёпот» работают сразу.
        </More>
      </div>
      <For each={FEATURES}>
        {([key, label, fallback, help]) => (
          <div class="row">
            <div class="about">
              <b>{label}</b>
              <span class="hint">{help}</span>
            </div>
            <div class="editor">
              <Pick
                class="bare"
                label={label}
                options={MODES}
                labels={MODE_LABELS}
                value={value(key) ?? fallback}
                onValue={(v) => set(key, v === fallback ? undefined : v)}
              />
            </div>
          </div>
        )}
      </For>
      <div class="pad">
      <Check
        label="Шептать всю ночь, пока включён ночной режим"
        value={!!value("whisper_at_night")}
        onValue={(on) => set("whisper_at_night", on || undefined)}
      />
      <details class="sub">
        <summary>Пороги</summary>
        <div class="grid">
          <For each={THRESHOLDS}>
            {([key, label, placeholder]) => (
              <Num label={label} placeholder={placeholder} value={value(key)} onValue={(v) => set(key, v)} />
            )}
          </For>
        </div>
      </details>
      <div class="bar">
        <Check
          label="Запись для калибровки"
          value={!!value("calibration")}
          onValue={(on) => set("calibration", on || undefined)}
        />
        <Check
          label="Сохранять звук последних 30 фраз"
          value={!!value("save_audio")}
          disabled={!value("calibration")}
          onValue={(on) => set("save_audio", on || undefined)}
        />
      </div>
      <div class="bar">
        <span class="hint grow">
          <Show when={status()} fallback="Измерений ещё нет.">
            Обычная речь: наклон {round(medians().tilt_db)} дБ, темп {round(medians().rate)} слогов/с по{" "}
            {medians().samples ?? 0} фразам{medians().samples < 5 ? " (нужно хотя бы 5)" : ""}. Режим шёпота голосом:{" "}
            {status().whisper_mode ? "включён" : "выключен"}.
          </Show>
        </span>
        <button onClick={load}>Обновить</button>
      </div>
      <Show when={status()?.recent?.length}>
        <div class="scroll">
          <table class="measure">
            <thead>
              <tr>
                <For each={COLUMNS}>{([, title]) => <th>{title}</th>}</For>
                <th>Вывод</th>
              </tr>
            </thead>
            <tbody>
              <For each={status().recent}>
                {(r) => (
                  <tr title={r.request_id}>
                    <For each={COLUMNS}>{([key]) => <td>{round(r[key])}</td>}</For>
                    <td>{r.notes.join(", ") || "—"}</td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </div>
      </Show>
      </div>
    </details>
  );
}
