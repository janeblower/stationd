import { createSignal, For, Show, snapshot } from "solid-js";
import { Actions } from "./create.jsx";
import { Modal, checkPlugin, idProblem, say, useAction } from "./dialog.jsx";
import { Text } from "./fields.jsx";
import { all, builtins, plugins } from "./model.js";
import { NO_TLS, scriptsEditable } from "./plugedit.jsx";
import { cfg, edit, setPath } from "./state.js";
import { builtinConnectionDefaults } from "./connections.jsx";

const plain = (v) => (v === undefined ? undefined : structuredClone(snapshot(v)));
const catalogEntry = (id) => builtins().find((b) => b.id === id);
const own = (id) => plain(cfg.plugins?.[id]) ?? {};

/** A built-in package with its scripts and this config's settings, in the user-package export format. */
export function builtinExport(id) {
  const b = catalogEntry(id);
  const mine = own(id);
  const skills = Object.fromEntries(Object.entries(b.skills ?? {}).map(([sid, s]) => [sid, { ...plain(s), ...mine.skills?.[sid] }]));
  const out = { id, title: b.title, description: b.description };
  if (mine.connections) out.connections = mine.connections;
  out.tools = plain(b.tools ?? {});
  out.skills = skills;
  return out;
}

export function download(name, value) {
  const url = URL.createObjectURL(new Blob([JSON.stringify(value, null, 2)], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

// A user package may hold only http and mcp connections; the other built-in
// ones stay shared and the copied tools keep using them by id.
const copiedConnection = (b) => {
  const c = b.builtin.connection;
  const used = Object.values(b.tools ?? {}).some((t) => t.implementation?.kind === "rhai" && t.uses?.includes(c.id));
  return c.type === "http" && used ? c.id : null;
};

/**
 * The user package a copy of built-in `b` becomes. Tools and skills get `prefix`
 * (their names would shadow the built-ins); the http connection gets `conn`.
 */
export function copyOf(b, { title, prefix, conn }) {
  const old = copiedConnection(b);
  const mine = own(b.id);
  const moved = (u) => (old && u === old ? conn.id : u);
  const tools = {};
  const kept = [];
  for (const [name, t] of Object.entries(b.tools ?? {})) {
    if (t.implementation?.kind !== "rhai") {
      kept.push(name);
      continue;
    }
    const copy = plain(t);
    if (copy.uses) copy.uses = copy.uses.map(moved);
    if (old) copy.implementation.script = copy.implementation.script.replaceAll(`"${old}"`, `"${conn.id}"`);
    tools[prefix + name] = copy;
  }
  const renamed = (name) => (tools[prefix + name] ? prefix + name : name);
  const skills = {};
  for (const [sid, s] of Object.entries(b.skills ?? {})) {
    const skill = { title: s.title, enabled: false };
    if (s.description) skill.description = s.description;
    if (s.examples?.length) skill.examples = plain(s.examples);
    if (s.tools?.length) skill.tools = s.tools.map(renamed);
    const domains = mine.skills?.[sid]?.ha_domains ?? s.ha_domains;
    if (domains?.length) skill.ha_domains = plain(domains);
    if (s.prompt) skill.prompt = s.prompt;
    skills[prefix + sid] = skill;
  }
  const plugin = { title };
  if (b.description) plugin.description = b.description;
  if (old) {
    const base = mine.connections?.[old] ?? builtinConnectionDefaults(old) ?? { type: "http" };
    plugin.connections = { [conn.id]: { ...plain(base), base_url: conn.base_url } };
  }
  if (Object.keys(tools).length) plugin.tools = tools;
  plugin.skills = skills;
  return { plugin, kept };
}

/** «Создать копию» of a built-in package: one user package, its skills switched off until checked. */
export function CopyPackageDialog(props) {
  const b = catalogEntry(props.id);
  const old = copiedConnection(b);
  const [title, setTitle] = createSignal(`${b.title} (копия)`);
  const [id, setId] = createSignal(`my_${b.id}`);
  const [prefix, setPrefix] = createSignal("my_");
  const [connId, setConnId] = createSignal(old ? `my_${old}` : "");
  const [baseUrl, setBaseUrl] = createSignal((old && (own(b.id).connections?.[old]?.base_url ?? builtinConnectionDefaults(old)?.base_url)) || "");
  const [tried, setTried] = createSignal(false);
  const act = useAction(props.guard);
  const made = () => copyOf(b, { title: title().trim(), prefix: prefix(), conn: { id: connId(), base_url: baseUrl().trim() } });
  const clash = () => {
    const names = [...Object.keys(made().plugin.tools ?? {}), ...Object.keys(made().plugin.skills)];
    const taken = new Set([...all(cfg, "tools").map((t) => t.name), ...all(cfg, "skills").map((s) => s.id)]);
    return names.find((n) => taken.has(n) || !/^[a-z0-9_]+$/.test(n) || n.includes("__"));
  };
  const problems = () => ({
    title: !title().trim() && "Нужно название.",
    id: idProblem(id(), plugins(cfg).map((p) => p.id)),
    prefix: clash() && `Имя «${clash()}» уже занято или недопустимо: смените приставку.`,
    conn: old && idProblem(connId(), all(cfg, "connections").map((c) => c.id)),
    url: old && !/^https?:\/\/[^/\s]+/.test(baseUrl()) && "Нужен адрес вида https://сервер/…",
  });
  const invalid = () => Object.values(problems()).some(Boolean);
  const apply = (c) => setPath(c, `plugins.${id()}`, made().plugin);
  const add = (e) => {
    e.preventDefault();
    setTried(true);
    if (invalid()) return;
    act.run(async () => {
      await checkPlugin(apply, id());
      edit(apply);
      say({
        text:
          `Пакет «${title().trim()}» создан, его навыки выключены. ` +
          (old ? "Секрет подключения задайте на странице «Подключения»." : "Включите навыки, когда проверите копию."),
      });
      props.onClose();
    });
  };
  const show = (k) => tried() && problems()[k];
  return (
    <Modal title={`Копия пакета «${b.title}»`} onClose={props.onClose}>
      <form class="mform" onSubmit={add}>
        <p class="hint">
          Копия — свой пакет: его скрипты можно править, встроенный пакет не меняется. Навыки копии создаются
          выключенными, чтобы модель не получила одно и то же дважды.
        </p>
        <div class="grid">
          <Text class="wide" label="Название" value={title()} error={show("title")} onValue={setTitle} />
          <Text label="Id пакета" value={id()} error={show("id")} onValue={(v) => setId(v.trim())} />
          <Text label="Приставка к именам" value={prefix()} error={show("prefix")} onValue={(v) => setPrefix(v.trim())} />
          <Show when={old}>
            <Text label="Id подключения" value={connId()} error={show("conn")} onValue={(v) => setConnId(v.trim())} />
            <Text class="wide" label="Адрес подключения" placeholder="https://…" value={baseUrl()} error={show("url")} onValue={setBaseUrl} />
          </Show>
        </div>
        <dl class="facts plain">
          <div>
            <dt>Инструменты</dt>
            <dd>{Object.keys(made().plugin.tools ?? {}).join(", ") || "—"}</dd>
          </div>
          <div>
            <dt>Навыки</dt>
            <dd>{Object.keys(made().plugin.skills).join(", ") || "—"}</dd>
          </div>
        </dl>
        <Show when={made().kept.length}>
          <p class="hint">
            Остаются встроенными (их нельзя скопировать, навыки копии вызывают их как есть):{" "}
            <For each={made().kept}>{(n, i) => <>{i() ? ", " : ""}<code>{n}</code></>}</For>.
          </p>
        </Show>
        <Show when={!scriptsEditable()}>
          <p class="alert warn">{NO_TLS}</p>
        </Show>
        <Actions error={act.error()} busy={act.busy()} disabled={!scriptsEditable()} action="Создать копию" onClose={props.onClose} />
      </form>
    </Modal>
  );
}
