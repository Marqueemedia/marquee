<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import UiTooltip from '@/components/primitives/UiTooltip.vue';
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

const MONITORED_HEALTH_IDS = new Set([
  'libraries',
  'indexers',
  'downloads',
  'media-servers',
  'metadata',
  'system',
]);

function healthTooltip(prefixes: string[]): string {
  const issues = shell.healthIssuesForPrefix(prefixes);
  if (issues.length === 0) return '';
  if (issues.length === 1) return issues[0]!.message;
  return `${issues.length} notices: ${issues[0]!.message}`;
}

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
      class="space-y-0.5"
      :class="idx > 0 ? 'mt-3.5 pt-3.5 border-t border-rail-border' : 'pt-1'"
    >
      <div class="px-2.5 pb-1 font-mono text-[11px] font-bold uppercase tracking-wider text-rail-fg/85">
        {{ t(group.labelKey) }}
      </div>
      <button
        v-for="item in group.items"
        :key="item.id"
        type="button"
        :aria-current="isActive(item.to) ? 'page' : undefined"
        class="relative flex w-full items-center gap-2.5 rounded-md px-2.5 text-left text-sm transition-colors cursor-pointer"
        :class="[
          mode === 'mobile' ? 'min-h-[40px] py-2' : 'py-1.5',
          isActive(item.to)
            ? 'bg-accent text-accent-fg font-medium'
            : 'text-rail-muted font-normal hover:bg-rail-hover/60 hover:text-rail-fg',
        ]"
        @click="emit('goTo', item.to)"
      >
        <span class="flex-1 truncate">{{ t(item.labelKey) }}</span>
        <UiTooltip
          v-if="shell.healthForPrefix(item.actionPrefixes)"
          :label="healthTooltip(item.actionPrefixes)"
          side="right"
        >
          <span
            data-settings-health-badge
            class="inline-flex min-w-5 items-center justify-center rounded-full px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none"
            :style="
              isActive(item.to)
                ? {
                    backgroundColor:
                      shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                        ? 'var(--err)'
                        : 'var(--warn)',
                    color: '#09090B',
                  }
                : {
                    backgroundColor:
                      shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                        ? 'var(--err-soft)'
                        : 'var(--warn-soft)',
                    color:
                      shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                        ? 'var(--err)'
                        : 'var(--warn)',
                  }
            "
          >
            {{ shell.healthForPrefix(item.actionPrefixes)?.count }}
          </span>
        </UiTooltip>
        <span
          v-else-if="shell.telemetryInitialized && MONITORED_HEALTH_IDS.has(item.id)"
          data-settings-healthy-dot
          class="h-1.5 w-1.5 shrink-0 rounded-full"
          :class="isActive(item.to) ? 'bg-accent-fg/70' : 'bg-ok/75'"
          title="Healthy"
          aria-hidden="true"
        />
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
