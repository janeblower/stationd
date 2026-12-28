import { createSignal } from "solid-js";
import { apiJson } from "./api.ts";
import type {
  BuiltinPluginManifest,
  CatalogResponse,
  ConnectionHealth,
  ConnectionHealthState,
  ConnectionsResponse,
  McpToolListed,
  McpToolMissing,
  PluginConfig,
  PluginConnectionView,
  PluginSkillView,
  PluginToolView,
  PluginView,
  RouterConfig,
  StationConfig,
} from "./types.ts";

// Built-in plugins as stationd describes them; the config only adds settings.
export const [builtins, setBuiltins] = createSignal<Array<BuiltinPluginManifest>>([]);
// Connection id -> {state, error} in the running stationd.
export const [health, setHealth] = createSignal<Record<string, ConnectionHealth>>({});
// MCP connection id -> its tools as last listed, or null before the first listing.
export const [mcpLists, setMcpLists] = createSignal<Record<string, Array<McpToolListed> | null>>({});
// Built-in tool -> why the running stationd keeps it back, e.g. no phone in HA.
export const [unavailable, setUnavailable] = createSignal<Record<string, string>>({});
// The router section a fresh «включить» starts from.
export const [routerDefaults, setRouterDefaults] = createSignal<RouterConfig>({});

export async function loadCatalog(): Promise<void> {
  const catalog = await apiJson<CatalogResponse>("/api/catalog");
  setBuiltins(catalog.plugins);
  setRouterDefaults({ ...catalog.router, backends: catalog.router_backends });
}

export async function loadHealth(): Promise<void> {
  const data = await apiJson<ConnectionsResponse>("/api/connections");
  setHealth(data.connections);
  setMcpLists((lists) => ({ ...lists, ...data.mcp }));
  setUnavailable(data.unavailable ?? {});
}

/** A list fetched just now from the UI wins until the next load. */
export const setMcpList = (id: string, tools: Array<McpToolListed>): void => {
  setMcpLists((lists) => ({ ...lists, [id]: tools }));
};

// Tools of an MCP connection: those the server lists, then those skills name
// that it no longer lists (or that are not known yet).
function mcpTools(p: PluginConfig, plugin: string, cid: string): Array<PluginToolView> {
  const listed = mcpLists()[cid];
  const tools: Array<PluginToolView> = (listed ?? []).map((t) => ({
    name: t.name,
    remote: t.remote,
    title: t.title,
    description: t.description,
    parameters: t.parameters,
    uses: [cid],
    kind: "mcp",
    params: Object.keys(t.parameters?.properties ?? {}),
    plugin,
  }));
  const named = Object.values(p.skills ?? {}).flatMap((s) => s.tools ?? []);
  const gone = [...new Set(named)].flatMap((name): Array<PluginToolView> =>
    name.startsWith(`${cid}__`) && !tools.some((t) => t.name === name)
      ? [{ name, uses: [cid], kind: "mcp", params: [], plugin, missing: listed ? "gone" : "unlisted" }]
      : [],
  );
  return [...tools, ...gone];
}

export const isBuiltin = (id: string): boolean => builtins().some((b) => b.id === id);

/** A built-in package: its manifest, shaped like a user package's, with the switches `p` sets. */
function builtinPlugin(b: BuiltinPluginManifest, p: PluginConfig): PluginView {
  const own = (id: string) => p.skills?.[id];
  const conn = b.builtin.connection;
  const configured = conn.type === "device" || Boolean(p.connections?.[conn.id]);
  return {
    id: b.id,
    title: b.title,
    description: b.description,
    builtin: true,
    connections: [{ ...conn, plugin: b.id, configured }],
    tools: Object.entries(b.tools ?? {}).map(([name, t]) => ({
      name,
      uses: t.uses ?? [],
      description: t.description,
      script: t.implementation?.script,
      params: Object.keys(t.parameters?.properties ?? {}),
      manifest: t,
      plugin: b.id,
      builtin: true,
    })),
    skills: Object.entries(b.skills ?? {}).map(([sid, s]) => {
      const overrides = own(sid);
      return {
        id: sid,
        plugin: b.id,
        title: s.title ?? sid,
        description: s.description ?? "",
        tools: s.tools ?? [],
        prompt: s.prompt,
        offline: Boolean(s.offline),
        builtin: true,
        off_by_default: s.enabled === false,
        enabled: overrides?.enabled ?? s.enabled ?? true,
        examples: s.examples ?? [],
        ha_domains: overrides?.ha_domains ?? s.ha_domains ?? [],
        settings: overrides?.settings ?? {},
        builtin_settings: b.builtin.settings?.[sid] ?? [],
      };
    }),
  };
}

function userPlugin(id: string, p: PluginConfig): PluginView {
  const single = Object.keys(p.connections ?? {}).length === 1;
  return {
    id,
    title: p.title ?? id,
    description: p.description ?? "",
    builtin: false,
    connections: Object.entries(p.connections ?? {}).map(([cid, c]) => ({
      id: cid,
      type: c.type,
      title: single ? (p.title ?? cid) : `${p.title ?? id}: ${cid}`,
      description: c.base_url ? `${p.title ?? id}: ${c.base_url}` : "",
      plugin: id,
      configured: true,
    })),
    tools: [
      ...Object.entries(p.connections ?? {}).flatMap(([cid, c]) => (c.type === "mcp" ? mcpTools(p, id, cid) : [])),
      ...Object.entries(p.tools ?? {}).map(([name, t]) => ({
        name,
        uses: t.uses ?? [],
        description: t.description,
        kind: t.implementation?.kind,
        script: t.implementation?.script,
        params: Object.keys(t.parameters?.properties ?? {}),
        plugin: id,
      })),
    ],
    skills: Object.entries(p.skills ?? {}).map(([sid, s]) => ({
      id: sid,
      plugin: id,
      title: s.title ?? sid,
      description: s.description ?? "",
      examples: s.examples ?? [],
      tools: s.tools ?? [],
      ha_domains: s.ha_domains ?? [],
      enabled: s.enabled ?? true,
      offline: Boolean(s.offline),
    })),
  };
}

