import { createSignal } from "solid-js";

export class AuthError extends Error {}

// Whether the last request reached stationd at all.
export const [online, setOnline] = createSignal(true);

// X-Stationd marks the request as ours: the server refuses POSTs without it.
export async function api(path, body) {
  const init =
    body === undefined
      ? {}
      : {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-Stationd": "1" },
          body: JSON.stringify(body),
        };
  let resp;
  try {
    resp = await fetch(path, init);
  } catch {
    setOnline(false);
    throw new Error("Нет связи со stationd");
  }
  setOnline(true);
  if (resp.status === 401 && path !== "/api/login") throw new AuthError("Нужен вход");
  if (!resp.ok) {
    const err = await resp.json().catch(() => ({}));
    throw Object.assign(new Error(err.error || `HTTP ${resp.status}`), { status: resp.status });
  }
  return resp;
}
