<script setup lang="ts">
import { Plus, X } from 'lucide-vue-next';
import type { GroupRoleRow } from './types';

defineProps<{
  description: string;
  placeholder: string;
  defaultRole: string;
  roleOptions: string[];
  rows: GroupRoleRow[];
}>();

const emit = defineEmits<{
  add: [];
  remove: [index: number];
}>();
</script>

<template>
  <div class="space-y-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <div class="micro-label">GROUP → ROLE MAPPING</div>
        <p class="text-xs text-muted mt-0.5">{{ description }}</p>
      </div>
      <button type="button" class="btn btn-sm" @click="emit('add')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Mapping</span>
      </button>
    </div>

    <slot />

    <div v-if="rows.length" class="space-y-2">
      <div
        v-for="(row, idx) in rows"
        :key="idx"
        class="flex flex-wrap items-center gap-2"
      >
        <input
          v-model="row.group" aria-label="Identity provider group name"
          type="text"
          class="field font-mono text-base sm:text-sm flex-1 min-w-[160px]"
          :placeholder="placeholder"
        />
        <select v-model="row.role" aria-label="Mapped Marquee role" class="field w-auto max-w-full min-w-0 text-base sm:text-sm">
          <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
        </select>
        <button
          type="button"
          class="btn btn-sm btn-danger"
          aria-label="Remove mapping"
          @click="emit('remove', idx)"
        >
          <X class="h-3.5 w-3.5" />
        </button>
      </div>
    </div>
    <p v-else class="text-xs text-muted">
      No group mappings configured. New users will receive the Default Role ({{ defaultRole }}).
    </p>
  </div>
</template>
