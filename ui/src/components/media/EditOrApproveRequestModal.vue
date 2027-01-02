<script setup lang="ts">
/**
 * Modal for editing a pending media request or approving it with manager overrides.
 *
 * Uses `ArchitecturalModal` and `UiSelect` to adjust quality profile, seasons, future-season
 * monitoring, note (edit mode), and target library (managers only).
 * Accessible to request owners (`requests.create`) in `edit` mode and `requests.manage` in both modes.
 */
import { computed, ref, watch } from 'vue';
import { AlertCircle, Check, CheckCircle2, Clock, Film, Loader2, Sparkles, Tv } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import UiSelect, { type UiSelectOption } from '@/components/primitives/UiSelect.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  approveRequest,
  getRequestOptions,
  updateRequest,
  type GrantedProfileOptionResponse,
  type MediaRequestResponse,
  type RequestOptionsResponse,
  type SeasonRequestOptionStatusDto,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const props = defineProps<{
  open: boolean;
  mode: 'edit' | 'approve';
  request: MediaRequestResponse | null;
}>();

const emit = defineEmits<{
  close: [];
  saved: [request: MediaRequestResponse];
}>();

const auth = useAuthStore();
const shell = useShellStore();

const loading = ref(false);
const loadError = ref('');
const submitError = ref('');
const submitting = ref(false);

const options = ref<RequestOptionsResponse | null>(null);
const libraries = ref<LibraryResponse[]>([]);
const selectedProfileId = ref('');
const targetLibraryId = ref('');
const selectedSeasons = ref<number[]>([]);
const showSpecials = ref(false);
const monitorFutureSeasons = ref(false);
const note = ref('');

const canManage = computed(() => auth.canManageRequests);
const isTv = computed(
  () => props.request?.media_type === 'series' || props.request?.media_type === 'anime',
);

const libraryOptions = computed<UiSelectOption[]>(() => {
  const mt = props.request?.media_type;
  const matching = libraries.value.filter((l) => !mt || l.media_type === mt);
  return [
    { value: '', label: 'Auto (Routing Rules)' },
    ...matching.map((l) => ({ value: String(l.id), label: l.name })),
  ];
});

function isProfileSelectable(prof: GrantedProfileOptionResponse): boolean {
  if (!props.request) return false;
  if (isTv.value) return true;
  if (prof.already_available) return false;
  if (!prof.already_requested) return true;
  return String(prof.quality_profile_id) === String(props.request.quality_profile_id);
}

function seasonEntryForSelectedProfile(seasonNumber: number) {
  const s = options.value?.seasons.find((item) => item.season_number === seasonNumber);
  if (!s || !selectedProfileId.value) return null;
  return (
    s.profiles.find((p) => String(p.quality_profile_id) === selectedProfileId.value) ?? null
  );
}

function seasonStatusForSelectedProfile(seasonNumber: number): SeasonRequestOptionStatusDto {
  return seasonEntryForSelectedProfile(seasonNumber)?.status ?? 'unrequested';
}

function isSeasonOwnedByThisRequest(seasonNumber: number): boolean {
  if (!props.request) return false;
  const entry = seasonEntryForSelectedProfile(seasonNumber);
  return entry?.request_id != null && String(entry.request_id) === String(props.request.id);
}

function isSeasonSelectable(seasonNumber: number): boolean {
  const st = seasonStatusForSelectedProfile(seasonNumber);
  if (st === 'unrequested' || st === 'partially_available') return true;
  return st === 'requested' && isSeasonOwnedByThisRequest(seasonNumber);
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
  regularSeasons.value.map((s) => s.season_number).filter((sn) => isSeasonSelectable(sn)),
);

const canSubmit = computed(() => {
  if (loading.value || submitting.value || !props.request || !selectedProfileId.value) return false;
  if (isTv.value && regularSeasons.value.length > 0 && selectedSeasons.value.length === 0) {
    return false;
  }
  return true;
});

let loadSeq = 0;

