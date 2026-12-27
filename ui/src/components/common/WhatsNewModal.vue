<script setup lang="ts">
/**
 * Structured "What's New" & incoming update changelog modal.
 *
 * Renders one or more `ChangelogEntryDto` releases grouped into `New`, `Improved`, and `Fixed`
 * sections inside `ArchitecturalModal`. Used both on first login after an upgrade and when
 * previewing an incoming update from the admin banner or System Health view.
 */
import { ExternalLink, Sparkles, Wrench, CheckCircle2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { isSafeHttpUrl } from '@/lib/navigation';
import type { ChangelogEntryDto } from '@/api/system';

withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    subtitle?: string | null;
    entries: ChangelogEntryDto[];
    commitUrl?: string | null;
    isPreview?: boolean;
  }>(),
  {
    subtitle: null,
    commitUrl: null,
    isPreview: false,
  },
);

const emit = defineEmits<{
  close: [];
}>();
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="title"
    :subtitle="subtitle"
    size="lg"
    @close="emit('close')"
  >
    <div v-if="entries.length === 0" class="py-6 text-center text-xs font-mono text-muted">
      No release notes available.
    </div>

    <div v-else class="space-y-5">
      <article
        v-for="entry in entries"
        :key="entry.version"
        class="border border-border bg-bg/60 rounded-ui overflow-hidden"
      >
        <header class="border-b border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2 min-w-0">
            <span class="font-mono text-xs font-bold text-accent bg-accent-soft px-2 py-0.5 rounded-chip">
              v{{ entry.version }}
            </span>
            <span v-if="entry.title" class="text-xs font-semibold text-fg truncate">
              {{ entry.title }}
            </span>
          </div>
          <span class="font-mono text-[11px] text-muted shrink-0">{{ entry.date }}</span>
        </header>

        <div class="p-4 space-y-3.5 text-xs">
          <div v-if="entry.new.length > 0" class="space-y-1.5">
            <div class="flex items-center gap-1.5 font-mono text-[11px] font-bold uppercase tracking-wider text-ok">
              <Sparkles class="h-3.5 w-3.5" />
              <span>New</span>
            </div>
            <ul class="space-y-1 pl-5 list-disc text-fg/90">
              <li v-for="(item, idx) in entry.new" :key="`new-${idx}`">{{ item }}</li>
            </ul>
          </div>

          <div v-if="entry.improved.length > 0" class="space-y-1.5">
            <div class="flex items-center gap-1.5 font-mono text-[11px] font-bold uppercase tracking-wider text-accent">
              <CheckCircle2 class="h-3.5 w-3.5" />
              <span>Improved</span>
            </div>
            <ul class="space-y-1 pl-5 list-disc text-fg/90">
              <li v-for="(item, idx) in entry.improved" :key="`imp-${idx}`">{{ item }}</li>
            </ul>
          </div>

          <div v-if="entry.fixed.length > 0" class="space-y-1.5">
            <div class="flex items-center gap-1.5 font-mono text-[11px] font-bold uppercase tracking-wider text-warn">
              <Wrench class="h-3.5 w-3.5" />
              <span>Fixed</span>
            </div>
            <ul class="space-y-1 pl-5 list-disc text-fg/90">
              <li v-for="(item, idx) in entry.fixed" :key="`fix-${idx}`">{{ item }}</li>
            </ul>
          </div>
        </div>
      </article>

      <p v-if="isPreview" class="text-xs font-mono text-muted">
        To apply this update in Docker, pull the latest image and recreate your container
        (<code class="text-fg">docker compose pull &amp;&amp; docker compose up -d</code>).
      </p>
    </div>

    <template #footer>
      <div class="flex flex-wrap items-center justify-between gap-2 w-full">
        <a
          v-if="isSafeHttpUrl(commitUrl)"
          :href="commitUrl!"
          target="_blank"
          rel="noopener noreferrer"
          class="btn btn-sm"
        >
          <ExternalLink class="h-3.5 w-3.5" />
          <span>View Commit on GitHub</span>
        </a>
        <span v-else />
        <button type="button" class="btn btn-primary" @click="emit('close')">
          <span>Got it</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
