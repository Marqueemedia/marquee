<script setup lang="ts">
/**
 * Simple Profile Editor 2.0 — Step 4: per-profile community bad-groups filter, compact/daily
 * encoder exemption hint, favorite/avoid release group chips, and movie edition preference.
 *
 * Strictly per-profile — global feed URL management lives in the `Community Sync` tab.
 */
import { ShieldCheck, X } from 'lucide-vue-next';
import { computed, ref } from 'vue';
import type { DraftState } from './presets';

const props = defineProps<{
  draft: DraftState;
}>();

const emit = defineEmits<{
  dirty: [];
  openSync: [];
}>();

const avoidGroupInput = ref('');
const preferGroupInput = ref('');

const hasCompactExemptions = computed(() => {
  const cfg = props.draft.simple_config;
  return (
    cfg.size_strategy === 'compact' ||
    cfg.codec === 'h265' ||
    cfg.archetype === 'tv_daily'
  );
});

function addGroupChip(listKey: 'avoid_groups' | 'prefer_groups'): void {
  const raw = listKey === 'avoid_groups' ? avoidGroupInput.value : preferGroupInput.value;
  const entries = raw
    .split(/[,\s]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  if (!entries.length) return;
  const list = [...(props.draft.simple_config[listKey] ?? [])];
  for (const name of entries) {
    if (!list.some((g) => g.toLowerCase() === name.toLowerCase())) {
      list.push(name);
    }
  }
  props.draft.simple_config[listKey] = list;
  if (listKey === 'avoid_groups') avoidGroupInput.value = '';
  else preferGroupInput.value = '';
  emit('dirty');
}

function removeGroupChip(listKey: 'avoid_groups' | 'prefer_groups', name: string): void {
  props.draft.simple_config[listKey] = (props.draft.simple_config[listKey] ?? []).filter(
    (g) => g !== name,
  );
  emit('dirty');
}
</script>

<template>
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 4</span>
        <span class="micro-label">RELEASE GROUPS &amp; EXTRAS</span>
      </div>
      <button
        type="button"
        class="text-[11px] font-mono text-muted hover:text-fg underline-offset-2 hover:underline cursor-pointer"
        @click="emit('openSync')"
      >
        Manage blocklist feed in Community Sync →
      </button>
    </div>

    <div class="plate-body space-y-3.5">
      <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
        <input
          v-model="draft.simple_config.block_known_bad_groups"
          type="checkbox"
          class="mt-0.5 accent-[var(--accent)]"
          @change="emit('dirty')"
        />
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5 text-xs font-semibold text-fg">
            <ShieldCheck class="h-3.5 w-3.5 text-ok shrink-0" />
            <span>Auto-block low-quality release groups</span>
            <span class="chip text-ok text-[10px]">THIS PROFILE</span>
          </div>
          <p class="text-[11px] text-muted leading-snug">
            Rejects groups on the community low-quality list for this profile only.
            <span v-if="hasCompactExemptions" class="text-fg">
              Compact / HEVC / Daily-safe encoders (e.g. Tigole, QxR, PSA, MeGusta, SYNCOPY) are automatically allowed unless added to Extra Avoid below.
            </span>
          </p>
        </div>
      </label>

      <label v-if="draft.media_type === 'movie'" class="block space-y-1 max-w-sm">
        <span class="micro-label">Movie Edition Preference</span>
        <select
          v-model="draft.simple_config.edition_preference"
          class="field text-base sm:text-xs"
          @change="emit('dirty')"
        >
          <option value="any">Any edition</option>
          <option value="prefer_special">Prefer Special / Director's / IMAX cuts</option>
          <option value="prefer_theatrical">Prefer Theatrical cut</option>
        </select>
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-2 rounded-ui border border-border bg-bg p-3">
          <span class="micro-label block">Extra Avoid Groups</span>
          <div class="flex gap-1.5">
            <input
              v-model="avoidGroupInput"
              type="text"
              aria-label="Extra avoid release groups"
              placeholder="e.g. YTS, MeGusta"
              class="field flex-1 font-mono text-base sm:text-xs"
              @keyup.enter.prevent="addGroupChip('avoid_groups')"
            />
            <button type="button" class="btn btn-sm" @click="addGroupChip('avoid_groups')">Add</button>
          </div>
          <div v-if="(draft.simple_config.avoid_groups ?? []).length" class="flex flex-wrap gap-1.5">
            <span v-for="g in draft.simple_config.avoid_groups ?? []" :key="g" class="chip text-err">
              {{ g }}
              <button
                type="button"
                class="ml-1 cursor-pointer"
                :aria-label="`Remove avoid group ${g}`"
                @click="removeGroupChip('avoid_groups', g)"
              >
                <X class="h-3 w-3" />
              </button>
            </span>
          </div>
        </div>

        <div class="space-y-2 rounded-ui border border-border bg-bg p-3">
          <span class="micro-label block">Favorite / Prefer Groups</span>
          <div class="flex gap-1.5">
            <input
              v-model="preferGroupInput"
              type="text"
              aria-label="Favorite or preferred release groups"
              placeholder="e.g. FLUX, NTb, FraMeSToR"
              class="field flex-1 font-mono text-base sm:text-xs"
              @keyup.enter.prevent="addGroupChip('prefer_groups')"
            />
            <button type="button" class="btn btn-sm" @click="addGroupChip('prefer_groups')">Add</button>
          </div>
          <div v-if="(draft.simple_config.prefer_groups ?? []).length" class="flex flex-wrap gap-1.5">
            <span v-for="g in draft.simple_config.prefer_groups ?? []" :key="g" class="chip text-ok">
              {{ g }}
              <button
                type="button"
                class="ml-1 cursor-pointer"
                :aria-label="`Remove preferred group ${g}`"
                @click="removeGroupChip('prefer_groups', g)"
              >
                <X class="h-3 w-3" />
              </button>
            </span>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>
