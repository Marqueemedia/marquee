/**
 * Human-readable formatter for security and operational audit log events (`AuditLogResponse`).
 *
 * Translates raw backend event keys and JSON metadata payloads into display labels and concise
 * summaries for the Security Settings audit log viewer while preserving raw payloads for inspection.
 */
import type { AuditLogResponse } from '@/api/security';

export interface FormattedAuditEvent {
  label: string;
  summary: string;
  rawType: string;
  rawDetails: string | null;
}

const EVENT_LABELS: Record<string, string> = {
  // Authentication & Sessions
  'auth.setup': 'Initial Setup Completed',
  'auth.login': 'Signed In',
  'auth.login_success': 'Signed In',
  'auth.login_failed': 'Sign-In Failed',
  'auth.logout': 'Signed Out',
  'auth.password_changed': 'Password Changed',
  'auth.password_change_failed': 'Password Change Failed',
  'auth.permission_denied': 'Permission Denied',
  'auth.rate_limited': 'Sign-In Rate Limited',
  'auth.admin_recovery': 'Admin Recovery Used',
  'auth.auto_provisioned': 'User Auto-Provisioned',
  'auth.external_roles_synced': 'External Roles Synced',
  'auth.external_access_granted': 'External Access Granted',
  'auth.external_access_revoked': 'External Access Revoked',
  'account.plex_linked': 'Plex Account Linked',
  'account.plex_unlinked': 'Plex Account Unlinked',
  'session.revoked': 'Session Revoked',
  'session.revoked_all': 'All Other Sessions Revoked',

  // Security & API Keys
  'api_key.created': 'API Key Created',
  'api_key.updated': 'API Key Updated',
  'api_key.deleted': 'API Key Revoked',
  'security.permission_denied': 'Permission Denied',
  'security.api_key_rate_limited': 'API Key Rate Limited',
  'security.rate_limited': 'Rate Limit Triggered',
  'security.csrf_rejected': 'Blocked Invalid Request (CSRF)',
  'iam.user_created': 'User Created',
  'iam.user_updated': 'User Updated',
  'iam.user_deleted': 'User Deleted',
  'iam.user_overrides_updated': 'User Overrides Updated',
  'iam.identity_revoked': 'External Identity Unlinked',
  'iam.role_created': 'Role Created',
  'iam.role_updated': 'Role Updated',
  'iam.role_deleted': 'Role Deleted',
  'invites.created': 'Invite Created',
  'invites.revoked': 'Invite Revoked',
  'invites.redeemed': 'Invite Redeemed',
  'requests.role_policy_updated': 'Role Request Policy Updated',
  'requests.user_policy_updated': 'User Request Policy Updated',
  'import_list.created': 'Import List Created',
  'import_list.updated': 'Import List Updated',
  'import_list.deleted': 'Import List Deleted',
  'import_list.trakt_oauth_updated': 'Import List Trakt OAuth Updated',

  // Media & Libraries
  'media.target_deleted': 'Library Entry Removed',
  'media.item_deleted': 'Media Item Deleted',
  'media.file_deleted': 'Media File Deleted',
  'media.file_updated': 'Media File Updated',
  'media.manual_import': 'Manual Import',
  'media.requested': 'Media Requested',
  'media.target_move_queued': 'Media Move Queued',
  'media.targets_bulk_edited': 'Bulk Edited Library Items',
  'library.created': 'Library Created',
  'library.deleted': 'Library Deleted',
  'library.root_folder_added': 'Root Folder Added',
  'library.root_folder_deleted': 'Root Folder Removed',

  // Queue & Downloads
  'queue.item_removed': 'Queue Item Removed',
  'queue.bulk_removed': 'Queue Items Removed',
  'downloads.marked_failed': 'Download Marked Failed',
  'downloads.history_marked_failed': 'History Item Marked Failed',
  'downloads.blocklist_added': 'Release Added to Blocklist',
  'downloads.blocklist_deleted': 'Blocklist Entry Removed',
  'downloads.blocklist_cleared': 'Blocklist Cleared',

  // Integrations
  'integration.download_client_created': 'Download Client Added',
  'integration.download_client_updated': 'Download Client Updated',
  'integration.download_client_deleted': 'Download Client Removed',
  'integration.indexer_created': 'Indexer Added',
  'integration.indexer_updated': 'Indexer Updated',
  'integration.indexer_deleted': 'Indexer Removed',
  'integration.media_server_created': 'Media Server Added',
  'integration.media_server_updated': 'Media Server Updated',
  'integration.media_server_deleted': 'Media Server Removed',
  'integration.notification_created': 'Notification Channel Added',
  'integration.notification_updated': 'Notification Channel Updated',
  'integration.notification_deleted': 'Notification Channel Removed',
  'integration.notification_tested': 'Notification Channel Tested',
  'integration.prowlarr_updated': 'Prowlarr Settings Updated',
  'integration.prowlarr_sync_triggered': 'Prowlarr Sync Triggered',
  'integration.remote_path_mapping_created': 'Remote Path Mapping Added',
  'integration.remote_path_mapping_updated': 'Remote Path Mapping Updated',
  'integration.remote_path_mapping_deleted': 'Remote Path Mapping Removed',

  // Quality & Routing
  'quality.profile_created': 'Quality Profile Created',
  'quality.profile_updated': 'Quality Profile Updated',
  'quality.profile_deleted': 'Quality Profile Deleted',
  'quality.profile_cloned_to_advanced': 'Quality Profile Cloned to Advanced',
  'quality.custom_format_created': 'Custom Format Created',
  'quality.custom_format_updated': 'Custom Format Updated',
  'quality.custom_format_deleted': 'Custom Format Deleted',
  'quality.definition_updated': 'Quality Size Limit Updated',
  'quality.definition_preset_applied': 'Quality Size Preset Applied',
  'quality.delay_profile_created': 'Delay Profile Created',
  'quality.delay_profile_updated': 'Delay Profile Updated',
  'quality.delay_profile_deleted': 'Delay Profile Deleted',
  'quality.release_profile_created': 'Release Profile Created',
  'quality.release_profile_updated': 'Release Profile Updated',
  'quality.release_profile_deleted': 'Release Profile Deleted',
  'quality.bad_groups_updated': 'Bad Release Groups Updated',
  'quality.bad_groups_refreshed': 'Bad Release Groups Refreshed',
  'quality.catalog_imported': 'Quality Catalog Imported',
  'quality.raw_payload_imported': 'Quality Config Imported',
  'quality.sync_settings_updated': 'Quality Sync Settings Updated',
  'quality.sync_source_created': 'Quality Sync Source Added',
  'quality.sync_source_updated': 'Quality Sync Source Updated',
  'quality.sync_source_deleted': 'Quality Sync Source Removed',
  'quality.sync_source_triggered': 'Quality Sync Triggered',
  'routing.rule_created': 'Routing Rule Created',
  'routing.rule_updated': 'Routing Rule Updated',
  'routing.rule_deleted': 'Routing Rule Deleted',
  'routing.rules_reordered': 'Routing Rules Reordered',
  'routing.settings_updated': 'Routing Settings Updated',
  'routing.reconcile_queued': 'Routing Reconcile Queued',

  // Settings, Jobs, System
  'settings.general_updated': 'General Settings Updated',
  'settings.auth_updated': 'Auth Settings Updated',
  'settings.automation_updated': 'Automation Settings Updated',
  'settings.email_updated': 'Email Settings Updated',
  'settings.email_tested': 'Test Email Sent',
  'settings.metadata_updated': 'Metadata Settings Updated',
  'calendar.feed_token_rotated': 'Calendar Feed Token Rotated',
  'jobs.cancelled': 'Background Job Cancelled',
  'schedules.triggered': 'Scheduled Task Run',
  'system.backup_created': 'Backup Created',
  'system.backup_deleted': 'Backup Deleted',
  'system.backup_restored': 'Backup Restored',
  'system.database_restore_staged': 'Database Restore Staged',
  'system.database_restore_cancelled': 'Database Restore Cancelled',
  'system.outbox_dismissed': 'Outbox Event Dismissed',
  'system.outbox_replayed': 'Outbox Event Replayed',
  'artwork.sync_triggered': 'Artwork Sync Triggered',
  'artwork.cache_cleared': 'Artwork Cache Cleared',
  'tag.deleted': 'Tag Deleted',
};

