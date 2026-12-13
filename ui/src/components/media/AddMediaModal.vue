<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { Check, Film, Loader2, Search, Sparkles, Tv } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  lookupMedia,
  refreshMediaMetadata,
  upsertMovie,
  upsertSeries,
  type MediaLookupResult,
  type MediaType,
} from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { evaluateRouting, type EvaluateRoutingResponse } from '@/api/routing';
import {
  createTarget,
  listTargets,
  type MinimumAvailability,
  type MonitorPreset,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { sanitizeFolderName } from '@/lib/format';
import { qualityProfileOptionLabel } from '@/lib/quality';
import { useAuthStore } from '@/stores/auth';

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

const libraries = ref<LibraryResponse[]>([]);
const profiles = ref<QualityProfileResponse[]>([]);
const loadingMeta = ref(false);

interface LibraryAddSelection {
  selected: boolean;
  rootFolderId: string;
  profileId: string;
}

const chosenLibraryId = ref<string>('');
const chosenRootFolderId = ref<string>('');
const chosenProfileId = ref<string>('');
const librarySelections = ref<Record<string, LibraryAddSelection>>({});
const existingLibraryIds = ref<string[]>([]);
const auth = useAuthStore();
const canGrab = computed(() => auth.hasPermission('queue.manage'));

const folderName = ref('');
const monitored = ref(true);
const searchOnAdd = ref(canGrab.value);
const monitorPreset = ref<MonitorPreset>('all');
const minimumAvailability = ref<MinimumAvailability>('released');
const submitting = ref(false);
const routingEval = ref<EvaluateRoutingResponse | null>(null);
const routingOverridden = ref(false);
let routingEvalSeq = 0;

async function runAddRoutingEval(): Promise<void> {
  if (!selected.value) {
    routingEval.value = null;
    return;
  }
  const seq = ++routingEvalSeq;
  try {
    const res = await evaluateRouting({
      stage: 'add_time',
      media_item_id: selected.value.local_media_item_id ? String(selected.value.local_media_item_id) : null,
      media_type: activeType.value,
      quality_profile_id: chosenProfileId.value || null,
    });
    if (seq !== routingEvalSeq) return;
    routingEval.value = res;
    if (res.evaluation.matched_rule_id && res.evaluation.target_library_id && !routingOverridden.value && !props.libraryId) {
      const destId = String(res.evaluation.target_library_id);
      if (isMultiLibrary.value) {
        const next: Record<string, LibraryAddSelection> = {};
        for (const lib of matchingLibraries.value) {
          const id = String(lib.id);
          const existing = librarySelections.value[id];
          next[id] = {
            selected: id === destId,
            rootFolderId:
              id === destId && res.evaluation.target_root_folder_id
                ? String(res.evaluation.target_root_folder_id)
                : existing?.rootFolderId ?? defaultRootFolderIdFor(lib),
            profileId: existing?.profileId ?? defaultProfileIdFor(lib),
          };
        }
        librarySelections.value = next;
      } else {
        chosenLibraryId.value = destId;
        if (res.evaluation.target_root_folder_id) {
          chosenRootFolderId.value = String(res.evaluation.target_root_folder_id);
        }
      }
    }
  } catch {
    if (seq === routingEvalSeq) routingEval.value = null;
  }
}

const matchingLibraries = computed(() =>
  libraries.value.filter((l) => l.media_type === activeType.value && l.enabled),
);

const isMultiLibrary = computed(() => matchingLibraries.value.length > 1);

const existingLibraryNames = computed(() =>
  existingLibraryIds.value
    .map((id) => libraries.value.find((l) => String(l.id) === id)?.name)
    .filter((name): name is string => Boolean(name)),
);

const selectedLibrary = computed(
  () => matchingLibraries.value.find((l) => String(l.id) === chosenLibraryId.value) ?? null,
);

const rootFolders = computed(() => selectedLibrary.value?.root_folders ?? []);

const selectedLibraryEntries = computed(() => {
  if (!isMultiLibrary.value) {
    if (!selectedLibrary.value || !chosenRootFolderId.value) return [];
    return [
      {
        library: selectedLibrary.value,
        rootFolderId: chosenRootFolderId.value,
        profileId: chosenProfileId.value,
      },
    ];
  }
  return matchingLibraries.value
    .filter((lib) => librarySelections.value[String(lib.id)]?.selected)
    .map((lib) => {
      const sel = librarySelections.value[String(lib.id)];
      return {
        library: lib,
        rootFolderId: sel?.rootFolderId || (lib.root_folders[0] ? String(lib.root_folders[0].id) : ''),
        profileId: sel?.profileId ?? '',
      };
    })
    .filter((entry) => Boolean(entry.rootFolderId));
});

function defaultRootFolderIdFor(lib: LibraryResponse): string {
  const def = lib.root_folders.find((r) => r.is_default) ?? lib.root_folders[0];
  return def ? String(def.id) : '';
}

function defaultProfileIdFor(lib: LibraryResponse): string {
  if (lib.default_quality_profile_id) return String(lib.default_quality_profile_id);
  return profiles.value[0] ? String(profiles.value[0].id) : '';
}

function syncDefaultsForLibrary(): void {
  const existingSet = new Set(existingLibraryIds.value);
  const preferred =
    (props.libraryId
      ? matchingLibraries.value.find((l) => String(l.id) === props.libraryId)
      : null) ??
    selectedLibrary.value ??
    matchingLibraries.value.find((l) => !existingSet.has(String(l.id))) ??
    matchingLibraries.value[0] ??
    null;

  const nextSelections: Record<string, LibraryAddSelection> = {};
  for (const lib of matchingLibraries.value) {
    const id = String(lib.id);
    nextSelections[id] = {
      selected: preferred ? String(preferred.id) === id : false,
      rootFolderId: defaultRootFolderIdFor(lib),
      profileId: defaultProfileIdFor(lib),
    };
  }
  librarySelections.value = nextSelections;

  if (!preferred) {
    chosenLibraryId.value = '';
    chosenRootFolderId.value = '';
    return;
  }
  chosenLibraryId.value = String(preferred.id);
  chosenRootFolderId.value = defaultRootFolderIdFor(preferred);
  chosenProfileId.value = defaultProfileIdFor(preferred);
  monitorPreset.value = preferred.default_monitor_preset ?? 'all';
  minimumAvailability.value = preferred.default_minimum_availability ?? 'released';
}

function toggleLibrarySelection(libId: string): void {
  const entry = librarySelections.value[libId];
  if (!entry) return;
  routingOverridden.value = true;
  entry.selected = !entry.selected;
}

let existingTargetsSeq = 0;
async function loadExistingLibrariesForItem(localMediaItemId: string | null | undefined): Promise<void> {
  const seq = ++existingTargetsSeq;
  if (!localMediaItemId) {
    existingLibraryIds.value = [];
    return;
  }
  try {
    const page = await listTargets({ media_item_id: String(localMediaItemId), page: 1, page_size: 100 });
    if (seq !== existingTargetsSeq) return;
    existingLibraryIds.value = Array.from(new Set(page.items.map((t) => String(t.library_id))));
    syncDefaultsForLibrary();
  } catch {
    if (seq !== existingTargetsSeq) return;
    existingLibraryIds.value = [];
  }
}

async function loadOptions(): Promise<void> {
  loadingMeta.value = true;
  try {
    const [libs, profs] = await Promise.all([listLibraries(), listQualityProfiles()]);
    libraries.value = libs;
    profiles.value = profs;
    if (props.libraryId) {
      const targetLib = libs.find((l) => String(l.id) === props.libraryId);
      if (targetLib) {
        activeType.value = targetLib.media_type;
        chosenLibraryId.value = String(targetLib.id);
      }
    }
    syncDefaultsForLibrary();
  } catch (err) {
    errorMsg.value =
      err instanceof ApiClientError ? err.message : 'Unable to load libraries and profiles.';
  } finally {
    loadingMeta.value = false;
  }
}

let lookupTimer: ReturnType<typeof setTimeout> | null = null;
let lookupSeq = 0;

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
    const hits = await lookupMedia({
      term: term || undefined,
      tmdb_id: !term && props.initialTmdbId ? props.initialTmdbId : undefined,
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
  selected.value = hit;
  folderName.value = sanitizeFolderName(hit.title, hit.year);
  existingLibraryIds.value = [];
  routingOverridden.value = false;
  routingEval.value = null;
  syncDefaultsForLibrary();
  if (hit.local_media_item_id) {
    void loadExistingLibrariesForItem(String(hit.local_media_item_id));
  }
  void runAddRoutingEval();
}

async function submitAdd(): Promise<void> {
  const entries = selectedLibraryEntries.value;
  if (!selected.value || entries.length === 0) return;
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
          series_type: activeType.value === 'anime' ? 'anime' : 'standard',
          episode_ordering: 'tmdb_aired',
          external_ids: externalIds,
          aliases: [],
          genres: [],
          synced_now: false,
        });
        mediaItemId = String(created.id);
      }
    }

    // Hydrate TMDB metadata (and TV/anime seasons + episodes) before creating targets
    // so monitor_preset seeding and search_on_add have full episode/release metadata.
    if (isNewCatalogItem && hit.tmdb_id) {
      await refreshMediaMetadata(mediaItemId).catch(() => undefined);
    }

    const useLibraryNameLabel = entries.length > 1 || existingLibraryIds.value.length > 0;
    const targetFolderPath = folderName.value.trim() || sanitizeFolderName(hit.title, hit.year);

    for (const entry of entries) {
      const matchedRuleForEntry =
        !routingOverridden.value &&
        routingEval.value?.evaluation.matched_rule_id &&
        String(routingEval.value.evaluation.target_library_id) === String(entry.library.id);
      const suggestedLabel =
        routingEval.value?.resolved_label ?? routingEval.value?.evaluation.default_label ?? null;
      await createTarget(mediaItemId, {
        library_id: String(entry.library.id),
        root_folder_id: entry.rootFolderId,
        label:
          matchedRuleForEntry && suggestedLabel
            ? suggestedLabel
            : useLibraryNameLabel
              ? entry.library.name
              : 'Default',
        folder_path: targetFolderPath,
        quality_profile_id: entry.profileId || null,
        monitored: monitored.value,
        monitor_preset: monitorPreset.value,
        minimum_availability: minimumAvailability.value,
        use_season_folders: activeType.value !== 'movie',
        source_kind: 'manual',
        tag_ids: [],
        inherit_library_defaults: !entry.profileId,
        search_on_add: canGrab.value && searchOnAdd.value && monitored.value,
        routing_mode: routingOverridden.value ? 'pinned' : 'auto',
        routed_by_rule_id: matchedRuleForEntry
          ? String(routingEval.value!.evaluation.matched_rule_id)
          : null,
      });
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
  existingLibraryIds.value = [];
  if (results.value.length === 0 && searchTerm.value.trim().length >= 2) {
    void runLookup();
  }
}

