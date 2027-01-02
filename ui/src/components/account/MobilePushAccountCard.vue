<script setup lang="ts">
/**
 * Self-service mobile push devices and notification preferences card (`/account/profile`).
 * Owns loading, test push dispatch, device deletion, per-category toggles, and DST-aware quiet
 * hours persisted via `/api/v1/mobile/{devices,preferences}`.
 * Requires an interactive browser session (API keys rejected server-side).
 */
import { computed, onMounted, reactive, ref } from 'vue';
import {
  BellRing,
  CheckCircle2,
  FlaskConical,
  Loader2,
  Save,
  Smartphone,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  deleteMobilePushDevice,
  getMobilePushPreferences,
  listMobilePushDevices,
  putMobilePushPreferences,
  sendMobileTestPush,
  type PushDeviceDto,
  type PushPreferencesDto,
} from '@/api/mobile';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const CATEGORY_LABELS: Array<{ key: string; label: string }> = [
  { key: 'request_pending', label: 'Request pending review' },
  { key: 'request_approved', label: 'Request approved' },
  { key: 'request_declined', label: 'Request declined' },
  { key: 'request_available', label: 'Request available' },
  { key: 'issue_created', label: 'Media issue reported' },
  { key: 'issue_resolved', label: 'Media issue resolved' },
  { key: 'download_failed', label: 'Download failed' },
  { key: 'health_issue', label: 'System health issue' },
  { key: 'leaving_soon', label: 'Title leaving soon' },
  { key: 'matchmaker_invite', label: 'Matchmaker invite' },
  { key: 'activity_violation', label: 'Streaming rule violation' },
];

const COMMON_TIMEZONES = [
  'UTC',
  'America/New_York',
  'America/Chicago',
  'America/Denver',
  'America/Los_Angeles',
  'America/Toronto',
  'Europe/London',
  'Europe/Paris',
  'Europe/Berlin',
  'Europe/Amsterdam',
  'Asia/Tokyo',
  'Asia/Singapore',
  'Australia/Sydney',
];

const loading = ref(true);
const prefsLoaded = ref(false);
const savingPrefs = ref(false);
const testingDeviceId = ref<number | null>(null);
const deletingDevice = ref(false);
const deleteError = ref<string | null>(null);
const pendingDelete = ref<PushDeviceDto | null>(null);

const devices = ref<PushDeviceDto[]>([]);
const error = ref('');
const feedback = ref('');

const form = reactive({
  enabled: true,
  categories: {} as Record<string, boolean>,
  quietHoursEnabled: false,
  quietStart: '22:00',
  quietEnd: '07:00',
  quietTz: 'UTC',
});

function defaultLocalTz(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
}

function minsToTime(mins: number | null | undefined, fallback: string): string {
  if (mins == null || !Number.isFinite(mins) || mins < 0 || mins > 1439) return fallback;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}`;
}

function timeToMins(value: string): number | null {
  const m = /^(\d{2}):(\d{2})$/.exec(value.trim());
  if (!m) return null;
  const hours = Number(m[1]);
  const minutes = Number(m[2]);
  if (hours < 0 || hours > 23 || minutes < 0 || minutes > 59) return null;
  return hours * 60 + minutes;
}

function applyPrefs(p: PushPreferencesDto): void {
  form.enabled = p.enabled;
  const nextCats: Record<string, boolean> = {};
  for (const item of CATEGORY_LABELS) {
    nextCats[item.key] = p.categories[item.key] ?? true;
  }
  form.categories = nextCats;
  const hasQuiet = p.quiet_hours_start_min != null && p.quiet_hours_end_min != null;
  form.quietHoursEnabled = hasQuiet;
  form.quietStart = minsToTime(p.quiet_hours_start_min, '22:00');
  form.quietEnd = minsToTime(p.quiet_hours_end_min, '07:00');
  form.quietTz = p.quiet_hours_tz || defaultLocalTz();
}

const timezoneOptions = computed(() => {
  const set = new Set<string>(COMMON_TIMEZONES);
  const local = defaultLocalTz();
  if (local) set.add(local);
  if (form.quietTz.trim()) set.add(form.quietTz.trim());
  return Array.from(set).sort();
});

function platformLabel(platform: string): string {
  return platform === 'ios' ? 'iOS' : platform === 'android' ? 'Android' : platform;
}

function transportLabel(transport: string): string {
  if (transport === 'unified_push') return 'UnifiedPush';
  if (transport === 'relay') return 'Relay';
  return 'Direct Poll';
}

async function load(): Promise<void> {
  loading.value = true;
  prefsLoaded.value = false;
  error.value = '';
  try {
    const [devRes, prefRes] = await Promise.allSettled([
      listMobilePushDevices(),
      getMobilePushPreferences(),
    ]);
    const errs: string[] = [];
    if (devRes.status === 'fulfilled') {
      devices.value = devRes.value;
    } else {
      errs.push(
        devRes.reason instanceof ApiClientError
          ? devRes.reason.message
          : 'Failed to load push devices.',
      );
    }
    if (prefRes.status === 'fulfilled') {
      applyPrefs(prefRes.value);
      prefsLoaded.value = true;
    } else {
      errs.push(
        prefRes.reason instanceof ApiClientError
          ? prefRes.reason.message
          : 'Failed to load mobile push preferences.',
      );
    }
    if (errs.length > 0) error.value = errs.join(' ');
  } finally {
    loading.value = false;
  }
}

async function handleTestPush(dev: PushDeviceDto): Promise<void> {
  testingDeviceId.value = dev.id;
  error.value = '';
  feedback.value = '';
  try {
    await sendMobileTestPush(dev.id);
    feedback.value = `Test push queued for ${platformLabel(dev.platform)} device #${dev.id}.`;
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to queue test push notification.';
  } finally {
    testingDeviceId.value = null;
  }
}

