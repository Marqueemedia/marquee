<script setup lang="ts">
/**
 * Settings tab listing delay profiles with priority reordering, scope badges, and CRUD modal triggers.
 */
import { Loader2, Pencil, Plus, Save, Trash2 } from 'lucide-vue-next';
import type { DelayProfileResponse } from '@/api/quality';

defineProps<{
  delayProfiles: DelayProfileResponse[];
  tagNameMap: Record<string, string>;
  protocolPreference: string;
  savingProtocolPref: boolean;
}>();

const emit = defineEmits<{
  'update:protocolPreference': [value: string];
  saveProtocolPreference: [];
  create: [];
  edit: [dp: DelayProfileResponse];
  delete: [dp: DelayProfileResponse];
}>();

function formatDelayProfileSummary(dp: DelayProfileResponse): string {
  const parts: string[] = [];
  if (dp.preferred_protocol === 'usenet') {
    parts.push(
      dp.fallback_protocol_delay_mins > 0
        ? `Prefer Usenet (${dp.fallback_protocol_delay_mins}m fallback)`
        : 'Prefer Usenet',
    );
  } else if (dp.preferred_protocol === 'torrent') {
    parts.push(
      dp.fallback_protocol_delay_mins > 0
        ? `Prefer Torrent (${dp.fallback_protocol_delay_mins}m fallback)`
        : 'Prefer Torrent',
    );
  } else {
    parts.push('Best Score Only');
  }

  if (dp.usenet_delay_mins === dp.torrent_delay_mins) {
    parts.push(dp.usenet_delay_mins > 0 ? `Quality wait ${dp.usenet_delay_mins}m` : 'Immediate grab');
  } else {
    parts.push(`Usenet ${dp.usenet_delay_mins}m · Torrent ${dp.torrent_delay_mins}m`);
  }

  if (dp.bypass_if_highest_quality) parts.push('Cutoff bypass');
  if (dp.bypass_if_above_cf_score != null) parts.push(`CF ≥ ${dp.bypass_if_above_cf_score} bypass`);
  if (dp.min_usenet_age_mins > 0) parts.push(`Usenet age ${dp.min_usenet_age_mins}m`);
  return parts.join(' · ');
}
</script>

