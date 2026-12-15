<script setup lang="ts">
import { computed } from 'vue';
import { useRoute } from 'vue-router';
import AppShell from '@/components/shell/AppShell.vue';
import { useAppearanceStore } from '@/stores/appearance';

const route = useRoute();
useAppearanceStore();

const useShell = computed(() => !route.meta.noShell);
</script>

<template>
  <AppShell v-if="useShell">
    <router-view />
  </AppShell>
  <router-view v-else />
</template>