watch(
  () => props.open,
  (isOpen) => {
    clearLookupTimer();
    if (!isOpen) {
      lookupSeq += 1;
      searching.value = false;
      return;
    }
    errorMsg.value = '';
    results.value = [];
    searchOnAdd.value = canGrab.value;
    if (props.initialSelection) {
      activeType.value = props.mediaType ?? props.initialSelection.media_type;
      searchTerm.value = props.initialSelection.title;
      selectCandidate(props.initialSelection);
      void loadOptions().then(() => {
        syncDefaultsForLibrary();
      });
      return;
    }
    selected.value = null;
    activeType.value = props.mediaType ?? 'movie';
    searchTerm.value = props.initialQuery ?? '';
    void loadOptions().then(() => {
      if (searchTerm.value.trim() || props.initialTmdbId) {
        void runLookup();
      }
    });
  },
);

watch(searchTerm, (raw) => {
  if (!props.open) return;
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
  const switchingTvKind =
    selected.value !== null &&
    (prev === 'series' || prev === 'anime') &&
    (next === 'series' || next === 'anime');
  if (switchingTvKind) {
    syncDefaultsForLibrary();
    return;
  }
  selected.value = null;
  results.value = [];
  syncDefaultsForLibrary();
  if (props.open && searchTerm.value.trim().length >= 2) {
    void runLookup();
  }
});

