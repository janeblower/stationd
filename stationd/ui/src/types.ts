export type JsonPrimitive = string | number | boolean | null;
export type JsonValue = JsonPrimitive | Array<JsonValue> | JsonObject;
export type JsonObject = { [key: string]: JsonValue | undefined };

export type GuardFn = (fn: () => Promise<void>) => Promise<void>;

export type PageId = "overview" | "talks" | "path" | "skills" | "connections" | "providers" | "wifi" | "settings";
export type Theme = "system" | "light" | "dark";
export type SpeechStage = "stt" | "tts";
export type ChainStage = "stt" | "llm" | "tts";

export type ProviderKind = "openai" | "wyoming" | "home_assistant" | "websocket" | "http" | "alice";

export type ProviderHttpStt = {
  method?: string;
  url: string;
  upload?: string;
  audio?: string;
  file_field?: string;
  fields?: Record<string, string>;
  transcript?: string;
  headers?: Record<string, string>;
};

export type ProviderHttpTts = {
  method?: string;
  url: string;
  body?: JsonValue;
  response?: string;
  pointer?: string;
  format?: string;
  max_bytes?: number;
  headers?: Record<string, string>;
};

export type ProviderConfig = {
  kind?: ProviderKind;
  // openai
  base_url?: string;
  key_file?: string;
  balance_check?: boolean;
  decisions_path?: string;
  keep_warm?: boolean;
  // wyoming
  address?: string;
  // home_assistant / http
  connection?: string;
  // websocket
  url?: string;
  protocol?: string;
  sample_rate?: number;
  // http
  stt?: ProviderHttpStt;
  tts?: ProviderHttpTts;
  // alice
  enabled?: boolean;
  addresses?: Array<string>;
  mark?: number;
  lang?: string;
  topic?: string;
  emotion?: string;
  declines?: Array<string>;
  speech_directives?: Array<string>;
  directives?: JsonValue;
  deferred_ms?: number;
  [key: string]: JsonValue | ProviderHttpStt | ProviderHttpTts | undefined;
};

export type SttRoute = {
  provider: string;
  model: string;
  language?: string;
  timeout_ms?: number;
};

export type LlmRoute = {
  provider: string;
  model: string;
  timeout_ms?: number;
  max_tokens?: number;
  temperature?: number;
  extra?: JsonObject;
};

export type TtsRoute = {
  name: string;
  provider: string;
  model: string;
  voice?: string;
  language?: string;
  pcm_rate: number;
  timeout_ms?: number;
  speed?: number;
  prefix?: string;
  instructions?: string;
};

export type VoicePolicyMode = "" | "fixed" | "random" | "daily" | "weekdays";

export type VoicePolicy = {
  mode: "fixed" | "random" | "daily" | "weekdays";
  voice?: string;
  pool?: Array<string>;
  days?: Array<string>;
};

export type LocalAsrConfig = {
  log?: string;
  min_score?: number;
  wait_ms?: number;
};

export type CaptureConfig = {
  dir?: string;
  max_mb?: number;
};

export type RouterRule = {
  pattern: string;
  route: string;
  tool?: string;
  say?: string;
};

export type RouterRouteConfig = {
  description: string;
  skills?: Array<string>;
  call?: string;
  filler?: string;
  alice_first?: boolean;
};

export type RouterBackend = {
  provider: string;
  model: string;
};

export type RouterConfig = {
  enabled?: boolean;
  rules?: Array<RouterRule>;
  routes?: Record<string, RouterRouteConfig>;
  backends?: Array<RouterBackend>;
  timeout_ms?: number;
  min_confidence?: number;
  blend_confidence?: number;
  blend_routes?: number;
  instructions?: string;
};

export type FillerCategory = "search" | "music" | "action" | "generic";
export type FillerPickValue = FillerCategory | "none";

export type FillersConfig = {
  enabled?: boolean;
  watchdog_ms?: number;
  phrases?: Partial<Record<FillerCategory, Array<string>>>;
};

