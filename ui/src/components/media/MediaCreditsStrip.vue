<script setup lang="ts">
/**
 * Horizontal cast and crew credits rail with keyboard-accessible category tabs.
 */
import { computed, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { Users } from 'lucide-vue-next';
import type { MediaCreditResponse } from '@/api/media';

const props = defineProps<{
  credits: MediaCreditResponse[];
}>();

const castList = computed(() =>
  props.credits.filter((c) => c.credit_type === 'cast'),
);
const crewList = computed(() =>
  props.credits.filter((c) => c.credit_type === 'crew'),
);

const activeTab = ref<'cast' | 'crew'>('cast');

watch(
  () => [castList.value.length, crewList.value.length] as const,
  ([castLen, crewLen]) => {
    if (activeTab.value === 'cast' && castLen === 0 && crewLen > 0) {
      activeTab.value = 'crew';
    } else if (activeTab.value === 'crew' && crewLen === 0 && castLen > 0) {
      activeTab.value = 'cast';
    }
  },
  { immediate: true },
);

const visibleCredits = computed(() =>
  activeTab.value === 'cast' ? castList.value : crewList.value,
);

function initials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return '?';
  if (parts.length === 1) return parts[0]!.slice(0, 2).toUpperCase();
  return `${parts[0]![0] ?? ''}${parts[parts.length - 1]![0] ?? ''}`.toUpperCase();
}
</script>

<template>
  <section
    v-if="credits.length > 0"
    class="border border-border bg-card rounded-ui overflow-hidden"
  >
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
      <div class="flex items-center gap-1.5">
        <Users class="h-3.5 w-3.5 text-muted" aria-hidden="true" />
        <span class="micro-label">CAST &amp; CREW</span>
      </div>

      <div
        class="flex items-center gap-1"
        role="tablist"
        aria-label="Credits category"
        @keydown.left.prevent="
          if (castList.length > 0 && crewList.length > 0) {
            activeTab = activeTab === 'cast' ? 'crew' : 'cast';
          }
        "
        @keydown.right.prevent="
          if (castList.length > 0 && crewList.length > 0) {
            activeTab = activeTab === 'cast' ? 'crew' : 'cast';
          }
        "
      >
        <button
          v-if="castList.length > 0"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'cast'"
          :tabindex="activeTab === 'cast' ? 0 : -1"
          class="px-2 py-0.5 font-mono text-[11px] border rounded-chip cursor-pointer transition-colors"
          :class="
            activeTab === 'cast'
              ? 'border-accent bg-accent text-accent-fg font-semibold'
              : 'border-border bg-bg text-muted hover:text-fg'
          "
          @click="activeTab = 'cast'"
        >
          Cast ({{ castList.length }})
        </button>
        <button
          v-if="crewList.length > 0"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'crew'"
          :tabindex="activeTab === 'crew' ? 0 : -1"
          class="px-2 py-0.5 font-mono text-[11px] border rounded-chip cursor-pointer transition-colors"
          :class="
            activeTab === 'crew'
              ? 'border-accent bg-accent text-accent-fg font-semibold'
              : 'border-border bg-bg text-muted hover:text-fg'
          "
          @click="activeTab = 'crew'"
        >
          Crew ({{ crewList.length }})
        </button>
      </div>
    </header>

    <div class="p-3.5">
      <div class="flex gap-3 overflow-x-auto pb-1.5">
        <RouterLink
          v-for="credit in visibleCredits"
          :key="`${credit.credit_type}-${credit.tmdb_person_id}-${credit.billing_order}`"
          :to="`/person/${credit.tmdb_person_id}`"
          class="group w-[112px] sm:w-[124px] shrink-0 overflow-hidden border border-border bg-bg hover:border-border-strong rounded-ui transition-colors flex flex-col"
        >
          <div class="aspect-[2/3] w-full bg-obi flex items-center justify-center overflow-hidden border-b border-border">
            <img
              v-if="credit.profile_url"
              :src="credit.profile_url"
              :alt="credit.name"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-full w-full object-cover object-top"
            />
            <span
              v-else
              class="font-mono text-lg font-semibold text-subtle tracking-wider select-none"
              aria-hidden="true"
            >
              {{ initials(credit.name) }}
            </span>
          </div>
          <div class="p-2 space-y-0.5 min-w-0 flex-1">
            <div class="text-xs font-semibold text-fg leading-snug line-clamp-2 group-hover:text-accent transition-colors">
              {{ credit.name }}
            </div>
            <div
              v-if="credit.credit_type === 'cast' ? credit.character_name : credit.job"
              class="font-mono text-[10px] text-muted leading-snug line-clamp-2"
            >
              {{ credit.credit_type === 'cast' ? credit.character_name : credit.job }}
            </div>
          </div>
        </RouterLink>
      </div>
    </div>
  </section>
</template>
