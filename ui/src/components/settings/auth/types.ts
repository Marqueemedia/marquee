export type AuthTab = 'local' | 'oidc' | 'plex' | 'jellyfin' | 'forward';

export interface GroupRoleRow {
  group: string;
  role: string;
}

export interface AuthFormState {
  local_auth_enabled: boolean;
  session_lifetime_days: number;
  oidc_client_secret: string;
  oidc: {
    enabled: boolean;
    display_name: string;
    issuer_url: string;
    client_id: string;
    scopes: string;
    auto_provision: boolean;
    default_role: string;
    group_claim: string;
    allow_insecure_tls: boolean;
  };
  oidc_group_rows: GroupRoleRow[];
  plex: {
    enabled: boolean;
    auto_provision: boolean;
    default_role: string;
    require_server_access: boolean;
    allowed_machine_ids_text: string;
  };
  jellyfin: {
    enabled: boolean;
    server_url: string;
    server_type: string;
    auto_provision: boolean;
    default_role: string;
    allow_insecure_tls: boolean;
  };
  forward_auth: {
    enabled: boolean;
    preset: string;
    user_header: string;
    email_header: string;
    groups_header: string;
    group_delimiter: string;
    auto_provision: boolean;
    default_role: string;
  };
  forward_group_rows: GroupRoleRow[];
}

export const DEFAULT_ROLE_NAMES = ['Viewer', 'User', 'Moderator', 'Admin'] as const;

export const FORWARD_AUTH_PRESETS = [
  {
    id: 'authelia',
    label: 'Authelia',
    userHeader: 'Remote-User',
    emailHeader: 'Remote-Email',
    groupsHeader: 'Remote-Groups',
    delimiter: ',',
    description: 'Standard Authelia Forward-Auth headers (comma-separated groups).',
  },
  {
    id: 'authentik',
    label: 'Authentik',
    userHeader: 'X-authentik-username',
    emailHeader: 'X-authentik-email',
    groupsHeader: 'X-authentik-groups',
    delimiter: '|',
    description: 'Authentik Proxy Outpost headers (pipe-delimited groups).',
  },
  {
    id: 'pangolin',
    label: 'Pangolin',
    userHeader: 'Remote-User',
    emailHeader: 'Remote-Email',
    groupsHeader: 'Remote-Groups',
    delimiter: ',',
    description: 'Pangolin tunnel identity headers (configure Trusted Proxies for the tunnel peer IP).',
  },
  {
    id: 'tailscale',
    label: 'Tailscale',
    userHeader: 'Tailscale-User-Login',
    emailHeader: 'Tailscale-User-Login',
    groupsHeader: '',
    delimiter: ',',
    description: 'Tailscale Serve / Funnel identity headers.',
  },
  {
    id: 'cloudflare',
    label: 'Cloudflare Access',
    userHeader: 'Cf-Access-Authenticated-User-Email',
    emailHeader: 'Cf-Access-Authenticated-User-Email',
    groupsHeader: '',
    delimiter: ',',
    description: 'Cloudflare Zero Trust Access authenticated email header.',
  },
  {
    id: 'custom',
    label: 'Custom',
    userHeader: 'Remote-User',
    emailHeader: 'Remote-Email',
    groupsHeader: 'Remote-Groups',
    delimiter: ',',
    description: 'Specify custom reverse-proxy identity header names.',
  },
] as const;

export function normalizeRole(role?: string | null): string {
  const trimmed = role?.trim();
  return trimmed || 'Viewer';
}

export function mapToRows(map?: Record<string, string> | null): GroupRoleRow[] {
  if (!map) return [];
  return Object.entries(map).map(([group, role]) => ({
    group,
    role: normalizeRole(role),
  }));
}

export function rowsToMap(rows: GroupRoleRow[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const row of rows) {
    const key = row.group.trim();
    if (key) {
      out[key] = row.role;
    }
  }
  return out;
}
