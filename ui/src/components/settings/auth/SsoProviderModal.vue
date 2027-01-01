<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  Info,
  KeyRound,
  Loader2,
  Shield,
  ShieldCheck,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { testOidcDiscovery, type TestOidcDiscoveryResponse } from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import GroupRoleMappingEditor from './GroupRoleMappingEditor.vue';
import {
  FORWARD_AUTH_PRESETS,
  OIDC_PROVIDER_PRESETS,
  detectOidcProviderPreset,
  type AuthFormState,
  type GroupRoleRow,
  type OidcProviderPreset,
  type OidcProviderPresetId,
  type SsoProviderKind,
} from './types';

export interface SaveOidcPayload {
  oidc: AuthFormState['oidc'];
  groupRows: GroupRoleRow[];
  secret: string;
  clearSecret: boolean;
}

export interface SaveForwardPayload {
  forward_auth: AuthFormState['forward_auth'];
  groupRows: GroupRoleRow[];
}

const props = defineProps<{
  open: boolean;
  mode: 'add' | 'edit';
  initialKind: SsoProviderKind | null;
  oidcConfigured: boolean;
  forwardConfigured: boolean;
  form: AuthFormState;
  oidcRedirectUri: string;
  hasOidcSecret: boolean;
  trustedProxiesConfigured: boolean;
  roleOptions: string[];
  saving: boolean;
  saveError?: string;
}>();

const emit = defineEmits<{
  close: [];
  saveOidc: [payload: SaveOidcPayload];
  saveForward: [payload: SaveForwardPayload];
}>();

const selectedKind = ref<SsoProviderKind>('oidc');
const oidcPresetId = ref<OidcProviderPresetId>('authelia');
const showSetupGuide = ref(true);
const showOidcSecret = ref(false);
const clearOidcSecret = ref(false);
const oidcSecretDraft = ref('');
const MOBILE_OIDC_REDIRECT_URI = 'marquee://auth/oidc/callback';
const copiedRedirect = ref(false);
const copiedMobileRedirect = ref(false);
let redirectCopyTimer: ReturnType<typeof setTimeout> | null = null;
let mobileRedirectCopyTimer: ReturnType<typeof setTimeout> | null = null;
const testingOidc = ref(false);
const oidcTestResult = ref<TestOidcDiscoveryResponse | null>(null);
const oidcTestError = ref('');
const modalError = ref('');

const oidcDraft = reactive<AuthFormState['oidc']>({
  enabled: true,
  display_name: 'Authelia',
  issuer_url: '',
  client_id: '',
  scopes: 'openid profile email groups',
  auto_provision: false,
  default_role: 'Viewer',
  group_claim: 'groups',
  allow_insecure_tls: false,
});
const oidcGroupRows = ref<GroupRoleRow[]>([]);

const forwardDraft = reactive<AuthFormState['forward_auth']>({
  enabled: true,
  preset: 'authelia',
  user_header: 'Remote-User',
  email_header: 'Remote-Email',
  groups_header: 'Remote-Groups',
  group_delimiter: ',',
  auto_provision: false,
  default_role: 'Viewer',
});
const forwardGroupRows = ref<GroupRoleRow[]>([]);

const activeOidcPreset = computed<OidcProviderPreset>(
  () => OIDC_PROVIDER_PRESETS.find((p) => p.id === oidcPresetId.value) ?? OIDC_PROVIDER_PRESETS[0],
);

const activeForwardPreset = computed(
  () =>
    FORWARD_AUTH_PRESETS.find((p) => p.id === forwardDraft.preset) ??
    FORWARD_AUTH_PRESETS[FORWARD_AUTH_PRESETS.length - 1],
);

const DEFAULT_OIDC_DISPLAY_NAMES = new Set(
  OIDC_PROVIDER_PRESETS.map((p) => p.displayName.toLowerCase()),
);

const modalTitle = computed(() => {
  if (props.mode === 'edit') {
    return selectedKind.value === 'oidc' ? 'Edit OIDC / SSO Provider' : 'Edit Forward-Auth Provider';
  }
  return 'Add SSO Provider';
});

const modalSubtitle = computed(() =>
  props.mode === 'edit'
    ? 'Update provider settings and save immediately.'
    : 'Choose an authentication method, pick your provider, and configure its required fields.',
);

