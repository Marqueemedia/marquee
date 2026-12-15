<script setup lang="ts">
import { Check } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import { THEME_PRESETS, type ThemePresetDefinition, type ThemePresetId } from '@/lib/themes';

const { t } = useI18n();

const props = defineProps<{
  activePreset: ThemePresetId;
  resolvedMode: 'dark' | 'light';
}>();

const emit = defineEmits<{
  select: [presetId: ThemePresetId];
}>();

function swatchForPreset(presetDef: ThemePresetDefinition) {
  return props.resolvedMode === 'dark' ? presetDef.dark : presetDef.light;
}
</script>

<template>
  <section class="plate">
    <header class="plate-header flex-col items-start gap-1 sm:flex-row sm:items-center">
      <div>
        <h2 class="text-base font-semibold tracking-tight text-fg">
          {{ t('appearance.presets.title') }}
        </h2>
        <p class="text-xs text-muted mt-0.5">
          {{ t('appearance.presets.description') }}
        </p>
      </div>
      <span class="chip font-mono text-[11px] uppercase text-muted">
        {{ activePreset }} · {{ resolvedMode }}
      </span>
    </header>

    <div class="plate-body">
      <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">
        <button
          v-for="presetDef in THEME_PRESETS"
          :key="presetDef.id"
          type="button"
          :data-preset-card="presetDef.id"
          :aria-pressed="activePreset === presetDef.id"
          class="flex cursor-pointer flex-col gap-2.5 rounded-lg border p-3 text-left transition-colors"
          :class="
            activePreset === presetDef.id
              ? 'border-accent bg-obi/80 ring-1 ring-accent'
              : 'border-border bg-bg/50 hover:bg-obi/50 hover:border-border-strong'
          "
          @click="emit('select', presetDef.id)"
        >
          <!-- Miniature v1 theme swatch preview -->
          <div
            class="flex h-10 w-full items-center justify-between rounded-md border px-2.5"
            :style="{
              backgroundColor: swatchForPreset(presetDef).bg,
              borderColor: swatchForPreset(presetDef).border,
            }"
          >
            <div class="flex items-center gap-1.5">
              <span
                class="h-4 w-4 rounded-sm border"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).card,
                  borderColor: swatchForPreset(presetDef).border,
                }"
              />
              <span
                class="h-2.5 w-10 rounded-sm"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).accent,
                }"
              />
            </div>
            <span
              class="h-3.5 w-3.5 rounded-full"
              :style="{
                backgroundColor: swatchForPreset(presetDef).accent,
              }"
            />
          </div>

          <div class="space-y-0.5">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-1.5 min-w-0">
                <span class="text-sm font-medium text-fg truncate">
                  {{ t(presetDef.nameKey) }}
                </span>
                <span
                  v-if="presetDef.isDefault"
                  class="rounded-full border border-border bg-card px-1.5 py-0.5 text-[10px] font-medium text-muted shrink-0"
                >
                  {{ t('common.defaultBadge') }}
                </span>
              </div>
              <Check
                v-if="activePreset === presetDef.id"
                class="h-4 w-4 shrink-0 text-accent"
                aria-hidden="true"
              />
            </div>
            <p class="text-xs text-muted leading-snug">
              {{ t(presetDef.descKey) }}
            </p>
          </div>
        </button>
      </div>
    </div>
  </section>
</template>
