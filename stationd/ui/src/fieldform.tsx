import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";
import { apiJson } from "./api.ts";
import type { ComboItem } from "./combo.tsx";
import { Combo, createModelList, ModelCombo } from "./combo.tsx";
import { Check, ListEditor, Num, Pairs, Select, SortableList, Text } from "./fields.tsx";
import { models } from "./state.ts";
import type { Choice, Field, JsonObject, JsonValue } from "./types.ts";
import { isObject, isStringMap, isStrings } from "./util.ts";

const SHORT_LIST = 8;

type FieldFormProps = {
  /** The integration whose scripts list the choices. */
  id: string;
  fields: ReadonlyArray<Field>;
  values: JsonObject;
  /** Secrets typed now; a saved one is only known to exist. */
  secrets: Record<string, string>;
  has: Record<string, boolean>;
  onValue: (key: string, value: JsonValue | undefined) => void;
  onSecret: (key: string, value: string) => void;
};

const text = (v: JsonValue | undefined): string => (typeof v === "string" ? v : typeof v === "number" ? String(v) : "");
const keyOf = (v: JsonValue): string => (typeof v === "string" ? v : JSON.stringify(v));
const asItem = (c: Choice): ComboItem => ({ value: keyOf(c.value), title: c.title, hint: c.hint });

/** The settings form of an integration, drawn from its field list. What it works without is folded below what it needs. */
export function FieldForm(props: FieldFormProps): JSX.Element {
  const later = (f: Field): boolean => props.fields.some((x) => x.required) && !f.required && f.type !== "secret";
  const rest = (): Array<Field> => props.fields.filter(later);
  return (
    <>
      <Fields {...props} fields={props.fields.filter((f) => !later(f))} />
      <Show when={rest().length > 0}>
        <details class="more">
          <summary>Ещё настройки</summary>
          <Fields {...props} fields={rest()} />
        </details>
      </Show>
    </>
  );
}

function Fields(props: FieldFormProps): JSX.Element {
  return (
    <div class="stack">
      <For each={props.fields} keyed={(f) => f.key}>
        {(f) => (
          <div class="stack tight">
            <FieldInput form={props} field={f()} />
            <Show when={f().help}>
              <small class="hint">{f().help}</small>
            </Show>
          </div>
        )}
      </For>
    </div>
  );
}

