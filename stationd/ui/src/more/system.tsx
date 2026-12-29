import type { JSX } from "@solidjs/web";
import { createSignal, For, Show } from "solid-js";
import { api, setSignedIn } from "../api.ts";
import type { ComboItem } from "../combo.tsx";
import { Combo } from "../combo.tsx";
import { Check, SaveBar, Select, Text } from "../fields.tsx";
import { LoadCharts } from "../load.tsx";
import { applyNow, cfg, createDraft, guard, home, patch } from "../state.ts";
import { setTheme, theme, THEME_NAMES, THEMES } from "../theme.ts";
import type { Config } from "../types.ts";

const BROWSER_ZONE = Intl.DateTimeFormat().resolvedOptions().timeZone;
// The names of the calibration files on the speaker.
const COLORS = ["beige", "green", "pink", "purple", "red", "yellow"] as const;
const COLOR_NAMES = { beige: "Бежевый", green: "Зелёный", pink: "Розовый", purple: "Фиолетовый", red: "Красный", yellow: "Жёлтый" };

// The words the speaker has models for.
const WORDS = [
  ["alisa", "Алиса"],
  ["yandex", "Яндекс"],
] as const;

/** Its Russian name and offset, as «Красноярск, GMT+7»: the names of the zones themselves are English. */
const about = (timeZone: string): string =>
  (["long", "shortOffset"] as const)
    .map((timeZoneName) => {
      const parts = new Intl.DateTimeFormat("ru", { timeZone, timeZoneName }).formatToParts();
      return parts.find((p) => p.type === "timeZoneName")?.value.replace(/, [^,]*время$/, "");
    })
    .join(", ");

const logout = (): Promise<boolean> =>
  guard(async () => {
    await api("/api/logout", {});
    setSignedIn(false);
  });

export function System(): JSX.Element {
  const draft = createDraft<Config["speaker"]>(() => cfg().speaker);
  const [zones, setZones] = createSignal<Array<ComboItem>>([]);
  const all = (): Array<ComboItem> => [{ value: "", title: "Как у Яндекса, без него московский" }, ...zones()];
  const set = (part: Partial<Config["speaker"]>): void => draft.set({ ...draft.value(), ...part });
  return (
    <>
      <section class="card">
        <h2>Часы</h2>
        <Combo
          label="Часовой пояс"
          value={cfg().timezone ?? ""}
          items={all()}
          onOpen={() =>
            zones().length > 0 || setZones(Intl.supportedValuesOf("timeZone").map((z) => ({ value: z, title: z, hint: about(z) })))
          }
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
        <div class="f" role="group" aria-label="На какие слова откликаться">
          <span>На какие слова откликаться</span>
          <For each={WORDS}>
            {([word, title]) => (
              <Check
                label={title}
                value={draft.value().wake.includes(word)}
                onValue={(on) => set({ wake: [...draft.value().wake.filter((w) => w !== word), ...(on ? [word] : [])] })}
              />
            )}
          </For>
          <Show when={draft.value().wake.length === 0}>
            <small class="hint">Без слов колонка слушает только по кнопке.</small>
          </Show>
        </div>
        <div class="grid">
          <Select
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
        <Select label="Тема" options={THEMES} labels={THEME_NAMES} value={theme()} onValue={(t) => setTheme(t || "system")} />
        <Show when={home()?.fingerprint}>
          {(print) => (
            <div class="f">
              <span>Отпечаток сертификата. Он должен совпадать с тем, что показывает браузер</span>
              <code>{print()}</code>
            </div>
          )}
        </Show>
        <button type="button" class="add" onClick={() => void logout()}>
          Выйти
        </button>
      </section>
      <LoadCharts />
      <SaveBar draft={draft} onSave={() => patch({ speaker: { ...draft.value() } })} />
    </>
  );
}
