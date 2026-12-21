/**
 * Declarative UI metadata descriptors for pluggable media server and notification channel targets.
 * Mirrors the backend capability structs in `marquee-integrations` so modals, pickers, and hints
 * stay target-driven without hardcoding provider branches in templates.
 */
import type { MediaServerType, NotificationChannelType } from '@/api/integrations';

export interface MediaServerProviderDescriptor {
  type: MediaServerType;
  label: string;
  shortLabel: string;
  defaultName: string;
  urlPlaceholder: string;
  urlHint: string | null;
  tokenLabel: string;
  tokenPlaceholder: string;
  tokenHint: string | null;
  supportsPinDiscovery: boolean;
}

export const MEDIA_SERVER_PROVIDERS: Record<MediaServerType, MediaServerProviderDescriptor> = {
  plex: {
    type: 'plex',
    label: 'Plex Media Server',
    shortLabel: 'Plex',
    defaultName: 'Plex',
    urlPlaceholder: 'http://plex:32400',
    urlHint: null,
    tokenLabel: 'X-Plex-Token',
    tokenPlaceholder: '',
    tokenHint: null,
    supportsPinDiscovery: true,
  },
  jellyfin: {
    type: 'jellyfin',
    label: 'Jellyfin',
    shortLabel: 'Jellyfin',
    defaultName: 'Jellyfin',
    urlPlaceholder: 'http://jellyfin:8096',
    urlHint: null,
    tokenLabel: 'API Key',
    tokenPlaceholder: '',
    tokenHint: 'Generated in Jellyfin Dashboard → API Keys (sent via Authorization: MediaBrowser).',
    supportsPinDiscovery: false,
  },
  emby: {
    type: 'emby',
    label: 'Emby',
    shortLabel: 'Emby',
    defaultName: 'Emby',
    urlPlaceholder: 'http://emby:8096',
    urlHint: null,
    tokenLabel: 'API Key',
    tokenPlaceholder: '',
    tokenHint: 'Generated in Emby Dashboard → API Keys.',
    supportsPinDiscovery: false,
  },
  silo: {
    type: 'silo',
    label: 'Silo',
    shortLabel: 'Silo',
    defaultName: 'Silo',
    urlPlaceholder: 'http://silo:8090',
    urlHint:
      "Use Silo's primary web server URL and port (default :8090, not the Jellyfin-compat :8096 port).",
    tokenLabel: 'Admin API Key',
    tokenPlaceholder: 'sa_...',
    tokenHint: 'Requires a Silo Admin API key (sa_ prefix) sent via the X-API-Key header.',
    supportsPinDiscovery: false,
  },
};

export const MEDIA_SERVER_PROVIDER_LIST: MediaServerProviderDescriptor[] = [
  MEDIA_SERVER_PROVIDERS.plex,
  MEDIA_SERVER_PROVIDERS.jellyfin,
  MEDIA_SERVER_PROVIDERS.emby,
  MEDIA_SERVER_PROVIDERS.silo,
];

export interface NotificationChannelDescriptor {
  type: NotificationChannelType;
  label: string;
  urlMode: 'none' | 'required' | 'optional';
  urlLabel: string;
  urlPlaceholder: string;
  showWebhookUrlSecret: boolean;
  webhookUrlLabel: string;
  webhookUrlPlaceholder: string;
  showToken: boolean;
  tokenLabel: string;
  tokenHint: string | null;
  showUsername: boolean;
  usernameLabel: string;
  usernamePlaceholder: string;
  usernameHint: string | null;
  showChatId: boolean;
  showUserKey: boolean;
  showSigningSecret: boolean;
  showPriority: boolean;
  priorityLabel: string;
  priorityMin: number | null;
  priorityMax: number | null;
}

export const NOTIFICATION_CHANNEL_PROVIDERS: Record<
  NotificationChannelType,
  NotificationChannelDescriptor
