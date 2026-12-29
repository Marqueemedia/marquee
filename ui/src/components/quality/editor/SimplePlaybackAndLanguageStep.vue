<script setup lang="ts">
/**
 * Simple Profile Editor 2.0 — Step 3: video codec, 4-way HDR/SDR, decoupled AV1 guard,
 * 4-way audio setup, household primary language + foreign title policy, and SeaDex boost.
 */
import { computed } from 'vue';
import { catalogSupportedLanguages, useSimpleCatalog, type DraftState } from './presets';

const props = defineProps<{
  draft: DraftState;
}>();

const emit = defineEmits<{
  dirty: [];
}>();

const { catalog } = useSimpleCatalog();
const languages = computed(() => catalogSupportedLanguages(catalog.value));
const showSeadexToggle = computed(
  () =>
    props.draft.media_type === 'anime' ||
    props.draft.simple_config.archetype === 'anime_movie' ||
    props.draft.simple_config.archetype === 'anime_series',
);
</script>

<template>
  <div class="plate">
    <div class="plate-header">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 3</span>
        <span class="micro-label">PLAYBACK, HDR, AUDIO &amp; LANGUAGE</span>
      </div>
    </div>
    <div class="plate-body space-y-3.5">
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Video Codec</span>
          <select v-model="draft.simple_config.codec" class="field text-base sm:text-xs" @change="emit('dirty')">
            <option value="smart">Smart (1080p H.264 / 4K HEVC)</option>
            <option value="any">Any (H.264 / H.265)</option>
            <option value="h264">Prefer H.264 (Max compatibility)</option>
            <option value="h265">Prefer H.265 / HEVC (Smaller files)</option>
            <option value="h264_only">H.264 Only (Block HEVC &amp; AV1)</option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="micro-label">HDR &amp; Display</span>
          <select v-model="draft.simple_config.hdr_mode" class="field text-base sm:text-xs" @change="emit('dirty')">
            <option value="prefer_dv_hdr10_fallback">Prefer DV + HDR10 (Block DV-only)</option>
            <option value="prefer_any_hdr">Prefer Any HDR / DV</option>
            <option value="neutral">Neutral (No HDR bias)</option>
            <option value="sdr_only">SDR Only (Block HDR &amp; DV)</option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="micro-label">Audio Setup</span>
          <select v-model="draft.simple_config.audio_mode" class="field text-base sm:text-xs" @change="emit('dirty')">
            <option value="streaming_surround">Streaming Surround (DD+ / Atmos)</option>
            <option value="home_theater_lossless">Home Theater (TrueHD / DTS-HD)</option>
            <option value="stereo_safe">Stereo / TV Speakers Safe</option>
            <option value="any">Any Audio</option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="micro-label">Primary Household Language</span>
          <select v-model="draft.simple_config.primary_language" class="field text-base sm:text-xs" @change="emit('dirty')">
            <option v-for="lang in languages" :key="lang" :value="lang">{{ lang }}</option>
          </select>
        </label>
      </div>

      <label class="block space-y-1 max-w-md">
        <span class="micro-label">Foreign Title Audio Policy</span>
        <select
          v-model="draft.simple_config.foreign_audio_policy"
          class="field text-base sm:text-xs"
          @change="emit('dirty')"
        >
          <option value="original_with_subs">Original audio w/ subs (block 3rd-lang dubs)</option>
          <option value="prefer_dub">Prefer {{ draft.simple_config.primary_language }} dub when available</option>
          <option value="require_primary">Require {{ draft.simple_config.primary_language }} or Multi/Dual audio</option>
          <option value="any">Any language</option>
        </select>
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer">
          <input
            v-model="draft.simple_config.block_av1"
            type="checkbox"
            class="mt-0.5 accent-[var(--accent)]"
            @change="emit('dirty')"
          />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Block AV1 Video</div>
            <div class="text-[11px] text-muted">Prevents hardware decode fallbacks on older TVs &amp; streaming sticks.</div>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer">
          <input
            v-model="draft.simple_config.block_junk"
            type="checkbox"
            class="mt-0.5 accent-[var(--accent)]"
            @change="emit('dirty')"
          />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Block Junk Releases</div>
            <div class="text-[11px] text-muted">Reject 3D SBS/HOU, hardcoded subs, BR-DISK folders, and samples.</div>
          </div>
        </label>

        <label
          v-if="showSeadexToggle"
          class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer sm:col-span-2"
        >
          <input
            v-model="draft.simple_config.prefer_seadex"
            type="checkbox"
            class="mt-0.5 accent-[var(--accent)]"
            @change="emit('dirty')"
          />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Boost SeaDex Best Releases</div>
            <div class="text-[11px] text-muted">Awards +3000 for SeaDex Best and +1500 for Alt releases when AniList ID is mapped.</div>
          </div>
        </label>
      </div>
    </div>
  </div>
</template>