onBeforeUnmount(() => {
  clearLookupTimer();
  lookupSeq += 1;
});

watch(chosenLibraryId, () => {
  const lib = selectedLibrary.value;
  if (lib) {
    chosenRootFolderId.value = lib.root_folders[0] ? String(lib.root_folders[0].id) : '';
  }
});
</script>

<template>
  <ArchitecturalModal :open="open" :busy="submitting" title="Add Title" size="lg" @close="emit('close')">
    <div class="space-y-4">
      <!-- Media Type Switcher (hidden for pre-selected movies; Series/Anime toggle shown for TV) -->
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
          class="inline-flex h-9 items-center gap-1.5 border px-3 text-xs font-medium rounded-ui cursor-pointer"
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

      <!-- Search Form (shown only when choosing a title) -->
      <form v-if="!selected" class="flex flex-col gap-2 sm:flex-row" @submit.prevent="runLookup">
        <div class="relative flex-1">
          <Search class="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-muted" />
          <input
            v-model="searchTerm"
            type="text"
            placeholder="Search by title, tmdb:12345, or imdb:tt..."
            class="h-10 sm:h-9 w-full border border-border bg-bg pl-9 pr-9 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none"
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

        <div v-else class="grid gap-3 sm:grid-cols-2">
          <!-- Matched Routing Rule Badge -->
          <div
            v-if="routingEval?.evaluation.matched_rule_name"
            class="sm:col-span-2 flex flex-wrap items-center justify-between gap-2 px-3 py-2 border rounded-ui text-xs"
            :class="
              routingOverridden
                ? 'border-border bg-bg text-muted'
                : 'border-accent/40 bg-accent-soft text-accent'
            "
          >
            <div class="flex items-center gap-1.5 min-w-0">
              <Sparkles class="h-3.5 w-3.5 shrink-0" />
              <span v-if="routingOverridden">
                Manual library selection (rule "{{ routingEval.evaluation.matched_rule_name }}" overridden · Pinned)
              </span>
              <span v-else class="truncate">
                Matched routing rule: <strong>{{ routingEval.evaluation.matched_rule_name }}</strong>
              </span>
            </div>
            <button
              v-if="routingOverridden"
              type="button"
              class="underline text-xs text-accent cursor-pointer shrink-0"
              @click="routingOverridden = false; void runAddRoutingEval()"
            >
              Apply rule
            </button>
          </div>

          <!-- Multi-Library Checklist (when 2+ compatible libraries exist) -->
          <div v-if="isMultiLibrary" class="space-y-2 sm:col-span-2">
            <div class="flex items-center justify-between gap-2">
              <span class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Destination Libraries ({{ selectedLibraryEntries.length }} selected)
              </span>
              <span class="font-mono text-[10px] text-subtle">
                Select one or more to add coexisting versions
              </span>
            </div>
            <div class="space-y-2">
              <div
                v-for="lib in matchingLibraries"
                :key="String(lib.id)"
                class="border rounded-ui p-2.5 space-y-2 transition-colors"
                :class="
                  librarySelections[String(lib.id)]?.selected
                    ? 'border-accent bg-bg'
                    : 'border-border bg-card/60'
                "
              >
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <label class="inline-flex items-center gap-2 text-xs font-semibold text-fg cursor-pointer">
                    <input
                      type="checkbox"
                      :checked="Boolean(librarySelections[String(lib.id)]?.selected)"
                      class="h-4 w-4 accent-accent"
                      @change="toggleLibrarySelection(String(lib.id))"
                    />
                    <span>{{ lib.name }}</span>
                  </label>
                  <div class="flex items-center gap-1.5 font-mono text-[10px] text-muted">
                    <span
                      v-if="existingLibraryIds.includes(String(lib.id))"
                      class="px-1.5 py-0.5 border border-ok/40 bg-ok-soft text-ok rounded-chip"
                    >
                      Already in library
                    </span>
                    <span v-if="lib.root_folders.length === 1" class="truncate max-w-[180px]">
                      {{ lib.root_folders[0]?.path }}
                    </span>
                  </div>
                </div>

                <div
                  v-if="librarySelections[String(lib.id)]?.selected && librarySelections[String(lib.id)]"
                  class="grid gap-2 sm:grid-cols-2 pt-1"
                >
                  <div v-if="lib.root_folders.length > 1" class="space-y-1">
                    <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                      Root Folder
                    </label>
                    <select
                      v-model="librarySelections[String(lib.id)]!.rootFolderId"
                      class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
                    >
                      <option v-for="rf in lib.root_folders" :key="String(rf.id)" :value="String(rf.id)">
                        {{ rf.path }}
                      </option>
                    </select>
                  </div>
                  <div class="space-y-1" :class="lib.root_folders.length <= 1 ? 'sm:col-span-2' : ''">
                    <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                      Quality Profile
                    </label>
                    <select
                      v-model="librarySelections[String(lib.id)]!.profileId"
                      class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
                    >
                      <option value="">Library Default</option>
                      <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
                        {{ qualityProfileOptionLabel(p) }}
                      </option>
                    </select>
                  </div>
                </div>
              </div>
            </div>
          </div>

          <!-- Single-Library Selectors -->
          <template v-else>
            <div class="space-y-1">
              <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Library
              </label>
              <select
                v-model="chosenLibraryId"
                class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
              >
                <option v-for="lib in matchingLibraries" :key="String(lib.id)" :value="String(lib.id)">
                  {{ lib.name }}
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Root Folder
              </label>
              <select
                v-model="chosenRootFolderId"
                class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
              >
                <option v-for="rf in rootFolders" :key="String(rf.id)" :value="String(rf.id)">
                  {{ rf.path }}
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Quality Profile
              </label>
              <select
                v-model="chosenProfileId"
                class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
              >
                <option value="">Library Default</option>
                <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
                  {{ qualityProfileOptionLabel(p) }}
                </option>
              </select>
            </div>
          </template>

          <div class="space-y-1">
            <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Folder Name
            </label>
            <input
              v-model="folderName"
              type="text"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
            />
          </div>

          <div v-if="activeType === 'movie'" class="space-y-1">
            <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Minimum Availability
            </label>
            <select
              v-model="minimumAvailability"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
            >
              <option value="announced">Announced</option>
              <option value="in_cinemas">In Cinemas</option>
              <option value="released">Released</option>
            </select>
          </div>

          <div v-else class="space-y-1">
            <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Monitor Preset
            </label>
            <select
              v-model="monitorPreset"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
            >
              <option value="all">All Episodes</option>
              <option value="future">Future Episodes</option>
              <option value="missing">Missing Episodes</option>
              <option value="first_season">First Season</option>
              <option value="latest_season">Latest Season</option>
              <option value="pilot">Pilot Only</option>
              <option value="none">None</option>
            </select>
          </div>

          <div class="space-y-2 pt-3 sm:col-span-2">
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="monitored" type="checkbox" class="h-4 w-4 accent-accent" />
              Monitor for automatic downloads
            </label>
            <label
              class="flex items-center gap-2 text-xs text-fg"
              :class="!monitored || !canGrab ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'"
              :title="!canGrab ? 'Requires queue.manage permission' : undefined"
            >
              <input
                v-model="searchOnAdd"
                type="checkbox"
                class="h-4 w-4 accent-accent"
                :disabled="!monitored || !canGrab"
              />
              Search for missing media immediately after adding
            </label>
          </div>
        </div>
      </div>

      <!-- Lookup Results List -->
      <div v-else-if="results.length > 0" class="max-h-80 divide-y divide-border overflow-y-auto border border-border rounded-ui">
        <button
          v-for="hit in results"
          :key="`${hit.media_type}:${hit.tmdb_id ?? hit.title}`"
          type="button"
          class="flex w-full items-start gap-3 bg-card p-3 text-left hover:bg-obi cursor-pointer"
          @click="selectCandidate(hit)"
        >
          <img
            v-if="hit.poster_url"
            :src="hit.poster_url"
            :alt="hit.title"
            loading="lazy"
            decoding="async"
            class="h-16 w-11 shrink-0 border border-border object-cover rounded-ui"
          />
          <div v-else class="flex h-16 w-11 shrink-0 items-center justify-center border border-border bg-obi text-muted rounded-ui">
            <Film v-if="hit.media_type === 'movie'" class="h-4 w-4" />
            <Tv v-else class="h-4 w-4" />
          </div>
          <div class="min-w-0 flex-1 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <span class="truncate text-xs font-semibold text-fg">{{ hit.title }}</span>
              <span v-if="hit.year" class="font-mono text-[11px] text-muted tabular-nums">
                {{ hit.year }}
              </span>
              <span
                v-if="hit.local_media_item_id"
                class="inline-flex items-center gap-1 border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok rounded-ui"
              >
                <Check class="h-2.5 w-2.5" />
                In Catalog
              </span>
            </div>
            <p v-if="hit.overview" class="line-clamp-2 text-xs text-muted">
              {{ hit.overview }}
            </p>
          </div>
        </button>
      </div>

      <p v-else-if="!searching && !loadingMeta" class="text-xs text-muted">
        Search for a movie, series, or anime to add to one of your libraries.
      </p>
    </div>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          :disabled="submitting"
          class="h-9 border border-border bg-bg px-3.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button
          type="button"
          :disabled="!selected || selectedLibraryEntries.length === 0 || submitting"
          class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
          @click="submitAdd"
        >
          <Loader2 v-if="submitting" class="h-3.5 w-3.5 animate-spin" />
          {{
            selectedLibraryEntries.length > 1
              ? `Add to ${selectedLibraryEntries.length} Libraries`
              : 'Add to Library'
          }}
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
