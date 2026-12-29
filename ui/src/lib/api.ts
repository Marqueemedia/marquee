/**
 * Core HTTP transport, `PUBLIC_URL` subpath resolution, CSRF header injection, and error normalization.
 *
 * Owns `resolveBasePath`, `apiUrl`, `ApiClientError`, `apiFetch`, and the global `401` unauthorized
 * hook. Every `/api/v1/*` and mutating request automatically attaches `X-Requested-With: Marquee`
 * and sends same-origin session cookies.
 */
export interface ApiErrorEnvelope {
  error: string;
  code: string;
  request_id?: string;
  details?: Record<string, unknown>;
}

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;
  readonly requestId?: string;
  readonly details?: Record<string, unknown>;

  constructor(
    status: number,
    message: string,
    code = 'api_error',
    requestId?: string,
    details?: Record<string, unknown>,
  ) {
    super(message);
    this.name = 'ApiClientError';
    this.status = status;
    this.code = code;
    this.requestId = requestId;
    this.details = details;
  }
}

declare global {
  interface Window {
    __MARQUEE_BASE_PATH__?: string;
  }
}

function normalizeBasePath(raw: string | undefined | null): string {
  if (!raw) return '';
  let trimmed = raw.trim();
  if (!trimmed || trimmed === '/' || trimmed === '.' || trimmed === './') return '';
  if (!trimmed.startsWith('/')) {
    trimmed = `/${trimmed}`;
  }
  return trimmed.replace(/\/+$/, '');
}

/**
 * Resolves the active PUBLIC_URL base path so subpath reverse-proxy installs
 * route `/api/v1/*`, `/events`, and assets identically.
 */
export function resolveBasePath(): string {
  if (typeof window !== 'undefined') {
    if (window.__MARQUEE_BASE_PATH__) {
      return normalizeBasePath(window.__MARQUEE_BASE_PATH__);
    }
    const baseEl = document.querySelector('base[href]');
    if (baseEl) {
      try {
        const parsed = new URL(baseEl.getAttribute('href') || '/', window.location.origin);
        return normalizeBasePath(parsed.pathname);
      } catch {
        // Fallback to Vite BASE_URL
      }
    }
  }
  return normalizeBasePath(import.meta.env.BASE_URL);
}

export function apiUrl(path: string): string {
  const cleanPath = path.startsWith('/') ? path : `/${path}`;
  const base = resolveBasePath();
  return `${base}${cleanPath}`;
}

const MUTATING_METHODS = new Set(['POST', 'PUT', 'PATCH', 'DELETE']);

export interface ApiFetchOptions extends Omit<RequestInit, 'body'> {
  body?: unknown;
  timeoutMs?: number;
}

type UnauthorizedHandler = (status: number, path: string) => void;
let unauthorizedHandler: UnauthorizedHandler | null = null;

/** Registers a callback fired when an authenticated `/api/v1/*` call returns 401. */
export function setUnauthorizedHandler(handler: UnauthorizedHandler | null): void {
  unauthorizedHandler = handler;
}

/** Triggers the registered unauthorized handler (e.g. when SSE detects a revoked session). */
export function notifyUnauthorized(path = '/api/v1/events'): boolean {
  if (!unauthorizedHandler) return false;
  unauthorizedHandler(401, path);
  return true;
}

export function isApiClientError(err: unknown, status?: number): err is ApiClientError {
  return err instanceof ApiClientError && (status === undefined || err.status === status);
}

/** Human-readable message for any thrown value (prefers the server `ErrorEnvelope.error`). */
export function errorMessage(err: unknown, fallback = 'Request failed'): string {
  if (err instanceof ApiClientError) return err.message || fallback;
  if (err instanceof DOMException && err.name === 'TimeoutError') return 'Request timed out';
  if (err instanceof DOMException && err.name === 'AbortError') return 'Request cancelled';
  if (err instanceof Error) return err.message || fallback;
  return fallback;
}

