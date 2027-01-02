export type JsonValue = string | number | boolean | null | Array<JsonValue> | JsonObject;
export type JsonObject = { [key: string]: JsonValue | undefined };

export type Theme = "system" | "light" | "dark";
export type Level = "bad" | "warn";

export type Problem = { id: string; level: Level; text: string; fix: { title: string; go: string } | null };

export type StepStage = "hear" | "route" | "model" | "tool" | "voice";
export type Step = {
  stage: StepStage;
  title: string;
  at_ms: number;
  ms: number;
  text: string;
  tokens?: { in: number; out: number; cached: number };
  failed?: Array<string>;
};
export type Turn = {
  id: string;
  at: number;
  text: string;
  answer: string;
  ms: number;
  outcome: "ok" | "failed" | "cancelled" | "dropped";
  by: "alice" | "model" | "rule" | "clip";
  error: string;
  steps: Array<Step>;
};
export type TalksResponse = { talks: Array<Turn>; older: string | null };
export type LogResponse = { log: Array<string>; more: boolean };

export type AliceState = "off" | "connecting" | "ok" | "no_account" | "refused" | "offline";
export type AliceView = { state: AliceState; text: string };
export type Home = {
  boot: string;
  version: string;
  device: { model: string; title: string; name: string; verified: boolean };
  answers: { title: string; provider: string; own: boolean };
  alice: AliceView;
  wifi: { ssid: string; quality: number; ip: string } | null;
  problems: Array<Problem>;
  talks: Array<Turn>;
  fingerprint?: string;
};

/** A stage of a phrase, and the config list of routes for it. */
export type Stage = "models" | "hearing" | "voices";
export type ListStage = Stage | "decisions";

export type Route = { provider: string; model?: string; timeout_ms?: number };
export type ModelRoute = Route & { model: string; wire?: string; extra?: JsonObject };
export type HearingRoute = Route & { language?: string };
export type VoiceRoute = Route & {
  voice?: string;
  name?: string;
  language?: string;
  rate?: number;
  speed?: number;
  instructions?: string;
  prefix?: string;
  whisper?: boolean;
};
export type Rule = { match: string; route?: string; tool?: string; args?: JsonObject; say?: string };
export type FillerKind = "search" | "music" | "action" | "generic";

export type LiveConfig = {
  wake?: string | null;
  provider: string;
  url?: string | null;
  model: string;
  voice?: string | null;
  prompt?: string | null;
  search: boolean;
  tools: boolean;
  barge_in: boolean;
  idle_timeout_s: number;
};

/** The config with the defaults filled in. */
export type Config = {
  providers: Record<string, { preset?: string; url?: string }>;
  models: Array<ModelRoute>;
  hearing: Array<HearingRoute>;
  voices: Array<VoiceRoute>;
  alice: { enabled: boolean; voice: string };
  prompt: string;
  timezone?: string | null;
  skills: Record<string, boolean>;
  integrations: Record<string, JsonObject>;
  router: { models: Array<ModelRoute> | null; rules: Array<Rule>; alice_first: Array<string> };
  fillers: { enabled: boolean; phrases?: Partial<Record<FillerKind, Array<string>>> };
  user_voice: { whisper: boolean; noise: boolean; tempo: boolean };
  record_phrases: boolean;
  live: LiveConfig;
  speaker: { wake: Array<string>; led_color: string | null; wifi_country: string };
};
export type ConfigResponse = { revision: string; config: JsonObject; defaults: JsonObject; secrets: Array<string> };

export type Model = {
  id: string;
  name: string;
  context: number | null;
  price_in: number | null;
  price_out: number | null;
  wire?: string;
  extra?: JsonObject;
  voices: Array<string>;
  hint: string;
  recommended: boolean;
};
export type ModelState = "ok" | "resting" | "bad_key" | "no_money" | "unknown";
export type Preset = {
  id: string;
  title: string;
  hint: string;
  key_url: string;
  needs: Array<"key" | "url">;
  stages: Array<ListStage>;
  recommended: string | null;
};
export type Provider = {
  id: string;
  preset: string;
  title: string;
  url: string;
  key: boolean;
  balance: number | null;
  limits: ProviderLimits | null;
  checked_s: number | null;
};
export type ModelsResponse = {
  models: Array<{ provider: string; provider_title: string; model: string; state: ModelState; text: string; rest_s: number }>;
  alice: AliceView;
  providers: Array<Provider>;
  presets: Array<Preset>;
  local: { golos: boolean; tiny: boolean };
};

export type LimitWindow = { used: number; cap: number; exceeded?: boolean; resetAt: number };
export type ProviderLimits = {
  period_end?: string;
  five_hour?: LimitWindow;
  weekly?: LimitWindow;
  free_model_daily_requests?: { used: number; limit: number; remaining: number };
  limit?: number;
  limit_remaining?: number;
  resets_at?: string;
  usage_daily?: number;
  usage_weekly?: number;
  usage_monthly?: number;
};

export type Choice = { value: JsonValue; title: string; hint?: string };
export type FieldType = "text" | "url" | "secret" | "number" | "bool" | "time" | "choice" | "multi" | "list" | "map" | "place" | "model";
export type Field = {
  key: string;
  type: FieldType;
  title: string;
  help?: string;
  default?: JsonValue;
  required?: boolean;
  options?: Array<Choice>;
  options_from?: string;
  min?: number;
  max?: number;
};
export type Skill = { id: string; title: string; about: string; examples: Array<string>; on: boolean };
export type FileError = { file: string; line?: number; error: string };
export type Integration = {
  id: string;
  title: string;
  about: string;
  source: "builtin" | "user" | "override";
  newer_builtin: boolean;
  state: "ok" | "setup" | "down" | "error";
  text: string;
  errors: Array<FileError>;
  fields: Array<Field>;
  values: JsonObject;
  secrets: Record<string, boolean>;
  skills: Array<Skill>;
  tools: Array<{ name: string; about: string; held?: string }>;
  uses: Array<string>;
};
/** Where a phrase may go; `folder` is null for the plain talk with the model. */
export type RouteInfo = { id: string; about: string; folder: string | null; skills: Array<string>; rules: Array<Rule> };
export type FilesResponse = { id: string; source: Integration["source"]; files: Record<string, string> };
export type CheckResponse = { ok: boolean; text: string; tools?: Array<{ name: string; about: string }> };
export type TryResponse = { result?: JsonValue; error?: string; logs: Array<string>; ms: number; file?: string; line?: number };

export type LoadResponse = {
  kept: number;
  interval_s: number;
  mem_total_mb: number;
  cpu: Array<number | null>;
  ram_mb: Array<number | null>;
  npu: Array<number | null>;
};

export type WifiMode = "client" | "trying" | "setup";
export type WifiKnownNetwork = {
  id: number;
  ssid: string;
  priority: number;
  bssid?: string;
  secured: boolean;
  current: boolean;
  disabled: boolean;
};
export type WifiSeenNetwork = { ssid: string; freq: number; quality: number; signal: number; secured: boolean };
export type WifiView = {
  status?: { ssid?: string; ip?: string; state?: string } | null;
  quality?: number | null;
  signal?: number | null;
  state: { mode: WifiMode; note?: string };
  setup: { ssid: string; password: string; address: string };
  networks: Array<WifiKnownNetwork>;
};
export type WifiChangeRequest =
  | { action: "connect"; id: number }
  | { action: "remove"; id: number }
  | { action: "save"; id?: number; ssid: string; password?: string; priority?: number; connect: boolean };
