<script setup lang="ts">
import { computed } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertTriangle,
  KeyRound,
  Pencil,
  Plus,
  Power,
  Shield,
  Trash2,
} from 'lucide-vue-next';
import {
  FORWARD_AUTH_PRESETS,
  OIDC_PROVIDER_PRESETS,
  detectOidcProviderPreset,
  type AuthFormState,
  type SsoProviderKind,
} from './types';

const props = defineProps<{
  form: AuthFormState;
  oidcConfigured: boolean;
  forwardConfigured: boolean;
  hasOidcSecret: boolean;
  trustedProxiesConfigured: boolean;
  busy: boolean;
}>();

const emit = defineEmits<{
  add: [];
  edit: [kind: SsoProviderKind];
  toggle: [kind: SsoProviderKind];
  remove: [kind: SsoProviderKind];
}>();

const oidcPresetLabel = computed(() => {
  const id = detectOidcProviderPreset(props.form.oidc.issuer_url, props.form.oidc.display_name);
  return OIDC_PROVIDER_PRESETS.find((p) => p.id === id)?.label ?? 'OIDC';
});

const forwardPresetLabel = computed(
  () =>
    FORWARD_AUTH_PRESETS.find((p) => p.id === props.form.forward_auth.preset)?.label ?? 'Custom',
);

const canAddMore = computed(() => !props.oidcConfigured || !props.forwardConfigured);
const bothEnabled = computed(() => props.form.oidc.enabled && props.form.forward_auth.enabled);
</script>

