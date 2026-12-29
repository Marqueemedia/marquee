<script setup lang="ts">
/**
 * Cross-Seed webhook integration card rendered inside Download Handling settings.
 *
 * Updates `cross_seed_webhook_url` and `cross_seed_api_key` on `/api/v1/settings/automation`
 * while preserving all other automation settings fields.
 */
import { reactive, ref, watch } from 'vue';
import { Eye, EyeOff, Loader2, Save, Trash2, Webhook } from 'lucide-vue-next';
import {
  getAutomationSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  automation: AutomationSettingsDto | null;
}>();

const emit = defineEmits<{
  'update:automation': [value: AutomationSettingsDto];
  feedback: [message: string];
  error: [message: string];
}>();

const saving = ref(false);
const form = reactive({
  webhook_url: props.automation?.cross_seed_webhook_url ?? '',
  allow_insecure_tls: props.automation?.cross_seed_allow_insecure_tls ?? false,
  api_key: '',
  clear_api_key: false,
  show_api_key: false,
});

watch(
  () => props.automation,
  (auto) => {
    if (!auto) return;
    form.webhook_url = auto.cross_seed_webhook_url ?? '';
    form.allow_insecure_tls = auto.cross_seed_allow_insecure_tls ?? false;
    form.api_key = '';
    form.clear_api_key = false;
  },
);

async function saveCrossSeed(): Promise<void> {
  saving.value = true;
  try {
    const current = props.automation ?? (await getAutomationSettings());
    // Omit orphan hygiene fields so stale `props.automation` cannot overwrite them or trip AdminSession.
    const {
      orphan_scan_roots: _roots,
      min_orphan_age_hours: _minAge,
      orphan_health_threshold_gb: _threshold,
      ...baseWithoutOrphans
    } = current;
    const saved = await putAutomationSettings({
      ...baseWithoutOrphans,
      cross_seed_webhook_url: form.webhook_url.trim() || null,
      cross_seed_allow_insecure_tls: form.allow_insecure_tls,
      cross_seed_api_key: form.clear_api_key ? '' : form.api_key.trim() || null,
    });
    emit('update:automation', saved);
    form.webhook_url = saved.cross_seed_webhook_url ?? '';
    form.allow_insecure_tls = saved.cross_seed_allow_insecure_tls ?? false;
    form.api_key = '';
    form.clear_api_key = false;
    emit('feedback', 'Cross-Seed webhook settings saved.');
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to save Cross-Seed settings.',
    );
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <form
    class="border border-border bg-card rounded-ui overflow-hidden"
    @submit.prevent="saveCrossSeed"
  >
    <header class="flex items-center gap-2 border-b border-border bg-obi px-4 py-2.5">
      <Webhook class="h-3.5 w-3.5 text-accent" />
      <span class="micro-label">CROSS-SEED WEBHOOK INTEGRATION</span>
    </header>
    <div class="p-4 space-y-4">
      <p class="text-xs text-muted">
        Automatically notify your Cross-Seed instance when Marquee imports a release so it can search matching trackers
        without re-downloading.
      </p>

      <label class="block space-y-1">
        <span class="micro-label">Cross-Seed Webhook URL</span>
        <input
          v-model="form.webhook_url"
          type="url"
          class="field font-mono text-base sm:text-sm"
          placeholder="http://cross-seed:2468/api/webhook"
        />
      </label>

      <div class="space-y-1">
        <div class="flex items-center justify-between gap-2">
          <span class="micro-label">
            Cross-Seed API Key (optional)
            <span v-if="automation?.has_cross_seed_api_key && !form.clear_api_key" class="text-ok ml-1">
              (Configured)
            </span>
            <span v-else-if="form.clear_api_key" class="text-warn ml-1">(Will clear on save)</span>
          </span>
          <button
            v-if="automation?.has_cross_seed_api_key && !form.clear_api_key"
            type="button"
            class="text-xs font-mono text-err hover:underline inline-flex items-center gap-1"
            @click="form.clear_api_key = true; form.api_key = ''"
          >
            <Trash2 class="h-3 w-3" />
            <span>Clear saved key</span>
          </button>
        </div>
        <div class="relative">
          <input
            v-model="form.api_key"
            aria-label="Cross-Seed API key"
            :type="form.show_api_key ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="automation?.has_cross_seed_api_key ? '•••••••• (leave blank to keep)' : 'Enter X-Api-Key'"
            autocomplete="new-password"
            @input="form.clear_api_key = false"
          />
          <button
            type="button"
            class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
            :aria-label="form.show_api_key ? 'Hide API key' : 'Show API key'"
            @click="form.show_api_key = !form.show_api_key"
          >
            <EyeOff v-if="form.show_api_key" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </div>

      <label class="flex items-start gap-2.5 cursor-pointer">
        <input
          v-model="form.allow_insecure_tls"
          type="checkbox"
          class="mt-0.5 accent-[var(--accent)]"
        />
        <span class="text-xs text-muted">
          <span class="text-fg font-medium">Allow self-signed / insecure TLS certificates</span>
          — Skip TLS certificate verification when connecting to the Cross-Seed webhook over HTTPS on a trusted LAN.
        </span>
      </label>
    </div>
    <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
      <button type="submit" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Cross-Seed Settings</span>
      </button>
    </footer>
  </form>
</template>
