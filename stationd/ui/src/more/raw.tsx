import type { JSX } from "@solidjs/web";
import { createSignal } from "solid-js";
import { errorBody, errorMessage, parseJson } from "../api.ts";
import { CodeArea, SaveBar } from "../fields.tsx";
import { createDraft, patch, saved } from "../state.ts";
import type { JsonValue } from "../types.ts";
import { isObject } from "../util.ts";

const asText = (v: unknown): string => JSON.stringify(v, null, 2);

export function Raw(): JSX.Element {
  const draft = createDraft(() => ({ text: asText(saved()?.config ?? {}) }));
  const [error, setError] = createSignal("");
  const save = async (): Promise<void> => {
    setError("");
    try {
      const config = parseJson<JsonValue>(draft.value().text.trim() || "{}");
      if (!isObject(config)) {
        throw new Error("Нужен объект в фигурных скобках");
      }
      await patch(config, { replace: true });
    } catch (error) {
      const { path } = errorBody(error);
      setError(path ? `${path}: ${errorMessage(error)}` : errorMessage(error));
      throw new Error("Не сохранено: настройки остались прежними.", { cause: error });
    }
  };
  return (
    <>
      <p class="hint">Здесь только то, что отличается от стандартного. Ключей тут нет. Адрес панели меняется только на колонке.</p>
      <CodeArea label="config.json" rows={24} value={draft.value().text} error={error()} onValue={(text) => draft.set({ text })} />
      <details class="more">
        <summary>Стандартные значения</summary>
        <pre class="raw">{asText(saved()?.defaults ?? {})}</pre>
      </details>
      <SaveBar draft={draft} onSave={save} />
    </>
  );
}
