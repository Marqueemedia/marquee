/**
 * Authentication & session endpoints (`/api/v1/auth/*`).
 */
import { api, type Schema } from '@/lib/http';

export type AuthStatusResponse = Schema<'AuthStatusResponse'>;
export type PrincipalResponse = Schema<'PrincipalResponse'>;
export type SetupBody = Schema<'SetupBody'>;
export type LoginBody = Schema<'LoginBody'>;
export type ChangePasswordBody = Schema<'ChangePasswordBody'>;
export type AuthProvidersResponse = Schema<'AuthProvidersResponse'>;
export type OidcStartBody = Schema<'OidcStartBody'>;
export type OidcStartDto = Schema<'OidcStartDto'>;
export type PlexLoginPinDto = Schema<'PlexLoginPinDto'>;
export type PlexLoginPollDto = Schema<'PlexLoginPollDto'>;
export type PlexPollBody = Schema<'PlexPollBody'>;

/** Arbitrary JSON preferences blob persisted per user (server caps it at 64 KiB). */
export type UserPreferences = Record<string, unknown>;

export function getAuthStatus(signal?: AbortSignal): Promise<AuthStatusResponse> {
  return api.get('/api/v1/auth/status', { signal });
}

export function getAuthProviders(): Promise<AuthProvidersResponse> {
  return api.get('/api/v1/auth/providers');
}

/** Creates the first admin account (only valid while `setup_required`). */
export function setupInitialAdmin(body: SetupBody): Promise<PrincipalResponse> {
  return api.post('/api/v1/auth/setup', { body });
}

export function loginLocal(body: LoginBody): Promise<PrincipalResponse> {
  return api.post('/api/v1/auth/login', { body });
}

/** Logs in with Jellyfin credentials (validated against the configured Jellyfin server). */
export function loginJellyfin(body: LoginBody): Promise<PrincipalResponse> {
  return api.post('/api/v1/auth/jellyfin/login', { body });
}

/** Exchanges trusted-proxy Forward-Auth headers for a Marquee session. */
export function loginForwardAuth(): Promise<PrincipalResponse> {
  return api.post('/api/v1/auth/forward');
}

export async function logoutSession(): Promise<void> {
  await api.post('/api/v1/auth/logout');
}

export function getCurrentUser(signal?: AbortSignal): Promise<PrincipalResponse> {
  return api.get('/api/v1/auth/me', { signal });
}

/** Updates the current user's local password and revokes other active sessions. */
export async function changePassword(body: ChangePasswordBody): Promise<void> {
  await api.post('/api/v1/auth/change-password', { body });
}

/** Starts an OIDC authorization-code flow; redirect the browser to the returned URL. */
export function startOidcLogin(redirectUri: string): Promise<OidcStartDto> {
  return api.post('/api/v1/auth/oidc/start', { body: { redirect_uri: redirectUri } });
}

/** Completes the OIDC flow with the `state`/`code` pair from the IdP redirect via POST. */
export function completeOidcCallback(state: string, code: string): Promise<PrincipalResponse> {
  return api.post('/api/v1/auth/oidc/callback', { body: { state, code } });
}

/** Creates a Plex PIN for "Sign in with Plex"; open its auth URL then poll. */
export function startPlexLogin(): Promise<PlexLoginPinDto> {
  return api.post('/api/v1/auth/plex/start');
}

export function pollPlexLogin(pinId: number): Promise<PlexLoginPollDto> {
  return api.post('/api/v1/auth/plex/poll', { body: { pin_id: pinId } });
}

/** Cookie-session only: API-key principals receive 403. */
export async function getPreferences(): Promise<UserPreferences> {
  const data = await api.get('/api/v1/auth/me/preferences');
  return data && typeof data === 'object' && !Array.isArray(data) ? (data as UserPreferences) : {};
}

/** Replaces the stored preferences blob (PUT, full replacement, ≤ 64 KiB). */
export async function putPreferences(preferences: UserPreferences): Promise<UserPreferences> {
  const data = await api.put('/api/v1/auth/me/preferences', { body: preferences });
  return data && typeof data === 'object' && !Array.isArray(data) ? (data as UserPreferences) : preferences;
}

/**
 * Best-effort server persistence for user appearance preferences.
 * Returns `false` on any failure (unauthenticated, API-key session, payload too large, offline).
 */
export async function updateUserPreferences(preferences: UserPreferences): Promise<boolean> {
  try {
    await putPreferences(preferences);
    return true;
  } catch {
    return false;
  }
}
