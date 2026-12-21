/**
 * Identity & access management: users, per-user permission overrides, roles.
 */
import { api, type Schema } from '@/lib/http';

export type UserResponse = Schema<'UserResponse'>;
export type UserIdentityResponse = Schema<'UserIdentityResponse'>;
export type UserRoleAssignmentResponse = Schema<'UserRoleAssignmentResponse'>;
export type CreateUserBody = Schema<'CreateUserBody'>;
export type UpdateUserBody = Schema<'UpdateUserBody'>;
export type SetOverridesBody = Schema<'SetOverridesBody'>;
export type PermissionOverrideDto = Schema<'PermissionOverrideDto'>;
export type PermissionEffect = Schema<'PermissionEffect'>;
export type RoleResponse = Schema<'RoleResponse'>;
export type SaveRoleBody = Schema<'SaveRoleBody'>;
export type UserSessionResponse = Schema<'SessionResponse'>;

// ── Users ────────────────────────────────────────────────────────────────

export function listUsers(): Promise<UserResponse[]> {
  return api.get('/api/v1/iam/users');
}

export function getUser(id: string): Promise<UserResponse> {
  return api.get('/api/v1/iam/users/{id}', { path: { id } });
}

export function createUser(body: CreateUserBody): Promise<UserResponse> {
  return api.post('/api/v1/iam/users', { body });
}

export function updateUser(id: string, body: UpdateUserBody): Promise<UserResponse> {
  return api.patch('/api/v1/iam/users/{id}', { path: { id }, body });
}

/** Deletes a user (server rejects removing the last Admin). */
export async function deleteUser(id: string): Promise<void> {
  await api.delete('/api/v1/iam/users/{id}', { path: { id } });
}

/** Replaces the user's full set of allow/deny permission overrides. */
export function setUserOverrides(id: string, body: SetOverridesBody): Promise<UserResponse> {
  return api.put('/api/v1/iam/users/{id}/overrides', { path: { id }, body });
}

/** Lists active sessions for a specific user (requires interactive session + system.users). */
export function listUserSessionsAdmin(id: string): Promise<UserSessionResponse[]> {
  return api.get('/api/v1/iam/users/{id}/sessions', { path: { id } });
}

/** Unlinks a specific external login identity from a user (requires interactive session + system.users). */
export async function revokeUserIdentityAdmin(userId: string, identityId: string): Promise<void> {
  await api.delete('/api/v1/iam/users/{id}/identities/{identity_id}', {
    path: { id: userId, identity_id: identityId },
  });
}

// ── Roles ────────────────────────────────────────────────────────────────

export function listRoles(): Promise<RoleResponse[]> {
  return api.get('/api/v1/iam/roles');
}

export function createRole(body: SaveRoleBody): Promise<RoleResponse> {
  return api.post('/api/v1/iam/roles', { body });
}

export function updateRole(id: string, body: SaveRoleBody): Promise<RoleResponse> {
  return api.patch('/api/v1/iam/roles/{id}', { path: { id }, body });
}

export async function deleteRole(id: string): Promise<void> {
  await api.delete('/api/v1/iam/roles/{id}', { path: { id } });
}
