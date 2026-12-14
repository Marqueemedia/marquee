<script setup lang="ts">
import {
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Loader2,
  Pencil,
  Plus,
  Power,
  Trash2,
} from 'lucide-vue-next';
import type { RoutingRuleResponse } from '@/api/routing';

const props = defineProps<{
  loading: boolean;
  rules: RoutingRuleResponse[];
  profileNameMap: Record<string, string>;
  tagNameMap: Record<string, string>;
  genreNameMap: Record<string, string>;
  canEditSettings: boolean;
  reordering: boolean;
  togglingRuleId: string | null;
}>();

const emit = defineEmits<{
  create: [];
  edit: [rule: RoutingRuleResponse];
  delete: [rule: RoutingRuleResponse];
  toggleEnabled: [rule: RoutingRuleResponse];
  move: [index: number, delta: -1 | 1];
}>();

function conditionChips(rule: RoutingRuleResponse): string[] {
  const c = rule.conditions;
  const chips: string[] = [];
  for (const r of c.resolutions ?? []) chips.push(r);
  if (c.hdr_mode === 'hdr_only') chips.push('HDR Only');
  if (c.hdr_mode === 'sdr_only') chips.push('SDR Only');
  for (const h of c.hdr_formats ?? []) chips.push(h);
  for (const pid of c.quality_profile_ids ?? []) {
    chips.push(`Profile: ${props.profileNameMap[String(pid)] ?? pid}`);
  }
  for (const tid of c.tag_ids ?? []) {
    chips.push(`#${props.tagNameMap[String(tid)] ?? tid}`);
  }
  for (const gid of c.genre_ids ?? []) {
    chips.push(props.genreNameMap[String(gid)] ?? `Genre #${gid}`);
  }
  for (const rating of c.content_ratings ?? []) chips.push(rating);
  for (const lang of c.original_languages ?? []) chips.push(`lang:${lang}`);
  if (c.edition_regex) chips.push(`edition:/${c.edition_regex}/`);
  return chips;
}

function conflictPolicyLabel(policy: string): string {
  if (policy === 'keep_both_disambiguate') return 'Conflict: Keep Both';
  if (policy === 'replace_existing') return 'Conflict: Replace';
  return 'Conflict: Warn';
}
</script>

<template>
  <section class="space-y-3">
    <div v-if="loading" class="py-12 text-center text-sm text-muted">
      <Loader2 class="h-5 w-5 animate-spin inline-block mr-2" />
      Loading routing rules…
    </div>

    <div
      v-else-if="rules.length === 0"
      class="border border-border bg-card rounded-ui p-8 text-center space-y-3"
    >
      <p class="text-sm text-muted">
        No library routing rules yet. Create rules to automatically route 4K, Kids, Anime, or tagged titles to dedicated libraries.
      </p>
      <button v-if="canEditSettings" type="button" class="btn btn-primary" @click="emit('create')">
        <Plus class="h-4 w-4" />
        <span>Create First Routing Rule</span>
      </button>
    </div>

    <div v-else class="space-y-2.5">
      <article
        v-for="(rule, index) in rules"
        :key="String(rule.id)"
        class="border border-border bg-card rounded-ui p-3.5 transition-colors"
        :class="{ 'opacity-60': !rule.enabled }"
      >
        <div class="flex flex-col sm:flex-row sm:items-start justify-between gap-3">
          <div class="min-w-0 flex-1 space-y-2">
            <div class="flex flex-wrap items-center gap-2">
              <span class="px-1.5 py-0.5 font-mono text-[11px] font-semibold bg-obi border border-border rounded-chip tabular-nums">
                #{{ index + 1 }}
              </span>
              <span class="text-sm font-semibold text-fg">{{ rule.name }}</span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-bg text-muted rounded-chip">
                {{ rule.media_type }}
              </span>
              <span
                v-if="!rule.enabled"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border text-subtle rounded-chip"
              >
                Disabled
              </span>
            </div>

            <div class="flex flex-wrap items-center gap-1.5">
              <span
                v-for="chip in conditionChips(rule)"
                :key="chip"
                class="px-2 py-0.5 font-mono text-[11px] border border-border bg-bg text-fg rounded-chip"
              >
                {{ chip }}
              </span>
            </div>

            <div class="flex flex-wrap items-center gap-2 text-xs text-muted">
              <span class="inline-flex items-center gap-1.5 font-medium text-accent">
                <ArrowRight class="h-3.5 w-3.5" />
                <span>{{ rule.target_library_name }}</span>
              </span>
              <span class="font-mono text-[11px] text-subtle truncate max-w-full">
                {{ rule.target_root_folder_path }}
              </span>
              <span v-if="rule.default_label" class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi rounded-chip">
                Label: {{ rule.default_label }}
              </span>
              <span v-if="rule.relocate_on_import" class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip">
                Relocate on Import
              </span>
              <span v-if="rule.relocate_on_import" class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip">
                {{ conflictPolicyLabel(rule.import_conflict_policy) }}
              </span>
              <span v-if="rule.auto_move_on_retag" class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip">
                Auto-Move on Retag
              </span>
              <span v-if="rule.apply_to_unified_arr" class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip">
                Unified *arr Override
              </span>
            </div>
          </div>

          <div v-if="canEditSettings" class="flex flex-wrap items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="index === 0 || reordering"
              aria-label="Move rule up"
              title="Move up"
              @click="emit('move', index, -1)"
            >
              <ArrowUp class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="index === rules.length - 1 || reordering"
              aria-label="Move rule down"
              title="Move down"
              @click="emit('move', index, 1)"
            >
              <ArrowDown class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="togglingRuleId === String(rule.id)"
              :aria-label="rule.enabled ? 'Disable rule' : 'Enable rule'"
              :title="rule.enabled ? 'Disable rule' : 'Enable rule'"
              @click="emit('toggleEnabled', rule)"
            >
              <Power class="h-3.5 w-3.5" :class="rule.enabled ? 'text-ok' : 'text-subtle'" />
            </button>
            <button
              type="button"
              class="btn btn-sm"
              aria-label="Edit rule"
              @click="emit('edit', rule)"
            >
              <Pencil class="h-3.5 w-3.5" />
              <span>Edit</span>
            </button>
            <button
              type="button"
              class="btn btn-sm text-err hover:bg-err-soft"
              aria-label="Delete rule"
              @click="emit('delete', rule)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </article>
    </div>
  </section>
</template>
