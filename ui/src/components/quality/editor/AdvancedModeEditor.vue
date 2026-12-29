<script setup lang="ts">
/**
 * Advanced quality profile editor orchestrating `AdvancedQualitiesStep` (tier ordering,
 * quality groups, per-tier limits, language gating) and `AdvancedFormatsStep` (custom format
 * scoring and inline format creation).
 */
import type { CustomFormatResponse, QualityDefinitionResponse } from '@/api/quality';
import AdvancedFormatsStep from './AdvancedFormatsStep.vue';
import AdvancedQualitiesStep from './AdvancedQualitiesStep.vue';
import type { DraftState } from './presets';

defineProps<{
  draft: DraftState;
  formats: CustomFormatResponse[];
  definitions: QualityDefinitionResponse[];
  showRawScores: boolean;
}>();

const emit = defineEmits<{
  dirty: [];
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();
</script>

<template>
  <AdvancedQualitiesStep
    :draft="draft"
    :definitions="definitions"
    :show-raw-scores="showRawScores"
    @dirty="emit('dirty')"
    @error="emit('error', $event)"
  />

  <AdvancedFormatsStep
    :draft="draft"
    :formats="formats"
    :show-raw-scores="showRawScores"
    @dirty="emit('dirty')"
    @reload="emit('reload')"
    @notify="emit('notify', $event)"
    @error="emit('error', $event)"
  />
</template>