export async function apiFetch<T>(path: string, options: ApiFetchOptions = {}): Promise<T> {
  const cleanPath = path.startsWith('/') ? path : `/${path}`;
  const method = (options.method ?? 'GET').toUpperCase();
  const headers = new Headers(options.headers);

  if (!headers.has('Accept')) {
    headers.set('Accept', 'application/json');
  }
  const expectsJson = (headers.get('Accept') || '').includes('application/json');

  // CSRF guard contract: every /api/v1/* request carries X-Requested-With: Marquee.
  if (MUTATING_METHODS.has(method) || cleanPath.startsWith('/api/v1')) {
    headers.set('X-Requested-With', 'Marquee');
  }

  let bodyInit: BodyInit | undefined;
  if (options.body !== undefined && options.body !== null) {
    if (
      typeof options.body === 'string' ||
      options.body instanceof FormData ||
      options.body instanceof URLSearchParams ||
      options.body instanceof Blob
    ) {
      bodyInit = options.body;
    } else {
      if (!headers.has('Content-Type')) {
        headers.set('Content-Type', 'application/json');
      }
      bodyInit = JSON.stringify(options.body);
    }
  }

  const controller = new AbortController();
  const timeoutMs = options.timeoutMs ?? 15_000;
  const timer = globalThis.setTimeout(
    () => controller.abort(new DOMException('Request timed out', 'TimeoutError')),
    timeoutMs,
  );

  let signal: AbortSignal = controller.signal;
  let onExternalAbort: (() => void) | null = null;
  if (options.signal) {
    if (typeof AbortSignal.any === 'function') {
      signal = AbortSignal.any([options.signal, controller.signal]);
    } else if (options.signal.aborted) {
      controller.abort(options.signal.reason);
    } else {
      onExternalAbort = () => controller.abort(options.signal?.reason);
      options.signal.addEventListener('abort', onExternalAbort, { once: true });
    }
  }

  try {
    const response = await fetch(apiUrl(cleanPath), {
      ...options,
      method,
      headers,
      body: bodyInit,
      credentials: 'same-origin',
      signal,
    });

    if (response.status === 204) {
      return undefined as T;
    }

    const contentType = response.headers.get('content-type') || '';
    const isJson = contentType.includes('application/json');

    if (!response.ok) {
      if (
        response.status === 401 &&
        unauthorizedHandler &&
        !cleanPath.startsWith('/api/v1/auth/')
      ) {
        unauthorizedHandler(response.status, cleanPath);
      }
      if (isJson) {
        const errBody = (await response.json().catch(() => null)) as ApiErrorEnvelope | null;
        if (errBody && typeof errBody.error === 'string') {
          throw new ApiClientError(
            response.status,
            errBody.error,
            errBody.code || 'api_error',
            errBody.request_id,
            errBody.details,
          );
        }
      }
      const fallbackText = await response.text().catch(() => response.statusText);
      const trimmedFallback = (fallbackText || '').trim();
      const looksHtml =
        contentType.toLowerCase().includes('text/html') || trimmedFallback.startsWith('<');
      const message = looksHtml || !trimmedFallback
        ? response.statusText || `Request failed with status ${response.status}`
        : trimmedFallback.length > 240
          ? `${trimmedFallback.slice(0, 240)}…`
          : trimmedFallback;
      throw new ApiClientError(response.status, message);
    }

    if (!isJson) {
      const text = await response.text();
      if (expectsJson) {
        if (!text.trim()) {
          return undefined as T;
        }
        throw new ApiClientError(
          response.status,
          'Unexpected non-JSON response from server',
          'invalid_response',
        );
      }
      return text as T;
    }
    return (await response.json()) as T;
  } finally {
    globalThis.clearTimeout(timer);
    if (options.signal && onExternalAbort) {
      options.signal.removeEventListener('abort', onExternalAbort);
    }
  }
}
