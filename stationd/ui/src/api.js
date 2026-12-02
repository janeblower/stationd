export class AuthError extends Error {}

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
  const resp = await fetch(path, init);
  if (resp.status === 401 && path !== "/api/login") throw new AuthError("Нужен вход");
  if (!resp.ok) {
    const err = await resp.json().catch(() => ({}));
    throw new Error(err.error || `HTTP ${resp.status}`);
  }
  return resp;
}
