<script setup lang="ts">
/**
 * Reusable 1-click OAuth connection card for Import List providers (Plex, TMDB v4, Simkl,
 * AniList, MyAnimeList, MDBList). Supports both browser-redirect and device/PIN flows.
 */
import { computed, toRef } from 'vue';
import { Check, CheckCircle2, Copy, ExternalLink, KeyRound, Loader2, X } from 'lucide-vue-next';
import type { ImportListProviderType } from '@/api/importLists';
import {
  useImportListOAuth,
  type OAuthAuthorizedPayload,
} from '@/composables/useImportListOAuth';

const props = defineProps<{
  provider: ImportListProviderType;
  providerLabel: string;
  available: boolean;
  oauthScope?: 'admin' | 'account';
  savedListId?: string | null;
  hasSavedSecret?: boolean;
  oauthGrantId?: string | null;
  connectedLabel?: string | null;
  hint?: string;
  unavailableHint?: string;
}>();

const emit = defineEmits<{
  authorized: [payload: OAuthAuthorizedPayload];
  error: [message: string];
}>();

const isConnected = computed(() => Boolean(props.oauthGrantId || props.hasSavedSecret));

const {
  starting,
  polling,
  copied,
  statusText,
  localError,
  session,
  start,
  cancel,
  copyCode,
  openAuthUrl,
} = useImportListOAuth({
  provider: toRef(props, 'provider'),
  savedListId: toRef(props, 'savedListId'),
  scope: toRef(props, 'oauthScope'),
  onAuthorized: (payload) => emit('authorized', payload),
  onError: (msg) => emit('error', msg),
});
</script>

<template>
  <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-2 min-w-0">
        <KeyRound class="h-3.5 w-3.5 text-accent shrink-0" />
        <span class="micro-label">{{ providerLabel }} Account (OAuth)</span>
        <span
          v-if="isConnected"
          class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-ok-soft text-ok"
        >
          <CheckCircle2 class="h-3 w-3" />
          {{ connectedLabel ? `Connected (${connectedLabel})` : 'Connected' }}
        </span>
      </div>

      <div class="flex items-center gap-1.5">
        <button
          v-if="polling"
          type="button"
          class="btn btn-sm"
          @click="cancel"
        >
          <X class="h-3.5 w-3.5" />
          <span>Cancel</span>
        </button>
        <button
          v-else
          type="button"
          class="btn btn-sm"
          :class="isConnected ? '' : 'btn-primary'"
          :disabled="!available || starting"
          @click="start"
        >
          <Loader2 v-if="starting" class="h-3.5 w-3.5 animate-spin" />
          <ExternalLink v-else class="h-3.5 w-3.5" />
          <span>{{ isConnected ? `Reconnect ${providerLabel}` : `Sign in with ${providerLabel}` }}</span>
        </button>
      </div>
    </div>

    <div
      v-if="session && polling"
      class="rounded-ui border border-accent/30 bg-accent/5 p-3 space-y-2"
      role="status"
    >
      <div v-if="session.user_code" class="flex flex-wrap items-center justify-between gap-2">
        <div class="space-y-0.5">
          <span class="micro-label">Activation Code</span>
          <div class="font-mono text-lg font-bold tracking-widest text-fg select-all">
            {{ session.user_code }}
          </div>
        </div>
        <button type="button" class="btn btn-sm" @click="copyCode">
          <Check v-if="copied" class="h-3.5 w-3.5 text-ok" />
          <Copy v-else class="h-3.5 w-3.5" />
          <span>{{ copied ? 'Copied' : 'Copy Code' }}</span>
        </button>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="inline-flex items-center gap-1.5 text-xs text-muted">
          <Loader2 class="h-3.5 w-3.5 animate-spin text-accent shrink-0" />
          <span>{{ statusText }}</span>
        </span>
        <button
          v-if="session.authorize_url || session.verification_url"
          type="button"
          class="btn btn-sm btn-primary"
          @click="openAuthUrl"
        >
          <ExternalLink class="h-3.5 w-3.5" />
          <span>Open {{ providerLabel }}</span>
        </button>
      </div>
    </div>

    <p v-if="localError" class="text-xs text-err" role="alert">{{ localError }}</p>
    <p v-else-if="!available" class="text-[11px] text-muted">
      {{
        unavailableHint ||
        `1-click ${providerLabel} OAuth requires Use Marquee Relay to be enabled in Settings → Metadata.`
      }}
    </p>
    <p v-else-if="hint" class="text-[11px] text-muted">{{ hint }}</p>
  </div>
</template>