async function confirmDelete(): Promise<void> {
  if (!pendingDelete.value) return;
  deletingDevice.value = true;
  deleteError.value = null;
  try {
    const id = pendingDelete.value.id;
    await deleteMobilePushDevice(id);
    devices.value = devices.value.filter((d) => d.id !== id);
    pendingDelete.value = null;
    feedback.value = 'Removed push device.';
  } catch (err) {
    deleteError.value =
      err instanceof ApiClientError ? err.message : 'Failed to remove push device.';
  } finally {
    deletingDevice.value = false;
  }
}

function onToggleQuietHours(): void {
  if (form.quietHoursEnabled && !form.quietTz.trim()) {
    form.quietTz = defaultLocalTz();
  }
}

async function handleSavePreferences(): Promise<void> {
  if (!prefsLoaded.value) return;
  error.value = '';
  feedback.value = '';
  let startMin: number | null = null;
  let endMin: number | null = null;
  let tz: string | null = null;

  if (form.quietHoursEnabled) {
    startMin = timeToMins(form.quietStart);
    endMin = timeToMins(form.quietEnd);
    tz = form.quietTz.trim();
    if (startMin === null || endMin === null) {
      error.value = 'Quiet hours require valid HH:MM start and end times.';
      return;
    }
    if (startMin === endMin) {
      error.value = 'Quiet hours start and end times must differ.';
      return;
    }
    if (!tz) {
      error.value = 'Enter an IANA timezone for quiet hours (for example UTC or America/New_York).';
      return;
    }
  }

  savingPrefs.value = true;
  try {
    const updated = await putMobilePushPreferences({
      enabled: form.enabled,
      categories: { ...form.categories },
      quiet_hours_start_min: startMin,
      quiet_hours_end_min: endMin,
      quiet_hours_tz: tz,
    });
    applyPrefs(updated);
    feedback.value = 'Saved mobile notification preferences.';
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to save mobile notification preferences.';
  } finally {
    savingPrefs.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <div class="flex items-center gap-2 min-w-0">
        <BellRing class="h-3.5 w-3.5 text-muted shrink-0" />
        <h3 class="micro-label">MOBILE PUSH &amp; DEVICES</h3>
      </div>
      <span class="font-mono text-[10px] text-muted">{{ devices.length }} / 10 devices</span>
    </div>

    <div class="p-4 space-y-5 min-w-0">
      <div
        v-if="feedback"
        role="status"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft px-3 py-2 text-xs font-mono text-ok rounded-ui"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span class="min-w-0 break-words">{{ feedback }}</span>
      </div>
      <p v-if="error" role="alert" class="alert alert-err">{{ error }}</p>

      <div v-if="loading" class="text-xs text-muted">Loading mobile push settings…</div>

      <template v-else>
        <!-- Paired Push Devices -->
        <div class="space-y-2.5">
          <div class="flex items-center gap-1.5">
            <Smartphone class="h-3.5 w-3.5 text-muted shrink-0" />
            <h4 class="text-xs font-semibold text-fg">Registered Push Devices</h4>
          </div>

          <div
            v-if="devices.length === 0"
            class="border border-dashed border-border rounded-ui px-3 py-4 text-center text-xs text-muted"
          >
            No mobile push devices registered yet. Pair a native iOS or Android companion app to receive alerts.
          </div>

          <div v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
            <div
              v-for="dev in devices"
              :key="dev.id"
              class="p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0"
            >
              <div class="min-w-0 space-y-0.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-xs font-semibold text-fg">
                    {{ platformLabel(dev.platform) }} · {{ transportLabel(dev.transport) }}
                  </span>
                  <span
                    v-if="dev.is_current_session"
                    class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-ok-soft text-ok rounded-chip"
                  >
                    Current
                  </span>
                  <span
                    v-if="dev.has_e2e_key"
                    class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-chip text-fg rounded-chip"
                  >
                    E2E
                  </span>
                  <span
                    v-if="dev.app_version"
                    class="font-mono text-[10px] text-muted"
                  >
                    v{{ dev.app_version }}
                  </span>
                </div>
                <div class="font-mono text-[11px] text-muted">
                  <template v-if="dev.last_delivered_at">
                    Last delivered {{ formatRelative(dev.last_delivered_at) }}
                  </template>
                  <template v-else>No push delivered yet</template>
                </div>
                <div v-if="dev.last_error" class="font-mono text-[11px] text-err break-words">
                  {{ dev.last_error }}
                </div>
              </div>

              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="dev.transport === 'direct_poll' || testingDeviceId === dev.id"
                  :title="
                    dev.transport === 'direct_poll'
                      ? 'Test push requires UnifiedPush or Relay transport'
                      : 'Send encrypted test push'
                  "
                  @click="handleTestPush(dev)"
                >
                  <Loader2 v-if="testingDeviceId === dev.id" class="h-3.5 w-3.5 animate-spin" />
                  <FlaskConical v-else class="h-3.5 w-3.5" />
                  <span>Test Push</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm text-err"
                  :aria-label="`Remove push device ${dev.id}`"
                  @click="deleteError = null; pendingDelete = dev"
                >
                  <Trash2 class="h-3.5 w-3.5" />
                  <span>Remove</span>
                </button>
              </div>
            </div>
          </div>
        </div>

        <!-- Preferences & Quiet Hours -->
        <div
          v-if="!prefsLoaded"
          class="flex flex-wrap items-center justify-between gap-2 pt-4 border-t border-border text-xs text-muted"
        >
          <span>Unable to edit mobile notification preferences until current settings load.</span>
          <button type="button" class="btn btn-sm" @click="load">Retry</button>
        </div>
        <form v-else class="space-y-4 pt-4 border-t border-border" @submit.prevent="handleSavePreferences">
          <label class="flex items-center justify-between gap-3 cursor-pointer select-none">
            <span class="min-w-0">
              <span class="block text-xs font-semibold text-fg">Mobile push notifications</span>
              <span class="block text-[11px] text-muted">
                Master switch controlling alerts sent to your registered mobile devices.
              </span>
            </span>
            <input
              v-model="form.enabled"
              type="checkbox"
              class="rounded border-border accent-[var(--accent)] shrink-0"
              aria-label="Enable mobile push notifications"
            />
          </label>

          <div class="space-y-2" :class="{ 'opacity-60': !form.enabled }">
            <span class="micro-label">CATEGORIES</span>
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
              <label
                v-for="cat in CATEGORY_LABELS"
                :key="cat.key"
                class="flex items-center gap-2 text-xs text-fg cursor-pointer select-none"
              >
                <input
                  v-model="form.categories[cat.key]"
                  type="checkbox"
                  :disabled="!form.enabled"
                  class="rounded border-border accent-[var(--accent)]"
                />
                <span>{{ cat.label }}</span>
              </label>
            </div>
          </div>

          <div class="space-y-3 pt-3 border-t border-border" :class="{ 'opacity-60': !form.enabled }">
            <label class="flex items-center gap-2 text-xs font-semibold text-fg cursor-pointer select-none">
              <input
                v-model="form.quietHoursEnabled"
                type="checkbox"
                :disabled="!form.enabled"
                class="rounded border-border accent-[var(--accent)]"
                @change="onToggleQuietHours"
              />
              <span>Quiet hours</span>
            </label>

            <div v-if="form.quietHoursEnabled" class="grid grid-cols-1 sm:grid-cols-3 gap-3">
              <label class="block space-y-1">
                <span class="micro-label">Start</span>
                <input
                  v-model="form.quietStart"
                  type="time"
                  :disabled="!form.enabled"
                  class="field w-full text-base sm:text-sm"
                />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">End</span>
                <input
                  v-model="form.quietEnd"
                  type="time"
                  :disabled="!form.enabled"
                  class="field w-full text-base sm:text-sm"
                />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Timezone (IANA)</span>
                <input
                  v-model="form.quietTz"
                  type="text"
                  list="mobile-push-tz-options"
                  :disabled="!form.enabled"
                  placeholder="America/New_York"
                  class="field w-full font-mono text-base sm:text-sm"
                />
                <datalist id="mobile-push-tz-options">
                  <option v-for="tz in timezoneOptions" :key="tz" :value="tz" />
                </datalist>
              </label>
            </div>
          </div>

          <div class="flex justify-end">
            <button type="submit" class="btn btn-primary" :disabled="savingPrefs">
              <Loader2 v-if="savingPrefs" class="h-3.5 w-3.5 animate-spin" />
              <Save v-else class="h-3.5 w-3.5" />
              <span>Save Preferences</span>
            </button>
          </div>
        </form>
      </template>
    </div>

    <ConfirmModal
      :open="pendingDelete !== null"
      title="Remove Push Device"
      :message="
        pendingDelete
          ? `Remove ${platformLabel(pendingDelete.platform)} push device #${pendingDelete.id}? Attached Live Activities will also be removed.`
          : null
      "
      confirm-label="Remove"
      danger
      :busy="deletingDevice"
      :error="deleteError"
      @close="pendingDelete = null; deleteError = null"
      @confirm="confirmDelete"
    />
  </section>
</template>
