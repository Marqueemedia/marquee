<script setup lang="ts">
/**
 * Settings page frame: concise 1-line description, optional PageTabs, and a
 * vertical rhythm container for `SettingsSection` plates. The Topbar owns the
 * page title (no duplicate H1).
 */
import { computed } from 'vue';
import { useAuthStore } from '@/stores/auth';
import PageTabs from '@/components/primitives/PageTabs.vue';
import type { PageTabItem } from '@/components/primitives/types';

const props = withDefaults(
  defineProps<{
    description?: string | null;
    tabs?: PageTabItem[] | null;
    activeTab?: string | null;
    /** Any-of permissions required; renders a calm denial plate otherwise. */
    permissions?: string[];
    loading?: boolean;
    error?: string | null;
  }>(),
  { description: null, tabs: null, activeTab: null, permissions: () => [], loading: false, error: null },
);

const emit = defineEmits<{ 'update:activeTab': [id: string] }>();
const auth = useAuthStore();
const allowed = computed(() => props.permissions.length === 0 || auth.hasAnyPermission(props.permissions));
</script>

<template>
  <div class="mx-auto w-full max-w-5xl min-w-0 space-y-5 pb-10">
    <div class="space-y-3">
      <p v-if="description" class="text-sm text-muted text-pretty">{{ description }}</p>
      <PageTabs
        v-if="tabs && tabs.length > 0 && activeTab"
        :tabs="tabs"
        :model-value="activeTab"
        @update:model-value="(id: string) => emit('update:activeTab', id)"
      />
    </div>

    <div v-if="!allowed" class="alert alert-warn" role="alert">
      {{ $t('common.permissionDenied') }}
    </div>
    <template v-else>
      <div v-if="error" class="alert alert-err" role="alert">{{ error }}</div>
      <div v-if="loading" class="space-y-4" aria-busy="true">
        <div class="plate">
          <div class="plate-header"><div class="skeleton h-3 w-28" /></div>
          <div class="plate-body space-y-3">
            <div class="skeleton h-9 w-full" />
            <div class="skeleton h-9 w-2/3" />
          </div>
        </div>
      </div>
      <div v-else class="space-y-5">
        <slot />
      </div>
    </template>
  </div>
</template>
