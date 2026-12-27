<script setup lang="ts">
/**
 * Account appearance preferences view (`/account/appearance`).
 *
 * Manages theme preset, color mode, corner radius, and UI locale via `useAppearanceStore`
 * and `useAuthStore`. Accessible to any authenticated user (persists locally in demo mode).
 */
import { computed, nextTick, ref } from 'vue';
import type { ComponentPublicInstance } from 'vue';
import { Check, Globe, Monitor, Moon, RotateCcw, Sun } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import ThemePresetsCard from '@/components/account/ThemePresetsCard.vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import { SUPPORTED_LOCALES, resolveAutoLocale } from '@/i18n';
import { type ColorMode, CORNER_RADII } from '@/lib/themes';
import { useAppearanceStore } from '@/stores/appearance';
import { useAuthStore } from '@/stores/auth';

const { t } = useI18n();
const appearance = useAppearanceStore();
const auth = useAuthStore();

const canPersist = computed(() => auth.isAuthenticated && !auth.demoPreview);
const autoLocaleCode = computed(() => resolveAutoLocale().toUpperCase());
const resetConfirmOpen = ref(false);

const activeLocaleLabel = computed(() => {
  const found = SUPPORTED_LOCALES.find((l) => l.code === appearance.activeLocale);
  return found ? found.label : appearance.activeLocale.toUpperCase();
});

function confirmResetDefaults(): void {
  resetConfirmOpen.value = false;
  void appearance.resetDefaults(canPersist.value);
}

