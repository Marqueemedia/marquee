<script setup lang="ts">
/**
 * Guided Simple Lifecycle Mode 2.0 editor coordinator.
 *
 * Composes `SimpleStrategyAndTimelineStep`, `SimplePlaybackAndLanguageStep`, and
 * `SimpleGroupsAndExtrasStep` against a single per-profile reactive `draft` object.
 */
import type { QualityDefinitionResponse } from '@/api/quality';
import type { DraftState } from './presets';
import SimpleGroupsAndExtrasStep from './SimpleGroupsAndExtrasStep.vue';
import SimplePlaybackAndLanguageStep from './SimplePlaybackAndLanguageStep.vue';
import SimpleStrategyAndTimelineStep from './SimpleStrategyAndTimelineStep.vue';

defineProps<{
  draft: DraftState;
  definitions: QualityDefinitionResponse[];
}>();

const emit = defineEmits<{
  dirty: [];
  openSizeLimits: [];
  openSync: [];
  error: [message: string];
}>();
</script>

<template>
  <SimpleStrategyAndTimelineStep
    :draft="draft"
    :definitions="definitions"
    @dirty="emit('dirty')"
    @open-size-limits="emit('openSizeLimits')"
    @error="emit('error', $event)"
  />
  <SimplePlaybackAndLanguageStep :draft="draft" @dirty="emit('dirty')" />
  <SimpleGroupsAndExtrasStep
    :draft="draft"
    @dirty="emit('dirty')"
    @open-sync="emit('openSync')"
  />
</template>
