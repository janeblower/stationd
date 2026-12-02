import { createSignal, createStore } from "solid-js";

// The whole config as the server sent it: fields the UI does not know about
// are kept and sent back untouched.
export const [cfg, setCfg] = createStore({});
// Provider name -> whether its key file holds a key.
export const [keys, setKeys] = createStore({});
// Provider name -> a key typed in but not saved yet. Never read back from the server.
export const [newKeys, setNewKeys] = createStore({});
export const [dirty, setDirty] = createSignal(false);

export function edit(fn) {
  setCfg(fn);
  setDirty(true);
}

export const providerNames = () => Object.keys(cfg.providers ?? {});
export const voiceNames = () => (cfg.tts ?? []).map((r) => r.name);
