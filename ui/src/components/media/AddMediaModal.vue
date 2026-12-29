<script setup lang="ts">
/**
 * Add Media modal for searching TheTVDB/TMDB/IMDb and adding a movie, series, or anime to a library.
 *
 * Orchestrates lookup queries, target quality/monitoring/tag configuration, folder preview,
 * and optional immediate acquisition search. Requires `library.manage`.
 */
import { computed, onBeforeUnmount, ref, toRef, watch } from 'vue';
import { Check, Film, Loader2, Search, Sparkles, Tv } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  lookupMedia,
  refreshMediaMetadata,
  upsertMovie,
  upsertSeries,
  type EpisodeOrdering,
  type MediaLookupResult,
  type MediaType,
  type SeriesType,
} from '@/api/media';
import { getAutomationSettings } from '@/api/settings';
import { createTag } from '@/api/tags';
import {
  createTarget,
  type MinimumAvailability,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { sanitizeFolderName } from '@/lib/format';
import { parseLookupInput } from '@/lib/formUtils';
import { MINIMUM_AVAILABILITY_OPTIONS } from '@/lib/targets';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';
import AddMediaSearchList from './add-media/AddMediaSearchList.vue';
import AddMediaVersionList from './add-media/AddMediaVersionList.vue';
import { saveLastProfileId, useAddMediaRouting } from './add-media/useAddMediaRouting';

const props = withDefaults(
  defineProps<{
    open: boolean;
    mediaType?: 'movie' | 'series' | 'anime' | null;
    initialQuery?: string | null;
    initialTmdbId?: number | null;
    initialSelection?: MediaLookupResult | null;
    libraryId?: string | null;
  }>(),
  {
    mediaType: null,
    initialQuery: null,
    initialTmdbId: null,
    initialSelection: null,
    libraryId: null,
  },
);

const emit = defineEmits<{ close: []; added: [mediaItemId: string] }>();

const activeType = ref<MediaType>('movie');
const searchTerm = ref('');
const searching = ref(false);
const results = ref<MediaLookupResult[]>([]);
const selected = ref<MediaLookupResult | null>(null);
const errorMsg = ref('');

const auth = useAuthStore();
const canGrab = computed(() => auth.hasPermission('queue.manage'));

const folderName = ref('');
const minimumAvailability = ref<MinimumAvailability>('released');
const useSeasonFolders = ref(true);
const seriesType = ref<SeriesType>('standard');
const episodeOrdering = ref<'' | EpisodeOrdering>('');
const searchOnAdd = ref(canGrab.value);
const userToggledSearchOnAdd = ref(false);
const submitting = ref(false);

const {
  compatibleProfiles,
  tags,
  folderLayout,
  loadingMeta,
  drafts,
  existingTargets,
  existingLibraryIds,
  existingLibraryNames,
  matchingLibraries,
  hasMonitoredDraft,
  draftValidationErrors,
  hasValidationErrors,
  sameFolderCollisionWarning,
  syncDraftsForCurrentType,
  syncSharedDefaultsToDrafts,
  addDraftVersion,
  removeDraftVersion,
  updateDraftLibrary,
  updateDraftRootFolder,
  updateDraftProfile,
  updateDraftLabel,
  updateDraftEdition,
  updateDraftPreferredLanguage,
  updateDraftMonitored,
  updateDraftMonitorPreset,
  updateDraftMonitorNewItems,
  toggleDraftTag,
  updateDraftFolderPath,
  updateDraftRoutingMode,
  applyDraftRoutingRule,
  toggleDraftAdvanced,
  applySeriesTypeDefaults,
  runRoutingEvalForDraft,
  loadExistingTargetsForItem,
  loadOptions,
  resetRoutingState,
  cancelRoutingEval,
} = useAddMediaRouting({
  open: toRef(props, 'open'),
  libraryId: toRef(props, 'libraryId'),
  activeType,
  seriesType,
  selected,
  baseFolderName: folderName,
  minimumAvailability,
  useSeasonFolders,
  onError: (msg) => {
    errorMsg.value = msg;
  },
});

const pendingDraftCount = computed(() => drafts.value.filter((d) => !d.created).length);

const submitLabel = computed(() => {
  if (drafts.value.length > 1) {
    return `Add ${drafts.value.length} Versions`;
  }
  return 'Add to Library';
});

let lookupTimer: ReturnType<typeof setTimeout> | null = null;
let lookupSeq = 0;
let hydratingInitial = false;

function clearLookupTimer(): void {
  if (lookupTimer !== null) {
    clearTimeout(lookupTimer);
    lookupTimer = null;
  }
}

async function runLookup(): Promise<void> {
  clearLookupTimer();
  const term = searchTerm.value.trim();
  if (!term && !props.initialTmdbId) {
    results.value = [];
    searching.value = false;
    return;
  }
  const seq = ++lookupSeq;
  searching.value = true;
  errorMsg.value = '';
  try {
    const parsed = term ? parseLookupInput(term) : {};
    const hits = await lookupMedia({
      ...parsed,
      tmdb_id: parsed.tmdb_id ?? (!term && props.initialTmdbId ? props.initialTmdbId : undefined),
      media_type: activeType.value,
    });
    if (seq !== lookupSeq) return;
    results.value = hits;
    if (props.initialTmdbId && !selected.value) {
      const exact = hits.find((h) => h.tmdb_id === props.initialTmdbId);
      if (exact) selectCandidate(exact);
    }
  } catch (err) {
    if (seq !== lookupSeq) return;
    errorMsg.value =
      err instanceof ApiClientError ? err.message : 'Lookup failed. Check metadata settings.';
  } finally {
    if (seq === lookupSeq) {
      searching.value = false;
    }
  }
}

function selectCandidate(hit: MediaLookupResult): void {
  clearLookupTimer();
  lookupSeq += 1;
  searching.value = false;
  selected.value = hit;
  folderName.value = sanitizeFolderName(hit.title, hit.year);
  seriesType.value = activeType.value === 'anime' ? 'anime' : 'standard';
  episodeOrdering.value = '';
  existingTargets.value = [];
  syncDraftsForCurrentType();
  if (hit.local_media_item_id) {
    void loadExistingTargetsForItem(String(hit.local_media_item_id));
  } else if (drafts.value[0]) {
    void runRoutingEvalForDraft(drafts.value[0].key);
  }
}

async function submitAdd(): Promise<void> {
  if (!selected.value || drafts.value.length === 0 || hasValidationErrors.value) return;
  submitting.value = true;
  errorMsg.value = '';
  try {
    const hit = selected.value;
    const externalIds: Array<{ provider: 'tmdb_movie' | 'tmdb_tv' | 'tvdb' | 'imdb'; external_id: string }> = [];
    if (hit.tmdb_id) {
      externalIds.push({
        provider: activeType.value === 'movie' ? 'tmdb_movie' : 'tmdb_tv',
        external_id: String(hit.tmdb_id),
      });
    }
    if (hit.tvdb_id) {
      externalIds.push({ provider: 'tvdb', external_id: String(hit.tvdb_id) });
    }
    if (hit.imdb_id) {
      externalIds.push({ provider: 'imdb', external_id: hit.imdb_id });
    }

    let mediaItemId = hit.local_media_item_id ? String(hit.local_media_item_id) : '';
    const isNewCatalogItem = !mediaItemId;
    if (!mediaItemId) {
      if (activeType.value === 'movie') {
        const created = await upsertMovie({
          title: hit.title,
          year: hit.year ?? undefined,
          overview: hit.overview ?? undefined,
          poster_url: hit.poster_url ?? undefined,
          external_ids: externalIds,
          aliases: [],
          genres: [],
          synced_now: false,
        });
        mediaItemId = String(created.id);
      } else {
        const created = await upsertSeries({
          media_type: activeType.value,
          title: hit.title,
          year: hit.year ?? undefined,
          overview: hit.overview ?? undefined,
          poster_url: hit.poster_url ?? undefined,
          series_type: seriesType.value,
          episode_ordering: episodeOrdering.value || undefined,
          external_ids: externalIds,
          aliases: [],
          genres: [],
          synced_now: false,
        });
        mediaItemId = String(created.id);
      }
      selected.value = { ...hit, local_media_item_id: mediaItemId };
    }

    let metadataWarning = '';
    if (isNewCatalogItem && (hit.tmdb_id || hit.tvdb_id)) {
      try {
        await refreshMediaMetadata(mediaItemId);
      } catch (refreshErr) {
        metadataWarning =
          refreshErr instanceof ApiClientError
            ? refreshErr.message
            : 'Metadata refresh failed; continuing with basic info.';
      }
    }

    const fallbackFolderPath = folderName.value.trim() || sanitizeFolderName(hit.title, hit.year);
    if (drafts.value[0]?.profileId) {
      saveLastProfileId(drafts.value[0].profileId);
    }

    for (const draft of drafts.value) {
      if (draft.created) continue;
      // Re-evaluate routing after metadata refresh so metadata-conditioned rules apply on add.
      if (
        isNewCatalogItem &&
        !metadataWarning &&
        draft.routingMode === 'auto' &&
        !draft.routingOverridden &&
        !(Boolean(props.libraryId) && draft === drafts.value[0])
      ) {
        await runRoutingEvalForDraft(draft.key);
      }
      const matchedRuleForDraft =
        !draft.routingOverridden &&
        draft.routingMode === 'auto' &&
        draft.routingEval?.evaluation.matched_rule_id &&
        String(draft.routingEval.evaluation.target_library_id) === draft.libraryId;

      const createdTarget = await createTarget(mediaItemId, {
        library_id: draft.libraryId,
        root_folder_id: draft.rootFolderId,
        label: draft.label.trim() || 'Default',
        folder_path: draft.folderPath.trim() || fallbackFolderPath,
        quality_profile_id: draft.profileId || null,
        monitored: draft.monitored,
        monitor_preset: activeType.value === 'movie' ? 'all' : draft.monitorPreset,
        monitor_new_items: activeType.value === 'movie' ? 'all' : draft.monitorNewItems,
        edition: draft.edition.trim() || null,
        preferred_language: draft.preferredLanguage.trim() || null,
        minimum_availability: draft.minimumAvailability,
        use_season_folders: activeType.value !== 'movie' ? draft.useSeasonFolders : false,
        source_kind: 'manual',
        tag_ids: draft.tagIds,
        inherit_library_defaults: !draft.profileId,
        inherit_library_default_tags: !draft.tagsTouched,
        search_on_add: canGrab.value && searchOnAdd.value && draft.monitored,
        routing_mode: draft.routingMode,
        routed_by_rule_id: matchedRuleForDraft
          ? String(draft.routingEval!.evaluation.matched_rule_id)
          : null,
      });

      draft.created = true;
      if (createdTarget?.summary) {
        existingTargets.value = [
          ...existingTargets.value,
          {
            ...createdTarget.summary,
            library_id: createdTarget.summary.library_id ?? draft.libraryId,
            root_folder_id: createdTarget.summary.root_folder_id ?? draft.rootFolderId,
            label: createdTarget.summary.label ?? (draft.label.trim() || 'Default'),
            folder_path: createdTarget.summary.folder_path ?? (draft.folderPath.trim() || fallbackFolderPath),
          },
        ];
      }
    }

    if (metadataWarning) {
      useToastStore().warn('Title added, but metadata sync failed', metadataWarning);
    }
    emit('added', mediaItemId);
    emit('close');
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Failed to add title.';
  } finally {
    submitting.value = false;
  }
}

function clearSelection(): void {
  selected.value = null;
  existingTargets.value = [];
  drafts.value = [];
  if (results.value.length === 0 && searchTerm.value.trim().length >= 2) {
    void runLookup();
  }
}

async function handleCreateTag(draftKey: string, rawName: string): Promise<void> {
  const name = rawName.trim();
  if (!name) return;
  const existing = tags.value.find((t) => t.name.toLowerCase() === name.toLowerCase());
  if (existing) {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (draft && !draft.tagIds.includes(String(existing.id))) {
      toggleDraftTag(draftKey, String(existing.id));
    }
    return;
  }
  try {
    const created = await createTag({ name });
    if (!tags.value.some((t) => String(t.id) === String(created.id))) {
      tags.value = [...tags.value, created];
    }
    toggleDraftTag(draftKey, String(created.id));
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Failed to create tag.';
  }
}

watch(
  () => props.open,
  async (isOpen) => {
    clearLookupTimer();
    if (!isOpen) {
      lookupSeq += 1;
      hydratingInitial = false;
      cancelRoutingEval();
      searching.value = false;
      selected.value = null;
      return;
    }
    selected.value = null;
    errorMsg.value = '';
    results.value = [];
    resetRoutingState();
    userToggledSearchOnAdd.value = false;
    searchOnAdd.value = canGrab.value;
    if (canGrab.value && auth.hasPermission('system.settings')) {
      void getAutomationSettings()
        .then((auto) => {
          if (props.open && !userToggledSearchOnAdd.value) {
            searchOnAdd.value = Boolean(auto.auto_search_on_add);
          }
        })
        .catch(() => {});
    }
    if (props.initialSelection) {
      const initial = props.initialSelection;
      hydratingInitial = true;
      try {
        activeType.value = props.mediaType ?? initial.media_type;
        searchTerm.value = initial.title;
        await loadOptions();
      } finally {
        hydratingInitial = false;
      }
      if (!props.open) return;
      selectCandidate(initial);
      return;
    }
    activeType.value = props.mediaType ?? 'movie';
    searchTerm.value = props.initialQuery ?? '';
    await loadOptions();
    if (!props.open) return;
    if (searchTerm.value.trim() || props.initialTmdbId) {
      void runLookup();
    }
  },
);

watch(searchTerm, (raw) => {
  if (!props.open || hydratingInitial) return;
  if (selected.value && raw === selected.value.title) return;
  clearLookupTimer();
  const trimmed = raw.trim();
  if (!trimmed) {
    lookupSeq += 1;
    results.value = [];
    selected.value = null;
    searching.value = false;
    errorMsg.value = '';
    return;
  }
  if (trimmed.length < 2) {
    return;
  }
  lookupTimer = setTimeout(() => {
    lookupTimer = null;
    void runLookup();
  }, 300);
});

watch(activeType, (next, prev) => {
  if (hydratingInitial) return;
  const switchingTvKind =
    selected.value !== null &&
    (prev === 'series' || prev === 'anime') &&
    (next === 'series' || next === 'anime');
  if (switchingTvKind) {
    seriesType.value = next === 'anime' ? 'anime' : 'standard';
    syncDraftsForCurrentType();
    if (drafts.value[0]) {
      void runRoutingEvalForDraft(drafts.value[0].key);
    }
    return;
  }
  selected.value = null;
  results.value = [];
  syncDraftsForCurrentType();
  if (props.open && searchTerm.value.trim().length >= 2) {
    void runLookup();
  }
});

watch([folderName, minimumAvailability, useSeasonFolders], () => {
  if (selected.value) {
    syncSharedDefaultsToDrafts();
  }
});

watch(seriesType, (next) => {
  if (selected.value && activeType.value !== 'movie') {
    applySeriesTypeDefaults(next === 'daily');
  }
});

onBeforeUnmount(() => {
  clearLookupTimer();
  cancelRoutingEval();
  lookupSeq += 1;
});
</script>

<template>
  <ArchitecturalModal :open="open" :busy="submitting" title="Add Title" size="lg" @close="emit('close')">
    <div class="space-y-4">
      <!-- Media Type Switcher -->
      <div v-if="!selected || selected.media_type !== 'movie'" class="flex flex-wrap items-center gap-1.5">
        <button
          v-for="opt in (selected
            ? [
                { value: 'series', label: 'Series', icon: Tv },
                { value: 'anime', label: 'Anime', icon: Sparkles },
              ]
            : [
                { value: 'movie', label: 'Movie', icon: Film },
                { value: 'series', label: 'Series', icon: Tv },
                { value: 'anime', label: 'Anime', icon: Sparkles },
              ]) as ReadonlyArray<{ value: MediaType; label: string; icon: typeof Film }>"
          :key="opt.value"
          type="button"
          class="inline-flex h-10 sm:h-9 items-center gap-1.5 border px-3 text-xs font-medium rounded-ui cursor-pointer"
          :class="
            activeType === opt.value
              ? 'border-accent bg-accent text-accent-fg'
              : 'border-border bg-bg text-fg hover:border-border-strong'
          "
          @click="activeType = opt.value"
        >
          <component :is="opt.icon" class="h-3.5 w-3.5" />
          {{ opt.label }}
        </button>
      </div>

      <!-- Search Form -->
      <form v-if="!selected" class="flex flex-col gap-2 sm:flex-row" @submit.prevent="runLookup">
        <div class="relative flex-1">
          <Search class="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-muted" />
          <input
            v-model="searchTerm"
            type="text"
            aria-label="Search titles to add"
            :placeholder="
              activeType === 'movie'
                ? 'Search by title, tmdb:12345, or imdb:tt...'
                : 'Search by title, tvdb:81189, tmdb:12345, or imdb:tt...'
            "
            class="h-10 sm:h-9 w-full border border-border bg-bg pl-9 pr-9 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
          />
          <Loader2
            v-if="searching"
            class="pointer-events-none absolute right-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 animate-spin text-muted"
          />
        </div>
        <button
          type="submit"
          :disabled="searching || !searchTerm.trim()"
          class="inline-flex h-10 sm:h-9 items-center justify-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
        >
          <Loader2 v-if="searching" class="h-3.5 w-3.5 animate-spin" />
          Search
        </button>
      </form>

      <div
        v-if="errorMsg"
        role="alert"
        class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ errorMsg }}
      </div>

      <!-- Selected Candidate Configuration -->
      <div v-if="selected" class="space-y-4 border border-border-strong bg-obi p-4 rounded-ui">
        <div class="flex items-start justify-between gap-3">
          <div class="flex items-start gap-3 min-w-0">
            <img
              v-if="selected.poster_url"
              :src="selected.poster_url"
              :alt="selected.title"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-20 w-14 shrink-0 border border-border object-cover rounded-ui"
            />
            <div class="min-w-0 space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <h3 class="text-sm font-semibold text-fg">{{ selected.title }}</h3>
                <span v-if="selected.year" class="font-mono text-xs text-muted tabular-nums">
                  {{ selected.year }}
                </span>
                <span
                  v-if="existingLibraryNames.length > 0"
                  class="inline-flex items-center gap-1 border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok rounded-chip"
                >
                  <Check class="h-2.5 w-2.5" />
                  Already in: {{ existingLibraryNames.join(', ') }}
                </span>
              </div>
              <p v-if="selected.overview" class="line-clamp-3 text-xs text-muted">
                {{ selected.overview }}
              </p>
            </div>
          </div>
          <button
            type="button"
            class="shrink-0 text-xs text-muted hover:text-fg underline cursor-pointer"
            @click="clearSelection"
          >
            Change
          </button>
        </div>

        <div v-if="matchingLibraries.length === 0" class="border border-warn/50 bg-warn-soft p-3 text-xs text-warn rounded-ui">
          No {{ activeType }} library is configured yet. Create one in Settings → Libraries first.
        </div>

        <template v-else>
          <!-- Multi-Version Targets Builder -->
          <AddMediaVersionList
            :active-type="activeType"
            :drafts="drafts"
            :matching-libraries="matchingLibraries"
            :compatible-profiles="compatibleProfiles"
            :tags="tags"
            :existing-library-ids="existingLibraryIds"
            :validation-errors="draftValidationErrors"
            :same-folder-collision-warning="sameFolderCollisionWarning"
            :folder-layout="folderLayout"
            :base-folder-name="folderName"
            :submitting="submitting"
            @add-version="addDraftVersion"
            @remove-version="removeDraftVersion"
            @update-library="updateDraftLibrary"
            @update-root-folder="updateDraftRootFolder"
            @update-profile="updateDraftProfile"
            @update-label="updateDraftLabel"
            @update-edition="updateDraftEdition"
            @update-preferred-language="updateDraftPreferredLanguage"
            @update-monitored="updateDraftMonitored"
            @update-monitor-preset="updateDraftMonitorPreset"
            @update-monitor-new-items="updateDraftMonitorNewItems"
            @toggle-tag="toggleDraftTag"
            @create-tag="handleCreateTag"
            @update-folder-path="updateDraftFolderPath"
            @update-routing-mode="updateDraftRoutingMode"
            @apply-rule="applyDraftRoutingRule"
            @toggle-advanced="toggleDraftAdvanced"
          />

          <!-- Title-Level Defaults -->
          <div class="grid gap-3 border-t border-border pt-3 sm:grid-cols-2">
            <div class="space-y-1">
              <label for="add-media-folder-name" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Folder Name
              </label>
              <input
                id="add-media-folder-name"
                v-model="folderName"
                data-testid="add-media-folder-name"
                type="text"
                class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 font-mono text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
              />
            </div>

            <div v-if="activeType === 'movie'" class="space-y-1">
              <label for="add-media-min-avail" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Minimum Availability
              </label>
              <select
                id="add-media-min-avail"
                v-model="minimumAvailability"
                class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
              >
                <option v-for="opt in MINIMUM_AVAILABILITY_OPTIONS" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
            </div>

            <div v-else class="flex items-end pb-1">
              <label class="flex min-h-10 sm:min-h-0 items-center gap-2 text-xs text-fg cursor-pointer">
                <input v-model="useSeasonFolders" type="checkbox" class="h-4 w-4 accent-accent" />
                Use Season Folders
              </label>
            </div>

            <template v-if="activeType !== 'movie' && !selected.local_media_item_id">
              <div class="space-y-1">
                <label for="add-media-series-type" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                  Series Type
                </label>
                <select
                  id="add-media-series-type"
                  v-model="seriesType"
                  data-testid="add-media-series-type"
                  class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
                >
                  <option value="standard">Standard</option>
                  <option value="daily">Daily</option>
                  <option value="anime">Anime</option>
                </select>
              </div>
              <div class="space-y-1">
                <label for="add-media-ep-ordering" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                  Episode Ordering
                </label>
                <select
                  id="add-media-ep-ordering"
                  v-model="episodeOrdering"
                  data-testid="add-media-episode-ordering"
                  class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
                >
                  <option value="">Server Default</option>
                  <option value="tvdb_aired">TVDB Aired</option>
                  <option value="tmdb_aired">TMDB Aired</option>
                  <option value="absolute">Absolute</option>
                </select>
              </div>
            </template>

            <div class="space-y-1.5 sm:col-span-2">
              <label
                class="flex min-h-10 sm:min-h-0 items-center gap-2 text-xs text-fg"
                :class="!hasMonitoredDraft || !canGrab ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'"
                :title="!canGrab ? 'Requires queue.manage permission' : undefined"
              >
                <input
                  v-model="searchOnAdd"
                  data-testid="add-media-search-on-add"
                  type="checkbox"
                  class="h-4 w-4 accent-accent"
                  :disabled="!hasMonitoredDraft || !canGrab"
                  @change="userToggledSearchOnAdd = true"
                />
                <span>
                  Search for missing media immediately after adding
                  <span v-if="!hasMonitoredDraft && canGrab" class="text-muted">
                    (requires at least one monitored version)
                  </span>
                </span>
              </label>
            </div>
          </div>
        </template>
      </div>

      <AddMediaSearchList
        v-else-if="results.length > 0"
        :results="results"
        @select="selectCandidate"
      />

      <p v-else-if="!searching && !loadingMeta" class="text-xs text-muted">
        Search for a movie, series, or anime to add to one of your libraries.
      </p>
    </div>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          :disabled="submitting"
          class="h-10 sm:h-9 border border-border bg-bg px-3.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button
          type="button"
          data-testid="add-media-submit-btn"
          :disabled="!selected || pendingDraftCount === 0 || hasValidationErrors || submitting"
          class="inline-flex h-10 sm:h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="submitAdd"
        >
          <Loader2 v-if="submitting" class="h-3.5 w-3.5 animate-spin" />
          {{ submitLabel }}
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
