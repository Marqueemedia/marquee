<script setup lang="ts">
/**
 * Modal form for creating or editing protocol preference, hold-delay, and media-type/tag-scoped delay profiles.
 */
import { computed, reactive, ref, watch } from 'vue';
import { Loader2, Save } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createDelayProfile,
  updateDelayProfile,
  type DelayProfileResponse,
  type RuleMediaScope,
  type SaveDelayProfileBody,
} from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';

type QualityPreset = '0' | '60' | '180' | '360' | 'custom';

const props = defineProps<{
  open: boolean;
  editing: DelayProfileResponse | null;
  tags: TagResponse[];
}>();

const emit = defineEmits<{
  close: [];
  saved: [message: string];
}>();

const saving = ref(false);
const error = ref('');
const qualityPreset = ref<QualityPreset>('180');

const form = reactive({
  name: '',
  priority: 10,
  enabled: true,
  is_default: false,
  media_type: 'any' as RuleMediaScope,
  enable_usenet: true,
  enable_torrent: true,
  preferred_protocol: 'usenet' as 'usenet' | 'torrent' | 'none',
  usenet_delay_mins: 180,
  torrent_delay_mins: 180,
  fallback_protocol_delay_mins: 60,
  min_usenet_age_mins: 15,
  bypass_if_highest_quality: true,
  bypass_if_above_cf_score: '',
  tag_ids: [] as string[],
});

function detectPreset(
  usenetMins: number,
  torrentMins: number,
  enableUsenet = true,
  enableTorrent = true,
): QualityPreset {
  if (!enableUsenet && enableTorrent) {
    return [0, 60, 180, 360].includes(torrentMins)
      ? (String(torrentMins) as QualityPreset)
      : 'custom';
  }
  if (enableUsenet && !enableTorrent) {
    return [0, 60, 180, 360].includes(usenetMins)
      ? (String(usenetMins) as QualityPreset)
      : 'custom';
  }
  if (usenetMins === torrentMins && [0, 60, 180, 360].includes(usenetMins)) {
    return String(usenetMins) as QualityPreset;
  }
  return 'custom';
}

function applyQualityPreset(preset: QualityPreset): void {
  qualityPreset.value = preset;
  if (preset !== 'custom') {
    const mins = Number(preset);
    form.usenet_delay_mins = mins;
    form.torrent_delay_mins = mins;
  }
}

function toggleTag(tagId: string): void {
  const idx = form.tag_ids.indexOf(tagId);
  if (idx >= 0) form.tag_ids.splice(idx, 1);
  else form.tag_ids.push(tagId);
}

let hydrating = false;

watch(
  () => [props.open, props.editing] as const,
  ([open, dp]) => {
    if (!open) return;
    hydrating = true;
    try {
      error.value = '';
      if (dp) {
        form.name = dp.name;
        form.priority = dp.priority;
        form.enabled = dp.enabled;
        form.is_default = dp.is_default;
        form.media_type = (dp.media_type ?? 'any') as RuleMediaScope;
        form.enable_usenet = dp.enable_usenet ?? true;
        form.enable_torrent = dp.enable_torrent ?? true;
        form.preferred_protocol = dp.preferred_protocol;
        form.usenet_delay_mins = dp.usenet_delay_mins;
        form.torrent_delay_mins = dp.torrent_delay_mins;
        form.fallback_protocol_delay_mins = dp.fallback_protocol_delay_mins;
        form.min_usenet_age_mins = dp.min_usenet_age_mins;
        form.bypass_if_highest_quality = dp.bypass_if_highest_quality;
        form.bypass_if_above_cf_score =
          dp.bypass_if_above_cf_score != null ? String(dp.bypass_if_above_cf_score) : '';
        form.tag_ids = dp.tag_ids.map((id) => String(id));
        qualityPreset.value = detectPreset(
          dp.usenet_delay_mins,
          dp.torrent_delay_mins,
          form.enable_usenet,
          form.enable_torrent,
        );
      } else {
        form.name = '';
        form.priority = 10;
        form.enabled = true;
        form.is_default = false;
        form.media_type = 'any';
        form.enable_usenet = true;
        form.enable_torrent = true;
        form.preferred_protocol = 'usenet';
        form.usenet_delay_mins = 180;
        form.torrent_delay_mins = 180;
        form.fallback_protocol_delay_mins = 60;
        form.min_usenet_age_mins = 15;
        form.bypass_if_highest_quality = true;
        form.bypass_if_above_cf_score = '';
        form.tag_ids = [];
        qualityPreset.value = '180';
      }
    } finally {
      hydrating = false;
    }
  },
  { immediate: true },
);

