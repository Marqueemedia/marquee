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
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label">{{ t('appearance.presets.title') }}</span>
      <span class="font-mono text-[11px] uppercase text-muted">
        {{ activePreset }} · {{ resolvedMode }}
      </span>
    </header>

    <div class="p-4 space-y-4">
      <p class="text-xs text-muted">
        {{ t('appearance.presets.description') }}
      </p>

      <div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
        <button
          v-for="presetDef in THEME_PRESETS"
          :key="presetDef.id"
          type="button"
          :data-preset-card="presetDef.id"
          :aria-pressed="activePreset === presetDef.id"
          class="group flex flex-col border text-left rounded-ui overflow-hidden transition-colors cursor-pointer"
          :class="
            activePreset === presetDef.id
              ? 'border-accent ring-1 ring-accent bg-obi'
              : 'border-border bg-bg hover:border-border-strong'
          "
          @click="emit('select', presetDef.id)"
        >
          <!-- Miniature Architectural Shell Schematic Preview -->
          <div
            class="flex h-20 w-full border-b"
            :style="{
              backgroundColor: swatchForPreset(presetDef).bg,
              borderColor: swatchForPreset(presetDef).border,
            }"
          >
            <div
              class="w-10 shrink-0 border-r p-2 flex flex-col justify-between"
              :style="{
                backgroundColor: swatchForPreset(presetDef).rail,
                borderColor: swatchForPreset(presetDef).border,
              }"
            >
              <span
                class="h-2.5 w-2.5 rounded-[2px]"
                :style="{ backgroundColor: swatchForPreset(presetDef).accent }"
              />
              <div class="space-y-1">
                <span
                  class="block h-1 w-full opacity-55"
                  :style="{ backgroundColor: swatchForPreset(presetDef).accent }"
                />
                <span class="block h-1 w-4/5 bg-white/25" />
              </div>
            </div>

            <div class="flex flex-1 items-center gap-2 p-2.5">
              <div
                class="flex h-full w-10 flex-col overflow-hidden border"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).card,
                  borderColor: swatchForPreset(presetDef).border,
                }"
              >
                <div class="flex-1" />
                <div
                  class="h-[2px] w-full"
                  :style="{ backgroundColor: swatchForPreset(presetDef).accent }"
                />
                <div
                  class="h-3.5 w-full border-t"
                  :style="{
                    backgroundColor: swatchForPreset(presetDef).obi,
                    borderColor: swatchForPreset(presetDef).border,
                  }"
                />
              </div>
              <div class="flex-1 space-y-1.5">
                <div
                  class="h-2 w-3/4 border"
                  :style="{
                    backgroundColor: swatchForPreset(presetDef).card,
                    borderColor: swatchForPreset(presetDef).border,
                  }"
                />
                <div
                  class="h-2 w-1/2"
                  :style="{ backgroundColor: swatchForPreset(presetDef).obi }"
                />
              </div>
            </div>
          </div>

          <div class="flex flex-1 flex-col justify-between gap-2 p-3">
            <div class="flex items-start justify-between gap-2">
              <div class="min-w-0">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-xs font-semibold text-fg">
                    {{ t(presetDef.nameKey) }}
                  </span>
                  <span
                    v-if="presetDef.isDefault"
                    class="border border-border bg-card px-1.5 py-0.5 font-mono text-[10px] text-muted rounded-chip"
                  >
                    {{ t('common.defaultBadge') }}
                  </span>
                </div>
                <p class="mt-1 text-[11px] leading-snug text-muted">
                  {{ t(presetDef.descKey) }}
                </p>
              </div>

              <span
                v-if="activePreset === presetDef.id"
                class="flex h-5 w-5 shrink-0 items-center justify-center bg-accent text-accent-fg rounded-chip"
                aria-hidden="true"
              >
                <Check class="h-3.5 w-3.5" />
              </span>
            </div>

            <div class="flex items-center gap-1.5 pt-1">
              <span
                class="h-3.5 w-3.5 border rounded-[1px]"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).rail,
                  borderColor: swatchForPreset(presetDef).border,
                }"
              />
              <span
                class="h-3.5 w-3.5 border rounded-[1px]"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).bg,
                  borderColor: swatchForPreset(presetDef).border,
                }"
              />
              <span
                class="h-3.5 w-3.5 border rounded-[1px]"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).obi,
                  borderColor: swatchForPreset(presetDef).border,
                }"
              />
              <span
                class="h-3.5 w-3.5 border rounded-[1px]"
                :style="{
                  backgroundColor: swatchForPreset(presetDef).accent,
                  borderColor: swatchForPreset(presetDef).border,
                }"
              />
            </div>
          </div>
        </button>
      </div>
    </div>
  </section>
</template>
