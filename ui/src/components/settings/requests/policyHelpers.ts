/**
 * Pure helper functions for formatting, normalizing, and diffing role/user request policies,
 * quality-profile grants, and rolling quota specs across RequestsSettingsView components.
 */
import type {
  RoleProfileGrantSpec,
  RoleRequestPolicyResponse,
  UserRequestPolicyResponse,
} from '@/api/requests';

export const PRIVILEGED_PERMISSIONS = new Set([
  'system.settings',
  'system.users',
  'system.audit',
  'library.manage',
  'library.delete',
  'queue.manage',
  'requests.manage',
]);

export interface EffectiveProfileBadge {
  key: string;
  label: string;
  auto: boolean;
}

export interface EffectiveProfilesSummary {
  unrestricted: boolean;
  items: EffectiveProfileBadge[];
}

export function isPrivilegedRole(rp: RoleRequestPolicyResponse): boolean {
  if (rp.role_name === 'Admin') return true;
  return rp.permissions.some((p) => PRIVILEGED_PERMISSIONS.has(p));
}

export function mergeRoleGrants(
  roleIds: string[],
  rolePolicyById: Map<string, RoleRequestPolicyResponse>,
): RoleProfileGrantSpec[] {
  const byKey = new Map<string, RoleProfileGrantSpec>();
  for (const rid of roleIds) {
    const rp = rolePolicyById.get(rid);
    if (!rp) continue;
    for (const g of rp.profile_grants) {
      const k = `${g.media_type}:${g.quality_profile_id}`;
      const existing = byKey.get(k);
      if (!existing || g.auto_approve === true) {
        byKey.set(k, { ...g });
      }
    }
  }
  return Array.from(byKey.values());
}

export function summarizeEffectiveProfiles(
  u: UserRequestPolicyResponse,
  rolePolicyById: Map<string, RoleRequestPolicyResponse>,
  profileNameMap: Map<string, string>,
): EffectiveProfilesSummary {
  if (u.roles.includes('Admin')) {
    return { unrestricted: true, items: [] };
  }
  const inherited = mergeRoleGrants(u.role_ids.map(String), rolePolicyById);
  const map = new Map<string, { mediaType: string; profileId: string; auto: boolean }>();
  for (const g of inherited) {
    map.set(`${g.media_type}:${g.quality_profile_id}`, {
      mediaType: g.media_type,
      profileId: String(g.quality_profile_id),
      auto: g.auto_approve === true,
    });
  }
  for (const ov of u.profile_overrides) {
    const k = `${ov.media_type}:${ov.quality_profile_id}`;
    if (ov.effect === 'deny') {
      map.delete(k);
    } else {
      const prev = map.get(k);
      map.set(k, {
        mediaType: ov.media_type,
        profileId: String(ov.quality_profile_id),
        auto:
          ov.auto_approve === null || ov.auto_approve === undefined
            ? (prev?.auto ?? false)
            : ov.auto_approve,
      });
    }
  }
  const items = Array.from(map.entries()).map(([key, v]) => {
    const prefix = v.mediaType === 'movie' ? 'Movies' : v.mediaType === 'series' ? 'TV' : 'Anime';
    const name = profileNameMap.get(v.profileId) ?? `#${v.profileId}`;
    return { key, label: `${prefix}: ${name}`, auto: v.auto };
  });
  return { unrestricted: false, items };
}

export function summarizeRoleGrants(
  grants: RoleProfileGrantSpec[],
  profileNameMap: Map<string, string>,
): EffectiveProfileBadge[] {
  return grants.map((g) => {
    const prefix = g.media_type === 'movie' ? 'Movies' : g.media_type === 'series' ? 'TV' : 'Anime';
    const name = profileNameMap.get(String(g.quality_profile_id)) ?? `#${g.quality_profile_id}`;
    return {
      key: `${g.media_type}:${g.quality_profile_id}`,
      label: `${prefix}: ${name}`,
      auto: g.auto_approve === true,
    };
  });
}

export function formatQuotaSummary(
  limit: number | null | undefined,
  windowDays: number | null | undefined,
): string {
  if (limit === null || limit === undefined) return 'Inherit';
  if (limit === 0) return 'Unlimited';
  return `${limit} / ${windowDays ?? 7}d`;
}

export function formatLiveBucket(bucket: {
  limit: number;
  used: number;
  unlimited: boolean;
  window_days: number;
}): string {
  if (bucket.unlimited) return 'Unlimited';
  return `${bucket.used}/${bucket.limit} (${bucket.window_days}d)`;
}

export function parseOptionalInt(raw: string | number | null | undefined): number | null {
  const trimmed = String(raw ?? '').trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? Math.trunc(n) : null;
}

export function authProviderLabel(provider: string): string {
  switch (provider.toLowerCase()) {
    case 'plex':
      return 'Plex';
    case 'local':
      return 'Local';
    case 'jellyfin':
      return 'Jellyfin';
    case 'oidc':
      return 'OIDC';
    case 'forward_auth':
      return 'Forward Auth';
    default:
      return provider;
  }
}
