<script setup lang="ts">
/**
 * Dashboard customization toolbar and setup checklist strip.
 *
 * Reads/mutates `useDashboardStore` for preset selection, per-viewport (desktop/mobile) layout
 * switching, widget visibility toggles, and layout reset.
 */
import { ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  ArrowRight,
  CheckCircle2,
  Circle,
  Monitor,
  Plus,
  RotateCcw,
  Smartphone,
  X,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import { useDashboardStore, type DashboardPresetId } from '@/stores/dashboard';

export interface ChecklistItem {
  key: string;
  label: string;
  to: string;
  done: boolean;
}

defineProps<{
  showChecklist: boolean;
  checklist: ChecklistItem[];
}>();

const dashStore = useDashboardStore();
const resetConfirmOpen = ref(false);

function confirmResetDefaults(): void {
  resetConfirmOpen.value = false;
  dashStore.resetDefaults();
}

const presets: Array<{ id: DashboardPresetId; label: string }> = [
  { id: 'balanced', label: 'Balanced' },
  { id: 'focused', label: 'Focused' },
  { id: 'discover', label: 'Discover' },
  { id: 'complete', label: 'Complete' },
];
</script>

<template>
  <!-- Customize Toolbar: Presets + Hidden Widgets Tray -->
  <section
    v-if="dashStore.customizeMode"
    class="border border-dashed border-accent bg-card rounded-ui p-3.5 space-y-3"
  >
    <div class="flex flex-wrap items-center justify-between gap-2.5">
      <div class="flex flex-wrap items-center gap-2.5">
        <!-- Per-User Desktop / Mobile Layout Switcher -->
        <div
          class="inline-flex items-center border border-border bg-bg rounded-ui p-0.5"
          role="group"
          aria-label="Dashboard layout viewport"
        >
          <button
            type="button"
            data-dash-vp="desktop"
            class="inline-flex h-7 items-center gap-1.5 px-2.5 text-xs font-medium rounded-[3px] transition-colors cursor-pointer"
            :class="
              dashStore.activeViewport === 'desktop'
                ? 'bg-accent text-accent-fg'
                : 'text-muted hover:text-fg'
            "
            @click="dashStore.setEditingViewport('desktop')"
          >
            <Monitor class="h-3.5 w-3.5" />
            <span>Desktop</span>
          </button>
          <button
            type="button"
            data-dash-vp="mobile"
            class="inline-flex h-7 items-center gap-1.5 px-2.5 text-xs font-medium rounded-[3px] transition-colors cursor-pointer"
            :class="
              dashStore.activeViewport === 'mobile'
                ? 'bg-accent text-accent-fg'
                : 'text-muted hover:text-fg'
            "
            @click="dashStore.setEditingViewport('mobile')"
          >
            <Smartphone class="h-3.5 w-3.5" />
            <span>Mobile</span>
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-1.5">
          <span class="micro-label mr-0.5">PRESETS</span>
          <button
            v-for="p in presets"
            :key="p.id"
            type="button"
            class="px-2.5 py-1 text-xs font-mono border rounded-ui cursor-pointer"
            :class="
              dashStore.preset === p.id
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="dashStore.applyPreset(p.id)"
          >
            {{ p.label }}
          </button>
        </div>
      </div>

      <button type="button" class="btn btn-sm" @click="resetConfirmOpen = true">
        <RotateCcw class="h-3.5 w-3.5" />
        <span>Reset Defaults</span>
      </button>
    </div>

    <div v-if="dashStore.hiddenWidgets.length > 0" class="flex flex-wrap items-center gap-1.5 pt-2 border-t border-border">
      <span class="micro-label mr-1">HIDDEN WIDGETS</span>
      <button
        v-for="w in dashStore.hiddenWidgets"
        :key="w.id"
        type="button"
        class="inline-flex items-center gap-1 px-2 py-1 text-xs font-mono border border-border bg-bg text-fg hover:border-accent rounded-chip cursor-pointer"
        @click="dashStore.setEnabled(w.id, true)"
      >
        <Plus class="h-3 w-3 text-accent" />
        <span>{{ w.title }}</span>
      </button>
    </div>
  </section>

  <!-- Dismissible Setup Checklist (system.settings gated) -->
  <section
    v-if="showChecklist"
    class="border border-border bg-card rounded-ui overflow-hidden"
  >
    <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
      <span class="micro-label">SETUP CHECKLIST</span>
      <div class="flex items-center gap-3">
        <RouterLink
          to="/setup?wizard=1"
          class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
        >
          <span>Launch Setup Wizard</span>
          <ArrowRight class="h-3 w-3" />
        </RouterLink>
        <button
          type="button"
          class="text-muted hover:text-fg cursor-pointer"
          aria-label="Dismiss setup checklist"
          @click="dashStore.dismissChecklist()"
        >
          <X class="h-3.5 w-3.5" />
        </button>
      </div>
    </header>
    <div class="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-5 divide-y sm:divide-y-0 sm:divide-x divide-border">
      <RouterLink
        v-for="step in checklist"
        :key="step.key"
        :to="step.to"
        class="px-3 py-2.5 flex items-center gap-2 text-xs hover:bg-obi/50 transition-colors min-w-0"
      >
        <CheckCircle2 v-if="step.done" class="h-3.5 w-3.5 shrink-0 text-ok" />
        <Circle v-else class="h-3.5 w-3.5 shrink-0 text-subtle" />
        <span class="truncate" :class="step.done ? 'text-muted line-through' : 'text-fg font-medium'">
          {{ step.label }}
        </span>
      </RouterLink>
    </div>
  </section>

  <ConfirmModal
    :open="resetConfirmOpen"
    title="Reset Dashboard Layout"
    message="Reset your dashboard layout, preset, and widget visibility back to Marquee defaults?"
    confirm-label="Reset Defaults"
    danger
    @close="resetConfirmOpen = false"
    @confirm="confirmResetDefaults"
  />
</template>