/** Every plugin, built-ins first, as config `c` sets it up. */
export function plugins(c: StationConfig): Array<PluginView> {
  const own = c.plugins ?? {};
  return [
    ...builtins().map((b) => builtinPlugin(b, own[b.id] ?? {})),
    ...Object.entries(own).flatMap(([id, p]) => (isBuiltin(id) ? [] : [userPlugin(id, p)])),
  ];
}

export function all(c: StationConfig, key: "connections"): Array<PluginConnectionView>;
export function all(c: StationConfig, key: "tools"): Array<PluginToolView>;
export function all(c: StationConfig, key: "skills"): Array<PluginSkillView>;
export function all(
  c: StationConfig,
  key: "connections" | "tools" | "skills",
): Array<PluginConnectionView | PluginToolView | PluginSkillView> {
  switch (key) {
    case "connections":
      return plugins(c).flatMap((p) => p.connections);
    case "tools":
      return plugins(c).flatMap((p) => p.tools);
    case "skills":
      return plugins(c).flatMap((p) => p.skills);
  }
}

export const connectionTitle = (c: StationConfig, id: string): string => all(c, "connections").find((x) => x.id === id)?.title ?? id;

export const CONNECTION_STATES: Record<ConnectionHealthState, string> = {
  off: "не настроено",
  unknown: "не проверено",
  up: "на связи",
  down: "недоступно",
};

// stationd's health errors in the panel's words; an unknown one stays as stationd wrote it.
const HEALTH_ERRORS: ReadonlyArray<readonly [RegExp, (m: RegExpMatchArray) => string]> = [
  [/secret is not set|key file is missing|key is not set/i, () => "ключ не задан"],
  [/token file is missing|token is not set/i, () => "токен не задан"],
  [/is in a private network/i, () => "адрес в домашней сети, это не разрешено"],
  [/timed out|timeout/i, () => "не отвечает"],
  [/HTTP (?:401|403)\b/, () => "ключ не подходит"],
  [/HTTP 429\b/, () => "лимит запросов (429)"],
  [/HTTP (5\d\d)\b/, (m) => `сервер с ошибкой (${m[1] ?? ""})`],
  [/HTTP (\d{3})\b/, (m) => `ошибка HTTP ${m[1] ?? ""}`],
  [/dns|resolve|connection refused|error sending request/i, () => "нет связи"],
];

export function healthError(e: string | undefined): string {
  if (!e) {
    return "";
  }
  for (const [re, say] of HEALTH_ERRORS) {
    const m = e.match(re);
    if (m) {
      return say(m);
    }
  }
  return e;
}

/** "off" until configured, then what the running stationd last found. */
export function connectionState(c: StationConfig, id: string): ConnectionHealthState {
  const conn = all(c, "connections").find((x) => x.id === id);
  if (!conn?.configured) {
    return "off";
  }
  return health()[id]?.state ?? "unknown";
}

export const toolUsable = (c: StationConfig, tool: PluginToolView): boolean =>
  tool.uses.every((u) => {
    const st = connectionState(c, u);
    return st !== "off" && st !== "down";
  });

/** Connections that keep tool `name` from being offered. */
export function blockers(c: StationConfig, name: string): Array<string> {
  const tool = all(c, "tools").find((t) => t.name === name);
  if (!tool) {
    return [];
  }
  return tool.uses.filter((u) => {
    const st = connectionState(c, u);
    return st === "off" || st === "down";
  });
}

export const MISSING: Record<McpToolMissing, string> = {
  gone: "нет на MCP-сервере",
  unlisted: "список инструментов ещё не получен",
};

/** Why a tool cannot be offered, as text, or "". */
export function missing(c: StationConfig, name: string): string {
  const why = all(c, "tools").find((t) => t.name === name)?.missing;
  return (why ? MISSING[why] : undefined) ?? unavailable()[name] ?? "";
}

export type SkillState = "off" | "ok" | "degraded" | "broken";

export const SKILL_STATES: Record<SkillState, string> = {
  off: "выключен",
  ok: "работает",
  degraded: "работает частично",
  broken: "не работает",
};

export function skillState(c: StationConfig, s: PluginSkillView): SkillState {
  if (!s.enabled) {
    return "off";
  }
  const usable = s.tools.filter((n) => blockers(c, n).length === 0 && !missing(c, n) && all(c, "tools").some((t) => t.name === n));
  if (usable.length === s.tools.length) {
    return "ok";
  }
  return usable.length > 0 ? "degraded" : "broken";
}

export const skillsUsing = (c: StationConfig, tool: string): Array<PluginSkillView> =>
  all(c, "skills").filter((s) => s.tools.includes(tool));
export const toolsUsing = (c: StationConfig, conn: string): Array<PluginToolView> => all(c, "tools").filter((t) => t.uses.includes(conn));

// Handled by the speaker's own grammars; stationd never sees these.
export const LOCAL_ABILITIES: ReadonlyArray<readonly [string, string]> = [
  ["Громче и тише", "«Громче», «Тише на 3»"],
  ["Пауза и стоп", "«Стоп», «Пауза», «Хватит» — останавливают и радио, и звонок таймера"],
  ["Bluetooth", "«Включи блютуз»"],
  ["Слово активации", "«Алиса»"],
];
