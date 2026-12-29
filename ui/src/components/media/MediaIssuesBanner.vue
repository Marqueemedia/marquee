<script setup lang="ts">
/**
 * Coalesced known-issue banner shown on Media Detail when active (`open`/`remediating`) issues exist.
 * Lets household members toggle "Notify me when fixed" without creating duplicate tickets.
 */
import { Bell, BellRing, Flag, Loader2, Wrench } from 'lucide-vue-next';
import type { MediaIssueCategory, MediaIssueResponse } from '@/api/issues';

defineProps<{
  issues: MediaIssueResponse[];
  busyIds: Set<number>;
}>();

const emit = defineEmits<{
  toggleWatch: [issue: MediaIssueResponse];
}>();

function categoryLabel(cat: MediaIssueCategory): string {
  switch (cat) {
    case 'video':
      return 'video';
    case 'audio':
      return 'audio';
    case 'subtitle':
      return 'subtitle';
    case 'wrong_content':
      return 'wrong content';
    case 'other':
    default:
      return 'playback';
  }
}

function scopeLabel(issue: MediaIssueResponse): string {
  const parts: string[] = [];
  if (issue.target_label) parts.push(issue.target_label);
  if (issue.season_number != null && issue.episode_number != null) {
    parts.push(
      `S${String(issue.season_number).padStart(2, '0')}E${String(issue.episode_number).padStart(2, '0')}`,
    );
  } else if (issue.season_number != null) {
    parts.push(issue.season_number === 0 ? 'Specials' : `Season ${issue.season_number}`);
  }
  return parts.join(' · ');
}
</script>

<template>
  <div v-if="issues.length > 0" class="space-y-2" role="status">
    <div
      v-for="issue in issues"
      :key="issue.id"
      class="flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 rounded-ui border px-3.5 py-2.5 text-xs"
      :class="
        issue.status === 'remediating'
          ? 'border-info/40 bg-info-soft text-fg'
          : 'border-warn/40 bg-warn-soft text-fg'
      "
    >
      <div class="flex items-start sm:items-center gap-2 min-w-0">
        <Wrench
          v-if="issue.status === 'remediating'"
          class="h-4 w-4 text-info shrink-0 mt-0.5 sm:mt-0"
        />
        <Flag v-else class="h-4 w-4 text-warn shrink-0 mt-0.5 sm:mt-0" />
        <div class="min-w-0 space-y-0.5">
          <p class="font-medium break-words">
            Known {{ categoryLabel(issue.category) }} issue
            <span v-if="scopeLabel(issue)" class="font-mono text-[11px] text-muted">
              ({{ scopeLabel(issue) }})
            </span>
            —
            <span :class="issue.status === 'remediating' ? 'text-info' : 'text-warn'">
              {{ issue.status === 'remediating' ? 'replacement in progress' : 'reported' }}
            </span>
          </p>
          <p v-if="issue.watcher_count > 1" class="text-[11px] text-muted">
            {{ issue.watcher_count }} users watching this issue
          </p>
        </div>
      </div>

      <button
        type="button"
        class="inline-flex items-center justify-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium shrink-0 transition-colors cursor-pointer disabled:opacity-50"
        :class="
          issue.is_watching
            ? 'border-accent/50 bg-accent-soft text-accent'
            : 'border-border bg-card text-fg hover:bg-obi'
        "
        :disabled="busyIds.has(issue.id)"
        :aria-pressed="issue.is_watching"
        @click="emit('toggleWatch', issue)"
      >
        <Loader2 v-if="busyIds.has(issue.id)" class="h-3.5 w-3.5 animate-spin" />
        <BellRing v-else-if="issue.is_watching" class="h-3.5 w-3.5" />
        <Bell v-else class="h-3.5 w-3.5" />
        <span>{{ issue.is_watching ? 'Watching' : 'Notify me when fixed' }}</span>
      </button>
    </div>
  </div>
</template>