const colorModeOptions: Array<{
  id: ColorMode;
  labelKey: string;
  descKey: string;
  icon: typeof Moon;
}> = [
  {
    id: 'dark',
    labelKey: 'appearance.colorMode.modes.dark',
    descKey: 'appearance.colorMode.descriptions.dark',
    icon: Moon,
  },
  {
    id: 'light',
    labelKey: 'appearance.colorMode.modes.light',
    descKey: 'appearance.colorMode.descriptions.light',
    icon: Sun,
  },
  {
    id: 'system',
    labelKey: 'appearance.colorMode.modes.system',
    descKey: 'appearance.colorMode.descriptions.system',
    icon: Monitor,
  },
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
  <div class="space-y-6 min-w-0">
    <!-- Language -->
    <section class="plate">
      <header class="plate-header flex-col items-start gap-1 sm:flex-row sm:items-center">
        <div>
          <h2 class="flex items-center gap-2 text-base font-semibold tracking-tight text-fg">
            <Globe class="h-4 w-4 text-accent" aria-hidden="true" />
            <span>{{ t('appearance.language.title') }}</span>
          </h2>
          <p class="text-xs text-muted mt-0.5">
            {{ t('appearance.language.description') }}
          </p>
        </div>
        <span class="chip font-mono text-[11px] text-muted">
          {{
            appearance.saving
              ? t('appearance.syncStatus.saving')
              : appearance.lastSyncState === 'synced'
                ? t('appearance.syncStatus.syncedAccount')
                : t('appearance.syncStatus.savedLocal')
          }}
        </span>
      </header>

      <div class="plate-body space-y-3">
        <div class="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
          <div class="min-w-0 flex-1 space-y-1.5 sm:max-w-xs">
            <label for="appearance-locale-select" class="field-label">
              {{ t('appearance.language.label') }}
            </label>
            <select
              id="appearance-locale-select"
              :value="appearance.locale"
              class="field-select"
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
          <div class="flex items-center gap-2 text-xs text-muted">
            <span class="rounded-full border border-border bg-bg px-2.5 py-0.5 text-xs font-medium text-fg">
              {{ t('appearance.language.activeLabel', { locale: activeLocaleLabel }) }}
            </span>
          </div>
        </div>
      </div>
    </section>

    <!-- Color Mode -->
    <section class="plate">
      <header class="plate-header flex-col items-start gap-3 sm:flex-row sm:items-center">
        <div>
          <h2 class="text-base font-semibold tracking-tight text-fg">
            {{ t('appearance.colorMode.title') }}
          </h2>
          <p class="text-xs text-muted mt-0.5">
            {{ t('appearance.colorMode.description') }}
          </p>
        </div>
        <button
          type="button"
          class="btn btn-sm"
          @click="resetConfirmOpen = true"
        >
          <RotateCcw class="h-3.5 w-3.5 text-muted" />
          <span>{{ t('common.resetDefaults') }}</span>
        </button>
      </header>

      <div class="plate-body">
        <div
          role="radiogroup"
          :aria-label="t('appearance.colorMode.title')"
          class="grid gap-3 sm:grid-cols-3"
        >
          <button
            v-for="(modeOpt, index) in colorModeOptions"
            :key="modeOpt.id"
            :ref="(el) => setButtonRef(colorModeButtonRefs, modeOpt.id, el)"
            type="button"
            role="radio"
            :tabindex="appearance.colorMode === modeOpt.id ? 0 : -1"
            :aria-checked="appearance.colorMode === modeOpt.id"
            class="flex cursor-pointer flex-col items-start gap-2 rounded-lg border p-3.5 text-left transition-colors"
            :class="
              appearance.colorMode === modeOpt.id
                ? 'border-accent bg-obi/80 ring-1 ring-accent'
                : 'border-border bg-bg/50 hover:bg-obi/50 hover:border-border-strong'
            "
            @click="appearance.setColorMode(modeOpt.id, canPersist)"
            @keydown="handleColorModeKeydown($event, index)"
          >
            <div class="flex w-full items-center justify-between">
              <div class="flex items-center gap-2">
                <component :is="modeOpt.icon" class="h-4 w-4 text-accent" />
                <span class="text-sm font-medium text-fg">{{ t(modeOpt.labelKey) }}</span>
              </div>
              <Check v-if="appearance.colorMode === modeOpt.id" class="h-4 w-4 text-accent" />
            </div>
            <p class="text-xs text-muted">{{ t(modeOpt.descKey) }}</p>
          </button>
        </div>
      </div>
    </section>

    <!-- Color Theme Presets -->
    <ThemePresetsCard
      :active-preset="appearance.preset"
      :resolved-mode="appearance.resolvedMode"
      @select="(id) => appearance.setPreset(id, canPersist)"
    />

    <!-- Corner Radius -->
    <section class="plate">
      <header class="plate-header">
        <div>
          <h2 class="text-base font-semibold tracking-tight text-fg">
            {{ t('appearance.radius.title') }}
          </h2>
          <p class="text-xs text-muted mt-0.5">
            {{ t('appearance.radius.description') }}
          </p>
        </div>
      </header>

      <div class="plate-body">
        <div
          role="radiogroup"
          :aria-label="t('appearance.radius.title')"
          class="grid grid-cols-2 gap-3 sm:grid-cols-4"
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
            class="flex cursor-pointer items-center justify-between gap-3 rounded-lg border p-3 text-left transition-colors"
            :class="
              appearance.radius === rad.id
                ? 'border-accent bg-obi/80 ring-1 ring-accent'
                : 'border-border bg-bg/50 hover:bg-obi/50 hover:border-border-strong'
            "
            @click="appearance.setRadius(rad.id, canPersist)"
            @keydown="handleRadiusKeydown($event, index)"
          >
            <div class="flex items-center gap-2.5">
              <div
                class="h-6 w-6 border-2 border-accent bg-accent-soft shrink-0"
                :style="{ borderRadius: rad.cssValue }"
                aria-hidden="true"
              />
              <div>
                <p class="text-sm font-medium text-fg">{{ t(rad.labelKey) }}</p>
                <p class="font-mono text-[11px] tabular-nums text-muted">{{ t(rad.valueKey) }}</p>
              </div>
            </div>
            <Check v-if="appearance.radius === rad.id" class="h-4 w-4 shrink-0 text-accent" />
          </button>
        </div>
      </div>
    </section>

    <!-- Live Preview (v1 style) -->
    <section class="plate">
      <header class="plate-header">
        <div>
          <h2 class="text-base font-semibold tracking-tight text-fg">
            {{ t('appearance.preview.title') }}
          </h2>
          <p class="text-xs text-muted mt-0.5">
            {{ t('appearance.preview.description') }}
          </p>
        </div>
      </header>

      <div class="plate-body space-y-4">
        <div class="flex flex-wrap items-center gap-2">
          <button type="button" class="btn btn-sm btn-primary">
            {{ t('appearance.preview.primaryBtn') }}
          </button>
          <button type="button" class="btn btn-sm bg-obi border-border text-fg">
            {{ t('appearance.preview.secondaryBtn') }}
          </button>
          <button type="button" class="btn btn-sm">
            {{ t('appearance.preview.outlineBtn') }}
          </button>
          <button type="button" class="btn btn-sm btn-danger">
            {{ t('common.delete') }}
          </button>
          <span class="chip bg-accent text-accent-fg">
            {{ t('appearance.preview.badgeRemux') }}
          </span>
          <span class="chip">
            {{ t('appearance.preview.badgeDv') }}
          </span>
          <span class="chip border border-border bg-transparent text-fg">
            {{ t('appearance.preview.badgeMonitored') }}
          </span>
        </div>

        <div class="flex flex-wrap items-center gap-3">
          <input
            type="text"
            :aria-label="t('appearance.preview.searchPlaceholder')" :placeholder="t('appearance.preview.searchPlaceholder')"
            class="field-input max-w-xs"
            readonly
          />
          <div class="flex items-center gap-2 rounded-lg border border-border bg-bg px-3 py-2 text-xs">
            <span class="h-2.5 w-2.5 rounded-full bg-accent" />
            <span class="font-medium text-fg">{{ t('appearance.preview.activeAccent') }}</span>
            <span class="text-muted">
              · {{ t(`appearance.colorMode.modes.${appearance.resolvedMode}`) }}
            </span>
          </div>
        </div>
      </div>
    </section>

    <ConfirmModal
      :open="resetConfirmOpen"
      :title="t('appearance.resetConfirm.title')"
      :message="t('appearance.resetConfirm.message')"
      :confirm-label="t('appearance.resetConfirm.confirm')"
      :cancel-label="t('common.cancel')"
      danger
      @close="resetConfirmOpen = false"
      @confirm="confirmResetDefaults"
    />
  </div>
</template>