export type FillerPhraseStatus = {
  text: string;
  ready: boolean;
};

export type FillerStatus = {
  voice?: string | null;
  generating?: boolean;
  error?: string | null;
  standard?: Partial<Record<FillerCategory, Array<string>>>;
  categories?: Partial<Record<FillerCategory, Array<FillerPhraseStatus>>>;
};

export type UserVoiceMode = "off" | "log" | "on";

export type UserVoiceConfig = {
  whisper?: UserVoiceMode;
  filter?: UserVoiceMode;
  noise?: UserVoiceMode;
  rate?: UserVoiceMode;
  whisper_at_night?: boolean;
  whisper_voiced_pct?: number;
  whisper_tilt_db?: number;
  min_dur_ms?: number;
  min_speech_ms?: number;
  min_voiced_pct?: number;
  max_noise_db?: number;
  min_snr_db?: number;
  fast_rate?: number;
  whisper_gain_percent?: number;
  calibration?: boolean;
  save_audio?: boolean;
};

export type UserVoiceMedians = {
  tilt_db?: number;
  rate?: number;
  samples?: number;
};

export type UserVoiceSample = {
  request_id: string;
  at: string;
  dur_ms: number;
  speech_ms: number;
  voiced_pct: number;
  tilt_db: number;
  noise_db: number;
  snr_db: number;
  rate: number;
  took_ms: number;
  notes: Array<string>;
};

export type UserVoiceStatus = {
  medians?: UserVoiceMedians;
  whisper_mode?: boolean;
  recent?: Array<UserVoiceSample>;
};

export type ConnectionType = "http" | "mcp" | "home_assistant" | "open_meteo" | "rss" | "radio" | "device";

export type ConnectionAuth = {
  header?: string;
  scheme?: string;
};

export type ConnectionConfig = {
  type: ConnectionType;
  base_url?: string;
  allowed_hosts?: Array<string>;
  health_path?: string;
  allow_private?: boolean;
  auth?: ConnectionAuth;
  token_file?: string;
  cache_s?: number;
  name?: string;
  latitude?: number;
  longitude?: number;
  feeds?: Array<string>;
  stations?: Record<string, string>;
  default?: string;
};

export type ConnectionHealthState = "off" | "unknown" | "up" | "down";

export type ConnectionHealth = {
  state: ConnectionHealthState;
  error?: string;
};

export type JsonSchemaProperty = {
  type?: string | Array<string>;
  description?: string;
  [key: string]: JsonValue | undefined;
};

export type JsonSchemaObject = {
  type?: string;
  properties?: Record<string, JsonSchemaProperty>;
  required?: Array<string>;
  [key: string]: JsonValue | Record<string, JsonSchemaProperty> | undefined;
};

export type ToolKind = "http" | "rhai" | "mcp" | "ha_script";

export type ToolImplementation = {
  kind: ToolKind;
  method?: string;
  url?: string;
  query?: Record<string, string>;
  headers?: Record<string, string>;
  body?: JsonValue;
  result?: string;
  timeout_ms?: number;
  max_bytes?: number;
  script?: string;
  response?: boolean;
};

export type ToolConfig = {
  description?: string;
  uses?: Array<string>;
  parameters?: JsonSchemaObject;
  implementation?: ToolImplementation;
  filler?: string;
};

export type McpToolListed = {
  name: string;
  remote: string;
  title?: string;
  description?: string;
  parameters?: JsonSchemaObject;
};

export type McpToolMissing = "gone" | "unlisted";

export type SkillSettings = {
  todo_entity?: string;
  sounds?: Record<string, string>;
  backends?: Array<string>;
  fallback_provider?: string;
  fallback_model?: string;
  start?: string;
  end?: string;
  max_level?: number;
  tts_percent?: number;
  [key: string]: JsonValue | undefined;
};

