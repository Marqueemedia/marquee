<script setup lang="ts">
import { ref } from 'vue';
import {
  Check,
  CheckCircle2,
  Copy,
  Eye,
  EyeOff,
  Loader2,
  ShieldCheck,
} from 'lucide-vue-next';
import { testOidcDiscovery, type TestOidcDiscoveryResponse } from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import GroupRoleMappingEditor from './GroupRoleMappingEditor.vue';
import type { AuthFormState } from './types';

const props = defineProps<{
  form: AuthFormState;
  oidcRedirectUri: string;
  hasOidcSecret: boolean;
  clearOidcSecret: boolean;
  roleOptions: string[];
}>();

const emit = defineEmits<{
  'update:clearOidcSecret': [value: boolean];
  error: [message: string];
}>();

const showOidcSecret = ref(false);
const copiedRedirect = ref(false);
const testingOidc = ref(false);
const oidcTestResult = ref<TestOidcDiscoveryResponse | null>(null);
const oidcTestError = ref('');

async function copyRedirectUri(): Promise<void> {
  const ok = await copyToClipboard(props.oidcRedirectUri);
  if (ok) {
    copiedRedirect.value = true;
    setTimeout(() => {
      copiedRedirect.value = false;
    }, 1800);
  } else {
    emit('error', 'Unable to copy automatically — please select and copy the redirect URI manually.');
  }
}

async function runOidcTest(): Promise<void> {
  testingOidc.value = true;
  oidcTestResult.value = null;
  oidcTestError.value = '';
  try {
    oidcTestResult.value = await testOidcDiscovery({
      issuer_url: props.form.oidc.issuer_url.trim(),
      allow_insecure_tls: props.form.oidc.allow_insecure_tls,
    });
  } catch (err) {
    oidcTestError.value =
      err instanceof ApiClientError ? err.message : 'OIDC discovery test failed.';
  } finally {
    testingOidc.value = false;
  }
}
</script>

<template>
  <div class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="space-y-0.5">
      <div class="text-sm font-semibold text-fg">OIDC / OpenID Connect</div>
      <p class="text-xs text-muted">
        Supports PKCE S256 discovery for Authelia, Authentik, Pocket ID, Keycloak, and Okta.
      </p>
    </div>
    <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer shrink-0">
      <input v-model="form.oidc.enabled" type="checkbox" class="accent-[var(--accent)]" />
      <span>{{ form.oidc.enabled ? 'Enabled' : 'Disabled' }}</span>
    </label>
  </div>

  <div class="rounded-ui border border-border bg-bg p-3 space-y-1.5">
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

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <label class="block space-y-1">
      <span class="micro-label">Button Display Name</span>
      <input v-model="form.oidc.display_name" type="text" class="field text-base sm:text-sm" placeholder="SSO" />
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Issuer URL</span>
      <div class="flex items-center gap-1.5">
        <input
          v-model="form.oidc.issuer_url"
          type="url"
          class="field font-mono text-base sm:text-sm flex-1 min-w-0"
          placeholder="https://auth.example.com"
        />
        <button
          type="button"
          class="btn btn-sm shrink-0"
          :disabled="testingOidc || !form.oidc.issuer_url.trim()"
          @click="runOidcTest"
        >
          <Loader2 v-if="testingOidc" class="h-3.5 w-3.5 animate-spin" />
          <ShieldCheck v-else class="h-3.5 w-3.5" />
          <span>Test</span>
        </button>
      </div>
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Client ID</span>
      <input v-model="form.oidc.client_id" type="text" class="field font-mono text-base sm:text-sm" />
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
            @click="emit('update:clearOidcSecret', true); form.oidc_client_secret = ''"
          >
            Clear
          </button>
          <button
            v-if="clearOidcSecret"
            type="button"
            class="text-[11px] text-accent hover:underline cursor-pointer"
            @click="emit('update:clearOidcSecret', false)"
          >
            Undo
          </button>
        </div>
      </div>
      <div class="relative flex items-center">
        <input
          v-model="form.oidc_client_secret"
          :type="showOidcSecret ? 'text' : 'password'"
          :disabled="clearOidcSecret"
          class="field font-mono text-base sm:text-sm pr-9"
          :placeholder="hasOidcSecret && !clearOidcSecret ? '•••••••• (leave blank to keep)' : 'Optional for public PKCE clients'"
          autocomplete="off"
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
    </div>
    <label class="block space-y-1">
      <span class="micro-label">Scopes</span>
      <input v-model="form.oidc.scopes" type="text" class="field font-mono text-base sm:text-sm" />
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Default Role</span>
      <select v-model="form.oidc.default_role" class="field text-base sm:text-sm">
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
      <input v-model="form.oidc.auto_provision" type="checkbox" class="accent-[var(--accent)]" />
      <span>Auto-provision new users on first OIDC login</span>
    </label>
    <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
      <input v-model="form.oidc.allow_insecure_tls" type="checkbox" class="accent-[var(--accent)]" />
      <span>Allow Insecure TLS (self-signed IdP cert)</span>
    </label>
  </div>

  <GroupRoleMappingEditor
    description="Map OIDC token or userinfo group claims to Marquee roles (highest matching role wins)."
    placeholder="e.g. marquee-admins"
    :default-role="form.oidc.default_role"
    :role-options="roleOptions"
    :rows="form.oidc_group_rows"
    @add="form.oidc_group_rows.push({ group: '', role: 'Viewer' })"
    @remove="form.oidc_group_rows.splice($event, 1)"
  >
    <label class="block space-y-1 max-w-xs">
      <span class="micro-label">Group Claim Name</span>
      <input v-model="form.oidc.group_claim" type="text" class="field font-mono text-base sm:text-sm" placeholder="groups" />
    </label>
  </GroupRoleMappingEditor>
</template>
