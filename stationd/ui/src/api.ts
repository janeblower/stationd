import { createSignal } from "solid-js";

export type ApiError = Error & {
  readonly status?: number;
  readonly isAuthError?: boolean;
};

export function createApiError(message: string, opts?: { readonly status?: number; readonly isAuthError?: boolean }): ApiError {
  return Object.assign(new Error(message), opts);
}

export function isAuthError(error: unknown): error is ApiError {
  return typeof error === "object" && error !== null && "isAuthError" in error && error.isAuthError === true;
}

export function errorStatus(error: unknown): number | undefined {
  if (typeof error === "object" && error !== null && "status" in error && typeof error.status === "number") {
    return error.status;
  }
  return undefined;
}

export function errorMessage(error: unknown): string {
  if (typeof error === "object" && error !== null && "message" in error && typeof error.message === "string") {
    return error.message;
  }
  return String(error);
}

// Whether the last request reached stationd at all.
export const [online, setOnline] = createSignal(true);

/** Parses JSON from a trusted response or string at an external boundary. */
export function parseJson<T>(raw: string): T {
  // oxlint-disable-next-line typescript/no-unsafe-return
  return JSON.parse(raw);
}

export async function readJson<T>(resp: Response): Promise<T> {
  return parseJson<T>(await resp.text());
}

// X-Stationd marks the request as ours: the server refuses POSTs without it.
export async function api(path: string, body?: unknown): Promise<Response> {
  const init: RequestInit =
    body === undefined
      ? {}
      : {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-Stationd": "1" },
          body: JSON.stringify(body),
        };
  let resp: Response;
  try {
    resp = await fetch(path, init);
  } catch {
    setOnline(false);
    throw new Error("Нет связи со stationd");
  }
  setOnline(true);
  if (resp.status === 401 && path !== "/api/login") {
    throw createApiError("Нужен вход", { status: 401, isAuthError: true });
  }
  if (!resp.ok) {
    let errText = "";
    try {
      const parsed = parseJson<{ error?: string }>(await resp.text());
      if (typeof parsed.error === "string") {
        errText = parsed.error;
      }
    } catch {
      // Non-JSON error body falls back to the HTTP status text below.
    }
    throw createApiError(errText || `HTTP ${resp.status}`, { status: resp.status });
  }
  return resp;
}

export async function apiJson<T>(path: string, body?: unknown): Promise<T> {
  return readJson<T>(await api(path, body));
}