export type SkillConfig = {
  title?: string;
  description?: string;
  examples?: Array<string>;
  tools?: Array<string>;
  ha_domains?: Array<string>;
  prompt?: string;
  enabled?: boolean;
  offline?: boolean;
  settings?: SkillSettings;
  pinned?: Record<string, Record<string, JsonValue>>;
};

export type PluginConfig = {
  title?: string;
  description?: string;
  connections?: Record<string, ConnectionConfig>;
  tools?: Record<string, ToolConfig>;
  skills?: Record<string, SkillConfig>;
};

export type BuiltinConnectionMeta = {
  id: string;
  type: ConnectionType;
  title: string;
  description?: string;
};

export type BuiltinPluginManifest = {
  id: string;
  title: string;
  description: string;
  builtin: {
    connection: BuiltinConnectionMeta;
    settings?: Record<string, Array<string>>;
  };
  tools?: Record<string, ToolConfig>;
  skills?: Record<string, SkillConfig>;
};

export type PluginConnectionView = {
  id: string;
  type: ConnectionType;
  title: string;
  description?: string;
  plugin: string;
  configured: boolean;
};

export type PluginToolView = {
  name: string;
  uses: Array<string>;
  description?: string;
  title?: string;
  remote?: string;
  parameters?: JsonSchemaObject;
  kind?: ToolKind;
  script?: string;
  params: Array<string>;
  manifest?: ToolConfig;
  plugin: string;
  builtin?: boolean;
  missing?: McpToolMissing;
};

export type PluginSkillView = {
  id: string;
  plugin: string;
  title: string;
  description: string;
  examples: Array<string>;
  tools: Array<string>;
  ha_domains: Array<string>;
  enabled: boolean;
  offline: boolean;
  builtin?: boolean;
  off_by_default?: boolean;
  settings?: SkillSettings;
  builtin_settings?: Array<string>;
  prompt?: string;
};

export type PluginView = {
  id: string;
  title: string;
  description: string;
  builtin: boolean;
  connections: Array<PluginConnectionView>;
  tools: Array<PluginToolView>;
  skills: Array<PluginSkillView>;
};

export type AssistantConfig = {
  system_prompt?: string;
  error_phrase?: string;
  no_balance_phrase?: string;
  phrases_dir?: string;
  history_turns?: number;
  history_ttl_s?: number;
};

export type VoiceConfig = {
  mode?: string;
};

export type YandexConfig = {
  enabled?: boolean;
};

export type UiConfig = {
  listen?: string;
  password_file?: string;
};

export type StationConfig = {
  listen?: string;
  timezone?: string;
  tool_timeout_ms?: number;
  assistant?: AssistantConfig;
  voice?: VoiceConfig;
  yandex?: YandexConfig;
  ui?: UiConfig;
  providers?: Record<string, ProviderConfig>;
  stt?: Array<SttRoute>;
  llm?: Array<LlmRoute>;
  tts?: Array<TtsRoute>;
  voice_policy?: VoicePolicy;
  local_asr?: LocalAsrConfig;
  capture?: CaptureConfig;
  router?: RouterConfig;
  fillers?: FillersConfig;
  user_voice?: UserVoiceConfig;
  plugins?: Record<string, PluginConfig>;
};

export type ConfigResponse = {
  config: StationConfig;
  keys: Record<string, boolean>;
  connection_keys?: Record<string, boolean>;
  revision: string;
};

export type CatalogResponse = {
  plugins: Array<BuiltinPluginManifest>;
  router: RouterConfig;
  router_backends: Array<RouterBackend>;
};

export type ConnectionsResponse = {
  connections: Record<string, ConnectionHealth>;
  mcp: Record<string, Array<McpToolListed> | null>;
  unavailable?: Record<string, string>;
};

export type LimitWindow = {
  used: number;
  cap: number;
  exceeded?: boolean;
  resetAt: number;
};

export type FreeDailyRequests = {
  used: number;
  limit: number;
  remaining: number;
};

