<script setup lang="ts">
/**
 * Mobile card list layout for evaluated releases inside InteractiveReleasePickerModal.
 */
import { ExternalLink } from 'lucide-vue-next';
import type { EvaluatedReleaseResponse } from '@/api/acquisition';
import { formatBytes } from '@/lib/format';
import ReleaseActionCell from './ReleaseActionCell.vue';
import {
  formatAge,
  formatCf,
  getLeechers,
  releaseKey,
  safeExternalUrl,
  type GrabStatusEntry,
} from './useInteractiveSearch';

defineProps<{
  releases: EvaluatedReleaseResponse[];
  hasQualityProfile: boolean;
  grabbingKey: string | null;
  grabStatus: Record<string, GrabStatusEntry>;
  canGrab: boolean;
  disabledReason?: string;
}>();

const emit = defineEmits<{
  grab: [rel: EvaluatedReleaseResponse, bypassDelay: boolean];
}>();
</script>

<template>
  <div class="lg:hidden space-y-2.5">
    <div
      v-for="rel in releases"
      :key="releaseKey(rel)"
      class="border border-border bg-bg rounded-ui p-3 space-y-2 min-w-0"
    >
      <div class="flex items-start gap-1.5">
        <div class="font-mono text-xs text-fg break-all leading-snug flex-1 min-w-0">
          {{ rel.title }}
        </div>
        <a
          v-if="safeExternalUrl(rel.info_url)"
          :href="safeExternalUrl(rel.info_url)!"
          target="_blank"
          rel="noopener noreferrer"
          class="text-muted hover:text-accent shrink-0 mt-0.5"
          title="Open release details"
          aria-label="Open release details"
        >
          <ExternalLink class="h-3.5 w-3.5" />
        </a>
      </div>

      <div
        v-if="rel.is_freeleech || rel.is_season_pack || rel.is_upgrade || (rel.matched_formats?.length ?? 0) > 0"
        class="flex flex-wrap items-center gap-1"
      >
        <span
          v-if="rel.is_freeleech"
          class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip"
        >
          FL
        </span>
        <span
          v-if="rel.is_season_pack"
          class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
        >
          SEASON PACK
        </span>
        <span
          v-if="rel.is_upgrade"
          class="px-1.5 py-0.5 font-mono text-[10px] border border-accent/40 bg-accent-soft text-accent rounded-chip"
        >
          UPGRADE
        </span>
        <span
          v-for="mf in rel.matched_formats"
          :key="mf.id"
          class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
        >
          {{ mf.name }} {{ formatCf(mf.score) }}
        </span>
      </div>

      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted tabular-nums">
        <span>{{ rel.indexer_name }} ({{ rel.protocol }})</span>
        <span>{{ rel.quality }}</span>
        <span>{{ formatBytes(rel.size_bytes) }}</span>
        <span v-if="rel.protocol === 'torrent'">
          <span :class="(rel.seeders ?? 0) > 0 ? 'text-ok font-semibold' : 'text-err'">
            {{ rel.seeders ?? '—' }}
          </span>
          <span class="text-subtle">/</span>
          <span>{{ getLeechers(rel) ?? '—' }}</span>
          <span class="text-subtle"> S/L</span>
        </span>
        <span v-if="hasQualityProfile">CF {{ formatCf(rel.custom_format_score) }}</span>
        <span>{{ formatAge(rel.age_hours) }}</span>
      </div>

      <div v-if="rel.rejection_reasons.length" class="text-[11px] text-err">
        {{ rel.rejection_reasons.join(' · ') }}
      </div>

      <div class="flex items-center justify-end gap-2 pt-1">
        <ReleaseActionCell
          compact
          :release="rel"
          :status="grabStatus[releaseKey(rel)]"
          :grabbing-key="grabbingKey"
          :can-grab="canGrab"
          :disabled-reason="disabledReason"
          @grab="(r, bypass) => emit('grab', r, bypass)"
        />
      </div>
    </div>
  </div>
</template>