async function loadForm(): Promise<void> {
  const req = props.request;
  if (!props.open || !req) return;
  const seq = ++loadSeq;
  loading.value = true;
  loadError.value = '';
  submitError.value = '';

  selectedProfileId.value = String(req.quality_profile_id);
  targetLibraryId.value = req.target_library_id ? String(req.target_library_id) : '';
  selectedSeasons.value = req.seasons.map((s) => s.season_number).sort((a, b) => a - b);
  showSpecials.value = selectedSeasons.value.includes(0);
  monitorFutureSeasons.value = req.monitor_future_seasons;
  note.value = req.note ?? '';

  try {
    const [optsRes, libsRes] = await Promise.all([
      getRequestOptions({ media_type: req.media_type, tmdb_id: req.tmdb_id }),
      canManage.value ? listLibraries().catch(() => []) : Promise.resolve([]),
    ]);
    if (seq !== loadSeq || !props.open) return;
    options.value = optsRes;
    libraries.value = libsRes;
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
  () => [props.open, props.request?.id, props.mode] as const,
  ([isOpen]) => {
    if (isOpen) {
      void loadForm();
    } else {
      loadSeq += 1;
      loading.value = false;
    }
  },
  { immediate: true },
);

watch(selectedProfileId, () => {
  if (!isTv.value) return;
  selectedSeasons.value = selectedSeasons.value.filter((sn) => isSeasonSelectable(sn));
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

function clearSeasons(): void {
  selectedSeasons.value = [];
}

function seasonBadgeTone(status: SeasonRequestOptionStatusDto, seasonNumber: number): string {
  if (isSeasonOwnedByThisRequest(seasonNumber)) {
    return 'bg-obi text-fg border-border hover:border-accent/60';
  }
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

async function handleSubmit(): Promise<void> {
  const req = props.request;
  if (!canSubmit.value || !req) return;
  submitting.value = true;
  submitError.value = '';
  try {
    const updated =
      props.mode === 'approve'
        ? await approveRequest(String(req.id), {
            quality_profile_id: selectedProfileId.value,
            target_library_id: canManage.value && targetLibraryId.value ? targetLibraryId.value : null,
            seasons: isTv.value ? selectedSeasons.value : null,
            monitor_future_seasons: isTv.value ? monitorFutureSeasons.value : null,
          })
        : await updateRequest(String(req.id), {
            quality_profile_id: selectedProfileId.value,
            target_library_id: canManage.value && targetLibraryId.value ? targetLibraryId.value : null,
            clear_target_library:
              canManage.value && Boolean(req.target_library_id) && targetLibraryId.value === '',
            seasons: isTv.value ? selectedSeasons.value : null,
            monitor_future_seasons: isTv.value ? monitorFutureSeasons.value : null,
            note: note.value.trim() || null,
            clear_note: Boolean(req.note) && note.value.trim() === '',
          });
    void shell.refreshRequestsSummary();
    emit('saved', updated);
    emit('close');
  } catch (err) {
    submitError.value = errorMessage(
      err,
      props.mode === 'approve' ? 'Failed to approve request.' : 'Failed to update request.',
    );
  } finally {
    submitting.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="mode === 'approve' ? 'Edit & Approve Request' : 'Edit Pending Request'"
    :subtitle="request ? (request.year ? `${request.title} (${request.year})` : request.title) : null"
    size="md"
    :busy="submitting"
    @close="emit('close')"
  >
    <div v-if="request" class="space-y-4">
      <div class="flex items-start gap-3 rounded-lg border border-border bg-obi/60 p-3">
        <div
          class="h-16 w-11 shrink-0 overflow-hidden rounded border border-border bg-card flex items-center justify-center"
        >
          <img
            v-if="request.poster_url"
            :src="request.poster_url"
            :alt="request.title"
            class="h-full w-full object-cover"
          />
          <Film v-else-if="request.media_type === 'movie'" class="h-4 w-4 text-muted" />
          <Sparkles v-else-if="request.media_type === 'anime'" class="h-4 w-4 text-muted" />
          <Tv v-else class="h-4 w-4 text-muted" />
        </div>
        <div class="min-w-0 flex-1 space-y-1">
          <p class="text-sm font-semibold text-fg leading-snug">{{ request.title }}</p>
          <p class="text-xs text-muted">
            Requested by <strong class="font-medium text-fg">{{ request.username }}</strong>
            <span v-if="request.year"> · {{ request.year }}</span>
          </p>
        </div>
      </div>

      <div v-if="loading" class="flex items-center justify-center py-8 text-muted gap-2 text-sm">
        <Loader2 class="h-4 w-4 animate-spin" />
        <span>Loading request options…</span>
      </div>

      <div
        v-else-if="loadError"
        role="alert"
        class="flex items-start gap-2 rounded-lg border border-err/40 bg-err-soft px-3 py-2.5 text-xs text-err"
      >
        <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>{{ loadError }}</span>
      </div>

      <template v-else-if="options">
        <!-- Quality profile selector -->
        <div class="space-y-2">
          <label class="text-xs font-medium text-fg">Quality Profile</label>
          <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <button
              v-for="prof in options.profiles"
              :key="String(prof.quality_profile_id)"
              type="button"
              :disabled="!isProfileSelectable(prof)"
              class="flex flex-col items-start gap-1 rounded-lg border p-2.5 text-left transition-colors"
              :class="[
                String(prof.quality_profile_id) === selectedProfileId
                  ? 'border-accent bg-accent-soft/60'
                  : 'border-border bg-card hover:border-accent/50',
                !isProfileSelectable(prof) ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer',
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
                  v-if="String(prof.quality_profile_id) === String(request.quality_profile_id)"
                  class="text-accent font-medium"
                >
                  Current selection
                </span>
                <span
                  v-else-if="!isTv && prof.already_available"
                  class="inline-flex items-center gap-1 text-ok font-medium"
                >
                  <CheckCircle2 class="h-3 w-3" /> Already available
                </span>
                <span
                  v-else-if="!isTv && prof.already_requested"
                  class="inline-flex items-center gap-1 text-accent font-medium"
                >
                  <Clock class="h-3 w-3" /> Requested
                </span>
              </div>
            </button>
          </div>
        </div>

        <!-- Target library override (managers only) -->
        <div v-if="canManage && libraryOptions.length > 1" class="space-y-1.5">
          <label class="text-xs font-medium text-fg">Target Library</label>
          <UiSelect
            v-model="targetLibraryId"
            :options="libraryOptions"
            aria-label="Target library"
            class="w-full"
          />
        </div>

        <!-- Seasons picker for TV / Anime -->
        <div v-if="isTv" class="space-y-2">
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

          <div v-if="visibleSeasons.length > 0" class="flex flex-wrap gap-1.5">
            <button
              v-for="s in visibleSeasons"
              :key="s.season_number"
              type="button"
              :disabled="!isSeasonSelectable(s.season_number)"
              class="inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium transition-colors"
              :class="[
                selectedSeasons.includes(s.season_number)
                  ? 'border-accent bg-accent text-accent-fg cursor-pointer'
                  : `${seasonBadgeTone(seasonStatusForSelectedProfile(s.season_number), s.season_number)} ${
                      isSeasonSelectable(s.season_number) ? 'cursor-pointer' : ''
                    }`,
              ]"
              @click="toggleSeason(s.season_number)"
            >
              <span class="font-mono">
                {{ s.season_number === 0 ? 'Specials' : `S${String(s.season_number).padStart(2, '0')}` }}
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

        <!-- Note (edit mode only) -->
        <div v-if="mode === 'edit' && (options.allow_requester_note || canManage)" class="space-y-1.5">
          <label for="edit-request-note" class="text-xs font-medium text-fg">
            Note <span class="font-normal text-muted">(optional)</span>
          </label>
          <textarea
            id="edit-request-note"
            v-model="note"
            rows="2"
            maxlength="500"
            class="w-full rounded-md border border-border bg-obi px-3 py-2 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
          />
        </div>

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
          <span>{{ mode === 'approve' ? 'Approve Request' : 'Save Changes' }}</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