watch(
  () => [form.enable_usenet, form.enable_torrent] as const,
  ([usenetOn, torrentOn]) => {
    if (hydrating) return;
    if (!usenetOn && torrentOn && form.preferred_protocol === 'usenet') {
      form.preferred_protocol = 'torrent';
    } else if (!torrentOn && usenetOn && form.preferred_protocol === 'torrent') {
      form.preferred_protocol = 'usenet';
    }
    if (!usenetOn || !torrentOn) {
      form.fallback_protocol_delay_mins = 0;
    }
  },
  { flush: 'sync' },
);

const bothProtocolsEnabled = computed(() => form.enable_usenet && form.enable_torrent);

const liveSummary = computed(() => {
  const parts: string[] = [];
  if (!form.enable_usenet && !form.enable_torrent) {
    return 'Enable at least one protocol (Usenet or Torrent).';
  }
  if (!form.enable_usenet) {
    parts.push('Torrents only (Usenet disabled).');
  } else if (!form.enable_torrent) {
    parts.push('Paid NZB (Usenet) only (Torrents disabled).');
  } else if (form.preferred_protocol === 'usenet') {
    parts.push(
      form.fallback_protocol_delay_mins > 0
        ? `Prefer Paid NZB (Usenet); hold Torrents for ${form.fallback_protocol_delay_mins}m before falling back.`
        : 'Prefer Paid NZB (Usenet) with no fallback delay.',
    );
  } else if (form.preferred_protocol === 'torrent') {
    parts.push(
      form.fallback_protocol_delay_mins > 0
        ? `Prefer Torrents; hold Usenet for ${form.fallback_protocol_delay_mins}m before falling back.`
        : 'Prefer Torrents with no fallback delay.',
    );
  } else {
    parts.push('Best quality & custom format score wins regardless of protocol.');
  }

  const activeDelays: number[] = [];
  if (form.enable_usenet) activeDelays.push(Number(form.usenet_delay_mins) || 0);
  if (form.enable_torrent) activeDelays.push(Number(form.torrent_delay_mins) || 0);
  const maxQual = activeDelays.length > 0 ? Math.max(...activeDelays) : 0;
  if (maxQual > 0) {
    const bypassNote = form.bypass_if_highest_quality
      ? ' (instantly bypassed once quality meets cutoff)'
      : '';
    parts.push(`Wait up to ${maxQual}m for a better quality release${bypassNote}.`);
  } else {
    parts.push('Grab eligible releases immediately without waiting for upgrades.');
  }

  const cfRaw = String(form.bypass_if_above_cf_score ?? '').trim();
  if (cfRaw !== '' && Number.isFinite(Number(cfRaw))) {
    parts.push(`Bypass quality wait when CF score ≥ ${Number(cfRaw)}.`);
  }

  if (form.enable_usenet && form.min_usenet_age_mins > 0) {
    parts.push(`Wait ${form.min_usenet_age_mins}m after publish for Usenet propagation.`);
  }

  return parts.join(' ');
});

