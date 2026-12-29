import type { JSX } from "@solidjs/web";
import { createSignal, Show } from "solid-js";
import { api, setSignedIn } from "../api.ts";
import { Combo } from "../combo.tsx";
import { Check, ListEditor, Pick, SaveBar, Text } from "../fields.tsx";
import { LoadCharts } from "../load.tsx";
import { applyNow, cfg, createDraft, guard, home, patch } from "../state.ts";
import { setTheme, theme, THEME_NAMES, THEMES } from "../theme.ts";
import type { Config } from "../types.ts";

const BROWSER_ZONE = Intl.DateTimeFormat().resolvedOptions().timeZone;
// The names of the calibration files on the speaker.
const COLORS = ["beige", "green", "pink", "purple", "red", "yellow"] as const;
const COLOR_NAMES = { beige: "Бежевый", green: "Зелёный", pink: "Розовый", purple: "Фиолетовый", red: "Красный", yellow: "Жёлтый" };

const zones = (): Array<{ value: string; title: string }> => [
  { value: "", title: "Как у Яндекса" },
  ...Intl.supportedValuesOf("timeZone").map((z) => ({ value: z, title: z.replaceAll("_", " ") })),
];

export function System(): JSX.Element {
  const draft = createDraft<Config["speaker"]>(() => cfg().speaker);
  const [busy, setBusy] = createSignal(false);
  const set = (part: Partial<Config["speaker"]>): void => draft.set({ ...draft.value(), ...part });
  const logout = async (): Promise<void> => {
    setBusy(true);
    await guard(async () => {
      await api("/api/logout", {});
      setSignedIn(false);
    });
    setBusy(false);
  };
  return (
    <>
      <LoadCharts />
      <section class="card">
        <h2>Часы</h2>
        <Combo
          label="Часовой пояс"
          value={cfg().timezone ?? ""}
          shown="Как у Яндекса"
          items={zones()}
          onValue={(z) => void applyNow({ timezone: z || null }, z ? `Часовой пояс: ${z}.` : "Часовой пояс берётся у Яндекса.")}
        />
        <Show when={cfg().timezone !== BROWSER_ZONE}>
          <button type="button" class="add" onClick={() => void applyNow({ timezone: BROWSER_ZONE }, `Часовой пояс: ${BROWSER_ZONE}.`)}>
            Как на этом устройстве: {BROWSER_ZONE}
          </button>
        </Show>
      </section>
      <section class="card">
        <h2>Колонка</h2>
        <ListEditor
          label="Слова активации"
          placeholder="alisa"
          add="Ещё слово"
          value={draft.value().wake}
          onValue={(wake) => set({ wake: wake ?? [] })}
        />
        <div class="grid">
          <Pick
            label="Цвет корпуса, только для Станции Лайт"
            empty="Не задан"
            options={COLORS}
            labels={COLOR_NAMES}
            value={COLORS.find((c) => c === draft.value().led_color)}
            onValue={(c) => set({ led_color: c || null })}
          />
          <Text
            label="Страна для Wi-Fi"
            help="Две буквы: от неё зависят разрешённые каналы."
            error={!/^[A-Z]{2}$/.test(draft.value().wifi_country) && "Две латинские буквы"}
            value={draft.value().wifi_country}
            onValue={(v) => set({ wifi_country: v.trim().toUpperCase() })}
          />
        </div>
        <Check
          label="Хранить записи фраз на колонке, до 1 ГБ, чтобы улучшать распознавание"
          value={cfg().record_phrases}
          onValue={(on) => applyNow({ record_phrases: on }, on ? "Фразы теперь записываются." : "Фразы больше не записываются.")}
        />
      </section>
      <section class="card">
        <h2>Панель</h2>
        <Pick label="Тема" options={THEMES} labels={THEME_NAMES} value={theme()} onValue={setTheme} />
        <Show when={home()?.fingerprint}>
          {(print) => (
            <div class="f">
              <span>Отпечаток сертификата. Он должен совпадать с тем, что показывает браузер</span>
              <code>{print()}</code>
            </div>
          )}
        </Show>
        <button type="button" class="add" disabled={busy()} onClick={() => void logout()}>
          Выйти
        </button>
      </section>
      <SaveBar draft={draft} onSave={() => patch({ speaker: { ...draft.value() } })} />
    </>
  );
}
