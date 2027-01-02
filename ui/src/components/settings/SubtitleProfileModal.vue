<script setup lang="ts">
/**
 * Modal for creating and editing subtitle language profiles.
 *
 * Manages profile-wide flags (ignore PGS, auto-sync timing, SDH strip, upgrade cutoff/window,
 * HI naming style, default flag, UTF-8 BOM) and a dynamic list of `(language, forced)` rules.
 */
import { reactive, ref, watch } from 'vue';
import { Loader2, Plus, Trash2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  COMMON_SUBTITLE_LANGUAGES,
  type HearingImpairedPolicy,
  type HiTagStyle,
  type SaveSubtitleProfileBody,
  type SubtitleProfileResponse,
} from '@/api/subtitles';

interface DraftItem {
  language: string;
  forced: boolean;
  hearing_impaired: HearingImpairedPolicy;
  only_when_audio_mismatch: boolean;
  min_score: number;
}

const props = defineProps<{
  open: boolean;
  profile: SubtitleProfileResponse | null;
  saving: boolean;
}>();

const emit = defineEmits<{
  close: [];
  save: [body: SaveSubtitleProfileBody];
}>();

const form = reactive({
  name: '',
  ignore_embedded_pgs: true,
  skip_hardcoded_subs: true,
  auto_sync_timing: true,
  strip_sdh_when_standard: false,
  upgrade_until_score: 100,
  upgrade_window_days: 30,
  hi_tag_style: 'sdh' as HiTagStyle,
  mark_default_flag: false,
  utf8_bom: false,
  items: [] as DraftItem[],
});
const localError = ref('');

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) return;
    localError.value = '';
    if (props.profile) {
      form.name = props.profile.name;
      form.ignore_embedded_pgs = props.profile.ignore_embedded_pgs;
      form.skip_hardcoded_subs = props.profile.skip_hardcoded_subs;
      form.auto_sync_timing = props.profile.auto_sync_timing;
      form.strip_sdh_when_standard = props.profile.strip_sdh_when_standard;
      form.upgrade_until_score = props.profile.upgrade_until_score;
      form.upgrade_window_days = props.profile.upgrade_window_days;
      form.hi_tag_style = props.profile.hi_tag_style;
      form.mark_default_flag = props.profile.mark_default_flag;
      form.utf8_bom = props.profile.utf8_bom;
      form.items = props.profile.items.map((i) => ({
        language: i.language,
        forced: i.forced,
        hearing_impaired: i.hearing_impaired,
        only_when_audio_mismatch: i.only_when_audio_mismatch,
        min_score: i.min_score,
      }));
    } else {
      form.name = '';
      form.ignore_embedded_pgs = true;
      form.skip_hardcoded_subs = true;
      form.auto_sync_timing = true;
      form.strip_sdh_when_standard = false;
      form.upgrade_until_score = 100;
      form.upgrade_window_days = 30;
      form.hi_tag_style = 'sdh';
      form.mark_default_flag = false;
      form.utf8_bom = false;
      form.items = [
        {
          language: 'en',
          forced: false,
          hearing_impaired: 'exclude',
          only_when_audio_mismatch: true,
          min_score: 70,
        },
      ];
    }
  },
  { immediate: true },
);

function addItem(): void {
  form.items.push({
    language: 'en',
    forced: false,
    hearing_impaired: 'exclude',
    only_when_audio_mismatch: false,
    min_score: 70,
  });
}

function removeItem(idx: number): void {
  if (form.items.length <= 1) return;
  form.items.splice(idx, 1);
}

function finiteOr(value: unknown, fallback: number): number {
  const n = Number(value);
  return Number.isFinite(n) ? n : fallback;
}