export type ProviderLimitsData = {
  period_end?: string;
  five_hour?: LimitWindow;
  weekly?: LimitWindow;
  free_model_daily_requests?: FreeDailyRequests;
  limit?: number;
  limit_remaining?: number;
  resets_at?: string;
  usage_daily?: number;
  usage_weekly?: number;
  usage_monthly?: number;
};

export type BalanceEntry = {
  provider: string;
  balance?: number;
  error?: string;
  limits?: ProviderLimitsData;
};

export type CooldownEntry = {
  route: string;
  remaining_ms: number;
};

export type StatusResponse = {
  version: string;
  balances?: Array<BalanceEntry>;
  cooldowns?: Array<CooldownEntry>;
  tls?: { fingerprint: string } | null;
  log?: Array<string>;
};

export type SpeechHealthEntry = {
  ok: boolean;
  detail?: string;
  error?: string;
};

export type SpeechHealthResponse = {
  providers: Record<string, SpeechHealthEntry>;
};

export type SpeechCheckSttResponse = {
  text: string;
  expected: string;
  ms: number;
};

export type SpeechCheckTtsResponse = {
  phrase: string;
  duration_ms: number;
  format: string;
  ms: number;
};

export type HaSpeechEntity = {
  id: string;
  name: string;
};

export type HaSpeechResponse = {
  stt: Array<HaSpeechEntity>;
  tts: Array<HaSpeechEntity>;
};

export type LoadResponse = {
  kept: number;
  interval_s: number;
  mem_total_mb: number;
  cpu: Array<number | null>;
  ram_mb: Array<number | null>;
  npu: Array<number | null>;
};

export type TalksResponse = {
  log: Array<string>;
  older?: string | null;
};

export type LogResponse = {
  log: Array<string>;
  more?: boolean;
};

export type OfferedToolFunction = {
  name: string;
  description: string;
};

export type ToolsResponse = {
  tools: Array<{ function: OfferedToolFunction }>;
};

export type HaScriptEntry = {
  id: string;
  title: string;
  description: string;
  parameters: JsonSchemaObject;
};

export type HaScriptsResponse = {
  scripts: Array<HaScriptEntry>;
};

export type HaScriptsImportResponse = {
  id: string;
  plugin: PluginConfig;
};

export type PluginCheckResponse = {
  id: string;
  replaces: boolean;
  plugin: PluginConfig;
};

export type RhaiCheckResponse = {
  error?: string;
  line?: number;
};

export type ToolTestRequestPreview = {
  method: string;
  url?: string;
  name?: string;
  headers?: Record<string, string>;
  body?: JsonValue;
  arguments?: JsonValue;
};

export type ToolTestResponse = {
  request?: ToolTestRequestPreview;
  status?: number;
  elapsed_ms?: number;
  logs?: Array<string>;
  result?: JsonValue;
  error?: string;
};

export type McpToolsResponse = {
  tools: Array<McpToolListed>;
};

export type WifiMode = "client" | "trying" | "setup";

export type WifiStatusInfo = {
  ssid?: string;
  ip?: string;
  state?: string;
};

export type WifiStateInfo = {
  mode: WifiMode;
  note?: string;
};

export type WifiSetupInfo = {
  ssid: string;
  password: string;
  address: string;
};

export type WifiKnownNetwork = {
  id: number;
  ssid: string;
  priority: number;
  bssid?: string;
  secured: boolean;
  current: boolean;
  disabled: boolean;
};

export type WifiSeenNetwork = {
  ssid: string;
  freq: number;
  quality: number;
  signal: number;
  secured: boolean;
};

export type WifiView = {
  error?: string;
  status?: WifiStatusInfo | null;
  quality?: number | null;
  signal?: number | null;
  state: WifiStateInfo;
  setup: WifiSetupInfo;
  networks: Array<WifiKnownNetwork>;
};

export type WifiChangeRequest =
  | { action: "connect"; id: number }
  | { action: "remove"; id: number }
  | { action: "save"; id?: number; ssid: string; password?: string; priority?: number; connect: boolean };

export type WifiScanResponse = {
  seen: Array<WifiSeenNetwork>;
};
