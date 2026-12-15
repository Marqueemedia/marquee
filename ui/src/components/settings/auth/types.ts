export type AuthTab = 'local' | 'sso' | 'plex' | 'jellyfin';

export type SsoProviderKind = 'oidc' | 'forward';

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

export type OidcProviderPresetId =
  | 'custom'
  | 'authelia'
  | 'authentik'
  | 'pocketid'
  | 'keycloak';

export interface OidcProviderPreset {
  id: OidcProviderPresetId;
  label: string;
  displayName: string;
  issuerPlaceholder: string;
  issuerHint: string;
  scopes: string;
  groupClaim: string;
  secretPlaceholder: string;
  secretHint: string;
  setupSteps: readonly string[];
}

export const OIDC_PROVIDER_PRESETS: readonly OidcProviderPreset[] = [
  {
    id: 'custom',
    label: 'Generic / Custom OIDC',
    displayName: 'SSO',
    issuerPlaceholder: 'https://auth.example.com',
    issuerHint: 'Base URL where /.well-known/openid-configuration is served.',
    scopes: 'openid profile email groups',
    groupClaim: 'groups',
    secretPlaceholder: 'Optional for public PKCE clients',
    secretHint: 'Marquee uses PKCE S256, so public clients work without a secret; confidential clients require one.',
    setupSteps: [
      'Create an OAuth 2.0 / OIDC application in your identity provider and register the Callback / Redirect URI above.',
      'Enable Authorization Code flow with PKCE (S256).',
      'Enter the Issuer URL, Client ID, and (if confidential) Client Secret below, then click Test.',
    ],
  },
  {
    id: 'authelia',
    label: 'Authelia',
    displayName: 'Authelia',
    issuerPlaceholder: 'https://auth.example.com',
    issuerHint: 'Your Authelia root URL (no trailing path).',
    scopes: 'openid profile email groups',
    groupClaim: 'groups',
    secretPlaceholder: 'Client secret (or leave blank if public)',
    secretHint: 'Works as a public PKCE client (no secret) or as a confidential client with a client secret.',
    setupSteps: [
      'Add a client entry under identity_providers.oidc.clients in Authelia configuration.yml.',
      'Add the Callback / Redirect URI above to redirect_uris and allow scopes: openid, profile, email, groups.',
      'Set grant_types to [authorization_code] and enable PKCE (require_pkce: true, pkce_challenge_method: S256).',
    ],
  },
  {
    id: 'authentik',
    label: 'Authentik',
    displayName: 'Authentik',
    issuerPlaceholder: 'https://auth.example.com/application/o/marquee/',
    issuerHint: 'Must include the full /application/o/<app-slug>/ path from Authentik.',
    scopes: 'openid profile email',
    groupClaim: 'groups',
    secretPlaceholder: 'Client Secret from Authentik provider',
    secretHint: 'Authentik defaults to Confidential (requires Client Secret). Leave blank only if Client Type is set to Public.',
    setupSteps: [
      'Create an OAuth2/OpenID Provider and Application in Authentik, and paste the Callback / Redirect URI into Redirect URIs.',
      'Under Advanced protocol settings, keep the default openid, email, and profile Property Mappings (Authentik includes groups in profile).',
      'Copy the OpenID Configuration Issuer URL (ending in /application/o/<slug>/), Client ID, and Client Secret.',
    ],
  },
  {
    id: 'pocketid',
    label: 'Pocket ID',
    displayName: 'Pocket ID',
    issuerPlaceholder: 'https://id.example.com',
    issuerHint: 'Your Pocket ID root URL (no trailing path).',
    scopes: 'openid profile email groups',
    groupClaim: 'groups',
    secretPlaceholder: 'Optional (leave blank for Public Client)',
    secretHint: 'Pocket ID supports Public Clients with PKCE (no secret needed) or Confidential clients with a secret.',
    setupSteps: [
      'Create a new OIDC Client in Pocket ID and paste the Callback / Redirect URI into Callback URLs.',
      'Enable "Public Client" (with PKCE) to skip the secret, or copy the generated Client Secret.',
      'Assign users to User Groups in Pocket ID if you plan to use Group-to-Role mapping below.',
    ],
  },
  {
    id: 'keycloak',
    label: 'Keycloak',
    displayName: 'Keycloak',
    issuerPlaceholder: 'https://keycloak.example.com/realms/master',
    issuerHint: 'Include /realms/<realm-name> in the Issuer URL.',
    scopes: 'openid profile email',
    groupClaim: 'groups',
    secretPlaceholder: 'Client Secret (if Client authentication is ON)',
    secretHint: 'Required when "Client authentication" is enabled in Keycloak; leave blank for public clients with PKCE S256.',
    setupSteps: [
      'Create an OpenID Connect client in your Keycloak realm and add the Callback / Redirect URI to Valid redirect URIs.',
      'Under Advanced settings, set Proof Key for Code Exchange Code Challenge Method to S256.',
      'For role mapping: add a "Group Membership" protocol mapper to the client scope with Token Claim Name set to groups.',
    ],
  },
] as const;