const FIELD_LABELS: Record<string, string> = {
  target_id: 'Target',
  media_item_id: 'Media Item',
  file_id: 'File',
  library_id: 'Library',
  job_id: 'Job',
  user_id: 'User',
  username: 'Username',
  name: 'Name',
  title: 'Title',
  kind: 'Type',
  provider: 'Provider',
  path: 'Path',
  count: 'Count',
  deleted: 'Deleted',
  updated: 'Updated',
  reason: 'Reason',
  delete_files: 'Delete files',
  add_import_exclusion: 'Import exclusion',
  blocklist: 'Blocklist',
  remove_from_client: 'Remove from client',
  scopes: 'Scopes',
};

function titleize(raw: string): string {
  return raw
    .replace(/[._-]+/g, ' ')
    .trim()
    .replace(/\b\w/g, (ch) => ch.toUpperCase());
}

function asRecord(details: unknown): Record<string, unknown> | null {
  if (!details || typeof details !== 'object' || Array.isArray(details)) return null;
  return details as Record<string, unknown>;
}

function str(d: Record<string, unknown>, key: string): string | null {
  const v = d[key];
  if (typeof v === 'string' && v.trim()) return v.trim();
  if (typeof v === 'number' && Number.isFinite(v)) return String(v);
  return null;
}

