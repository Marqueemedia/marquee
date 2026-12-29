<script setup lang="ts">
/**
 * SeaDex anime release-group scoring sync configuration card.
 */
import { Loader2, Save, Sparkles } from 'lucide-vue-next';
import { onMounted, reactive, ref } from 'vue';
import {
  getAutomationSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';

const emit = defineEmits<{
  notify: [message: string];
  error: [message: string];
}>();

const automationBase = ref<AutomationSettingsDto | null>(null);
const saving = ref(false);
const form = reactive({
  bad_groups_enabled: true,
  seadex_enabled: true,
  seadex_best_bonus: 3000,
  seadex_preferred_bonus: 1500,
});

async function load(): Promise<void> {
  try {
    const auto = await getAutomationSettings();
    automationBase.value = auto;
    form.bad_groups_enabled = auto.bad_groups_enabled;
    form.seadex_enabled = auto.seadex_enabled;
    form.seadex_best_bonus = auto.seadex_best_bonus;
    form.seadex_preferred_bonus = auto.seadex_preferred_bonus;
  } catch {
    // Non-fatal
  }
}

async function save(): Promise<void> {
  saving.value = true;
  try {
    const current = automationBase.value ?? (await getAutomationSettings());
    const saved = await putAutomationSettings({
      ...current,
      bad_groups_enabled: form.bad_groups_enabled,
      seadex_enabled: form.seadex_enabled,
      seadex_best_bonus: toFiniteInt(form.seadex_best_bonus, 3000),
      seadex_preferred_bonus: toFiniteInt(form.seadex_preferred_bonus, 1500),
      cross_seed_api_key: null,
    });
    automationBase.value = saved;
    emit('notify', 'SeaDex & release filtering settings saved.');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to save scoring settings.');
  } finally {
    saving.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <form class="plate" @submit.prevent="save">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <Sparkles class="h-3.5 w-3.5 text-accent" />
        <span class="micro-label">SEADEX ANIME SCORING &amp; RELEASE FILTERING</span>
      </div>
      <button type="submit" class="btn btn-sm btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Scoring</span>
      </button>
    </div>
    <div class="plate-body space-y-3 text-xs">
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">SeaDex Best Bonus</span>
          <input
            v-model.number="form.seadex_best_bonus"
            type="number"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">SeaDex Alt Bonus</span>
          <input
            v-model.number="form.seadex_preferred_bonus"
            type="number"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
      </div>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-1">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.seadex_enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Enable SeaDex anime release scoring</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.bad_groups_enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Enable Community Bad Groups filter</span>
        </label>
      </div>
    </div>
  </form>
</template>