function resetDraftsFromProps(): void {
  modalError.value = '';
  oidcTestResult.value = null;
  oidcTestError.value = '';
  showOidcSecret.value = false;
  clearOidcSecret.value = false;
  oidcSecretDraft.value = '';
  copiedRedirect.value = false;

  if (props.initialKind) {
    selectedKind.value = props.initialKind;
  } else if (props.oidcConfigured && !props.forwardConfigured) {
    selectedKind.value = 'forward';
  } else {
    selectedKind.value = 'oidc';
  }

  // Hydrate OIDC draft
  if (props.mode === 'edit' || props.oidcConfigured) {
    Object.assign(oidcDraft, { ...props.form.oidc });
    oidcGroupRows.value = props.form.oidc_group_rows.map((r) => ({ ...r }));
    oidcPresetId.value = detectOidcProviderPreset(oidcDraft.issuer_url, oidcDraft.display_name);
    showSetupGuide.value = false;
  } else {
    oidcPresetId.value = 'authelia';
    const preset = activeOidcPreset.value;
    Object.assign(oidcDraft, {
      enabled: true,
      display_name: preset.displayName,
      issuer_url: '',
      client_id: '',
      scopes: preset.scopes,
      auto_provision: false,
      default_role: props.form.oidc.default_role || 'Viewer',
      group_claim: preset.groupClaim,
      allow_insecure_tls: false,
    });
    oidcGroupRows.value = [];
    showSetupGuide.value = true;
  }

  // Hydrate Forward-Auth draft
  if (props.mode === 'edit' || props.forwardConfigured) {
    Object.assign(forwardDraft, { ...props.form.forward_auth });
    forwardGroupRows.value = props.form.forward_group_rows.map((r) => ({ ...r }));
  } else {
    const preset = FORWARD_AUTH_PRESETS[0];
    Object.assign(forwardDraft, {
      enabled: true,
      preset: preset.id,
      user_header: preset.userHeader,
      email_header: preset.emailHeader,
      groups_header: preset.groupsHeader,
      group_delimiter: preset.delimiter,
      auto_provision: false,
      default_role: props.form.forward_auth.default_role || 'Viewer',
    });
    forwardGroupRows.value = [];
  }
}

function clearSensitiveDrafts(): void {
  oidcSecretDraft.value = '';
  showOidcSecret.value = false;
  clearOidcSecret.value = false;
}

function clearCopyTimers(): void {
  if (redirectCopyTimer) {
    clearTimeout(redirectCopyTimer);
    redirectCopyTimer = null;
  }
  if (mobileRedirectCopyTimer) {
    clearTimeout(mobileRedirectCopyTimer);
    mobileRedirectCopyTimer = null;
  }
}

onBeforeUnmount(() => {
  clearSensitiveDrafts();
  clearCopyTimers();
});

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      resetDraftsFromProps();
    } else {
      clearSensitiveDrafts();
    }
  },
  { immediate: true },
);

function selectKind(kind: SsoProviderKind): void {
  if (props.mode === 'edit') return;
  selectedKind.value = kind;
  modalError.value = '';
  oidcTestResult.value = null;
  oidcTestError.value = '';
}

function onOidcPresetChange(event: Event): void {
  const nextId = (event.target as HTMLSelectElement).value as OidcProviderPresetId;
  const preset = OIDC_PROVIDER_PRESETS.find((p) => p.id === nextId);
  if (!preset) return;

  oidcPresetId.value = preset.id;
  showSetupGuide.value = true;

  const currentName = oidcDraft.display_name.trim().toLowerCase();
  if (!currentName || DEFAULT_OIDC_DISPLAY_NAMES.has(currentName)) {
    oidcDraft.display_name = preset.displayName;
  }
  oidcDraft.scopes = preset.scopes;
  oidcDraft.group_claim = preset.groupClaim;
}

function onForwardPresetChange(event: Event): void {
  const presetId = (event.target as HTMLSelectElement).value;
  const preset = FORWARD_AUTH_PRESETS.find((p) => p.id === presetId);
  forwardDraft.preset = presetId;
  showSetupGuide.value = true;
  if (preset && preset.id !== 'custom') {
    forwardDraft.user_header = preset.userHeader;
    forwardDraft.email_header = preset.emailHeader;
    forwardDraft.groups_header = preset.groupsHeader;
    forwardDraft.group_delimiter = preset.delimiter;
  }
}

async function copyRedirectUri(): Promise<void> {
  const ok = await copyToClipboard(props.oidcRedirectUri);
  if (ok) {
    copiedRedirect.value = true;
    if (redirectCopyTimer) clearTimeout(redirectCopyTimer);
    redirectCopyTimer = setTimeout(() => {
      copiedRedirect.value = false;
    }, 1800);
  } else {
    modalError.value = 'Unable to copy automatically — please select and copy the redirect URI manually.';
  }
}

