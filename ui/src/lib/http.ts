/**
 * Fully typed `/api/v1/*` client derived from the generated OpenAPI contract
 * (`ui/src/api/schema.d.ts`). Every call is routed through `apiFetch` so the
 * PUBLIC_URL base path, `X-Requested-With: Marquee`, timeouts, and the
 * `ErrorEnvelope` → `ApiClientError` mapping stay centralized.
 *
 * Usage:
 *   const page = await api.get('/api/v1/libraries/browse', { query: { library_id: 3 } });
 *   await api.patch('/api/v1/targets/{id}', { path: { id: 7 }, body: { monitored: false } });
 */
import type { components, paths } from '@/api/schema';
import { apiFetch, type ApiFetchOptions } from '@/lib/api';

export type Schemas = components['schemas'];
export type Schema<K extends keyof Schemas> = Schemas[K];

export type HttpMethod = 'get' | 'post' | 'put' | 'patch' | 'delete';

/** All paths that declare an operation for method `M`. */
export type PathsWith<M extends HttpMethod> = {
  [P in keyof paths]: paths[P] extends { [K in M]: infer O } ? (O extends undefined | never ? never : P) : never;
}[keyof paths];

export type Operation<P extends keyof paths, M extends HttpMethod> = NonNullable<paths[P][M]>;

type JsonContent<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** JSON request body for an operation (or `never` when it has none). */
export type RequestBody<O> = O extends { requestBody: infer RB }
  ? JsonContent<RB>
  : O extends { requestBody?: infer RB }
    ? JsonContent<NonNullable<RB>>
    : never;

type ResponseOf<R, S extends number> = S extends keyof R ? R[S] : never;

/** JSON body of the first success response (200 → 201 → 202), `void` for 204/no content. */
export type SuccessBody<O> = O extends { responses: infer R }
  ? [JsonContent<ResponseOf<R, 200>>] extends [never]
    ? [JsonContent<ResponseOf<R, 201>>] extends [never]
      ? [JsonContent<ResponseOf<R, 202>>] extends [never]
        ? void
        : JsonContent<ResponseOf<R, 202>>
      : JsonContent<ResponseOf<R, 201>>
    : JsonContent<ResponseOf<R, 200>>
  : never;

type ParamsOf<O> = O extends { parameters: infer PR } ? PR : Record<string, never>;
export type QueryParams<O> = ParamsOf<O> extends { query?: infer Q } ? ([Q] extends [never] ? never : Q) : never;
export type PathParams<O> = ParamsOf<O> extends { path: infer PP } ? ([PP] extends [never] ? never : PP) : never;

type MaybeKey<K extends string, T> = [T] extends [never] ? { [P in K]?: never } : { [P in K]: T };
type MaybeOptionalKey<K extends string, T> = [T] extends [never] ? { [P in K]?: never } : { [P in K]?: T };

export type RequestOptions<P extends keyof paths, M extends HttpMethod> = MaybeKey<
  'path',
  PathParams<Operation<P, M>>
> &
  MaybeOptionalKey<'query', QueryParams<Operation<P, M>>> &
  MaybeKey<'body', RequestBody<Operation<P, M>>> &
  Omit<ApiFetchOptions, 'body' | 'method'>;

type QueryValue = string | number | boolean | null | undefined | Array<string | number | boolean>;

/** Serializes query params, skipping `undefined`/`null`/empty strings and repeating arrays. */
export function buildQuery(query: Record<string, QueryValue> | undefined): string {
  if (!query) return '';
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === '') continue;
    if (Array.isArray(value)) {
      for (const v of value) params.append(key, String(v));
    } else {
      params.append(key, String(value));
    }
  }
  const qs = params.toString();
  return qs ? `?${qs}` : '';
}

/** Parses a string or number as a positive finite integer, or returns `undefined`. */
export function toPositiveIntOrUndefined(raw: unknown): number | undefined {
  if (raw === null || raw === undefined || raw === '') return undefined;
  const n = typeof raw === 'number' ? raw : Number(String(raw).trim());
  return Number.isInteger(n) && n > 0 ? n : undefined;
}

/** Substitutes `{param}` placeholders with URI-encoded values. */
export function fillPath(template: string, pathParams: Record<string, unknown> | undefined): string {
  return template.replace(/\{([^}]+)\}/g, (_, name: string) => {
    const value = pathParams?.[name];
    if (value === undefined || value === null || String(value).trim() === '') {
      throw new Error(`Missing path parameter "${name}" for ${template}`);
    }
    return encodeURIComponent(String(value));
  });
}

async function request<P extends keyof paths, M extends HttpMethod>(
  method: M,
  path: P,
  options?: RequestOptions<P, M>,
): Promise<SuccessBody<Operation<P, M>>> {
  const { path: pathParams, query, body, ...rest } = (options ?? {}) as {
    path?: Record<string, unknown>;
    query?: Record<string, QueryValue>;
    body?: unknown;
  } & Omit<ApiFetchOptions, 'body' | 'method'>;
  const url = fillPath(String(path), pathParams) + buildQuery(query);
  return apiFetch<SuccessBody<Operation<P, M>>>(url, {
    ...rest,
    method: method.toUpperCase(),
    body,
  });
}

type Args<P extends keyof paths, M extends HttpMethod> =
  // Make the options argument optional when nothing is required.
  [PathParams<Operation<P, M>>] extends [never]
    ? [RequestBody<Operation<P, M>>] extends [never]
      ? [options?: RequestOptions<P, M>]
      : [options: RequestOptions<P, M>]
    : [options: RequestOptions<P, M>];

export const api = {
  get<P extends PathsWith<'get'>>(path: P, ...args: Args<P, 'get'>) {
    return request('get', path, args[0]);
  },
  post<P extends PathsWith<'post'>>(path: P, ...args: Args<P, 'post'>) {
    return request('post', path, args[0]);
  },
  put<P extends PathsWith<'put'>>(path: P, ...args: Args<P, 'put'>) {
    return request('put', path, args[0]);
  },
  patch<P extends PathsWith<'patch'>>(path: P, ...args: Args<P, 'patch'>) {
    return request('patch', path, args[0]);
  },
  delete<P extends PathsWith<'delete'>>(path: P, ...args: Args<P, 'delete'>) {
    return request('delete', path, args[0]);
  },
};
