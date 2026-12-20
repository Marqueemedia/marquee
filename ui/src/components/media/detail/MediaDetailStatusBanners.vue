<script setup lang="ts">
/**
 * Feedback, background-job progress, and routing-suggestion banners for `MediaDetailView.vue`.
 *
 * Pure presentational component emitting dismiss, move, and pin actions back to `MediaDetailView.vue`.
 * Respects `canManage` and `readOnlyMode` props for routing-rule move actions.
 */
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Loader2,
  Sparkles,
} from 'lucide-vue-next';
import type { RoutingSuggestionResponse } from '@/api/routing';

export interface MediaBannerState {
  tone: 'ok' | 'warn' | 'err';
  text: string;
}

export interface TrackedItemJobView {
  jobId: string;
  kind: string;
  state: string;
  current: number;
  total: number;
  message?: string | null;
  error?: string | null;
}

export interface PendingRoutingSuggestion {
  targetId: string;
  suggestion: RoutingSuggestionResponse;
}

defineProps<{
  banner: MediaBannerState | null;
  activeItemJobs: TrackedItemJobView[];
  pendingSuggestion: PendingRoutingSuggestion | null;
  pinningSuggestion: boolean;
  canManage: boolean;
  readOnlyMode: boolean;
}>();

const emit = defineEmits<{
  dismissBanner: [];
  dismissJob: [jobId: string];
  moveSuggestion: [targetId: string, suggestion: RoutingSuggestionResponse];
  dismissAndPinSuggestion: [];
  dismissSuggestion: [];
}>();
</script>

<template>
  <!-- Feedback Banner -->
  <div
    v-if="banner"
    class="flex items-center justify-between gap-2 px-3.5 py-2.5 border rounded-ui text-xs font-mono"
    :class="
      banner.tone === 'ok'
        ? 'border-ok/40 bg-ok-soft text-ok'
        : banner.tone === 'warn'
          ? 'border-warn/40 bg-warn-soft text-warn'
          : 'border-err/40 bg-err-soft text-err'
    "
    role="status"
  >
    <div class="flex items-center gap-2 min-w-0">
      <CheckCircle2 v-if="banner.tone === 'ok'" class="h-4 w-4 shrink-0" />
      <AlertTriangle v-else-if="banner.tone === 'warn'" class="h-4 w-4 shrink-0" />
      <AlertCircle v-else class="h-4 w-4 shrink-0" />
      <span class="break-words">{{ banner.text }}</span>
    </div>
    <button
      type="button"
      class="text-xs underline shrink-0 cursor-pointer"
      @click="emit('dismissBanner')"
    >
      Dismiss
    </button>
  </div>

  <!-- Inline Background Job Progress Strip -->
  <div v-if="activeItemJobs.length > 0" class="space-y-1.5" role="status">
    <div
      v-for="job in activeItemJobs"
      :key="job.jobId"
      class="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2 border rounded-ui text-xs font-mono"
      :class="
        job.state === 'failed'
          ? 'border-err/40 bg-err-soft text-err'
          : 'border-accent/40 bg-accent-soft text-accent'
      "
    >
      <div class="flex items-center gap-2 min-w-0">
        <Loader2 v-if="job.state === 'running'" class="h-3.5 w-3.5 animate-spin shrink-0" />
        <AlertCircle v-else class="h-3.5 w-3.5 shrink-0" />
        <span class="truncate">
          {{ job.kind }} #{{ job.jobId }}
          <template v-if="job.message"> · {{ job.message }}</template>
          <template v-else-if="job.state === 'failed' && job.error"> · {{ job.error }}</template>
        </span>
      </div>
      <div class="flex items-center gap-2 shrink-0">
        <span v-if="job.total > 0" class="tabular-nums">
          {{ job.current }} / {{ job.total }}
        </span>
        <button
          v-if="job.state === 'failed'"
          type="button"
          class="underline cursor-pointer"
          @click="emit('dismissJob', job.jobId)"
        >
          Dismiss
        </button>
      </div>
    </div>
  </div>

  <!-- Non-blocking Routing Suggestion Banner -->
  <div
    v-if="pendingSuggestion"
    class="flex flex-wrap items-center justify-between gap-2.5 px-3.5 py-2.5 border border-accent/40 bg-accent-soft text-fg rounded-ui text-xs"
    role="status"
  >
    <div class="flex items-center gap-2 min-w-0">
      <Sparkles class="h-4 w-4 text-accent shrink-0" />
      <span class="break-words">
        Matches routing rule <strong>"{{ pendingSuggestion.suggestion.matched_rule_name }}"</strong>
        → <strong>{{ pendingSuggestion.suggestion.dest_library_name }}</strong>.
      </span>
    </div>
    <div class="flex items-center gap-1.5 shrink-0">
      <button
        v-if="canManage"
        type="button"
        class="btn btn-sm btn-primary"
        :title="readOnlyMode ? 'DB-only move in Read-Only Safe Mode' : undefined"
        @click="emit('moveSuggestion', pendingSuggestion.targetId, pendingSuggestion.suggestion)"
      >
        Move now
      </button>
      <button
        v-if="canManage"
        type="button"
        class="btn btn-sm"
        :disabled="pinningSuggestion"
        @click="emit('dismissAndPinSuggestion')"
      >
        Dismiss &amp; Pin
      </button>
      <button
        type="button"
        class="btn btn-sm"
        @click="emit('dismissSuggestion')"
      >
        Dismiss
      </button>
    </div>
  </div>
</template>
