/**
 * Security: API keys, active sessions, audit log.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type ApiKeyResponse = Schema<'ApiKeyResponse'>;
export type CreateApiKeyBody = Schema<'CreateApiKeyBody'>;
export type UpdateApiKeyBody = Schema<'UpdateApiKeyBody'>;
export type CreatedApiKeyResponse = Schema<'CreatedApiKeyResponse'>;
export type SessionResponse = Schema<'SessionResponse'>;
export type RevokeSessionsResponse = Schema<'RevokeSessionsResponse'>;
export type AuditLogResponse = Schema<'AuditLogResponse'>;
export type AuditLogPageDto = Schema<'AuditLogPageDto'>;
export type DevicePairQrResponse = Schema<'DevicePairQrResponse'>;

export type AuditLogQuery = NonNullable<QueryParams<Operation<'/api/v1/security/audit-logs', 'get'>>>;

export function listApiKeys(): Promise<ApiKeyResponse[]> {
  return api.get('/api/v1/security/api-keys');
}

/** Creates an API key. The plaintext key is only returned once, in this response. */
export function createApiKey(body: CreateApiKeyBody): Promise<CreatedApiKeyResponse> {
  return api.post('/api/v1/security/api-keys', { body });
}

/** Updates an existing API key's name, scopes, or expiration timestamp. */
export function updateApiKey(id: string, body: UpdateApiKeyBody): Promise<ApiKeyResponse> {
  return api.patch('/api/v1/security/api-keys/{id}', { path: { id }, body });
}

export async function deleteApiKey(id: string): Promise<void> {
  await api.delete('/api/v1/security/api-keys/{id}', { path: { id } });
}

export function listSessions(): Promise<SessionResponse[]> {
  return api.get('/api/v1/security/sessions');
}

export async function revokeSession(id: string): Promise<void> {
  await api.delete('/api/v1/security/sessions/{id}', { path: { id } });
}

export function revokeOtherSessions(): Promise<RevokeSessionsResponse> {
  return api.post('/api/v1/security/sessions/revoke-others');
}

export function listAuditLogs(query?: AuditLogQuery, signal?: AbortSignal): Promise<AuditLogPageDto> {
  return api.get('/api/v1/security/audit-logs', { query, signal });
}

/** Mints a single-use QR pairing code for linking a native iOS/Android companion device. */
export function createDevicePair(): Promise<DevicePairQrResponse> {
  return api.post('/api/v1/auth/device/pair');
}

/** Approves or declines a phone-initiated 6-character device pairing code. */
export async function approveDeviceCode(userCode: string, approve = true): Promise<void> {
  await api.post('/api/v1/auth/device/approve', { body: { user_code: userCode, approve } });
}