async function copyMobileRedirectUri(): Promise<void> {
  const ok = await copyToClipboard(MOBILE_OIDC_REDIRECT_URI);
  if (ok) {
    copiedMobileRedirect.value = true;
    if (mobileRedirectCopyTimer) clearTimeout(mobileRedirectCopyTimer);
    mobileRedirectCopyTimer = setTimeout(() => {
      copiedMobileRedirect.value = false;
    }, 1800);
  } else {
    modalError.value = 'Unable to copy automatically — please select and copy the mobile redirect URI manually.';
  }
}

async function runOidcTest(): Promise<void> {
  testingOidc.value = true;
  oidcTestResult.value = null;
  oidcTestError.value = '';
  try {
    oidcTestResult.value = await testOidcDiscovery({
      issuer_url: oidcDraft.issuer_url.trim(),
      allow_insecure_tls: oidcDraft.allow_insecure_tls,
    });
  } catch (err) {
    oidcTestError.value =
      err instanceof ApiClientError ? err.message : 'OIDC discovery test failed.';
  } finally {
    testingOidc.value = false;
  }
}

function handleSubmit(): void {
  if (props.saving) return;
  modalError.value = '';
  if (selectedKind.value === 'oidc') {
    if (!oidcDraft.issuer_url.trim()) {
      modalError.value = 'Issuer URL is required for OIDC / SSO.';
      return;
    }
    if (!oidcDraft.client_id.trim()) {
      modalError.value = 'Client ID is required for OIDC / SSO.';
      return;
    }
    emit('saveOidc', {
      oidc: {
        ...oidcDraft,
        display_name: oidcDraft.display_name.trim() || activeOidcPreset.value.displayName,
        issuer_url: oidcDraft.issuer_url.trim(),
        client_id: oidcDraft.client_id.trim(),
        scopes: oidcDraft.scopes.trim() || 'openid profile email',
        group_claim: oidcDraft.group_claim.trim() || 'groups',
      },
      groupRows: oidcGroupRows.value.map((r) => ({ ...r })),
      secret: oidcSecretDraft.value,
      clearSecret: clearOidcSecret.value,
    });
    return;
  }

  if (!forwardDraft.user_header.trim()) {
    modalError.value = 'User Header is required for Forward-Auth.';
    return;
  }
  emit('saveForward', {
    forward_auth: {
      ...forwardDraft,
      user_header: forwardDraft.user_header.trim(),
      email_header: forwardDraft.email_header.trim(),
      groups_header: forwardDraft.groups_header.trim(),
      group_delimiter: forwardDraft.group_delimiter || ',',
    },
    groupRows: forwardGroupRows.value.map((r) => ({ ...r })),
  });
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="modalTitle"
    :subtitle="modalSubtitle"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="sso-provider-form" class="space-y-4" @submit.prevent="handleSubmit">
      <p v-if="modalError || saveError" class="alert alert-err" role="alert">{{ modalError || saveError }}</p>

      <!-- Step 1: Method selector (only shown when adding) -->
      <div v-if="mode === 'add'" class="space-y-2">
        <span class="micro-label block">1. Authentication Method</span>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <button
            type="button"
            class="flex items-start gap-2.5 rounded-ui border p-3 text-left transition-colors cursor-pointer"
            :class="
              selectedKind === 'oidc'
                ? 'border-accent bg-accent/10'
                : 'border-border bg-bg hover:border-accent/50'
            "
            @click="selectKind('oidc')"
          >
            <KeyRound
              class="h-4 w-4 shrink-0 mt-0.5"
              :class="selectedKind === 'oidc' ? 'text-accent' : 'text-muted'"
            />
            <div class="min-w-0 space-y-0.5">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="text-xs font-semibold text-fg">OIDC / OpenID Connect</span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip bg-ok-soft text-ok">
                  Recommended
                </span>
                <span
                  v-if="oidcConfigured"
                  class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip bg-obi text-muted"
                >
                  Configured
                </span>
              </div>
              <p class="text-[11px] text-muted">
                Adds a “Sign in with…” button on Marquee’s login page using signed tokens.
              </p>
            </div>
          </button>

          <button
            type="button"
            class="flex items-start gap-2.5 rounded-ui border p-3 text-left transition-colors cursor-pointer"
            :class="
              selectedKind === 'forward'
                ? 'border-accent bg-accent/10'
                : 'border-border bg-bg hover:border-accent/50'
            "
            @click="selectKind('forward')"
          >
            <Shield
              class="h-4 w-4 shrink-0 mt-0.5"
              :class="selectedKind === 'forward' ? 'text-accent' : 'text-muted'"
            />
            <div class="min-w-0 space-y-0.5">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="text-xs font-semibold text-fg">Reverse Proxy Forward-Auth</span>
                <span
                  v-if="forwardConfigured"
                  class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip bg-obi text-muted"
                >
                  Configured
                </span>
              </div>
              <p class="text-[11px] text-muted">
                Zero-click login via trusted HTTP headers from Tailscale, Cloudflare Access, Pangolin, or your proxy.
              </p>
            </div>
          </button>
        </div>
      </div>

      <!-- OIDC Provider Fields -->
      <template v-if="selectedKind === 'oidc'">
        <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 items-end">
            <label class="block space-y-1">
              <span class="micro-label">{{ mode === 'add' ? '2. ' : '' }}Identity Provider</span>
              <select
                :value="oidcPresetId"
                class="field text-base sm:text-sm"
                aria-label="OIDC Identity Provider"
                @change="onOidcPresetChange"
              >
                <option v-for="preset in OIDC_PROVIDER_PRESETS" :key="preset.id" :value="preset.id">
                  {{ preset.label }}
                </option>
              </select>
            </label>
            <div class="flex items-center justify-between sm:justify-end gap-3">
              <button
                type="button"
                class="inline-flex items-center gap-1.5 text-xs font-medium text-accent hover:underline cursor-pointer"
                :aria-expanded="showSetupGuide"
                @click="showSetupGuide = !showSetupGuide"
              >
                <Info class="h-3.5 w-3.5 shrink-0" />
                <span>{{ activeOidcPreset.label }} setup guide</span>
                <ChevronDown v-if="showSetupGuide" class="h-3.5 w-3.5 shrink-0" />
                <ChevronRight v-else class="h-3.5 w-3.5 shrink-0" />
              </button>
              <label class="inline-flex items-center gap-1.5 text-xs font-medium text-fg cursor-pointer shrink-0">
                <input v-model="oidcDraft.enabled" type="checkbox" class="accent-[var(--accent)]" />
                <span>Enabled</span>
              </label>
            </div>
          </div>

          <div
            v-if="showSetupGuide"
            class="rounded-ui border border-border/80 bg-obi/40 p-3 text-xs text-muted space-y-1.5"
          >
            <div class="font-medium text-fg">{{ activeOidcPreset.label }} checklist</div>
            <ol class="list-decimal list-inside space-y-1">
              <li v-for="(step, idx) in activeOidcPreset.setupSteps" :key="idx">{{ step }}</li>
            </ol>
          </div>
        </div>

        <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
          <div class="space-y-1.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="micro-label">CALLBACK / REDIRECT URI (REGISTER IN YOUR IDP)</span>
              <button type="button" class="btn btn-sm" @click="copyRedirectUri">
                <Check v-if="copiedRedirect" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedRedirect ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
            <code class="block font-mono text-xs text-fg break-all">{{ oidcRedirectUri }}</code>
          </div>
          <div class="border-t border-border/70 pt-2 space-y-1.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="micro-label">MOBILE APP REDIRECT URI (OPTIONAL — ANDROID / IOS)</span>
              <button type="button" class="btn btn-sm" @click="copyMobileRedirectUri">
                <Check v-if="copiedMobileRedirect" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedMobileRedirect ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
            <code class="block font-mono text-xs text-fg break-all">{{ MOBILE_OIDC_REDIRECT_URI }}</code>
          </div>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Button Display Name</span>
            <input
              v-model="oidcDraft.display_name"
              type="text"
              class="field text-base sm:text-sm"
              :placeholder="activeOidcPreset.displayName"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Issuer URL</span>
            <div class="flex items-center gap-1.5">
              <input
                v-model="oidcDraft.issuer_url"
                type="url"
                class="field font-mono text-base sm:text-sm flex-1 min-w-0"
                :placeholder="activeOidcPreset.issuerPlaceholder"
              />
              <button
                type="button"
                class="btn btn-sm shrink-0"
                :disabled="testingOidc || !oidcDraft.issuer_url.trim()"
                @click="runOidcTest"
              >
                <Loader2 v-if="testingOidc" class="h-3.5 w-3.5 animate-spin" />
                <ShieldCheck v-else class="h-3.5 w-3.5" />
                <span>Test</span>
              </button>
            </div>
            <span class="block text-[11px] text-muted">{{ activeOidcPreset.issuerHint }}</span>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Client ID</span>
            <input v-model="oidcDraft.client_id" type="text" autocomplete="off" class="field font-mono text-base sm:text-sm" />
          </label>
          <div class="space-y-1">
            <div class="flex items-center justify-between gap-2">
              <span class="micro-label">
                Client Secret
                <span v-if="hasOidcSecret && !clearOidcSecret" class="text-ok">(stored)</span>
                <span v-else-if="clearOidcSecret" class="text-warn">(will clear)</span>
              </span>
              <div class="flex items-center gap-1.5">
                <button
                  v-if="hasOidcSecret && !clearOidcSecret"
                  type="button"
                  class="text-[11px] text-err hover:underline cursor-pointer"
                  @click="clearOidcSecret = true; oidcSecretDraft = ''"
                >
                  Clear
                </button>
                <button
                  v-if="clearOidcSecret"
                  type="button"
                  class="text-[11px] text-accent hover:underline cursor-pointer"
                  @click="clearOidcSecret = false"
                >
                  Undo
                </button>
              </div>
            </div>
            <div class="relative flex items-center">
              <input
                v-model="oidcSecretDraft" aria-label="OIDC client secret"
                :type="showOidcSecret ? 'text' : 'password'"
                :disabled="clearOidcSecret"
                class="field font-mono text-base sm:text-sm pr-9"
                :placeholder="hasOidcSecret && !clearOidcSecret ? '•••••••• (leave blank to keep)' : activeOidcPreset.secretPlaceholder"
                autocomplete="new-password"
              />
              <button
                type="button"
                class="absolute right-2 text-muted hover:text-fg cursor-pointer"
                :aria-label="showOidcSecret ? 'Hide secret' : 'Show secret'"
                @click="showOidcSecret = !showOidcSecret"
              >
                <EyeOff v-if="showOidcSecret" class="h-4 w-4" />
                <Eye v-else class="h-4 w-4" />
              </button>
            </div>
            <span class="block text-[11px] text-muted">{{ activeOidcPreset.secretHint }}</span>
          </div>
          <label class="block space-y-1">
            <span class="micro-label">Scopes</span>
            <input v-model="oidcDraft.scopes" type="text" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Default Role</span>
            <select v-model="oidcDraft.default_role" class="field text-base sm:text-sm">
              <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
            </select>
          </label>
        </div>

        <div v-if="oidcTestResult" class="rounded-ui border border-ok/40 bg-ok-soft p-3 text-xs text-ok space-y-1">
          <div class="font-semibold flex items-center gap-1.5">
            <CheckCircle2 class="h-4 w-4 shrink-0" />
            <span>Discovery document verified</span>
          </div>
          <div class="font-mono text-[11px] text-fg/90 break-all">
            Issuer: {{ oidcTestResult.issuer }}
          </div>
          <div class="font-mono text-[11px] text-muted break-all">
            Auth: {{ oidcTestResult.authorization_endpoint }}
          </div>
        </div>
        <p v-if="oidcTestError" class="alert alert-err" role="alert">{{ oidcTestError }}</p>

        <div class="flex flex-wrap gap-4">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="oidcDraft.auto_provision" type="checkbox" class="accent-[var(--accent)]" />
            <span>Auto-provision new users on first OIDC login</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="oidcDraft.allow_insecure_tls" type="checkbox" class="accent-[var(--accent)]" />
            <span>Allow Insecure TLS (self-signed IdP cert)</span>
          </label>
        </div>

        <GroupRoleMappingEditor
          description="Map OIDC token or userinfo group claims to Marquee roles (all matching mapped roles are granted)."
          placeholder="e.g. marquee-admins"
          :default-role="oidcDraft.default_role"
          :role-options="roleOptions"
          :rows="oidcGroupRows"
          @add="oidcGroupRows.push({ group: '', role: 'Viewer' })"
          @remove="oidcGroupRows.splice($event, 1)"
        >
          <label class="block space-y-1 max-w-xs">
            <span class="micro-label">Group Claim Name</span>
            <input
              v-model="oidcDraft.group_claim"
              type="text"
              class="field font-mono text-base sm:text-sm"
              placeholder="groups"
            />
          </label>
        </GroupRoleMappingEditor>
      </template>

      <!-- Forward-Auth Provider Fields -->
      <template v-else>
        <div
          v-if="!trustedProxiesConfigured"
          class="flex flex-wrap items-start justify-between gap-3 rounded-ui border border-warn/40 bg-warn-soft p-3 text-xs"
          role="alert"
        >
          <div class="flex items-start gap-2 min-w-0 flex-1">
            <AlertTriangle class="h-4 w-4 shrink-0 text-warn mt-0.5" />
            <div class="space-y-0.5">
              <div class="font-semibold text-warn">No Trusted Proxies configured</div>
              <p class="text-fg/90">
                Forward-Auth headers are ignored until your reverse proxy or tunnel peer IP / CIDR is added to Trusted Proxies.
              </p>
            </div>
          </div>
          <RouterLink to="/settings/general" class="btn btn-sm shrink-0" @click="emit('close')">
            Open Network &amp; URLs
          </RouterLink>
        </div>

        <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 items-end">
            <label class="block space-y-1">
              <span class="micro-label">{{ mode === 'add' ? '2. ' : '' }}Proxy / Identity Provider</span>
              <select
                :value="forwardDraft.preset"
                class="field text-base sm:text-sm"
                aria-label="Forward-Auth Provider"
                @change="onForwardPresetChange"
              >
                <option v-for="p in FORWARD_AUTH_PRESETS" :key="p.id" :value="p.id">
                  {{ p.label }}
                </option>
              </select>
            </label>
            <div class="flex items-center justify-between sm:justify-end gap-3">
              <button
                type="button"
                class="inline-flex items-center gap-1.5 text-xs font-medium text-accent hover:underline cursor-pointer"
                :aria-expanded="showSetupGuide"
                @click="showSetupGuide = !showSetupGuide"
              >
                <Info class="h-3.5 w-3.5 shrink-0" />
                <span>{{ activeForwardPreset.label }} setup guide</span>
                <ChevronDown v-if="showSetupGuide" class="h-3.5 w-3.5 shrink-0" />
                <ChevronRight v-else class="h-3.5 w-3.5 shrink-0" />
              </button>
              <label class="inline-flex items-center gap-1.5 text-xs font-medium text-fg cursor-pointer shrink-0">
                <input v-model="forwardDraft.enabled" type="checkbox" class="accent-[var(--accent)]" />
                <span>Enabled</span>
              </label>
            </div>
          </div>

          <p class="text-[11px] text-muted">{{ activeForwardPreset.description }}</p>

          <div
            v-if="showSetupGuide"
            class="rounded-ui border border-border/80 bg-obi/40 p-3 text-xs text-muted space-y-1.5"
          >
            <div class="font-medium text-fg">{{ activeForwardPreset.label }} checklist</div>
            <ol class="list-decimal list-inside space-y-1">
              <li v-for="(step, idx) in activeForwardPreset.setupSteps" :key="idx">{{ step }}</li>
            </ol>
          </div>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">User Header</span>
            <input
              v-model="forwardDraft.user_header"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @input="forwardDraft.preset = 'custom'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Email Header</span>
            <input
              v-model="forwardDraft.email_header"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @input="forwardDraft.preset = 'custom'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Groups Header (optional)</span>
            <input
              v-model="forwardDraft.groups_header"
              type="text"
              class="field font-mono text-base sm:text-sm"
              placeholder="Remote-Groups"
              @input="forwardDraft.preset = 'custom'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Group Delimiter</span>
            <input
              v-model="forwardDraft.group_delimiter"
              type="text"
              maxlength="4"
              class="field font-mono text-base sm:text-sm"
              placeholder=","
              @input="forwardDraft.preset = 'custom'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Default Role</span>
            <select v-model="forwardDraft.default_role" class="field text-base sm:text-sm">
              <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
            </select>
          </label>
        </div>

        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="forwardDraft.auto_provision" type="checkbox" class="accent-[var(--accent)]" />
          <span>Auto-provision new users from trusted Forward-Auth headers</span>
        </label>

        <GroupRoleMappingEditor
          description="Map reverse-proxy group header values to Marquee roles (all matching mapped roles are granted)."
          placeholder="e.g. admins"
          :default-role="forwardDraft.default_role"
          :role-options="roleOptions"
          :rows="forwardGroupRows"
          @add="forwardGroupRows.push({ group: '', role: 'Viewer' })"
          @remove="forwardGroupRows.splice($event, 1)"
        />
      </template>
    </form>

    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">
        Cancel
      </button>
      <button type="submit" form="sso-provider-form" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>{{ saving ? 'Saving…' : mode === 'edit' ? 'Save Changes' : 'Add Provider' }}</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>
