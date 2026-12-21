<script setup lang="ts">
import { AlertTriangle } from 'lucide-vue-next';
import type { AuthFormState, AuthTab } from './types';

const props = defineProps<{
  form: AuthFormState;
  confirmDisableLocal: boolean;
  anyExternalEnabled: boolean;
  canManageUsers?: boolean;
}>();

const emit = defineEmits<{
  'update:confirmDisableLocal': [value: boolean];
  selectTab: [tab: AuthTab];
}>();

function toggleLocalAuth(event: Event): void {
  const input = event.target as HTMLInputElement;
  const next = input.checked;
  if (!next && props.form.local_auth_enabled) {
    input.checked = true;
    emit('update:confirmDisableLocal', true);
    return;
  }
  emit('update:confirmDisableLocal', false);
  props.form.local_auth_enabled = next;
}

function confirmDisable(): void {
  props.form.local_auth_enabled = false;
  emit('update:confirmDisableLocal', false);
}
</script>

<template>
  <div class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="space-y-0.5 min-w-0">
      <div class="text-sm font-semibold text-fg">Local Username &amp; Password Login</div>
      <p class="text-xs text-muted">
        Built-in Marquee accounts. Keep enabled unless another identity provider is tested and active.
      </p>
    </div>
    <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer shrink-0">
      <input
        type="checkbox"
        :checked="form.local_auth_enabled"
        :disabled="canManageUsers === false"
        class="accent-[var(--accent)]"
        @change="toggleLocalAuth($event)"
      />
      <span>{{ form.local_auth_enabled ? 'Enabled' : 'Disabled' }}</span>
    </label>
  </div>

  <div
    v-if="confirmDisableLocal"
    class="rounded-ui border border-warn/40 bg-warn-soft p-3.5 space-y-2.5"
    role="alert"
  >
    <div class="flex items-start gap-2 text-xs text-warn">
      <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
      <div class="space-y-1">
        <div class="font-semibold">Disable local password login?</div>
        <p class="text-fg/90">
          {{
            anyExternalEnabled
              ? 'Make sure you have already verified an external provider can sign in as an Admin before saving.'
              : 'No external authentication provider is enabled right now. Saving with local login disabled will be rejected to prevent lockout.'
          }}
        </p>
      </div>
    </div>
    <div class="flex flex-wrap items-center gap-2">
      <button type="button" class="btn btn-sm btn-danger" @click="confirmDisable">
        Disable Local Login
      </button>
      <button type="button" class="btn btn-sm" @click="emit('update:confirmDisableLocal', false)">
        Keep Enabled
      </button>
    </div>
  </div>

  <label class="block space-y-1 max-w-xs">
    <span class="micro-label">Session Lifetime (days)</span>
    <input
      v-model.number="form.session_lifetime_days"
      type="number"
      min="1"
      max="365"
      :disabled="canManageUsers === false"
      class="field font-mono text-base sm:text-sm"
    />
    <span class="block text-[11px] text-muted">
      Cookie session expiration (1–365 days). Applies to new logins.
    </span>
  </label>

  <div class="space-y-2 pt-2 border-t border-border">
    <div class="micro-label">EXTERNAL IDENTITY PROVIDERS</div>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
      <button
        type="button"
        class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3.5 py-2.5 text-left transition-colors hover:border-accent/60 cursor-pointer"
        @click="emit('selectTab', 'sso')"
      >
        <div class="min-w-0">
          <div class="text-xs font-semibold text-fg">OIDC / OpenID Connect</div>
          <div class="text-[11px] text-muted truncate">
            {{ form.oidc.issuer_url || 'Authelia, Authentik, Pocket ID, Keycloak' }}
          </div>
        </div>
        <span
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
          :class="form.oidc.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
        >
          {{ form.oidc.enabled ? 'ON' : 'OFF' }}
        </span>
      </button>

      <button
        type="button"
        class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3.5 py-2.5 text-left transition-colors hover:border-accent/60 cursor-pointer"
        @click="emit('selectTab', 'plex')"
      >
        <div class="min-w-0">
          <div class="text-xs font-semibold text-fg">Plex Account SSO</div>
          <div class="text-[11px] text-muted truncate">
            Sign in with Plex.tv PIN &amp; explicit access grants
          </div>
        </div>
        <span
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
          :class="form.plex.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
        >
          {{ form.plex.enabled ? 'ON' : 'OFF' }}
        </span>
      </button>

      <button
        type="button"
        class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3.5 py-2.5 text-left transition-colors hover:border-accent/60 cursor-pointer"
        @click="emit('selectTab', 'jellyfin')"
      >
        <div class="min-w-0">
          <div class="text-xs font-semibold text-fg">Jellyfin / Emby</div>
          <div class="text-[11px] text-muted truncate">
            {{ form.jellyfin.server_url || 'Authenticate against your media server' }}
          </div>
        </div>
        <span
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
          :class="form.jellyfin.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
        >
          {{ form.jellyfin.enabled ? 'ON' : 'OFF' }}
        </span>
      </button>

      <button
        type="button"
        class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3.5 py-2.5 text-left transition-colors hover:border-accent/60 cursor-pointer"
        @click="emit('selectTab', 'sso')"
      >
        <div class="min-w-0">
          <div class="text-xs font-semibold text-fg">Reverse Proxy Forward-Auth</div>
          <div class="text-[11px] text-muted truncate">
            {{ form.forward_auth.preset }} · {{ form.forward_auth.user_header }}
          </div>
        </div>
        <span
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
          :class="form.forward_auth.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
        >
          {{ form.forward_auth.enabled ? 'ON' : 'OFF' }}
        </span>
      </button>
    </div>
  </div>
</template>
