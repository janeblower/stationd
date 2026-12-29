import type { JSX } from "@solidjs/web";
import { For, onSettled, Show } from "solid-js";
import { Combo, createModelList, ModelCombo } from "../combo.tsx";
import { Check, JsonField, SaveBar, SortableList, Text } from "../fields.tsx";
import { providerTitle, withModel } from "../models.tsx";
import { cfg, createDraft, guard, loadModels, loadSkills, models, patch, skills } from "../state.ts";
import type { ModelRoute, RouteInfo, Rule } from "../types.ts";

type Router = { models: Array<ModelRoute> | null; rules: Array<Rule>; alice_first: Array<string> };

const ruleText = (r: Rule): string => (r.tool ? `${r.match} → ${r.tool}` : r.match);
/** Several folders may have a part of one route. */
function routes(): Array<RouteInfo> {
  const byId = new Map<string, RouteInfo>();
  for (const r of skills()?.routes ?? []) {
    const was = byId.get(r.id);
    byId.set(r.id, was ? { ...was, rules: [...was.rules, ...r.rules] } : r);
  }
  return [...byId.values()];
}

const save = (router: Router): Promise<void> => {
  // An empty expression is found in every phrase.
  if (router.rules.some((r) => !r.match.trim())) {
    throw new Error("В правиле не написано, что сказано. Допишите или уберите его.");
  }
  return patch({ router: { ...router } });
};

const tools = (): Array<string> => (skills()?.integrations ?? []).flatMap((i) => i.tools.map((t) => t.name));

export function Routes(): JSX.Element {
  const draft = createDraft<Router>(() => cfg().router);
  onSettled(() => {
    void guard(async () => {
      await Promise.all([loadSkills(), loadModels()]);
    });
  });
  const set = (part: Partial<Router>): void => draft.set({ ...draft.value(), ...part });
  return (
    <>
      <p class="hint">
        Сначала фраза проверяется по правилам. Если ни одно не подошло, быстрая модель выбирает маршрут, и отвечающая модель получает только
        его навыки.
      </p>
      <section class="card">
        <h2>Свои правила</h2>
        <p class="hint">Проверяются раньше встроенных, сверху вниз.</p>
        <SortableList
          openNew
          items={draft.value().rules}
          title={(r) => <code>{r.match || "пусто"}</code>}
          onChange={(rules) => set({ rules })}
        >
          {(r, save) => (
            <>
              <Text
                class="wide"
                label="Что сказано (регулярное выражение)"
                help="Слова строчными, без знаков препинания. {n:number} — число, {t:duration} — время."
                error={!r().match.trim() && "Без него правило не сработает"}
                value={r().match}
                onValue={(match) => save({ ...r(), match })}
              />
              <Combo
                label="Маршрут"
                value={r().route ?? ""}
                items={[{ value: "", title: "не задан" }, ...routes().map((x) => ({ value: x.id, title: x.id, hint: x.about }))]}
                onValue={(v) => save({ ...r(), route: v || undefined })}
              />
              <Combo
                label="Сразу вызвать инструмент"
                value={r().tool ?? ""}
                items={[{ value: "", title: "не вызывать" }, ...tools().map((t) => ({ value: t, title: t }))]}
                onValue={(v) => save({ ...r(), tool: v || undefined })}
              />
              <JsonField label="Аргументы, JSON" value={r().args} onValue={(args) => save({ ...r(), args })} />
              <Text label="Что ответить" value={r().say} onValue={(say) => save({ ...r(), say: say || undefined })} />
            </>
          )}
        </SortableList>
        <button type="button" class="add" onClick={() => set({ rules: [...draft.value().rules, { match: "" }] })}>
          Добавить правило
        </button>
      </section>
      <section class="card">
        <h2>Кто выбирает маршрут</h2>
        <Check
          label="Подобрать самим из подключённых сервисов"
          value={draft.value().models === null}
          onValue={(on) => set({ models: on ? null : [] })}
        />
        <Show when={draft.value().models}>
          {(list) => (
            <>
              <SortableList
                openNew
                items={list()}
                title={(r) => [r.model, providerTitle(r.provider)].filter(Boolean).join(" · ")}
                last={list().length === 0 && "Никто: маршрут дают только правила."}
                onChange={(next) => set({ models: next })}
              >
                {(r, save) => <Decider route={r()} set={save} />}
              </SortableList>
              <Combo
                class="bare"
                label="Добавить сервис"
                placeholder="Добавить сервис"
                value=""
                items={(models()?.providers ?? []).map((p) => ({ value: p.id, title: p.title }))}
                onValue={(provider) => set({ models: [...list(), { provider, model: "" }] })}
              />
            </>
          )}
        </Show>
      </section>
      <section class="card">
        <h2>Маршруты</h2>
        <p class="hint">Отметьте те, где первой отвечает Алиса, а своя модель — запасная.</p>
        <For each={routes()} keyed={(r) => r.id} fallback={<p class="hint">Загрузка…</p>}>
          {(r) => (
            <div class="stack tight">
              <Check
                label={r().about || r().id}
                value={draft.value().alice_first.includes(r().id)}
                onValue={(on) => {
                  const others = draft.value().alice_first.filter((x) => x !== r().id);
                  set({ alice_first: on ? [...others, r().id] : others });
                }}
              />
              <Show when={r().rules.length > 0}>
                <details class="more">
                  <summary>
                    Встроенные правила маршрута {r().id}: {r().rules.length}
                  </summary>
                  <pre class="raw">{r().rules.map(ruleText).join("\n")}</pre>
                </details>
              </Show>
            </div>
          )}
        </For>
      </section>
      <SaveBar draft={draft} onSave={() => save(draft.value())} />
    </>
  );
}

function Decider(props: { route: ModelRoute; set: (next: ModelRoute) => void }): JSX.Element {
  const list = createModelList(() => ({ provider: props.route.provider, stage: "decisions" }));
  return <ModelCombo list={list} value={props.route.model} onValue={(m) => props.set(withModel(props.route, m))} />;
}
