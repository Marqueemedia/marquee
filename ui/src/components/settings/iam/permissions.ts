/**
 * Pure RBAC permission metadata and IAM badge/label helpers shared by `/settings/iam` components.
 */
import type { RoleResponse, UserIdentityResponse, UserResponse } from '@/api/iam';

export interface PermMeta {
  key: string;
  label: string;
  description: string;
  group: 'Library' | 'Queue & Downloads' | 'Requests' | 'System & Security';
}

export const BUILT_IN_ROLE_NAMES = new Set(['Admin', 'Moderator', 'User', 'Requester', 'Viewer']);
export const MANUAL_ROLE_SOURCES = new Set(['manual', 'local', 'invite']);

export const PERMISSION_META: PermMeta[] = [
  { key: 'library.view', label: 'View Library', description: 'Browse movies, series, anime, and details.', group: 'Library' },
  { key: 'library.manage', label: 'Manage Library', description: 'Add, edit, scan, search, and organize titles.', group: 'Library' },
  { key: 'library.delete', label: 'Delete Media', description: 'Remove titles and delete files from disk.', group: 'Library' },
  { key: 'calendar.view', label: 'View Calendar', description: 'View upcoming release & air-date schedules.', group: 'Library' },
  { key: 'queue.view', label: 'View Queue', description: 'Inspect active downloads, history, and blocklist.', group: 'Queue & Downloads' },
  { key: 'queue.manage', label: 'Manage Queue', description: 'Grab releases, cancel/retry downloads, manual import.', group: 'Queue & Downloads' },
  { key: 'requests.create', label: 'Create Requests', description: 'Submit media requests using granted quality profiles.', group: 'Requests' },
  { key: 'requests.auto_approve', label: 'Auto-Approve Requests', description: 'Automatically approve requests when profile grants inherit approval.', group: 'Requests' },
  { key: 'requests.unlimited', label: 'Unlimited Quota', description: 'Bypass rolling movie and TV request limits.', group: 'Requests' },
  { key: 'requests.manage', label: 'Manage Requests', description: 'Review, approve, decline, and configure request policies.', group: 'Requests' },
  { key: 'lists.personal', label: 'Personal Import Lists', description: 'Connect personal Trakt, MDBList, Plex, TMDB, Simkl, AniList, MAL, Letterboxd, or RSS lists in Profile.', group: 'Requests' },
  { key: 'system.settings', label: 'System Settings', description: 'Modify instance, quality, indexer, and integration settings.', group: 'System & Security' },
  { key: 'system.users', label: 'Manage Users & Roles', description: 'Create/edit users, roles, and external auth grants.', group: 'System & Security' },
  { key: 'system.audit', label: 'Audit & Logs', description: 'Inspect security audit trails and system logs.', group: 'System & Security' },
];

export const PERM_GROUPS = ['Library', 'Queue & Downloads', 'Requests', 'System & Security'] as const;

export function permLabel(key: string): string {
  return PERMISSION_META.find((p) => p.key === key)?.label ?? key;
}

export function isBuiltInRole(r: RoleResponse): boolean {
  return Boolean(r.is_system) || BUILT_IN_ROLE_NAMES.has(r.name);
}

export function loginIdentities(u: UserResponse): UserIdentityResponse[] {
  return (u.identities ?? []).filter((ident) => ident.provider !== 'mdblist');
}

export function roleSourceBadge(u: UserResponse, roleName: string): string | null {
  const assignments = u.role_assignments ?? [];
  const match = assignments.find((a) => a.role_name === roleName && a.source !== 'manual');
  return match ? match.source : null;
}
