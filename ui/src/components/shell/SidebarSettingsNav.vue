<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import { SETTINGS_NAV_GROUPS } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

defineProps<{
  mode: 'desktop' | 'mobile';
  isActive: (to: string) => boolean;
}>();

const emit = defineEmits<{
  goTo: [to: string];
}>();

const { t } = useI18n();
const auth = useAuthStore();
const shell = useShellStore();

const filteredSettingsGroups = computed(() => {
  const q = shell.settingsFilterQuery.trim().toLowerCase();
  return SETTINGS_NAV_GROUPS.map((group) => {
    const groupLabel = t(group.labelKey).toLowerCase();
    const items = group.items.filter((item) => {
      if (!auth.hasAnyPermission(item.permissions)) return false;
      if (!q) return true;
      const label = t(item.labelKey).toLowerCase();
      const desc = t(item.descKey).toLowerCase();
      return (
        label.includes(q) ||
        desc.includes(q) ||
        groupLabel.includes(q) ||
        item.keywords.some((kw) => kw.includes(q))
      );
    });
    return { ...group, items };
  }).filter((group) => group.items.length > 0);
});
</script>

<template>
  <template v-if="filteredSettingsGroups.length > 0">
    <div
      v-for="(group, idx) in filteredSettingsGroups"
      :key="group.id"
      :class="idx > 0 ? 'mt-3 pt-2.5 border-t border-rail-border' : ''"
    >
      <div class="rail-micro-label px-3.5 mb-1">
        {{ t(group.labelKey) }}
      </div>
      <button
        v-for="item in group.items"
        :key="item.id"
        type="button"
        :aria-current="isActive(item.to) ? 'page' : undefined"
        class="relative flex w-full items-center gap-2.5 px-3.5 text-left text-[13px] transition-colors cursor-pointer"
        :class="[
          mode === 'mobile' ? 'min-h-[40px] py-2' : 'py-1.5',
          isActive(item.to)
            ? 'bg-rail-hover text-rail-fg font-semibold'
            : 'text-rail-muted font-medium hover:bg-rail-hover hover:text-rail-fg',
        ]"
        @click="emit('goTo', item.to)"
      >
        <span
          v-if="isActive(item.to)"
          class="absolute inset-y-0 left-0 w-[2px] bg-accent"
          aria-hidden="true"
        />
        <span class="flex-1 truncate">{{ t(item.labelKey) }}</span>
        <span
          v-if="shell.healthForPrefix(item.actionPrefixes)"
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none rounded-chip"
          :style="{
            backgroundColor:
              shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                ? 'var(--err-soft)'
                : 'var(--warn-soft)',
            color:
              shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                ? 'var(--err)'
                : 'var(--warn)',
          }"
        >
          {{ shell.healthForPrefix(item.actionPrefixes)?.count }}
        </span>
      </button>
    </div>
  </template>

  <div
    v-else
    class="px-4 py-6 text-center text-xs text-rail-muted"
  >
    {{ t('nav.settingsNoMatches', { query: shell.settingsFilterQuery.trim() }) }}
  </div>
</template>
