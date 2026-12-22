<script setup lang="ts">
/**
 * Expandable TMDB collection card showing owned/missing progress, poster parts, and monitoring controls.
 *
 * Delegates collection sync, bulk-add, and settings mutations to parent `CollectionsView` via emits.
 */
import { computed, reactive, watch } from 'vue';
import { Eye, EyeOff, Loader2, Plus, RefreshCw, Settings2 } from 'lucide-vue-next';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { LifecycleTone, ObiVersionChip } from '@/components/primitives/types';
import type { LibraryResponse } from '@/api/libraries';
import type { CollectionPartResponse, CollectionSummaryResponse } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import type { MinimumAvailability } from '@/api/targets';
import { qualityProfileOptionLabel } from '@/lib/quality';

export interface CollectionSettingsPayload {
  library_id: string | null;
  root_folder_id: string | null;
  quality_profile_id: string | null;
  minimum_availability: MinimumAvailability;
  search_on_add: boolean;
}

const props = withDefaults(
  defineProps<{
    collection: CollectionSummaryResponse;
    movieLibraries: LibraryResponse[];
    profiles: QualityProfileResponse[];
    canManage: boolean;
    canRequest?: boolean;
    settingsOpen: boolean;
    saving: boolean;
    syncing: boolean;
    addingMissing: boolean;
  }>(),
  {
    canRequest: false,
  },
);

const emit = defineEmits<{
  toggleSettings: [];
  toggleMonitor: [];
  saveSettings: [payload: CollectionSettingsPayload];
  syncOne: [];
  addAllMissing: [];
  selectPart: [part: CollectionPartResponse];
}>();

const settingsForm = reactive({
  library_id: '',
  root_folder_id: '',
  quality_profile_id: '',
  minimum_availability: 'released' as MinimumAvailability,
  search_on_add: false,
});

const selectedMovieLib = computed(
  () => props.movieLibraries.find((l) => String(l.id) === settingsForm.library_id) ?? null,
);

const progressPct = computed(() => {
  if (props.collection.part_count === 0) return 0;
  return Math.round((props.collection.owned_count / props.collection.part_count) * 100);
});

const wantedCount = computed(() =>
  Math.max(0, props.collection.available_count - props.collection.owned_count),
);

function hydrateSettings(): void {
  const c = props.collection;
  settingsForm.library_id = c.library_id
    ? String(c.library_id)
    : props.movieLibraries[0]
      ? String(props.movieLibraries[0].id)
      : '';
  settingsForm.root_folder_id = c.root_folder_id ? String(c.root_folder_id) : '';
  settingsForm.quality_profile_id = c.quality_profile_id ? String(c.quality_profile_id) : '';
  settingsForm.minimum_availability = c.minimum_availability;
  settingsForm.search_on_add = c.search_on_add;
}

watch(
  () => props.settingsOpen,
  (isOpen) => {
    if (isOpen) hydrateSettings();
  },
  { immediate: true },
);

watch(
  () => settingsForm.library_id,
  (nextLibId) => {
    if (!settingsForm.root_folder_id) return;
    const lib = props.movieLibraries.find((l) => String(l.id) === nextLibId);
    const stillValid = lib?.root_folders.some(
      (rf) => String(rf.id) === settingsForm.root_folder_id,
    );
    if (!stillValid) {
      settingsForm.root_folder_id = '';
    }
  },
);

function partStatus(part: CollectionPartResponse): LifecycleTone {
  if (part.media_item_id) return part.has_file ? 'ok' : 'info';
  if (part.excluded) return 'muted';
  return 'accent';
}

function partChips(part: CollectionPartResponse): ObiVersionChip[] {
  if (part.media_item_id) {
    return [
      {
        label: part.has_file ? 'On Disk' : 'Wanted',
        status: part.has_file ? 'ok' : 'info',
      },
    ];
  }
  if (part.excluded) {
    return [{ label: 'Excluded', status: 'muted' }];
  }
  return [
    {
      label: props.canManage ? '+ Add' : props.canRequest ? '+ Request' : 'Missing',
      status: 'accent',
    },
  ];
}

function submitSettings(): void {
  emit('saveSettings', {
    library_id: settingsForm.library_id || null,
    root_folder_id: settingsForm.root_folder_id || null,
    quality_profile_id: settingsForm.quality_profile_id || null,
    minimum_availability: settingsForm.minimum_availability,
    search_on_add: settingsForm.search_on_add,
  });
}
</script>

