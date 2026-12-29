import type { JSX } from "@solidjs/web";
import { Area, SaveBar } from "../fields.tsx";
import { cfg, createDraft, patch, saved } from "../state.ts";

const standard = (): string => String(saved()?.defaults.prompt ?? "");

export function Character(): JSX.Element {
  const draft = createDraft(() => ({ prompt: cfg().prompt }));
  // An empty text and the standard one are both «по умолчанию»: the key leaves the config.
  const save = (): Promise<void> => {
    const prompt = draft.value().prompt.trim();
    return patch({ prompt: prompt && prompt !== standard().trim() ? prompt : null });
  };
  return (
    <>
      <p class="hint">Так своя модель понимает, кто она и как говорить. Алисы это не касается.</p>
      <section class="card">
        <Area label="Что сказать модели о себе" rows={14} value={draft.value().prompt} onValue={(prompt) => draft.set({ prompt })} />
        <button type="button" class="add" disabled={draft.value().prompt === standard()} onClick={() => draft.set({ prompt: standard() })}>
          Вернуть стандартный текст
        </button>
      </section>
      <SaveBar draft={draft} onSave={save} />
    </>
  );
}