<template>
  <div class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="space-y-0.5 min-w-0">
      <div class="text-sm font-semibold text-fg">Single Sign-On (SSO)</div>
      <p class="text-xs text-muted">
        Configure an OIDC / OpenID Connect provider or Reverse Proxy Forward-Auth.
      </p>
    </div>
    <button
      v-if="canAddMore"
      type="button"
      class="btn btn-primary btn-sm shrink-0"
      :disabled="busy"
      @click="emit('add')"
    >
      <Plus class="h-3.5 w-3.5" />
      <span>Add SSO Provider</span>
    </button>
  </div>

  <div
    v-if="bothEnabled"
    class="flex items-start gap-2 rounded-ui border border-warn/40 bg-warn-soft p-3 text-xs"
    role="status"
  >
    <AlertTriangle class="h-4 w-4 shrink-0 text-warn mt-0.5" />
    <div class="space-y-0.5">
      <div class="font-semibold text-warn">Both OIDC and Forward-Auth are active</div>
      <p class="text-fg/85">
        You normally only need one SSO method active at a time. Forward-Auth logs users in at the reverse proxy, while OIDC adds a sign-in button on Marquee’s login page.
      </p>
    </div>
  </div>

  <!-- Empty State -->
  <div
    v-if="!oidcConfigured && !forwardConfigured"
    class="rounded-ui border border-dashed border-border bg-bg/60 px-5 py-8 text-center space-y-3"
  >
    <div class="mx-auto flex h-10 w-10 items-center justify-center rounded-full bg-obi text-muted">
      <KeyRound class="h-5 w-5" />
    </div>
    <div class="space-y-1 max-w-md mx-auto">
      <div class="text-sm font-semibold text-fg">No SSO provider configured</div>
      <p class="text-xs text-muted">
        Add an <strong>OIDC</strong> provider (Authentik, Authelia, Pocket ID, Keycloak) for a “Sign in with…” button, or <strong>Forward-Auth</strong> if your reverse proxy (Tailscale, Cloudflare Access, Pangolin) already handles login.
      </p>
    </div>
    <button
      type="button"
      class="btn btn-primary btn-sm"
      :disabled="busy"
      @click="emit('add')"
    >
      <Plus class="h-3.5 w-3.5" />
      <span>Add SSO Provider</span>
    </button>
  </div>

  <!-- Configured Provider Cards -->
  <div v-else class="space-y-3">
    <!-- OIDC Card -->
    <div
      v-if="oidcConfigured"
      class="rounded-ui border border-border bg-bg p-4 space-y-3"
    >
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div class="flex items-start gap-2.5 min-w-0 flex-1">
          <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-ui bg-obi text-accent">
            <KeyRound class="h-4 w-4" />
          </div>
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="text-sm font-semibold text-fg">
                {{ form.oidc.display_name || oidcPresetLabel }}
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-accent/15 text-accent">
                OIDC / SSO
              </span>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                :class="form.oidc.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ form.oidc.enabled ? 'Active' : 'Disabled' }}
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted break-all">
              {{ form.oidc.issuer_url || 'No issuer URL set' }}
            </div>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="busy"
            :title="form.oidc.enabled ? 'Disable OIDC' : 'Enable OIDC'"
            @click="emit('toggle', 'oidc')"
          >
            <Power class="h-3.5 w-3.5" :class="form.oidc.enabled ? 'text-ok' : 'text-muted'" />
            <span>{{ form.oidc.enabled ? 'Disable' : 'Enable' }}</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="busy"
            @click="emit('edit', 'oidc')"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err hover:border-err/50"
            :disabled="busy"
            aria-label="Remove OIDC provider"
            @click="emit('remove', 'oidc')"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-x-4 gap-y-1.5 pt-2 border-t border-border/60 text-[11px] text-muted font-mono">
        <span>Client: <strong class="text-fg font-medium">{{ form.oidc.client_id || '—' }}</strong></span>
        <span>Auth: <strong class="text-fg font-medium">{{ hasOidcSecret ? 'Secret stored' : 'Public PKCE' }}</strong></span>
        <span>Default role: <strong class="text-fg font-medium">{{ form.oidc.default_role }}</strong></span>
        <span>Auto-provision: <strong class="text-fg font-medium">{{ form.oidc.auto_provision ? 'On' : 'Off' }}</strong></span>
        <span>Group rules: <strong class="text-fg font-medium">{{ form.oidc_group_rows.length }}</strong></span>
      </div>
    </div>

    <!-- Forward-Auth Card -->
    <div
      v-if="forwardConfigured"
      class="rounded-ui border border-border bg-bg p-4 space-y-3"
    >
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div class="flex items-start gap-2.5 min-w-0 flex-1">
          <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-ui bg-obi text-accent">
            <Shield class="h-4 w-4" />
          </div>
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="text-sm font-semibold text-fg">
                {{ forwardPresetLabel }}
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-accent/15 text-accent">
                Forward-Auth
              </span>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                :class="form.forward_auth.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ form.forward_auth.enabled ? 'Active' : 'Disabled' }}
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted break-all">
              User: {{ form.forward_auth.user_header }}
              <template v-if="form.forward_auth.groups_header">
                · Groups: {{ form.forward_auth.groups_header }}
              </template>
            </div>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="busy"
            :title="form.forward_auth.enabled ? 'Disable Forward-Auth' : 'Enable Forward-Auth'"
            @click="emit('toggle', 'forward')"
          >
            <Power class="h-3.5 w-3.5" :class="form.forward_auth.enabled ? 'text-ok' : 'text-muted'" />
            <span>{{ form.forward_auth.enabled ? 'Disable' : 'Enable' }}</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="busy"
            @click="emit('edit', 'forward')"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err hover:border-err/50"
            :disabled="busy"
            aria-label="Remove Forward-Auth provider"
            @click="emit('remove', 'forward')"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <div
        v-if="!trustedProxiesConfigured"
        class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-warn/40 bg-warn-soft px-3 py-2 text-xs"
        role="alert"
      >
        <div class="flex items-center gap-1.5 text-warn font-medium">
          <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
          <span>No Trusted Proxies configured — Forward-Auth headers will be ignored until set.</span>
        </div>
        <RouterLink to="/settings/general" class="text-xs font-semibold text-accent hover:underline shrink-0">
          Open Network &amp; URLs
        </RouterLink>
      </div>

      <div class="flex flex-wrap items-center gap-x-4 gap-y-1.5 pt-2 border-t border-border/60 text-[11px] text-muted font-mono">
        <span>Email header: <strong class="text-fg font-medium">{{ form.forward_auth.email_header || '—' }}</strong></span>
        <span>Default role: <strong class="text-fg font-medium">{{ form.forward_auth.default_role }}</strong></span>
        <span>Auto-provision: <strong class="text-fg font-medium">{{ form.forward_auth.auto_provision ? 'On' : 'Off' }}</strong></span>
        <span>Group rules: <strong class="text-fg font-medium">{{ form.forward_group_rows.length }}</strong></span>
      </div>
    </div>
  </div>
</template>
