<script setup lang="ts">
/**
 * Desktop table layout for evaluated releases inside InteractiveReleasePickerModal.
 */
import { ExternalLink, ShieldAlert } from 'lucide-vue-next';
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
  <div class="hidden lg:block border border-border rounded-ui overflow-x-auto">
    <table class="w-full text-left border-collapse">
      <thead>
        <tr class="border-b border-border bg-obi font-mono text-[10px] uppercase tracking-wider text-muted">
          <th class="px-3 py-2">Source</th>
          <th class="px-3 py-2">Age</th>
          <th class="px-3 py-2">Release</th>
          <th class="px-3 py-2 text-right">Size</th>
          <th class="px-3 py-2 text-right" title="Seeders / Leechers">Seed / Leech</th>
          <th class="px-3 py-2">Quality</th>
          <th class="px-3 py-2 text-right">CF</th>
          <th class="px-3 py-2 text-right">Action</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-border text-xs">
        <tr
          v-for="rel in releases"
          :key="releaseKey(rel)"
          class="align-top hover:bg-obi/50 transition-colors"
          :class="!rel.accepted ? 'opacity-80' : ''"
        >
          <td class="px-3 py-2.5 whitespace-nowrap">
            <div class="font-mono text-[11px] font-medium text-fg">{{ rel.indexer_name }}</div>
            <div class="font-mono text-[10px] uppercase text-subtle">{{ rel.protocol }}</div>
          </td>
          <td class="px-3 py-2.5 font-mono tabular-nums text-muted whitespace-nowrap">
            {{ formatAge(rel.age_hours) }}
          </td>
          <td class="px-3 py-2.5 min-w-0 max-w-md space-y-1.5">
            <div class="flex items-start gap-1.5 min-w-0">
              <span class="font-mono text-xs text-fg break-all leading-snug">
                {{ rel.title }}
              </span>
              <a
                v-if="safeExternalUrl(rel.info_url)"
                :href="safeExternalUrl(rel.info_url)!"
                target="_blank"
                rel="noopener noreferrer"
                class="shrink-0 text-subtle hover:text-fg mt-0.5"
                title="Open release page"
                aria-label="Open release page"
              >
                <ExternalLink class="h-3 w-3" />
              </a>
            </div>

            <div class="flex flex-wrap items-center gap-1">
              <span
                v-if="rel.is_freeleech"
                class="px-1.5 py-0.5 font-mono text-[10px] bg-ok-soft text-ok border border-ok/30 rounded-chip"
              >
                FL
              </span>
              <span
                v-if="rel.is_season_pack"
                class="px-1.5 py-0.5 font-mono text-[10px] bg-obi text-fg border border-border rounded-chip"
              >
                SEASON PACK
              </span>
              <span
                v-if="rel.is_upgrade"
                class="px-1.5 py-0.5 font-mono text-[10px] bg-warn-soft text-warn border border-warn/30 rounded-chip"
              >
                UPGRADE
              </span>
              <span
                v-for="mf in rel.matched_formats"
                :key="`${releaseKey(rel)}-${mf.name}`"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-chip text-fg rounded-chip tabular-nums"
              >
                {{ mf.name }} ({{ formatCf(mf.score) }})
              </span>
            </div>

            <div
              v-if="rel.rejection_reasons.length > 0"
              class="flex flex-wrap items-center gap-1 text-[11px] text-err"
            >
              <ShieldAlert class="h-3 w-3 shrink-0" />
              <span>{{ rel.rejection_reasons.join(' · ') }}</span>
            </div>
          </td>
          <td class="px-3 py-2.5 text-right font-mono tabular-nums text-muted whitespace-nowrap">
            {{ formatBytes(rel.size_bytes) }}
          </td>
          <td class="px-3 py-2.5 text-right font-mono tabular-nums whitespace-nowrap">
            <template v-if="rel.protocol === 'torrent'">
              <span :class="(rel.seeders ?? 0) > 0 ? 'text-ok font-semibold' : 'text-err'">
                {{ rel.seeders ?? '—' }}
              </span>
              <span class="text-subtle"> / </span>
              <span class="text-muted">{{ getLeechers(rel) ?? '—' }}</span>
            </template>
            <template v-else>
              <span class="text-muted">—</span>
            </template>
          </td>
          <td class="px-3 py-2.5 font-mono text-[11px] text-fg whitespace-nowrap">
            {{ rel.quality }}
          </td>
          <td
            class="px-3 py-2.5 text-right font-mono font-semibold tabular-nums whitespace-nowrap"
            :class="
              !hasQualityProfile
                ? 'text-muted'
                : rel.custom_format_score > 0
                  ? 'text-ok'
                  : rel.custom_format_score < 0
                    ? 'text-err'
                    : 'text-muted'
            "
          >
            {{ hasQualityProfile ? formatCf(rel.custom_format_score) : '—' }}
          </td>
          <td class="px-3 py-2.5 text-right whitespace-nowrap">
            <ReleaseActionCell
              :release="rel"
              :status="grabStatus[releaseKey(rel)]"
              :grabbing-key="grabbingKey"
              :can-grab="canGrab"
              :disabled-reason="disabledReason"
              @grab="(r, bypass) => emit('grab', r, bypass)"
            />
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