async function handleSave(): Promise<void> {
  const name = form.name.trim();
  if (!name) {
    error.value = 'Delay profile name is required.';
    return;
  }
  if (!form.enable_usenet && !form.enable_torrent) {
    error.value = 'At least one protocol (Usenet or Torrent) must remain enabled.';
    return;
  }
  saving.value = true;
  error.value = '';
  const cfRaw = String(form.bypass_if_above_cf_score ?? '').trim();
  const cfVal = cfRaw === '' ? null : Number.parseInt(cfRaw, 10);
  const body: SaveDelayProfileBody = {
    name,
    priority: Number(form.priority) || 1,
    enabled: form.enabled,
    is_default: form.is_default,
    media_type: form.media_type,
    enable_usenet: form.enable_usenet,
    enable_torrent: form.enable_torrent,
    preferred_protocol: form.preferred_protocol,
    usenet_delay_mins: form.enable_usenet
      ? Math.max(0, Number(form.usenet_delay_mins) || 0)
      : 0,
    torrent_delay_mins: form.enable_torrent
      ? Math.max(0, Number(form.torrent_delay_mins) || 0)
      : 0,
    fallback_protocol_delay_mins:
      !bothProtocolsEnabled.value || form.preferred_protocol === 'none'
        ? 0
        : Math.max(0, Number(form.fallback_protocol_delay_mins) || 0),
    min_usenet_age_mins: form.enable_usenet
      ? Math.max(0, Number(form.min_usenet_age_mins) || 0)
      : 0,
    bypass_if_highest_quality: form.bypass_if_highest_quality,
    bypass_if_above_cf_score: cfVal !== null && Number.isFinite(cfVal) ? cfVal : null,
    tag_ids: form.is_default ? [] : form.tag_ids,
  };

  try {
    if (props.editing) {
      const saved = await updateDelayProfile(String(props.editing.id), body);
      emit('saved', `Delay profile "${saved.name}" updated.`);
    } else {
      const saved = await createDelayProfile(body);
      emit('saved', `Delay profile "${saved.name}" created.`);
    }
    emit('close');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save delay profile.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? `Edit Delay Profile: ${editing.name}` : 'Create Delay Profile'"
    subtitle="Applied automatically during RSS Sync. Manual searches always grab immediately."
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form class="space-y-4" @submit.prevent="handleSave">
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

      <!-- Live Plain-English Summary -->
      <div class="border border-accent/30 bg-accent-soft px-3.5 py-2.5 rounded-ui text-xs text-fg leading-relaxed">
        <span class="font-semibold text-accent">Behavior: </span>
        <span>{{ liveSummary }}</span>
      </div>

      <!-- Identity, Priority & Enabled -->
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1 sm:col-span-2">
          <span class="micro-label">Profile Name</span>
          <input
            v-model="form.name"
            type="text"
            placeholder="e.g. 4K Anime or Default"
            class="field text-base sm:text-sm"
            required
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Priority (lower = higher)</span>
          <input
            v-model.number="form.priority"
            type="number"
            min="1"
            max="100"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Media Type Scope</span>
          <select v-model="form.media_type" class="field text-base sm:text-sm" :disabled="form.is_default && form.media_type === 'any'">
            <option value="any">All Media Types</option>
            <option value="movie">Movies Only</option>
            <option value="series">Series Only</option>
            <option value="anime">Anime Only</option>
          </select>
        </label>
        <div class="flex flex-wrap items-end gap-4 pb-1">
          <label class="inline-flex min-h-10 sm:min-h-0 items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enable_usenet" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enable Usenet</span>
          </label>
          <label class="inline-flex min-h-10 sm:min-h-0 items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enable_torrent" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enable Torrent</span>
          </label>
        </div>
      </div>
      <p v-if="!form.enable_usenet && !form.enable_torrent" class="text-xs text-warn">
        At least one protocol (Usenet or Torrent) must remain enabled.
      </p>

      <label class="inline-flex min-h-10 sm:min-h-0 items-center gap-2 text-xs text-fg cursor-pointer">
        <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
        <span>Delay profile enabled (uncheck to disable delays for matching items)</span>
      </label>

      <!-- Tag Scoping (hidden for Default profile) -->
      <div v-if="!form.is_default" class="space-y-1.5 border-t border-border pt-3">
        <span class="micro-label">Apply to Tags (optional)</span>
        <p class="text-[11px] text-muted">
          Leave empty to apply globally (overrides Default when Priority is lower), or pick tags to scope to specific titles.
        </p>
        <div v-if="tags.length > 0" class="flex flex-wrap gap-1.5">
          <button
            v-for="tag in tags"
            :key="String(tag.id)"
            type="button"
            class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors cursor-pointer"
            :class="
              form.tag_ids.includes(String(tag.id))
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="toggleTag(String(tag.id))"
          >
            #{{ tag.name }}
          </button>
        </div>
        <p v-else class="text-xs text-muted">
          No tags configured yet. Create tags in Settings → Libraries → Tags to scope delay profiles to tagged titles.
        </p>
      </div>

      <!-- Source Priority Cards (only relevant when both protocols are enabled) -->
      <div v-if="bothProtocolsEnabled" class="space-y-2 border-t border-border pt-3">
        <span class="micro-label">Source Priority</span>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <button
            type="button"
            class="min-h-10 border p-3 text-left text-xs rounded-ui transition-colors cursor-pointer"
            :class="
              form.preferred_protocol === 'usenet'
                ? 'border-accent bg-accent-soft'
                : 'border-border bg-bg hover:border-border-strong'
            "
            @click="form.preferred_protocol = 'usenet'"
          >
            <div class="font-semibold text-fg">Prefer Usenet (NZB)</div>
            <p class="mt-0.5 text-muted">Hold Torrents briefly while waiting for Usenet.</p>
          </button>
          <button
            type="button"
            class="min-h-10 border p-3 text-left text-xs rounded-ui transition-colors cursor-pointer"
            :class="
              form.preferred_protocol === 'torrent'
                ? 'border-accent bg-accent-soft'
                : 'border-border bg-bg hover:border-border-strong'
            "
            @click="form.preferred_protocol = 'torrent'"
          >
            <div class="font-semibold text-fg">Prefer Torrents</div>
            <p class="mt-0.5 text-muted">Hold Usenet briefly while waiting for Torrents.</p>
          </button>
          <button
            type="button"
            class="min-h-10 border p-3 text-left text-xs rounded-ui transition-colors cursor-pointer"
            :class="
              form.preferred_protocol === 'none'
                ? 'border-accent bg-accent-soft'
                : 'border-border bg-bg hover:border-border-strong'
            "
            @click="form.preferred_protocol = 'none'"
          >
            <div class="font-semibold text-fg">Best Score Only</div>
            <p class="mt-0.5 text-muted">No protocol wait; quality &amp; CF score decide.</p>
          </button>
        </div>

        <label v-if="form.preferred_protocol !== 'none'" class="block max-w-xs space-y-1 pt-1">
          <span class="micro-label">Fallback Protocol Wait Window (minutes)</span>
          <input
            v-model.number="form.fallback_protocol_delay_mins"
            type="number"
            min="0"
            max="10080"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
      </div>

      <!-- Quality Patience Presets -->
      <div class="space-y-2 border-t border-border pt-3">
        <span class="micro-label">Quality Patience</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="opt in [
              { k: '0', label: 'Immediate (0m)' },
              { k: '60', label: 'Short (1h)' },
              { k: '180', label: 'Balanced (3h)' },
              { k: '360', label: 'Overnight (6h)' },
              { k: 'custom', label: 'Custom' },
            ] as const"
            :key="opt.k"
            type="button"
            class="h-9 sm:h-8 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
            :class="
              qualityPreset === opt.k
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-muted hover:text-fg hover:bg-obi'
            "
            @click="applyQualityPreset(opt.k)"
          >
            {{ opt.label }}
          </button>
        </div>

        <div v-if="qualityPreset === 'custom'" class="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
          <label v-if="form.enable_usenet" class="block space-y-1">
            <span class="micro-label">Usenet Quality Wait (min)</span>
            <input
              v-model.number="form.usenet_delay_mins"
              type="number"
              min="0"
              max="10080"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label v-if="form.enable_torrent" class="block space-y-1">
            <span class="micro-label">Torrent Quality Wait (min)</span>
            <input
              v-model.number="form.torrent_delay_mins"
              type="number"
              min="0"
              max="10080"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
        </div>
      </div>

      <!-- Cutoff Bypass & Usenet Propagation -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-4 border-t border-border pt-3">
        <div class="space-y-2.5">
          <label class="flex min-h-10 sm:min-h-0 items-start gap-2 text-xs text-fg cursor-pointer">
            <input
              v-model="form.bypass_if_highest_quality"
              type="checkbox"
              class="mt-0.5 accent-[var(--accent)]"
            />
            <span>
              Bypass Quality Patience wait when release meets quality &amp; CF cutoff (Usenet
              propagation age &amp; protocol wait still apply)
            </span>
          </label>

          <label class="block space-y-1">
            <span class="micro-label">Optional CF Score Bypass Threshold</span>
            <input
              v-model="form.bypass_if_above_cf_score"
              type="number"
              placeholder="Leave blank to disable"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
        </div>

        <div v-if="form.enable_usenet" class="space-y-2">
          <label class="block space-y-1.5">
            <span class="micro-label">
              Minimum Usenet Propagation Age: {{ form.min_usenet_age_mins }} min
            </span>
            <input
              v-model.number="form.min_usenet_age_mins"
              type="range"
              min="0"
              max="60"
              step="5"
              class="w-full cursor-pointer accent-[var(--accent)]"
            />
            <span class="block text-[11px] text-muted">
              Wait after publish before grabbing NZBs so articles finish propagating across Usenet servers.
            </span>
          </label>
        </div>
      </div>
    </form>

    <template #footer>
      <button type="button" class="btn" @click="emit('close')">Cancel</button>
      <button type="button" class="btn btn-primary" :disabled="saving || (!form.enable_usenet && !form.enable_torrent)" @click="handleSave">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Delay Profile</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>