<template>
  <article
    :id="`collection-${collection.id}`"
    class="border border-border bg-card rounded-ui overflow-hidden"
  >
    <header class="flex flex-col md:flex-row md:items-center justify-between gap-2.5 bg-obi/70 px-3.5 sm:px-4 py-3 border-b border-border min-w-0">
      <div class="min-w-0 flex-1 space-y-1.5">
        <div class="flex flex-wrap items-center gap-x-2 gap-y-1 min-w-0">
          <h2 class="text-sm sm:text-base font-semibold tracking-tight text-fg break-words">
            {{ collection.title }}
          </h2>
          <span
            v-if="collection.missing_count > 0"
            class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tabular-nums bg-warn-soft text-warn border border-warn/30 rounded-chip shrink-0"
          >
            {{ collection.missing_count }} missing
          </span>
          <span
            v-else-if="collection.part_count > 0"
            class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase bg-ok-soft text-ok border border-ok/30 rounded-chip shrink-0"
          >
            Complete
          </span>
          <span class="font-mono text-[11px] tabular-nums text-muted">
            {{ collection.owned_count }}/{{ collection.part_count }} on disk
            <template v-if="wantedCount > 0">
              · {{ wantedCount }} wanted
            </template>
          </span>
        </div>

        <div class="flex items-center gap-2.5">
          <div class="h-1.5 w-full max-w-xs overflow-hidden bg-border rounded-chip">
            <div
              class="h-full transition-all"
              :class="collection.missing_count === 0 && collection.part_count > 0 ? 'bg-ok' : 'bg-accent'"
              :style="{ width: `${progressPct}%` }"
            />
          </div>
          <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
            {{ progressPct }}%
          </span>
        </div>
      </div>

      <div v-if="canManage" class="flex flex-wrap items-center gap-1.5 shrink-0">
        <button
          v-if="collection.missing_count > 0"
          type="button"
          class="inline-flex h-8 items-center gap-1.5 bg-accent px-2.5 text-xs font-semibold text-accent-fg rounded-ui hover:opacity-95 transition-opacity cursor-pointer disabled:opacity-50"
          :disabled="addingMissing"
          @click="emit('addAllMissing')"
        >
          <Loader2 v-if="addingMissing" class="h-3.5 w-3.5 animate-spin" />
          <Plus v-else class="h-3.5 w-3.5" />
          <span>
            {{ collection.search_on_add ? `Add & Search (${collection.missing_count})` : `Add Missing (${collection.missing_count})` }}
          </span>
        </button>

        <button
          type="button"
          class="inline-flex h-8 items-center gap-1.5 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer disabled:opacity-50"
          :disabled="saving"
          @click="emit('toggleMonitor')"
        >
          <Eye v-if="collection.monitored" class="h-3.5 w-3.5 text-ok" />
          <EyeOff v-else class="h-3.5 w-3.5 text-subtle" />
          <span>{{ collection.monitored ? 'Monitored' : 'Unmonitored' }}</span>
        </button>

        <button
          type="button"
          class="inline-flex h-8 w-8 items-center justify-center border rounded-ui transition-colors cursor-pointer"
          :class="settingsOpen ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-muted hover:text-fg hover:border-border-strong'"
          aria-label="Collection settings"
          title="Collection settings"
          :aria-expanded="settingsOpen"
          @click="emit('toggleSettings')"
        >
          <Settings2 class="h-3.5 w-3.5" />
        </button>
      </div>
    </header>

    <div
      v-if="settingsOpen"
      class="p-4 border-b border-border bg-bg space-y-3"
    >
      <p v-if="collection.overview" class="text-xs text-muted leading-relaxed">
        {{ collection.overview }}
      </p>
      <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Target Library</span>
          <select v-model="settingsForm.library_id" class="field text-base sm:text-sm">
            <option value="">Default Movie Library</option>
            <option v-for="l in movieLibraries" :key="String(l.id)" :value="String(l.id)">
              {{ l.name }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Root Folder</span>
          <select v-model="settingsForm.root_folder_id" class="field text-base sm:text-sm">
            <option value="">Default</option>
            <option
              v-for="rf in selectedMovieLib?.root_folders ?? []"
              :key="String(rf.id)"
              :value="String(rf.id)"
            >
              {{ rf.path }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Quality Profile</span>
          <select v-model="settingsForm.quality_profile_id" class="field text-base sm:text-sm">
            <option value="">Library Default</option>
            <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Min Availability</span>
          <select v-model="settingsForm.minimum_availability" class="field text-base sm:text-sm">
            <option value="announced">Announced</option>
            <option value="in_cinemas">In Cinemas</option>
            <option value="released">Released</option>
          </select>
        </label>
      </div>
      <div class="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-border">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="settingsForm.search_on_add" type="checkbox" class="accent-[var(--accent)]" />
          <span>Search automatically when missing movies are added</span>
        </label>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="syncing"
            @click="emit('syncOne')"
          >
            <Loader2 v-if="syncing" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Sync TMDB</span>
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            :disabled="saving"
            @click="submitSettings"
          >
            Save Settings
          </button>
        </div>
      </div>
    </div>

    <div class="p-4">
      <div
        v-if="collection.parts && collection.parts.length > 0"
        class="flex max-w-full gap-3 overflow-x-auto pb-1"
      >
        <div
          v-for="part in collection.parts"
          :key="part.tmdb_movie_id"
          class="w-[120px] sm:w-[132px] shrink-0"
          :class="part.excluded && !part.media_item_id ? 'opacity-60' : ''"
        >
          <ObiPosterPlate
            :title="part.title"
            :year="part.year"
            :poster-url="part.poster_url"
            media-type="movie"
            :show-monitored-dot="Boolean(part.media_item_id)"
            :status="partStatus(part)"
            :versions="partChips(part)"
            @select="emit('selectPart', part)"
          />
        </div>
      </div>
      <div v-else class="py-4 text-center text-xs text-muted font-mono">
        No parts synced for this collection yet. Open Settings and click Sync TMDB.
      </div>
    </div>
  </article>
</template>
