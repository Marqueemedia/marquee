<script setup lang="ts">
/**
 * TMDB import list configuration fields (public TMDB lists, charts, company/keyword discovery,
 * and person filmographies). Reuses Marquee's TMDB client (personal key or Metadata Relay).
 */
import { computed } from 'vue';
import type { TmdbFormState } from '@/lib/importListProviders';

const tmdb = defineModel<TmdbFormState>('tmdb', { required: true });

const needsTarget = computed(
  () =>
    tmdb.value.list_kind === 'list' ||
    tmdb.value.list_kind === 'company' ||
    tmdb.value.list_kind === 'person' ||
    tmdb.value.list_kind === 'keyword',
);

const showMediaScope = computed(
  () =>
    tmdb.value.list_kind !== 'upcoming' &&
    tmdb.value.list_kind !== 'now_playing' &&
    tmdb.value.list_kind !== 'on_the_air' &&
    tmdb.value.list_kind !== 'airing_today',
);

const targetLabel = computed(() => {
  switch (tmdb.value.list_kind) {
    case 'list':
      return 'TMDB List ID or URL';
    case 'company':
      return 'TMDB Company ID or URL';
    case 'person':
      return 'TMDB Person ID or URL';
    case 'keyword':
      return 'TMDB Keyword ID or URL';
    default:
      return 'TMDB ID or URL';
  }
});

const targetPlaceholder = computed(() => {
  switch (tmdb.value.list_kind) {
    case 'list':
      return 'https://www.themoviedb.org/list/8256478 or 8256478';
    case 'company':
      return '41077 (e.g. A24) or https://www.themoviedb.org/company/41077';
    case 'person':
      return '137427 (e.g. Denis Villeneuve) or https://www.themoviedb.org/person/137427';
    case 'keyword':
      return '9715 (e.g. superhero) or https://www.themoviedb.org/keyword/9715';
    default:
      return '';
  }
});
</script>

<template>
  <div class="space-y-3">
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <label class="block space-y-1">
        <span class="micro-label">TMDB Source</span>
        <select v-model="tmdb.list_kind" class="field text-base sm:text-sm">
          <option value="popular">Popular</option>
          <option value="top_rated">Top Rated</option>
          <option value="upcoming">Upcoming (Movies)</option>
          <option value="now_playing">Now Playing (Movies)</option>
          <option value="on_the_air">On The Air (TV)</option>
          <option value="airing_today">Airing Today (TV)</option>
          <option value="list">Public TMDB List</option>
          <option value="company">Production Company</option>
          <option value="person">Person Filmography</option>
          <option value="keyword">Keyword</option>
        </select>
      </label>

      <label v-if="showMediaScope" class="block space-y-1">
        <span class="micro-label">TMDB Media Scope</span>
        <select v-model="tmdb.media_scope" class="field text-base sm:text-sm">
          <option value="all">Movies &amp; TV</option>
          <option value="movie">Movies Only</option>
          <option value="tv">TV Series Only</option>
        </select>
      </label>

      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="tmdb.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>

    <div v-if="needsTarget" class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <label
        class="block space-y-1"
        :class="tmdb.list_kind === 'person' ? 'sm:col-span-2' : 'sm:col-span-3'"
      >
        <span class="micro-label">{{ targetLabel }}</span>
        <input
          v-model="tmdb.target"
          required
          type="text"
          class="field text-base sm:text-sm font-mono"
          :placeholder="targetPlaceholder"
        />
      </label>

      <label v-if="tmdb.list_kind === 'person'" class="block space-y-1">
        <span class="micro-label">Credit Role</span>
        <select v-model="tmdb.person_role" class="field text-base sm:text-sm">
          <option value="all">Cast &amp; Crew</option>
          <option value="cast">Cast Only</option>
          <option value="crew">Crew Only</option>
        </select>
      </label>
    </div>

    <p class="text-[11px] text-muted">
      Uses your TMDB API key from Settings → Metadata or the built-in Marquee Metadata Relay automatically.
    </p>
  </div>
</template>
