<script setup lang="ts">
import { computed, nextTick } from 'vue';
import type { ComponentPublicInstance } from 'vue';
import { RotateCcw } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import AppearancePrimitivesPreview from '@/components/account/AppearancePrimitivesPreview.vue';
import ThemePresetsCard from '@/components/account/ThemePresetsCard.vue';
import { SUPPORTED_LOCALES, resolveAutoLocale } from '@/i18n';
import { type ColorMode, CORNER_RADII } from '@/lib/themes';
import { useAppearanceStore } from '@/stores/appearance';
import { useAuthStore } from '@/stores/auth';

const { t } = useI18n();
const appearance = useAppearanceStore();
const auth = useAuthStore();

const canPersist = computed(() => auth.isAuthenticated && !auth.demoPreview);
const autoLocaleCode = computed(() => resolveAutoLocale().toUpperCase());

const colorModeOptions: Array<{ id: ColorMode; labelKey: string }> = [
  { id: 'dark', labelKey: 'appearance.colorMode.modes.dark' },
  { id: 'light', labelKey: 'appearance.colorMode.modes.light' },
  { id: 'system', labelKey: 'appearance.colorMode.modes.system' },
];

const colorModeButtonRefs = new Map<ColorMode, HTMLButtonElement>();
const radiusButtonRefs = new Map<string, HTMLButtonElement>();

function setButtonRef<T extends string>(
  map: Map<T, HTMLButtonElement>,
  id: T,
  el: Element | ComponentPublicInstance | null,
): void {
  if (el instanceof HTMLButtonElement) {
    map.set(id, el);
  } else {
    map.delete(id);
  }
}

function handleColorModeKeydown(event: KeyboardEvent, index: number): void {
  let nextIndex = -1;
  if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
    nextIndex = (index + 1) % colorModeOptions.length;
  } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
    nextIndex = (index - 1 + colorModeOptions.length) % colorModeOptions.length;
  } else if (event.key === 'Home') {
    nextIndex = 0;
  } else if (event.key === 'End') {
    nextIndex = colorModeOptions.length - 1;
  }
  if (nextIndex < 0) return;
  const next = colorModeOptions[nextIndex];
  if (!next) return;
  event.preventDefault();
  appearance.setColorMode(next.id, canPersist.value);
  void nextTick(() => colorModeButtonRefs.get(next.id)?.focus());
}

function handleRadiusKeydown(event: KeyboardEvent, index: number): void {
  let nextIndex = -1;
  if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
    nextIndex = (index + 1) % CORNER_RADII.length;
  } else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
    nextIndex = (index - 1 + CORNER_RADII.length) % CORNER_RADII.length;
  } else if (event.key === 'Home') {
    nextIndex = 0;
  } else if (event.key === 'End') {
    nextIndex = CORNER_RADII.length - 1;
  }
  if (nextIndex < 0) return;
  const next = CORNER_RADII[nextIndex];
  if (!next) return;
  event.preventDefault();
  appearance.setRadius(next.id, canPersist.value);
  void nextTick(() => radiusButtonRefs.get(next.id)?.focus());
}
</script>

