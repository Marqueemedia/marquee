<script setup lang="ts">
/**
 * Simkl import list configuration fields: 1-click Simkl PIN OAuth, list kind, media scope,
 * and fetch limit.
 */
import OAuthConnectCard from '@/components/settings/import-lists/OAuthConnectCard.vue';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import type { SimklFormState } from '@/lib/importListProviders';

const simkl = defineModel<SimklFormState>('simkl', { required: true });

defineProps<{
  oauthAvailable: boolean;
  oauthScope?: 'admin' | 'account';
  savedListId?: string | null;
  hasSavedSecret: boolean;
  oauthGrantId?: string | null;
}>();

const emit = defineEmits<{
  authorized: [payload: OAuthAuthorizedPayload];
  error: [message: string];
}>();
</script>

<template>
  <div class="space-y-3">
    <OAuthConnectCard
      provider="simkl"
      provider-label="Simkl"
      :available="oauthAvailable"
      :oauth-scope="oauthScope"
      :saved-list-id="savedListId"
      :has-saved-secret="hasSavedSecret"
      :oauth-grant-id="oauthGrantId"
      hint="Syncs your personal Simkl watchlist, watching, completed, hold, or dropped lists across movies, TV, and anime."
      @authorized="emit('authorized', $event)"
      @error="emit('error', $event)"
    />

    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <label class="block space-y-1">
        <span class="micro-label">Simkl List</span>
        <select v-model="simkl.list_kind" class="field text-base sm:text-sm">
          <option value="plan_to_watch">Plan to Watch (Watchlist)</option>
          <option value="watching">Watching</option>
          <option value="completed">Completed</option>
          <option value="hold">On Hold</option>
          <option value="dropped">Dropped</option>
          <option value="all">All Statuses</option>
        </select>
      </label>

      <label class="block space-y-1">
        <span class="micro-label">Media Scope</span>
        <select v-model="simkl.media_scope" class="field text-base sm:text-sm">
          <option value="all">Movies, TV &amp; Anime</option>
          <option value="movies">Movies Only</option>
          <option value="shows">TV Shows Only</option>
          <option value="anime">Anime Only</option>
        </select>
      </label>

      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="simkl.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>
  </div>
</template>
