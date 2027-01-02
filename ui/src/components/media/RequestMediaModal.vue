<script setup lang="ts">
/**
 * Modal for submitting movie/series media requests with profile, season, and watchlist controls.
 */
import { computed, ref, watch } from 'vue';
import {
  AlertCircle,
  Bookmark,
  BookmarkCheck,
  Check,
  CheckCircle2,
  Clock,
  Film,
  Loader2,
  Sparkles,
  Tv,
  Zap,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import UiSelect, { type UiSelectOption } from '@/components/primitives/UiSelect.vue';
import {
  createRequest,
  getRequestOptions,
  listRequestRequesters,
  type GrantedProfileOptionResponse,
  type MediaRequestResponse,
  type RequestOptionsResponse,
  type RequesterOptionResponse,
  type SeasonRequestOptionStatusDto,
} from '@/api/requests';
import { addWatchlistItem, removeWatchlistItem } from '@/api/watchlist';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const props = withDefaults(
  defineProps<{
    open: boolean;
    mediaType: 'movie' | 'series' | 'anime';
    seriesType?: string | null;
    tmdbId: number;
    title: string;
    year?: number | null;
    posterUrl?: string | null;
    tvdbId?: number | null;
    imdbId?: string | null;
    initialInWatchlist?: boolean;
    preselectedSeason?: number | null;
  }>(),
  {
    year: null,
    seriesType: null,
    posterUrl: null,
    tvdbId: null,
    imdbId: null,
    initialInWatchlist: false,
    preselectedSeason: null,
  },
);

const emit = defineEmits<{
  close: [];
  requested: [request: MediaRequestResponse];
  watchlistChanged: [inWatchlist: boolean];
}>();

const auth = useAuthStore();
const shell = useShellStore();

const loading = ref(false);
const loadError = ref('');
const options = ref<RequestOptionsResponse | null>(null);
const selectedProfileId = ref<string>('');
const selectedSeasons = ref<number[]>([]);
const showSpecials = ref(false);
const monitorFutureSeasons = ref(false);
const includeMissingPrequels = ref(false);
const note = ref('');
const requesters = ref<RequesterOptionResponse[]>([]);
const onBehalfOfUserId = ref('');
const submitting = ref(false);
const submitError = ref('');

const canDelegate = computed(() => auth.canManageRequests);
const requesterOptions = computed<UiSelectOption[]>(() => {
  const selfId = auth.principal?.user_id ?? '';
  const selfLabel = auth.principal?.username ? `Myself (${auth.principal.username})` : 'Myself';
  return [
    { value: '', label: selfLabel },
    ...requesters.value
      .filter((u) => !u.disabled && String(u.user_id) !== String(selfId))
      .map((u) => ({ value: String(u.user_id), label: u.username })),
  ];
});

const inWatchlist = ref(false);
const watchlistBusy = ref(false);

const isTv = computed(() => props.mediaType === 'series' || props.mediaType === 'anime');

const selectedProfile = computed<GrantedProfileOptionResponse | null>(() => {
  const list = options.value?.profiles ?? [];
  return list.find((p) => String(p.quality_profile_id) === selectedProfileId.value) ?? null;
});

function seasonStatusForSelectedProfile(seasonNumber: number): SeasonRequestOptionStatusDto {
  const s = options.value?.seasons.find((item) => item.season_number === seasonNumber);
  if (!s || !selectedProfileId.value) return 'unrequested';
  const entry = s.profiles.find((p) => String(p.quality_profile_id) === selectedProfileId.value);
  return entry?.status ?? 'unrequested';
}

function isSeasonSelectable(seasonNumber: number): boolean {
  const st = seasonStatusForSelectedProfile(seasonNumber);
  return st === 'unrequested' || st === 'partially_available';
}

const regularSeasons = computed(() =>
  (options.value?.seasons ?? []).filter((s) => s.season_number > 0),
);
const specialSeasons = computed(() =>
  (options.value?.seasons ?? []).filter((s) => s.season_number === 0),
);
const visibleSeasons = computed(() =>
  showSpecials.value ? [...specialSeasons.value, ...regularSeasons.value] : regularSeasons.value,
);

const selectableRegularSeasonNumbers = computed(() =>
  regularSeasons.value
    .map((s) => s.season_number)
    .filter((sn) => isSeasonSelectable(sn)),
);

const activeQuotaBucket = computed(() => {
  const q = options.value?.quota;
  if (!q) return null;
  return isTv.value ? q.tv : q.movie;
});

const missingPrequels = computed(() => options.value?.missing_prequels ?? []);

const requestCost = computed(() => {
  if (!isTv.value) {
    return 1 + (includeMissingPrequels.value ? missingPrequels.value.length : 0);
  }
  const mode = options.value?.quota.tv_quota_mode ?? 'series';
  if (mode === 'season') {
    return Math.max(1, selectedSeasons.value.length);
  }
  return 1 + (props.mediaType === 'anime' && includeMissingPrequels.value ? missingPrequels.value.length : 0);
});

const quotaExceeded = computed(() => {
  const b = activeQuotaBucket.value;
  if (!b || b.unlimited) return false;
  return b.used + requestCost.value > b.limit;
});

const quotaResetLabel = computed(() => {
  const raw = activeQuotaBucket.value?.resets_at;
  if (!raw) return '';
  const diffMs = new Date(raw).getTime() - Date.now();
  if (!Number.isFinite(diffMs) || diffMs <= 0) return 'resets soon';
  const hours = Math.ceil(diffMs / 3_600_000);
  if (hours < 24) return `resets in ${hours}h`;
  const days = Math.ceil(hours / 24);
  return `resets in ${days}d`;
});

const canSubmit = computed(() => {
  if (loading.value || submitting.value || !options.value) return false;
  if (!options.value.requests_enabled) return false;
  const prof = selectedProfile.value;
  if (!prof) return false;
  if (!isTv.value && (prof.already_available || prof.already_requested)) return false;
  if (isTv.value) {
    if (regularSeasons.value.length > 0 && selectedSeasons.value.length === 0) return false;
  }
  if (quotaExceeded.value) return false;
  return true;
});

function pickDefaultProfile(opts: RequestOptionsResponse): string {
  const open = opts.profiles.filter((p) => !p.already_available && !p.already_requested);
  if (props.seriesType?.toLowerCase() === 'daily' || opts.is_daily_series) {
    const dailyOpen = open.find((p) => p.is_daily_preset);
    if (dailyOpen) return String(dailyOpen.quality_profile_id);
  }
  const firstOpen = open[0];
  return String((firstOpen ?? opts.profiles[0])?.quality_profile_id ?? '');
}

function initializeSeasonSelection(): void {
  if (!isTv.value) {
    selectedSeasons.value = [];
    return;
  }
  if (
    props.preselectedSeason != null &&
    isSeasonSelectable(props.preselectedSeason)
  ) {
    if (props.preselectedSeason === 0) showSpecials.value = true;
    selectedSeasons.value = [props.preselectedSeason];
    return;
  }
  // Pre-select all selectable regular seasons by default for quick 1-click requests.
  selectedSeasons.value = [...selectableRegularSeasonNumbers.value];
}

let loadSeq = 0;

async function loadOptions(): Promise<void> {
  if (!props.open || props.tmdbId <= 0) return;
  const seq = ++loadSeq;
  const reqMediaType = props.mediaType;
  const reqTmdbId = props.tmdbId;
  loading.value = true;
  loadError.value = '';
  submitError.value = '';
  note.value = '';
  monitorFutureSeasons.value = false;
  includeMissingPrequels.value = false;
  showSpecials.value = false;
  onBehalfOfUserId.value = '';
  inWatchlist.value = props.initialInWatchlist;
  try {
    const [res, reqList] = await Promise.all([
      getRequestOptions({
        media_type: reqMediaType,
        tmdb_id: reqTmdbId,
      }),
      canDelegate.value ? listRequestRequesters().catch(() => []) : Promise.resolve([]),
    ]);
    if (
      seq !== loadSeq ||
      !props.open ||
      props.mediaType !== reqMediaType ||
      props.tmdbId !== reqTmdbId
    ) {
      return;
    }
    options.value = res;
    requesters.value = reqList;
    selectedProfileId.value = pickDefaultProfile(res);
    initializeSeasonSelection();
  } catch (err) {
    if (seq !== loadSeq || !props.open) return;
    loadError.value = errorMessage(err, 'Failed to load request options.');
    options.value = null;
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

watch(
  () => [props.open, props.mediaType, props.tmdbId, props.preselectedSeason] as const,
  ([isOpen]) => {
    if (isOpen) {
      void loadOptions();
    } else {
      loadSeq += 1;
      loading.value = false;
    }
  },
  { immediate: true },
);

watch(selectedProfileId, () => {
  if (!isTv.value) return;
  // Drop any seasons that are unavailable/already requested under the newly selected profile.
  selectedSeasons.value = selectedSeasons.value.filter((sn) => isSeasonSelectable(sn));
  if (selectedSeasons.value.length === 0) {
    initializeSeasonSelection();
  }
});

function toggleSeason(seasonNumber: number): void {
  if (!isSeasonSelectable(seasonNumber)) return;
  if (selectedSeasons.value.includes(seasonNumber)) {
    selectedSeasons.value = selectedSeasons.value.filter((n) => n !== seasonNumber);
  } else {
    selectedSeasons.value = [...selectedSeasons.value, seasonNumber].sort((a, b) => a - b);
  }
}

function selectAllSeasons(): void {
  selectedSeasons.value = [...selectableRegularSeasonNumbers.value];
}

function selectLatestSeason(): void {
  const selectable = selectableRegularSeasonNumbers.value;
  const last = selectable[selectable.length - 1];
  selectedSeasons.value = last != null ? [last] : [];
}

function clearSeasons(): void {
  selectedSeasons.value = [];
}

async function toggleWatchlist(): Promise<void> {
  if (watchlistBusy.value) return;
  const capturedTmdbId = props.tmdbId;
  const normalizedMediaType = props.mediaType === 'movie' ? 'movie' : 'series';
  watchlistBusy.value = true;
  try {
    if (inWatchlist.value) {
      await removeWatchlistItem(normalizedMediaType, capturedTmdbId);
      if (props.open && props.tmdbId === capturedTmdbId) {
        inWatchlist.value = false;
      }
    } else {
      await addWatchlistItem({
        media_type: normalizedMediaType,
        tmdb_id: capturedTmdbId,
        tvdb_id: props.tvdbId ?? null,
        imdb_id: props.imdbId ?? null,
        title: props.title,
        year: props.year ?? null,
        poster_url: props.posterUrl ?? null,
      });
      if (props.open && props.tmdbId === capturedTmdbId) {
        inWatchlist.value = true;
      }
    }
    if (props.open && props.tmdbId === capturedTmdbId) {
      emit('watchlistChanged', inWatchlist.value);
    }
  } catch (err) {
    if (props.open && props.tmdbId === capturedTmdbId) {
      submitError.value = errorMessage(err, 'Failed to update watchlist.');
    }
  } finally {
    watchlistBusy.value = false;
  }
}

async function handleSubmit(): Promise<void> {
  if (!canSubmit.value || !selectedProfile.value) return;
  submitting.value = true;
  submitError.value = '';
  try {
    const noKnownSeasons = isTv.value && regularSeasons.value.length === 0;
    const created = await createRequest({
      media_type: props.mediaType,
      tmdb_id: props.tmdbId,
      tvdb_id: props.tvdbId ?? null,
      imdb_id: props.imdbId ?? null,
      title: props.title,
      year: props.year ?? null,
      poster_url: props.posterUrl ?? null,
      quality_profile_id: selectedProfile.value.quality_profile_id,
      seasons: isTv.value ? selectedSeasons.value : [],
      all_seasons: noKnownSeasons,
      monitor_future_seasons: isTv.value ? monitorFutureSeasons.value : false,
      note: note.value.trim() || null,
      also_request_prequel_tmdb_ids:
        includeMissingPrequels.value && missingPrequels.value.length > 0
          ? missingPrequels.value.map((p) => p.tmdb_id)
          : [],
      on_behalf_of_user_id: onBehalfOfUserId.value || null,
    });
    void shell.refreshRequestsSummary();
    emit('requested', created);
    emit('close');
  } catch (err) {
    submitError.value = errorMessage(err, 'Failed to submit request.');
  } finally {
    submitting.value = false;
  }
}

function seasonBadgeTone(status: SeasonRequestOptionStatusDto): string {
  switch (status) {
    case 'available':
      return 'bg-ok-soft text-ok border-ok/30 cursor-not-allowed opacity-80';
    case 'requested':
      return 'bg-accent-soft text-accent border-accent/30 cursor-not-allowed opacity-80';
    case 'partially_available':
      return 'bg-warn-soft text-warn border-warn/40 hover:border-warn';
    case 'unrequested':
    default:
      return 'bg-obi text-fg border-border hover:border-accent/60';
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="isTv ? 'Request Series' : 'Request Movie'"
    :subtitle="year ? `${title} (${year})` : title"
    size="md"
    :busy="submitting"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <!-- Media header summary + Watchlist toggle -->
      <div class="flex items-start gap-3 rounded-lg border border-border bg-obi/60 p-3">
        <div
          class="h-20 w-14 shrink-0 overflow-hidden rounded border border-border bg-card flex items-center justify-center"
        >
          <img
            v-if="posterUrl"
            :src="posterUrl"
            :alt="title"
            class="h-full w-full object-cover"
          />
          <Film v-else-if="mediaType === 'movie'" class="h-5 w-5 text-muted" />
          <Sparkles v-else-if="mediaType === 'anime'" class="h-5 w-5 text-muted" />
          <Tv v-else class="h-5 w-5 text-muted" />
        </div>
        <div class="min-w-0 flex-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <h4 class="text-sm font-semibold text-fg leading-snug">{{ title }}</h4>
            <span v-if="year" class="font-mono text-xs text-muted">{{ year }}</span>
          </div>
          <div class="mt-1 flex flex-wrap items-center gap-1.5">
            <span
              class="inline-flex items-center rounded bg-card px-1.5 py-0.5 font-mono text-[10px] uppercase tracking-wider text-muted border border-border"
            >
              {{ mediaType }}
            </span>
            <span
              v-if="options?.in_library"
              class="inline-flex items-center gap-1 rounded bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] font-medium text-ok"
            >
              <CheckCircle2 class="h-3 w-3" />
              In Library
            </span>
          </div>
        </div>
        <button
          type="button"
          class="inline-flex shrink-0 items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium transition-colors cursor-pointer"
          :class="
            inWatchlist
              ? 'border-accent/40 bg-accent-soft text-accent'
              : 'border-border bg-card text-muted hover:text-fg'
          "
          :disabled="watchlistBusy"
          :aria-pressed="inWatchlist"
          :aria-label="inWatchlist ? 'Remove from watchlist' : 'Add to watchlist'"
          @click="toggleWatchlist"
        >
          <Loader2 v-if="watchlistBusy" class="h-3.5 w-3.5 animate-spin" />
          <BookmarkCheck v-else-if="inWatchlist" class="h-3.5 w-3.5" />
          <Bookmark v-else class="h-3.5 w-3.5" />
          <span class="hidden sm:inline">{{ inWatchlist ? 'Watchlisted' : 'Watchlist' }}</span>
        </button>
      </div>

      <!-- Loading state -->
      <div v-if="loading" class="flex items-center justify-center py-8 text-muted gap-2 text-sm">
        <Loader2 class="h-4 w-4 animate-spin" />
        <span>Loading available quality profiles…</span>
      </div>

      <!-- Load error -->
      <div
        v-else-if="loadError"
        role="alert"
        class="flex items-start gap-2 rounded-lg border border-err/40 bg-err-soft px-3 py-2.5 text-xs text-err"
      >
        <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>{{ loadError }}</span>
      </div>

      <!-- Options form -->
      <template v-else-if="options">
        <div
          v-if="!options.requests_enabled"
          class="flex items-start gap-2 rounded-lg border border-warn/40 bg-warn-soft px-3 py-2.5 text-xs text-warn"
        >
          <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
          <span>Media requests are currently paused by an administrator.</span>
        </div>

        <!-- Quality profile selector -->
        <div
          v-if="missingPrequels.length > 0"
          data-missing-prequels-banner
          class="rounded-lg border border-warn/40 bg-warn-soft/70 p-3 space-y-2 text-xs"
        >
          <div class="text-fg leading-snug">
            Earlier installments aren't on the server yet:
            <strong class="font-semibold">
              {{
                missingPrequels
                  .map((p) => (p.year ? `${p.title} (${p.year})` : p.title))
                  .join(', ')
              }}
            </strong>
          </div>
          <label class="inline-flex items-center gap-2 text-fg cursor-pointer">
            <input
              v-model="includeMissingPrequels"
              data-include-prequels-checkbox
              type="checkbox"
              class="accent-[var(--accent)]"
            />
            <span>Also request missing {{ missingPrequels.length === 1 ? 'prequel' : 'prequels' }} (+{{ missingPrequels.length }})</span>
          </label>
        </div>

        <div class="space-y-2">
          <div class="flex items-center justify-between">
            <label class="text-xs font-medium text-fg">Quality Profile</label>
            <span v-if="selectedProfile" class="text-[11px] text-muted">
              {{ selectedProfile.auto_approve ? 'Auto-approved' : 'Requires admin approval' }}
            </span>
          </div>

          <div
            v-if="options.profiles.length === 0"
            class="rounded-lg border border-border bg-obi/60 p-3 text-xs text-muted"
          >
            You don't have access to request any quality profiles for this media type. Ask an
            administrator to grant a profile in Settings → Users &amp; Access.
          </div>

          <div v-else class="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <button
              v-for="prof in options.profiles"
              :key="String(prof.quality_profile_id)"
              type="button"
              :disabled="!isTv && (prof.already_available || prof.already_requested)"
              class="flex flex-col items-start gap-1 rounded-lg border p-2.5 text-left transition-colors"
              :class="[
                String(prof.quality_profile_id) === selectedProfileId
                  ? 'border-accent bg-accent-soft/60'
                  : 'border-border bg-card hover:border-accent/50',
                !isTv && (prof.already_available || prof.already_requested)
                  ? 'opacity-60 cursor-not-allowed'
                  : 'cursor-pointer',
              ]"
              @click="selectedProfileId = String(prof.quality_profile_id)"
            >
              <div class="flex w-full items-center justify-between gap-2">
                <span class="text-sm font-medium text-fg truncate">{{ prof.name }}</span>
                <Check
                  v-if="String(prof.quality_profile_id) === selectedProfileId"
                  class="h-4 w-4 shrink-0 text-accent"
                />
              </div>
              <div class="flex flex-wrap items-center gap-1.5 text-[11px]">
                <span
                  v-if="!isTv && prof.already_available"
                  class="inline-flex items-center gap-1 text-ok font-medium"
                >
                  <CheckCircle2 class="h-3 w-3" /> Already available
                </span>
                <span
                  v-else-if="!isTv && prof.already_requested"
                  class="inline-flex items-center gap-1 text-accent font-medium"
                >
                  <Clock class="h-3 w-3" /> Already requested ({{ prof.existing_request_status }})
                </span>
                <span
                  v-else-if="prof.auto_approve"
                  class="inline-flex items-center gap-1 text-ok"
                >
                  <Zap class="h-3 w-3" /> Auto-approve
                </span>
                <span v-else class="text-muted">Manual approval</span>
                <span
                  v-if="prof.is_daily_preset"
                  class="rounded border border-border bg-obi px-1.5 py-0.5 font-mono text-[9px] uppercase tracking-wider text-muted"
                >
                  Daily
                </span>
              </div>
            </button>
          </div>
        </div>

        <!-- Per-season picker for Series / Anime -->
        <div v-if="isTv && options.profiles.length > 0" class="space-y-2.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <label class="text-xs font-medium text-fg">
              Seasons
              <span v-if="selectedSeasons.length > 0" class="ml-1 font-mono text-muted">
                ({{ selectedSeasons.length }} selected)
              </span>
            </label>
            <div v-if="regularSeasons.length > 0" class="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                class="rounded border border-border bg-obi px-2 py-0.5 text-[11px] font-medium text-fg hover:border-accent cursor-pointer"
                @click="selectAllSeasons"
              >
                All
              </button>
              <button
                type="button"
                class="rounded border border-border bg-obi px-2 py-0.5 text-[11px] font-medium text-fg hover:border-accent cursor-pointer"
                @click="selectLatestSeason"
              >
                Latest
              </button>
              <button
                type="button"
                class="rounded border border-border bg-obi px-2 py-0.5 text-[11px] font-medium text-muted hover:text-fg cursor-pointer"
                @click="clearSeasons"
              >
                Clear
              </button>
              <button
                v-if="specialSeasons.length > 0"
                type="button"
                class="rounded border border-border bg-obi px-2 py-0.5 text-[11px] font-medium text-muted hover:text-fg cursor-pointer"
                @click="showSpecials = !showSpecials"
              >
                {{ showSpecials ? 'Hide Specials' : 'Specials' }}
              </button>
            </div>
          </div>

          <div
            v-if="visibleSeasons.length === 0"
            class="rounded-lg border border-border bg-obi/60 p-3 text-xs text-muted"
          >
            Season metadata isn't synced yet — submitting will request all available seasons once
            metadata loads.
          </div>

          <div v-else class="flex flex-wrap gap-1.5">
            <button
              v-for="s in visibleSeasons"
              :key="s.season_number"
              type="button"
              :disabled="!isSeasonSelectable(s.season_number)"
              class="inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium transition-colors"
              :class="[
                selectedSeasons.includes(s.season_number)
                  ? 'border-accent bg-accent text-accent-fg cursor-pointer'
                  : `${seasonBadgeTone(seasonStatusForSelectedProfile(s.season_number))} ${
                      isSeasonSelectable(s.season_number) ? 'cursor-pointer' : ''
                    }`,
              ]"
              @click="toggleSeason(s.season_number)"
            >
              <span class="font-mono">
                {{ s.season_number === 0 ? 'Specials' : `S${String(s.season_number).padStart(2, '0')}` }}
              </span>
              <span
                v-if="seasonStatusForSelectedProfile(s.season_number) === 'available'"
                class="text-[10px] opacity-90"
              >
                ✓
              </span>
              <span
                v-else-if="seasonStatusForSelectedProfile(s.season_number) === 'requested'"
                class="text-[10px] opacity-90"
              >
                Requested
              </span>
              <span
                v-else-if="seasonStatusForSelectedProfile(s.season_number) === 'partially_available'"
                class="text-[10px] opacity-90"
              >
                Partial
              </span>
            </button>
          </div>

          <label class="flex items-center gap-2 text-xs text-muted cursor-pointer select-none pt-1">
            <input
              v-model="monitorFutureSeasons"
              type="checkbox"
              class="h-4 w-4 rounded border-border accent-accent"
            />
            <span>Also monitor future seasons when announced</span>
          </label>
        </div>

        <!-- Optional request-on-behalf-of picker for managers -->
        <div
          v-if="canDelegate && requesterOptions.length > 1 && options.profiles.length > 0"
          class="space-y-1.5"
        >
          <label class="text-xs font-medium text-fg">Request on behalf of</label>
          <UiSelect
            v-model="onBehalfOfUserId"
            :options="requesterOptions"
            aria-label="Request on behalf of"
            class="w-full"
          />
        </div>

        <!-- Optional requester note -->
        <div v-if="options.allow_requester_note && options.profiles.length > 0" class="space-y-1.5">
          <label for="request-note-input" class="text-xs font-medium text-fg">
            Note <span class="font-normal text-muted">(optional)</span>
          </label>
          <textarea
            id="request-note-input"
            v-model="note"
            rows="2"
            maxlength="500"
            placeholder="Optional note for the admin (e.g., preferred release or audio)…"
            class="w-full rounded-md border border-border bg-obi px-3 py-2 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
          />
        </div>

        <!-- Quota bar -->
        <div
          v-if="activeQuotaBucket"
          class="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-xs"
          :class="
            quotaExceeded
              ? 'border-err/40 bg-err-soft text-err'
              : 'border-border bg-obi/60 text-muted'
          "
        >
          <span v-if="activeQuotaBucket.unlimited" class="font-medium text-fg">
            {{ isTv ? 'TV' : 'Movie' }} Quota: Unlimited
          </span>
          <span v-else>
            <strong class="font-mono text-fg">
              {{ activeQuotaBucket.remaining ?? 0 }} / {{ activeQuotaBucket.limit }}
            </strong>
            {{ isTv ? (options.quota.tv_quota_mode === 'season' ? 'TV season' : 'TV') : 'movie' }}
            requests remaining
            <span v-if="quotaResetLabel" class="ml-1">· {{ quotaResetLabel }}</span>
          </span>
          <span v-if="quotaExceeded" class="font-medium">Limit exceeded</span>
        </div>

        <!-- Submit error -->
        <div
          v-if="submitError"
          role="alert"
          class="flex items-start gap-2 rounded-lg border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
        >
          <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
          <span>{{ submitError }}</span>
        </div>
      </template>
    </div>

    <template #footer>
      <div class="flex flex-wrap items-center justify-end gap-2">
        <button
          type="button"
          class="rounded-md border border-border bg-card px-3.5 py-2 text-sm font-medium text-fg hover:bg-obi cursor-pointer"
          :disabled="submitting"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button
          type="button"
          class="inline-flex items-center gap-1.5 rounded-md bg-accent px-4 py-2 text-sm font-medium text-accent-fg transition-opacity disabled:opacity-50"
          :class="canSubmit ? 'cursor-pointer hover:opacity-90' : 'cursor-not-allowed'"
          :disabled="!canSubmit"
          @click="handleSubmit"
        >
          <Loader2 v-if="submitting" class="h-4 w-4 animate-spin" />
          <span>
            {{ selectedProfile?.auto_approve ? 'Request & Auto-Approve' : 'Submit Request' }}
          </span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