<template>
  <div class="mx-auto max-w-5xl space-y-6">
    <div class="flex flex-col gap-3 border-b border-border pb-4 sm:flex-row sm:items-center sm:justify-between">
      <p class="text-sm text-muted max-w-2xl">
        {{ t('appearance.subtitle') }}
      </p>

      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <span class="border border-border bg-obi px-2 py-1 font-mono text-[11px] text-muted rounded-ui">
          {{
            appearance.saving
              ? t('appearance.syncStatus.saving')
              : appearance.lastSyncState === 'synced'
                ? t('appearance.syncStatus.syncedAccount')
                : t('appearance.syncStatus.savedLocal')
          }}
        </span>

        <button
          type="button"
          class="inline-flex h-10 sm:h-8 items-center gap-1.5 border border-border bg-card px-3 text-xs font-medium text-fg hover:bg-obi hover:border-border-strong rounded-ui cursor-pointer"
          @click="appearance.resetDefaults(canPersist)"
        >
          <RotateCcw class="h-3.5 w-3.5 text-muted" />
          <span>{{ t('common.resetDefaults') }}</span>
        </button>
      </div>
    </div>

    <!-- Language & Color Mode Row -->
    <div class="grid grid-cols-1 gap-5 lg:grid-cols-2">
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">{{ t('appearance.language.title') }}</span>
          <span class="font-mono text-[11px] text-muted">
            {{ t('appearance.language.activeLabel', { locale: appearance.activeLocale.toUpperCase() }) }}
          </span>
        </header>

        <div class="p-4 space-y-3">
          <p class="text-xs text-muted">
            {{ t('appearance.language.description') }}
          </p>

          <div>
            <label
              for="appearance-locale-select"
              class="block text-xs font-medium text-fg mb-1.5"
            >
              {{ t('appearance.language.label') }}
            </label>
            <select
              id="appearance-locale-select"
              :value="appearance.locale"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-3 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none"
              @change="appearance.setLocale(($event.target as HTMLSelectElement).value, canPersist)"
            >
              <option value="auto">
                {{ t('appearance.language.autoOption', { locale: autoLocaleCode }) }}
              </option>
              <option
                v-for="loc in SUPPORTED_LOCALES"
                :key="loc.code"
                :value="loc.code"
              >
                {{ loc.label }} ({{ loc.code.toUpperCase() }})
              </option>
            </select>
          </div>
        </div>
      </section>

      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">{{ t('appearance.colorMode.title') }}</span>
          <span class="font-mono text-[11px] uppercase text-muted">
            {{
              t('appearance.colorMode.resolvedNote', {
                mode: t(`appearance.colorMode.modes.${appearance.resolvedMode}`),
              })
            }}
          </span>
        </header>

        <div class="p-4 space-y-3">
          <p class="text-xs text-muted">
            {{ t('appearance.colorMode.description') }}
          </p>

          <div
            role="radiogroup"
            :aria-label="t('appearance.colorMode.title')"
            class="grid grid-cols-3 border border-border bg-bg p-0.5 rounded-ui"
          >
            <button
              v-for="(modeOpt, index) in colorModeOptions"
              :key="modeOpt.id"
              :ref="(el) => setButtonRef(colorModeButtonRefs, modeOpt.id, el)"
              type="button"
              role="radio"
              :tabindex="appearance.colorMode === modeOpt.id ? 0 : -1"
              :aria-checked="appearance.colorMode === modeOpt.id"
              class="min-h-[40px] sm:min-h-[34px] px-3 text-xs font-medium rounded-chip transition-colors cursor-pointer"
              :class="
                appearance.colorMode === modeOpt.id
                  ? 'bg-accent text-accent-fg font-semibold'
                  : 'text-muted hover:text-fg hover:bg-obi'
              "
              @click="appearance.setColorMode(modeOpt.id, canPersist)"
              @keydown="handleColorModeKeydown($event, index)"
            >
              {{ t(modeOpt.labelKey) }}
            </button>
          </div>
        </div>
      </section>
    </div>

    <ThemePresetsCard
      :active-preset="appearance.preset"
      :resolved-mode="appearance.resolvedMode"
      @select="(id) => appearance.setPreset(id, canPersist)"
    />

    <!-- Corner Geometry -->
    <section class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="flex items-center justify-between border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">{{ t('appearance.radius.title') }}</span>
        <span class="font-mono text-[11px] uppercase text-muted">{{ appearance.radius }}</span>
      </header>

      <div class="p-4 space-y-3">
        <p class="text-xs text-muted">
          {{ t('appearance.radius.description') }}
        </p>

        <div
          role="radiogroup"
          :aria-label="t('appearance.radius.title')"
          class="grid grid-cols-1 sm:grid-cols-3 gap-2"
        >
          <button
            v-for="(rad, index) in CORNER_RADII"
            :key="rad.id"
            :ref="(el) => setButtonRef(radiusButtonRefs, rad.id, el)"
            type="button"
            role="radio"
            :tabindex="appearance.radius === rad.id ? 0 : -1"
            :data-radius-option="rad.id"
            :aria-checked="appearance.radius === rad.id"
            class="flex min-h-[44px] items-center justify-between border px-3 py-2 text-xs transition-colors rounded-ui cursor-pointer"
            :class="
              appearance.radius === rad.id
                ? 'border-accent bg-obi text-fg font-semibold'
                : 'border-border bg-bg text-muted hover:border-border-strong hover:text-fg'
            "
            @click="appearance.setRadius(rad.id, canPersist)"
            @keydown="handleRadiusKeydown($event, index)"
          >
            <span>{{ t(rad.labelKey) }}</span>
            <span class="font-mono text-[11px] tabular-nums">{{ t(rad.valueKey) }}</span>
          </button>
        </div>
      </div>
    </section>

    <AppearancePrimitivesPreview />
  </div>
</template>