<template>
  <section class="space-y-4">
    <div class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">GLOBAL HYBRID PROTOCOL PREFERENCE</span>
      </header>
      <div class="p-4 space-y-3">
        <p class="text-xs text-muted">
          Controls how Usenet and Torrent releases are prioritized globally during candidate ranking, and whether your tag-scoped Delay Profiles below decide protocol preference.
        </p>

        <div class="flex flex-col sm:flex-row sm:items-center gap-2">
          <select
            :value="protocolPreference"
            aria-label="Global Hybrid Protocol Preference"
            class="field text-base sm:text-sm sm:max-w-md"
            @change="emit('update:protocolPreference', ($event.target as HTMLSelectElement).value)"
          >
            <option value="none">Score Only — Defer to Delay Profiles (Recommended)</option>
            <option value="prefer_usenet">Usenet First — Global Override</option>
            <option value="prefer_torrent">Torrent First — Global Override</option>
          </select>
          <button
            type="button"
            class="btn btn-primary shrink-0 self-start sm:self-auto"
            :disabled="savingProtocolPref"
            @click="emit('saveProtocolPreference')"
          >
            <Loader2 v-if="savingProtocolPref" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>Save Preference</span>
          </button>
        </div>

        <div class="grid grid-cols-1 lg:grid-cols-3 gap-2 text-xs">
          <button
            type="button"
            class="border p-3 text-left rounded-ui transition-colors cursor-pointer"
            :class="protocolPreference === 'none' ? 'border-accent bg-accent-soft' : 'border-border bg-bg hover:border-border-strong'"
            @click="emit('update:protocolPreference', 'none')"
          >
            <div class="font-semibold text-fg">Score Only — Defer to Delay Profiles</div>
            <p class="mt-1 text-muted leading-relaxed">
              Ranks releases strictly by Quality Tier and Custom Format Score, letting each item's matching Delay Profile below control preferred protocol and wait timers.
            </p>
          </button>
          <button
            type="button"
            class="border p-3 text-left rounded-ui transition-colors cursor-pointer"
            :class="protocolPreference === 'prefer_usenet' ? 'border-accent bg-accent-soft' : 'border-border bg-bg hover:border-border-strong'"
            @click="emit('update:protocolPreference', 'prefer_usenet')"
          >
            <div class="font-semibold text-fg">Usenet First — Global Override</div>
            <p class="mt-1 text-muted leading-relaxed">
              Always prioritizes Usenet releases over Torrents across all libraries, overriding the Preferred Protocol in Delay Profiles. Falls back to Torrents if no Usenet release qualifies.
            </p>
          </button>
          <button
            type="button"
            class="border p-3 text-left rounded-ui transition-colors cursor-pointer"
            :class="protocolPreference === 'prefer_torrent' ? 'border-accent bg-accent-soft' : 'border-border bg-bg hover:border-border-strong'"
            @click="emit('update:protocolPreference', 'prefer_torrent')"
          >
            <div class="font-semibold text-fg">Torrent First — Global Override</div>
            <p class="mt-1 text-muted leading-relaxed">
              Always prioritizes Torrent releases over Usenet across all libraries, overriding the Preferred Protocol in Delay Profiles. Falls back to Usenet if no Torrent release qualifies.
            </p>
          </button>
        </div>

        <p
          v-if="protocolPreference !== 'none'"
          class="border border-warn/40 bg-warn-soft px-3 py-2 text-xs text-warn rounded-ui"
        >
          Note: A non-default global protocol preference overrides per-profile protocol priority below during searches and automatic grabs.
        </p>
      </div>
    </div>

    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-xs text-muted">
        Applied automatically during RSS Sync. Manual interactive and automatic searches always grab immediately.
      </p>
      <button type="button" class="btn btn-primary shrink-0" @click="emit('create')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Delay Profile</span>
      </button>
    </div>

    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-if="delayProfiles.length === 0" class="py-10 text-center text-xs font-mono text-muted">
        No delay profiles configured.
      </div>
      <div
        v-for="dp in delayProfiles"
        :key="String(dp.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
        :class="!dp.enabled ? 'opacity-65' : ''"
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-sm font-semibold text-fg">{{ dp.name }}</span>
            <span
              v-if="dp.is_default"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-accent-soft text-accent rounded-chip"
            >
              Default
            </span>
            <span
              v-if="dp.media_type && dp.media_type !== 'any'"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-accent-soft text-accent rounded-chip"
            >
              {{ dp.media_type }}
            </span>
            <span
              v-if="dp.enable_usenet === false"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-warn/40 bg-warn-soft text-warn rounded-chip"
            >
              No Usenet
            </span>
            <span
              v-if="dp.enable_torrent === false"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-warn/40 bg-warn-soft text-warn rounded-chip"
            >
              No Torrent
            </span>
            <span
              v-if="!dp.enabled"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-warn-soft text-warn rounded-chip"
            >
              Disabled
            </span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip tabular-nums">
              Priority {{ dp.priority }}
            </span>
          </div>
          <div class="font-mono text-xs text-muted tabular-nums">
            {{ formatDelayProfileSummary(dp) }}
          </div>
          <div v-if="dp.tag_ids.length > 0" class="flex flex-wrap gap-1 pt-0.5">
            <span
              v-for="tid in dp.tag_ids"
              :key="String(tid)"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-fg rounded-chip"
            >
              #{{ tagNameMap[String(tid)] ?? tid }}
            </span>
          </div>
          <div v-else-if="!dp.is_default" class="flex flex-wrap gap-1 pt-0.5">
            <span
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip"
            >
              All titles (Global)
            </span>
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="btn btn-sm" aria-label="Edit delay profile" @click="emit('edit', dp)">
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="!dp.is_default"
            type="button"
            class="btn btn-sm text-err"
            aria-label="Delete delay profile"
            @click="emit('delete', dp)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