> = {
  discord: {
    type: 'discord',
    label: 'Discord',
    urlMode: 'none',
    urlLabel: '',
    urlPlaceholder: '',
    showWebhookUrlSecret: true,
    webhookUrlLabel: 'Discord Webhook URL',
    webhookUrlPlaceholder: 'https://discord.com/api/webhooks/...',
    showToken: false,
    tokenLabel: '',
    tokenHint: null,
    showUsername: true,
    usernameLabel: 'Username (optional)',
    usernamePlaceholder: 'Marquee',
    usernameHint: null,
    showChatId: false,
    showUserKey: false,
    showSigningSecret: false,
    showPriority: false,
    priorityLabel: '',
    priorityMin: null,
    priorityMax: null,
  },
  ntfy: {
    type: 'ntfy',
    label: 'ntfy',
    urlMode: 'required',
    urlLabel: 'Topic URL',
    urlPlaceholder: 'https://ntfy.sh/my-topic',
    showWebhookUrlSecret: false,
    webhookUrlLabel: '',
    webhookUrlPlaceholder: '',
    showToken: true,
    tokenLabel: 'Access Token / Password (optional)',
    tokenHint: 'Sent as Bearer token, or as HTTP Basic Auth password when Username is also set.',
    showUsername: true,
    usernameLabel: 'Basic Auth Username (optional)',
    usernamePlaceholder: 'marquee',
    usernameHint: null,
    showChatId: false,
    showUserKey: false,
    showSigningSecret: false,
    showPriority: true,
    priorityLabel: 'Priority (1–5, optional)',
    priorityMin: 1,
    priorityMax: 5,
  },
  gotify: {
    type: 'gotify',
    label: 'Gotify',
    urlMode: 'required',
    urlLabel: 'Server URL',
    urlPlaceholder: 'https://gotify.example.com',
    showWebhookUrlSecret: false,
    webhookUrlLabel: '',
    webhookUrlPlaceholder: '',
    showToken: true,
    tokenLabel: 'Application Token',
    tokenHint: null,
    showUsername: false,
    usernameLabel: '',
    usernamePlaceholder: '',
    usernameHint: null,
    showChatId: false,
    showUserKey: false,
    showSigningSecret: false,
    showPriority: true,
    priorityLabel: 'Priority (0–10, optional)',
    priorityMin: 0,
    priorityMax: 10,
  },
  pushover: {
    type: 'pushover',
    label: 'Pushover',
    urlMode: 'optional',
    urlLabel: 'Custom API Base URL (optional)',
    urlPlaceholder: 'https://api.pushover.net',
    showWebhookUrlSecret: false,
    webhookUrlLabel: '',
    webhookUrlPlaceholder: '',
    showToken: true,
    tokenLabel: 'Application API Token',
    tokenHint: null,
    showUsername: false,
    usernameLabel: '',
    usernamePlaceholder: '',
    usernameHint: null,
    showChatId: false,
    showUserKey: true,
    showSigningSecret: false,
    showPriority: true,
    priorityLabel: 'Priority (-2 to 1, optional)',
    priorityMin: -2,
    priorityMax: 1,
  },
  telegram: {
    type: 'telegram',
    label: 'Telegram',
    urlMode: 'optional',
    urlLabel: 'Custom API Base URL (optional)',
    urlPlaceholder: 'https://api.telegram.org',
    showWebhookUrlSecret: false,
    webhookUrlLabel: '',
    webhookUrlPlaceholder: '',
    showToken: true,
    tokenLabel: 'Bot Token',
    tokenHint: null,
    showUsername: false,
    usernameLabel: '',
    usernamePlaceholder: '',
    usernameHint: null,
    showChatId: true,
    showUserKey: false,
    showSigningSecret: false,
    showPriority: false,
    priorityLabel: '',
    priorityMin: null,
    priorityMax: null,
  },
  webhook: {
    type: 'webhook',
    label: 'Custom Webhook',
    urlMode: 'required',
    urlLabel: 'Endpoint URL',
    urlPlaceholder: 'https://hooks.example.com/marquee',
    showWebhookUrlSecret: false,
    webhookUrlLabel: '',
    webhookUrlPlaceholder: '',
    showToken: false,
    tokenLabel: '',
    tokenHint: null,
    showUsername: false,
    usernameLabel: '',
    usernamePlaceholder: '',
    usernameHint: null,
    showChatId: false,
    showUserKey: false,
    showSigningSecret: true,
    showPriority: false,
    priorityLabel: '',
    priorityMin: null,
    priorityMax: null,
  },
};

export const NOTIFICATION_CHANNEL_PROVIDER_LIST: NotificationChannelDescriptor[] = [
  NOTIFICATION_CHANNEL_PROVIDERS.discord,
  NOTIFICATION_CHANNEL_PROVIDERS.ntfy,
  NOTIFICATION_CHANNEL_PROVIDERS.gotify,
  NOTIFICATION_CHANNEL_PROVIDERS.pushover,
  NOTIFICATION_CHANNEL_PROVIDERS.telegram,
  NOTIFICATION_CHANNEL_PROVIDERS.webhook,
];