function num(d: Record<string, unknown>, key: string): number | null {
  const v = d[key];
  if (typeof v === 'number' && Number.isFinite(v)) return v;
  if (typeof v === 'string' && v.trim() && !Number.isNaN(Number(v))) return Number(v);
  return null;
}

function bool(d: Record<string, unknown>, key: string): boolean | null {
  const v = d[key];
  return typeof v === 'boolean' ? v : null;
}

function formatGenericDetails(d: Record<string, unknown>): string {
  const parts: string[] = [];
  for (const [key, val] of Object.entries(d)) {
    if (val === null || val === undefined || val === '') continue;
    const label = FIELD_LABELS[key] ?? titleize(key);
    if (typeof val === 'boolean') {
      parts.push(`${label}: ${val ? 'Yes' : 'No'}`);
    } else if (Array.isArray(val)) {
      if (val.length === 0) continue;
      const preview = val.slice(0, 4).map((v) => String(v)).join(', ');
      parts.push(`${label}: ${val.length > 4 ? `${preview} (+${val.length - 4})` : preview}`);
    } else if (typeof val === 'object') {
      parts.push(`${label}: ${JSON.stringify(val)}`);
    } else if (key.endsWith('_id')) {
      parts.push(`${label} #${String(val)}`);
    } else {
      parts.push(`${label}: ${String(val)}`);
    }
  }
  return parts.join(' · ');
}

