<script setup lang="ts">
/**
 * Letterboxd official public RSS import list configuration fields (zero HTML scraping).
 */
import type { LetterboxdFormState } from '@/lib/importListProviders';

const letterboxd = defineModel<LetterboxdFormState>('letterboxd', { required: true });
</script>

<template>
  <div class="space-y-3">
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <label class="block space-y-1 sm:col-span-2">
        <span class="micro-label">Letterboxd Username or Profile URL</span>
        <input
          v-model="letterboxd.username"
          required
          type="text"
          class="field text-base sm:text-sm font-mono"
          placeholder="username or https://letterboxd.com/username/"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="letterboxd.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>

    <p class="text-[11px] text-muted">
      Reads Letterboxd&apos;s official public RSS XML feed (<code>/&#123;username&#125;/rss/</code>). HTML list page scraping is disabled; sync curated Letterboxd lists via MDBList instead.
    </p>
  </div>
</template>