function submit(): void {
  localError.value = '';
  if (!form.name.trim()) {
    localError.value = 'Profile name is required.';
    return;
  }
  if (form.items.length === 0) {
    localError.value = 'Add at least one language rule.';
    return;
  }
  emit('save', {
    name: form.name.trim(),
    ignore_embedded_pgs: form.ignore_embedded_pgs,
    skip_hardcoded_subs: form.skip_hardcoded_subs,
    auto_sync_timing: form.auto_sync_timing,
    strip_sdh_when_standard: form.strip_sdh_when_standard,
    upgrade_until_score: finiteOr(form.upgrade_until_score, 100),
    upgrade_window_days: finiteOr(form.upgrade_window_days, 30),
    hi_tag_style: form.hi_tag_style,
    mark_default_flag: form.mark_default_flag,
    utf8_bom: form.utf8_bom,
    items: form.items.map((i) => ({
      language: i.language.trim(),
      forced: i.forced,
      hearing_impaired: i.hearing_impaired,
      only_when_audio_mismatch: i.only_when_audio_mismatch,
      min_score: finiteOr(i.min_score, 0),
    })),
  });
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :busy="saving"
    :title="profile ? `Edit ${profile.name}` : 'Add Subtitle Profile'"
    size="lg"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="localError"
        role="alert"
        class="rounded-ui border border-err/50 bg-err-soft px-3 py-2 text-xs text-err"
      >
        {{ localError }}
      </div>

      <div class="grid gap-3 sm:grid-cols-3">
        <div class="space-y-1 sm:col-span-2">
          <label for="sub-prof-name" class="block micro-label">Profile Name</label>
          <input
            id="sub-prof-name"
            v-model="form.name"
            type="text"
            placeholder="English + Forced"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          />
        </div>
        <div class="space-y-1">
          <label for="sub-prof-hi-style" class="block micro-label">HI Tag Style</label>
          <select
            id="sub-prof-hi-style"
            v-model="form.hi_tag_style"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          >
            <option value="sdh">.sdh</option>
            <option value="hi">.hi</option>
            <option value="cc">.cc</option>
          </select>
        </div>
      </div>

      <div class="grid gap-3 sm:grid-cols-2">
        <div class="space-y-1">
          <label for="sub-prof-upgrade-score" class="block micro-label">Upgrade Until Score (0–120)</label>
          <input
            id="sub-prof-upgrade-score"
            v-model.number="form.upgrade_until_score"
            type="number"
            min="0"
            max="120"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          />
        </div>
        <div class="space-y-1">
          <label for="sub-prof-upgrade-days" class="block micro-label">Upgrade Window (Days)</label>
          <input
            id="sub-prof-upgrade-days"
            v-model.number="form.upgrade_window_days"
            type="number"
            min="0"
            max="3650"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          />
        </div>
      </div>

      <div class="grid gap-2 sm:grid-cols-2 text-xs text-fg">
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input v-model="form.ignore_embedded_pgs" type="checkbox" class="rounded border-border" />
          <span>Ignore embedded image subs (PGS/VobSub)</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input v-model="form.skip_hardcoded_subs" type="checkbox" class="rounded border-border" />
          <span>Skip hardcoded-sub releases (HC / Hardsub / KORSUB)</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input v-model="form.auto_sync_timing" type="checkbox" class="rounded border-border" />
          <span>Auto-sync timing on non-hash matches</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input v-model="form.strip_sdh_when_standard" type="checkbox" class="rounded border-border" />
          <span>Strip SDH brackets when standard requested</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input v-model="form.mark_default_flag" type="checkbox" class="rounded border-border" />
          <span>Append .default sidecar flag</span>
        </label>
        <label class="inline-flex items-center gap-2 cursor-pointer">
          <input v-model="form.utf8_bom" type="checkbox" class="rounded border-border" />
          <span>Write UTF-8 BOM (legacy TVs)</span>
        </label>
      </div>

      <div class="space-y-2 border-t border-border pt-3">
        <div class="flex items-center justify-between">
          <span class="micro-label">Languages</span>
          <button
            type="button"
            class="inline-flex items-center gap-1 rounded-ui border border-border bg-bg px-2.5 py-1 text-xs font-medium text-fg hover:border-border-strong cursor-pointer"
            @click="addItem"
          >
            <Plus class="h-3.5 w-3.5" />
            <span>Add Language</span>
          </button>
        </div>

        <div
          v-for="(item, idx) in form.items"
          :key="idx"
          class="rounded-ui border border-border bg-obi/40 p-2.5 space-y-2"
        >
          <div class="grid gap-2 sm:grid-cols-3 items-center">
            <select
              v-model="item.language"
              :aria-label="`Language row ${idx + 1}`"
              class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2 text-base sm:text-sm text-fg"
            >
              <option v-for="l in COMMON_SUBTITLE_LANGUAGES" :key="l.code" :value="l.code">
                {{ l.label }}
              </option>
            </select>
            <select
              v-model="item.hearing_impaired"
              :aria-label="`Hearing impaired policy row ${idx + 1}`"
              class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2 text-base sm:text-sm text-fg"
            >
              <option value="exclude">HI: Exclude</option>
              <option value="prefer">HI: Prefer</option>
              <option value="only">HI: Only</option>
              <option value="any">HI: Any</option>
            </select>
            <div class="flex items-center gap-2">
              <input
                v-model.number="item.min_score"
                type="number"
                min="0"
                max="120"
                aria-label="Minimum score"
                class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2 text-base sm:text-sm text-fg"
              />
              <button
                type="button"
                :disabled="form.items.length <= 1"
                aria-label="Remove language"
                class="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-ui border border-border bg-bg text-muted hover:text-err cursor-pointer disabled:opacity-40"
                @click="removeItem(idx)"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
          <div class="flex flex-wrap items-center gap-4 text-xs text-muted">
            <label class="inline-flex items-center gap-1.5 cursor-pointer">
              <input v-model="item.forced" type="checkbox" class="rounded border-border" />
              <span>Forced only</span>
            </label>
            <label class="inline-flex items-center gap-1.5 cursor-pointer">
              <input v-model="item.only_when_audio_mismatch" type="checkbox" class="rounded border-border" />
              <span>Only when audio mismatches</span>
            </label>
          </div>
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          :disabled="saving"
          class="h-9 rounded-ui border border-border bg-bg px-3.5 text-xs font-medium text-fg cursor-pointer"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button
          type="button"
          :disabled="saving"
          class="inline-flex h-9 items-center gap-1.5 rounded-ui bg-accent px-4 text-xs font-semibold text-accent-fg cursor-pointer disabled:opacity-50"
          @click="submit"
        >
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save Profile</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