function buildSummary(ev: AuditLogResponse): string {
  const d = asRecord(ev.details);
  if (!d) {
    if (ev.event_type === 'auth.login_success' || ev.event_type === 'auth.login') {
      return ev.provider ? `Signed in via ${ev.provider}.` : 'Signed in successfully.';
    }
    if (ev.event_type === 'auth.logout') return 'Signed out of session.';
    return '';
  }

  switch (ev.event_type) {
    case 'media.target_deleted': {
      const targetId = str(d, 'target_id');
      const title = str(d, 'title');
      const deleteFiles = bool(d, 'delete_files');
      const exclusion = bool(d, 'add_import_exclusion');
      const subject = title
        ? `"${title}"${targetId ? ` (#${targetId})` : ''}`
        : targetId
          ? `target #${targetId}`
          : 'library entry';
      const notes: string[] = [];
      if (deleteFiles === true) notes.push('files deleted from disk');
      else if (deleteFiles === false) notes.push('files kept on disk');
      if (exclusion === true) notes.push('added to import exclusions');
      return `Removed ${subject}${notes.length ? ` (${notes.join(', ')})` : ''}.`;
    }

    case 'media.item_deleted': {
      const itemId = str(d, 'media_item_id') ?? str(d, 'id');
      const title = str(d, 'title');
      const deleteFiles = bool(d, 'delete_files');
      const subject = title ? `"${title}"` : itemId ? `media item #${itemId}` : 'media item';
      const fileNote =
        deleteFiles === true ? ' and deleted files from disk' : deleteFiles === false ? ' (files kept on disk)' : '';
      return `Deleted ${subject}${fileNote}.`;
    }

    case 'media.file_deleted': {
      const path = str(d, 'path') ?? str(d, 'relative_path');
      const fileId = str(d, 'file_id');
      return path
        ? `Deleted file ${path}.`
        : fileId
          ? `Deleted media file #${fileId}.`
          : 'Deleted a media file.';
    }

    case 'media.targets_bulk_edited': {
      const count = num(d, 'count') ?? num(d, 'updated') ?? num(d, 'target_count');
      return count !== null
        ? `Updated ${count} library ${count === 1 ? 'entry' : 'entries'} in bulk.`
        : formatGenericDetails(d);
    }

    case 'queue.item_removed':
    case 'queue.bulk_removed': {
      const count = num(d, 'count') ?? num(d, 'removed');
      const blocklist = bool(d, 'blocklist');
      const fromClient = bool(d, 'remove_from_client');
      const notes: string[] = [];
      if (blocklist === true) notes.push('blocklisted');
      if (fromClient === true) notes.push('removed from download client');
      const base =
        count !== null
          ? `Removed ${count} queue ${count === 1 ? 'item' : 'items'}`
          : 'Removed item from queue';
      return `${base}${notes.length ? ` (${notes.join(', ')})` : ''}.`;
    }

    case 'auth.login_success':
    case 'auth.login': {
      const username = str(d, 'username');
      const provider = ev.provider ?? str(d, 'provider');
      if (username && provider) return `${username} signed in via ${provider}.`;
      if (username) return `${username} signed in.`;
      if (provider) return `Signed in via ${provider}.`;
      return formatGenericDetails(d);
    }

    case 'auth.login_failed': {
      const username = str(d, 'username');
      const reason = str(d, 'reason');
      const parts = [username ? `Account "${username}"` : null, reason ? reason : null].filter(Boolean);
      return parts.length ? `Failed sign-in attempt (${parts.join(' — ')}).` : 'Failed sign-in attempt.';
    }

    case 'api_key.created':
    case 'api_key.updated':
    case 'api_key.deleted': {
      const name = str(d, 'name');
      const action =
        ev.event_type === 'api_key.created'
          ? 'Created'
          : ev.event_type === 'api_key.updated'
            ? 'Updated'
            : 'Revoked';
      return name ? `${action} API key "${name}".` : formatGenericDetails(d);
    }

    case 'system.backup_created':
    case 'system.backup_deleted':
    case 'system.backup_restored': {
      const name = str(d, 'filename') ?? str(d, 'name') ?? str(d, 'backup_id');
      const action =
        ev.event_type === 'system.backup_created'
          ? 'Created'
          : ev.event_type === 'system.backup_deleted'
            ? 'Deleted'
            : 'Restored';
      return name ? `${action} backup ${name}.` : `${action} system backup.`;
    }

    case 'system.database_restore_staged': {
      const name = str(d, 'filename');
      return name
        ? `Staged SQLite database restore from ${name} for next restart.`
        : 'Staged SQLite database restore for next restart.';
    }

    case 'system.database_restore_cancelled':
      return 'Cancelled pending SQLite database restore.';

    default:
      return formatGenericDetails(d);
  }
}

export function formatAuditEvent(ev: AuditLogResponse): FormattedAuditEvent {
  const label = EVENT_LABELS[ev.event_type] ?? titleize(ev.event_type);
  const summary = buildSummary(ev);
  const rawDetails = ev.details ? JSON.stringify(ev.details, null, 2) : null;
  return {
    label,
    summary,
    rawType: ev.event_type,
    rawDetails,
  };
}
