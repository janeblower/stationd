import { createSignal, For, Show, onSettled } from "solid-js";
import { api } from "./api.js";
import { say } from "./dialog.jsx";
import { Check, More, Num, Pick } from "./fields.jsx";
import { cfg, edit, prune, setPath } from "./state.js";

const MODES = ["off", "log", "on"];
const MODE_LABELS = { off: "Выключено", log: "Только в журнал", on: "Включено" };
const FEATURES = [
  ["whisper", "Шёпот", "log", "шепчут — отвечаем шёпотом"],
  ["filter", "Ложные срабатывания", "log", "короткая или тихая фраза — молчим, без «не поняла»"],
  ["noise", "Шум", "on", "шумно — отвечаем короче, неуверенно — переспрашиваем"],
  ["rate", "Темп", "on", "темп ответа следует за темпом речи, 0,9–1,15"],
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
    <section class="card">
      <div>
        <h2>Голос пользователя</h2>
        <p class="hint">шёпот, шум и темп речи</p>
      </div>
      <div class="grid">
        <For each={FEATURES}>
          {([key, label, fallback, help]) => (
            <div class="f">
              <Pick label={label} options={MODES} labels={MODE_LABELS} value={value(key) ?? fallback} onValue={(v) => set(key, v === fallback ? undefined : v)} />
              <span class="hint">{help}</span>
            </div>
          )}
        </For>
      </div>
      <Check
        label="Шептать всю ночь в ночном режиме"
        value={!!value("whisper_at_night")}
        onValue={(on) => set("whisper_at_night", on || undefined)}
      />
      <More>
        Каждая фраза измеряется: длительность, доля звонких кадров, наклон спектра, шум и темп. Шёпот и темп сравниваются с
        обычной речью этого пользователя (медиана последних фраз). Пока пороги не откалиброваны, шёпот и отсев только пишутся в
        журнал. Команды «говори шёпотом» и «выключи шёпот» работают сразу.
      </More>
      <details class="sub">
        <summary>Пороги</summary>
        <div class="grid">
          <For each={THRESHOLDS}>
            {([key, label, placeholder]) => <Num label={label} placeholder={placeholder} value={value(key)} onValue={(v) => set(key, v)} />}
          </For>
        </div>
      </details>
      <div class="bar">
        <Check label="Запись для калибровки" value={!!value("calibration")} onValue={(on) => set("calibration", on || undefined)} />
        <Check
          label="Хранить звук 30 последних фраз"
          value={!!value("save_audio")}
          disabled={!value("calibration")}
          onValue={(on) => set("save_audio", on || undefined)}
        />
      </div>
      <div class="bar">
        <span class="hint grow">
          <Show when={status()} fallback="Измерений ещё нет.">
            Обычная речь: наклон {round(medians().tilt_db)} дБ, темп {round(medians().rate)} слогов/с · {medians().samples ?? 0} фраз
            {medians().samples < 5 ? " (нужно от 5)" : ""} · шёпот голосом {status().whisper_mode ? "включён" : "выключен"}
          </Show>
        </span>
        <button onClick={load}>Обновить</button>
      </div>
      <Show when={status()?.recent?.length}>
        <div class="scroll">
          <table class="t measure">
            <thead>
              <tr>
                <For each={COLUMNS}>{([, title]) => <th scope="col">{title}</th>}</For>
                <th scope="col">Вывод</th>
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
    </section>
  );
}