function FieldInput(props: { form: FieldFormProps; field: Field }): JSX.Element {
  const f = (): Field => props.field;
  const is = (...types: ReadonlyArray<Field["type"]>): boolean => types.includes(f().type);
  const value = (): JsonValue | undefined => props.form.values[f().key] ?? f().default;
  const set = (v: JsonValue | undefined): void => props.form.onValue(f().key, v);
  const label = (): string => f().title;

  // The values behind the last answer, by the key the dropdown uses.
  const seen = new Map<string, JsonValue>();
  const remember = (choices: ReadonlyArray<Choice>): Array<ComboItem> => {
    for (const c of choices) {
      seen.set(keyOf(c.value), c.value);
    }
    return choices.map(asItem);
  };
  const search = async (query: string): Promise<Array<ComboItem>> => {
    const { options } = await apiJson<{ options: Array<Choice> }>("/api/integrations/options", {
      id: props.form.id,
      field: f().key,
      query,
      values: props.form.values,
      secrets: props.form.secrets,
    });
    return remember(options);
  };
  const dynamic = (): boolean => Boolean(f().options_from) || is("place");
  const items = (): Array<ComboItem> => remember(f().options ?? []);
  const titleOf = (v: string): string => items().find((x) => x.value === v)?.title ?? v;
  const place = (): string => {
    const v = value();
    return isObject(v) ? text(v.name) : "";
  };
  const chosen = (): Array<string> => {
    const v = value();
    return isStrings(v) ? v : [];
  };

  return (
    <Switch
      fallback={
        <Text label={label()} type={f().type === "time" ? "time" : "text"} value={text(value())} onValue={(v) => set(v || undefined)} />
      }
    >
      <Match when={is("url")}>
        <Text label={label()} type="url" placeholder="http://" value={text(value())} onValue={(v) => set(v.trim() || undefined)} />
      </Match>
      <Match when={is("secret")}>
        <Text
          label={label()}
          type="password"
          placeholder={props.form.has[f().key] ? "Сохранён. Введите новый, чтобы заменить" : ""}
          value={props.form.secrets[f().key] ?? ""}
          onValue={(v) => props.form.onSecret(f().key, v)}
        />
      </Match>
      <Match when={is("number")}>
        <Num label={label()} min={f().min} max={f().max} value={value() === undefined ? undefined : Number(value())} onValue={set} />
      </Match>
      <Match when={is("bool")}>
        <Check label={label()} value={value() === true} onValue={(on) => set(on)} />
      </Match>
      <Match when={is("choice") && !dynamic() && items().length <= SHORT_LIST}>
        <Select
          label={label()}
          empty={f().required ? undefined : "Не выбрано"}
          options={items().map((x) => x.value)}
          labels={Object.fromEntries(items().map((x) => [x.value, x.title]))}
          value={text(value())}
          onValue={(v) => set(v || undefined)}
        />
      </Match>
      <Match when={is("choice", "place")}>
        <Combo
          label={label()}
          placeholder={is("place") ? "Начните вводить город" : undefined}
          value={is("place") ? place() : text(value())}
          items={dynamic() ? undefined : items()}
          search={dynamic() ? search : undefined}
          onValue={(v) => set(seen.get(v) ?? v)}
        />
      </Match>
      <Match when={is("multi")}>
        <div class="f" role="group" aria-label={label()}>
          <span>{label()}</span>
          <SortableList items={chosen()} title={titleOf} last={chosen().length === 0 && "Пока ничего не выбрано"} onChange={set} />
          <Show when={dynamic() || items().some((x) => !chosen().includes(x.value))}>
            <Combo
              class="bare"
              label={`${label()}: добавить`}
              placeholder="Добавить"
              value=""
              items={dynamic() ? undefined : items().filter((x) => !chosen().includes(x.value))}
              search={dynamic() ? search : undefined}
              onValue={(v) => set([...chosen().filter((x) => x !== v), v])}
            />
          </Show>
        </div>
      </Match>
      <Match when={is("list")}>
        <ListEditor label={label()} value={chosen()} onValue={set} />
      </Match>
      <Match when={is("map")}>
        <Pairs label={label()} value={mapOf(value())} onValue={(v) => set(v ?? {})} />
      </Match>
      <Match when={is("model")}>
        <ModelField label={label()} value={value()} onValue={set} />
      </Match>
    </Switch>
  );
}

const mapOf = (v: JsonValue | undefined): Record<string, string> => (isStringMap(v) ? v : {});

function ModelField(props: { label: string; value: JsonValue | undefined; onValue: (v: JsonValue | undefined) => void }): JSX.Element {
  const part = (key: "provider" | "model"): string => (isObject(props.value) ? text(props.value[key]) : "");
  const list = createModelList(() => ({ provider: part("provider"), stage: "models" }));
  return (
    <div class="grid" role="group" aria-label={props.label}>
      <Combo
        label={`${props.label}: чья`}
        value={part("provider")}
        items={(models()?.providers ?? []).map((p) => ({ value: p.id, title: p.title }))}
        onValue={(provider) => props.onValue({ provider, model: "" })}
      />
      <Show when={part("provider")}>
        <ModelCombo list={list} value={part("model")} onValue={(m) => props.onValue({ provider: part("provider"), model: m.id })} />
      </Show>
    </div>
  );
}

/** Whether every required field has something in it. */
export const isFilled = (fields: ReadonlyArray<Field>, values: JsonObject, has: (key: string) => boolean): boolean =>
  fields.every((f) => !f.required || (f.type === "secret" ? has(f.key) : (values[f.key] ?? f.default ?? "") !== ""));
