<script setup lang="ts">
/**
 * MDBList import list configuration fields: optional My/Top list picker, target URL/ID input,
 * fetch limit, and optional per-list API key override via `ChannelSecretField`.
 */
import ChannelSecretField from '@/components/settings/ChannelSecretField.vue';
import OAuthConnectCard from '@/components/settings/import-lists/OAuthConnectCard.vue';
import type { MdbListSummary } from '@/api/importLists';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import type { MdbListFormState } from '@/lib/importListProviders';

const mdblist = defineModel<MdbListFormState>('mdblist', { required: true });
const secretOverride = defineModel<string>('secretOverride', { required: true });
const showSecrets = defineModel<boolean>('showSecrets', { required: true });
const clearSecret = defineModel<boolean>('clearSecret', { required: true });

defineProps<{
  hasSavedSecret: boolean;
  oauthAvailable?: boolean;
  savedListId?: string | null;
  oauthGrantId?: string | null;
  browseLoading: boolean;
  browseError: string;
  browseItems: MdbListSummary[];
}>();

const emit = defineEmits<{
  browse: [scope: 'user' | 'top'];
  pick: [summary: MdbListSummary];
  authorized: [payload: OAuthAuthorizedPayload];
  error: [message: string];
}>();
</script>

<template>
  <div class="space-y-3">
    <div class="rounded-ui border border-border bg-bg p-3 space-y-2">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="micro-label">PICK FROM MDBLIST (OPTIONAL)</span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="browseLoading"
            @click="emit('browse', 'user')"
          >
            My Lists
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="browseLoading"
            @click="emit('browse', 'top')"
          >
            Top Public Lists
          </button>
        </div>
      </div>
      <p v-if="browseError" class="text-xs text-err">{{ browseError }}</p>
      <div v-if="browseLoading" class="text-xs font-mono text-muted py-2">Loading MDBList lists…</div>
      <div
        v-else-if="browseItems.length > 0"
        class="max-h-36 overflow-y-auto divide-y divide-border/50 border border-border/60 rounded-ui"
      >
        <button
          v-for="m in browseItems"
          :key="m.id"
          type="button"
          class="w-full text-left px-3 py-1.5 hover:bg-obi/70 flex items-center justify-between gap-2 text-xs"
          @click="emit('pick', m)"
        >
          <span class="truncate font-medium text-fg">{{ m.name }}</span>
          <span class="font-mono text-[11px] text-muted shrink-0">
            {{ m.item_count ?? '?' }} items
          </span>
        </button>
      </div>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <label class="block space-y-1 sm:col-span-2">
        <span class="micro-label">MDBList URL, Slug, or ID</span>
        <input
          v-model="mdblist.url"
          required
          class="field text-base sm:text-sm font-mono"
          placeholder="https://mdblist.com/lists/user/slug or 12345"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="mdblist.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>

    <OAuthConnectCard
      v-if="oauthAvailable"
      provider="mdblist"
      provider-label="MDBList"
      :available="Boolean(oauthAvailable)"
      :saved-list-id="savedListId"
      :has-saved-secret="hasSavedSecret"
      :oauth-grant-id="oauthGrantId"
      hint="Sign in with MDBList via OAuth, or leave unconnected to use your Settings → Metadata API key."
      @authorized="emit('authorized', $event)"
      @error="emit('error', $event)"
    />

    <ChannelSecretField
      id="mdblist-api-key-override"
      clear-id="mdblist-api-key-clear"
      v-model="secretOverride"
      v-model:show-secrets="showSecrets"
      v-model:clear-value="clearSecret"
      label="Per-List MDBList API Key Override (Optional)"
      :configured="hasSavedSecret"
      clearable
      placeholder="Leave blank to use Settings → Metadata key"
      hint="Stored encrypted; only needed if this list belongs to a different MDBList account."
    />
  </div>
</template>
