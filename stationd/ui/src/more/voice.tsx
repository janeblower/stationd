import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";
import { Check, ListEditor, SaveBar, Text } from "../fields.tsx";
import { cfg, createDraft, patch } from "../state.ts";
import type { Config, FillerKind } from "../types.ts";

const KINDS: ReadonlyArray<readonly [FillerKind, string]> = [
  ["search", "Пока ищет"],
  ["music", "Пока включает музыку"],
  ["action", "Пока что-то делает"],
  ["generic", "В остальных случаях"],
];

type Voice = { alice: string } & Pick<Config, "user_voice" | "fillers">;

export function VoicePage(): JSX.Element {
  const draft = createDraft<Voice>(() => ({ alice: cfg().alice.voice, user_voice: cfg().user_voice, fillers: cfg().fillers }));
  const v = (): Voice => draft.value();
  const set = (part: Partial<Voice>): void => draft.set({ ...v(), ...part });
  const own = (part: Partial<Voice["user_voice"]>): void => set({ user_voice: { ...v().user_voice, ...part } });
  const save = (): Promise<void> =>
    patch({ alice: { voice: v().alice.trim() || null }, user_voice: v().user_voice, fillers: { ...v().fillers } });
  return (
    <>
      <section class="card">
        <h2>Подстраиваться под говорящего</h2>
        <Check label="Шёпотом отвечать на шёпот" value={v().user_voice.whisper} onValue={(whisper) => own({ whisper })} />
        <Check label="В шуме отвечать короче и переспрашивать" value={v().user_voice.noise} onValue={(noise) => own({ noise })} />
        <Check label="Говорить в том же темпе" value={v().user_voice.tempo} onValue={(tempo) => own({ tempo })} />
      </section>
      <section class="card">
        <h2>Фразы, пока ответ готовится</h2>
        <Check
          label="Говорить их, если своя модель думает долго"
          value={v().fillers.enabled}
          onValue={(enabled) => set({ fillers: { ...v().fillers, enabled } })}
        />
        <Show when={v().fillers.enabled}>
          <For each={KINDS}>
            {([kind, title]) => (
              <ListEditor
                label={title}
                add="Своя фраза"
                value={v().fillers.phrases?.[kind]}
                onValue={(list) => set({ fillers: { ...v().fillers, phrases: { ...v().fillers.phrases, [kind]: list } } })}
              />
            )}
          </For>
        </Show>
      </section>
      <section class="card">
        <h2>Голос Алисы для своей модели</h2>
        <Text label="Голос" help="Им говорит своя модель, пока других голосов нет." value={v().alice} onValue={(alice) => set({ alice })} />
      </section>
      <SaveBar draft={draft} onSave={save} />
    </>
  );
}