export function detectOidcProviderPreset(issuerUrl: string, displayName: string): OidcProviderPresetId {
  const issuer = issuerUrl.trim().toLowerCase();
  if (issuer.includes('/application/o/')) return 'authentik';
  if (issuer.includes('/realms/')) return 'keycloak';

  const name = displayName.trim().toLowerCase();
  if (name === 'authelia') return 'authelia';
  if (name === 'authentik') return 'authentik';
  if (name === 'pocket id' || name === 'pocketid') return 'pocketid';
  if (name === 'keycloak') return 'keycloak';

  return 'custom';
}

export const FORWARD_AUTH_PRESETS = [
  {
    id: 'authelia',
    label: 'Authelia',
    userHeader: 'Remote-User',
    emailHeader: 'Remote-Email',
    groupsHeader: 'Remote-Groups',
    delimiter: ',',
    description: 'Standard Authelia Forward-Auth headers (comma-separated groups).',
    setupSteps: [
      'Configure your reverse proxy (Traefik, Nginx, or Caddy) to use Authelia Forward-Auth middleware in front of Marquee.',
      'Ensure your reverse proxy forwards the Remote-User, Remote-Email, and Remote-Groups response headers from Authelia.',
      'Add your reverse proxy IP or CIDR to Trusted Proxies under Settings → General → Network & URLs.',
    ],
  },
  {
    id: 'authentik',
    label: 'Authentik',
    userHeader: 'X-authentik-username',
    emailHeader: 'X-authentik-email',
    groupsHeader: 'X-authentik-groups',
    delimiter: '|',
    description: 'Authentik Proxy Outpost headers (pipe-delimited groups).',
    setupSteps: [
      'Create a Proxy Provider (Forward auth — single application or domain level) and attach it to your Authentik Outpost.',
      'Configure your reverse proxy to forward X-authentik-username, X-authentik-email, and X-authentik-groups headers.',
      'Add your reverse proxy IP or CIDR to Trusted Proxies under Settings → General → Network & URLs.',
    ],
  },
  {
    id: 'pangolin',
    label: 'Pangolin',
    userHeader: 'Remote-User',
    emailHeader: 'Remote-Email',
    groupsHeader: 'Remote-Groups',
    delimiter: ',',
    description: 'Pangolin tunnel identity headers (configure Trusted Proxies for the tunnel peer IP).',
    setupSteps: [
      'Enable Platform SSO / Identity Headers on your Marquee resource in Pangolin.',
      'Verify Pangolin sends Remote-User, Remote-Email, and Remote-Groups headers to the upstream Marquee container.',
      'Add the Newt / Pangolin tunnel peer IP or CIDR to Trusted Proxies under Settings → General → Network & URLs.',
    ],
  },
  {
    id: 'tailscale',
    label: 'Tailscale',
    userHeader: 'Tailscale-User-Login',
    emailHeader: 'Tailscale-User-Login',
    groupsHeader: '',
    delimiter: ',',
    description: 'Tailscale Serve / Funnel identity headers.',
    setupSteps: [
      'Expose Marquee via `tailscale serve` so Tailscale injects Tailscale-User-Login headers on tailnet requests.',
      'Leave Groups Header blank (Tailscale Serve does not send group headers) and pick the Default Role below.',
      'Add the Tailscale node / localhost proxy IP to Trusted Proxies under Settings → General → Network & URLs.',
    ],
  },
  {
    id: 'cloudflare',
    label: 'Cloudflare Access',
    userHeader: 'Cf-Access-Authenticated-User-Email',
    emailHeader: 'Cf-Access-Authenticated-User-Email',
    groupsHeader: '',
    delimiter: ',',
    description: 'Cloudflare Zero Trust Access authenticated email header.',
    setupSteps: [
      'Protect your Marquee hostname with a Cloudflare Zero Trust Access application behind your Cloudflare Tunnel.',
      'Ensure Cloudflare Access policies restrict who can reach Marquee; Cloudflare injects Cf-Access-Authenticated-User-Email.',
      'Add your cloudflared / reverse proxy peer IP to Trusted Proxies under Settings → General → Network & URLs.',
    ],
  },
  {
    id: 'custom',
    label: 'Custom',
    userHeader: 'Remote-User',
    emailHeader: 'Remote-Email',
    groupsHeader: 'Remote-Groups',
    delimiter: ',',
    description: 'Specify custom reverse-proxy identity header names.',
    setupSteps: [
      'Configure your reverse proxy to authenticate requests and strip any client-supplied copies of these headers before setting them.',
      'Enter the exact User, Email, and (optional) Groups header names and delimiter emitted by your proxy below.',
      'Add your reverse proxy IP or CIDR to Trusted Proxies under Settings → General → Network & URLs.',
    ],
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
