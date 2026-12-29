import { createSignal } from "solid-js";
import type { FileError } from "./types.ts";

/** What the server said about a refused request. */
export type ErrorBody = { error?: string; field?: string; path?: string; errors?: Array<FileError> };
export type ApiError = Error & { readonly status: number; readonly body: ErrorBody };

export const isApiError = (error: unknown): error is ApiError => error instanceof Error && "status" in error && "body" in error;
export const errorStatus = (error: unknown): number | undefined => (isApiError(error) ? error.status : undefined);
export const errorBody = (error: unknown): ErrorBody => (isApiError(error) ? error.body : {});
export const errorMessage = (error: unknown): string => (error instanceof Error ? error.message : String(error));

// Whether the last request reached stationd at all.
export const [online, setOnline] = createSignal(true);

export const [signedIn, setSignedIn] = createSignal(true);

/** Parses JSON from a trusted response or string at an external boundary. */
export function parseJson<T>(raw: string): T {
  // oxlint-disable-next-line typescript/no-unsafe-return
  return JSON.parse(raw);
}

// X-Stationd marks the request as ours: the server refuses POSTs without it.
export async function api(path: string, body?: unknown): Promise<Response> {
  const init: RequestInit =
    body === undefined
      ? {}
      : { method: "POST", headers: { "Content-Type": "application/json", "X-Stationd": "1" }, body: JSON.stringify(body) };
  let resp: Response;
  try {
    resp = await fetch(path, init);
  } catch {
    setOnline(false);
    throw new Error("Нет связи с колонкой");
  }
  setOnline(true);
  if (resp.ok) {
    return resp;
  }
  if (resp.status === 401 && path !== "/api/login") {
    setSignedIn(false);
  }
  let parsed: ErrorBody = {};
  try {
    parsed = parseJson<ErrorBody>(await resp.text());
  } catch {
    // Not JSON: the status says it.
  }
  throw Object.assign(new Error(parsed.error ?? `Ошибка HTTP ${resp.status}`), { status: resp.status, body: parsed });
}

export async function apiJson<T>(path: string, body?: unknown): Promise<T> {
  return parseJson<T>(await (await api(path, body)).text());
}
