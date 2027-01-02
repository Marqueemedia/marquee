<script setup lang="ts">
/**
 * Initial instance onboarding and guided setup wizard view (`/setup`).
 *
 * Uses `useAuthStore`, `useShellStore`, and `useMetadataSettingsForm` to create the first
 * Admin account and optionally configure metadata providers, libraries, download clients,
 * indexers, and media servers. Public before initialization; re-entry requires `system.settings`.
 */
import { computed, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import { ArrowLeft, ArrowRight, Check, CheckCircle2, Loader2 } from 'lucide-vue-next';
import MarqueeLogo from '@/components/MarqueeLogo.vue';
import DownloadClientFormModal from '@/components/settings/DownloadClientFormModal.vue';
import IndexerFormModal from '@/components/settings/IndexerFormModal.vue';
import LibraryFormModal from '@/components/settings/LibraryFormModal.vue';
import MediaServerFormModal from '@/components/settings/MediaServerFormModal.vue';
import SetupAdminStep, { type WizardMode } from '@/components/setup/SetupAdminStep.vue';
import SetupMetadataStep from '@/components/setup/SetupMetadataStep.vue';
import SetupResourcesStep from '@/components/setup/SetupResourcesStep.vue';
import {
  listDownloadClients,
  listIndexers,
  testDownloadClient,
  testIndexer,
  type DownloadClientResponse,
  type DownloadClientType,
  type IndexerResponse,
} from '@/api/acquisition';
import {
  listMediaServers,
  testMediaServer,
  type MediaServerResponse,
  type MediaServerType,
} from '@/api/integrations';
import { listLibraries, scanAllLibraries, type LibraryResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { useMetadataSettingsForm } from '@/composables/useMetadataSettingsForm';
import { i18n } from '@/i18n';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

type WizardStep = 'metadata' | 'libraries' | 'downloads' | 'indexers' | 'media_servers' | 'finish';

const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const phase = ref<'welcome' | 'admin' | 'wizard'>(auth.isAuthenticated ? 'wizard' : 'welcome');
const wizardMode = ref<WizardMode>('full');
const adminError = ref('');
const creatingAdmin = ref(false);

const currentStep = ref<WizardStep>('metadata');
const stepFeedback = ref('');
const stepError = ref('');
const testingIds = ref<Set<string>>(new Set());
const scanningOnFinish = ref(false);

const metadata = useMetadataSettingsForm();

const libraries = ref<LibraryResponse[]>([]);
const profiles = ref<QualityProfileResponse[]>([]);
const clients = ref<DownloadClientResponse[]>([]);
const indexers = ref<IndexerResponse[]>([]);
const mediaServers = ref<MediaServerResponse[]>([]);

const libModalOpen = ref(false);
const libPreset = ref<{ name?: string; media_type?: MediaType; root_folder?: string } | null>(null);
const clientModalOpen = ref(false);
const clientInitialType = ref<DownloadClientType | null>(null);
const indexerModalOpen = ref(false);
const serverModalOpen = ref(false);
const serverInitialType = ref<MediaServerType | null>(null);

const steps = computed<Array<{ id: WizardStep; label: string }>>(() => {
  if (wizardMode.value === 'quick') {
    return [
      { id: 'metadata', label: 'Metadata' },
      { id: 'libraries', label: 'Libraries' },
      { id: 'finish', label: 'Finish' },
    ];
  }
  return [
    { id: 'metadata', label: 'Metadata' },
    { id: 'libraries', label: 'Libraries' },
    { id: 'downloads', label: 'Download Clients' },
    { id: 'indexers', label: 'Indexers' },
    { id: 'media_servers', label: 'Media Servers' },
    { id: 'finish', label: 'Finish' },
  ];
});

const currentStepIndex = computed(() => steps.value.findIndex((s) => s.id === currentStep.value));

function setTestingKey(key: string, active: boolean): void {
  const next = new Set(testingIds.value);
  if (active) next.add(key);
  else next.delete(key);
  testingIds.value = next;
}

async function loadWizardResources(): Promise<void> {
  const [libsRes, profsRes, clientsRes, idxRes, srvRes] = await Promise.allSettled([
    listLibraries(),
    listQualityProfiles(),
    listDownloadClients(),
    listIndexers(),
    listMediaServers(),
  ]);
  if (libsRes.status === 'fulfilled') libraries.value = libsRes.value;
  if (profsRes.status === 'fulfilled') profiles.value = profsRes.value;
  if (clientsRes.status === 'fulfilled') clients.value = clientsRes.value;
  if (idxRes.status === 'fulfilled') indexers.value = idxRes.value;
  if (srvRes.status === 'fulfilled') mediaServers.value = srvRes.value;
  await metadata.load();
}

async function submitAdmin(payload: { username: string; email: string | null; password: string }): Promise<void> {
  if (creatingAdmin.value) return;
  adminError.value = '';
  creatingAdmin.value = true;
  try {
    await auth.setup(payload);
    await shell.initShellTelemetry();
    if (!auth.isAuthenticated) {
      adminError.value = i18n.global.t('auth.login.sessionLost');
      return;
    }
    phase.value = 'wizard';
    currentStep.value = 'metadata';
    await router.replace('/setup?wizard=1');
    await loadWizardResources();
  } catch (err) {
    adminError.value = err instanceof ApiClientError ? err.message : 'Unable to create admin account.';
  } finally {
    creatingAdmin.value = false;
  }
}

function nextStep(): void {
  stepError.value = '';
  stepFeedback.value = '';
  const next = steps.value[currentStepIndex.value + 1];
  if (next) currentStep.value = next.id;
}

function prevStep(): void {
  stepError.value = '';
  stepFeedback.value = '';
  const prev = steps.value[currentStepIndex.value - 1];
  if (prev) currentStep.value = prev.id;
}

async function saveMetadataAndContinue(): Promise<void> {
  const ok = await metadata.save();
  if (ok) nextStep();
}

function openLibraryPreset(name: string, media_type: MediaType, root_folder?: string): void {
  libPreset.value = { name, media_type, ...(root_folder ? { root_folder } : {}) };
  libModalOpen.value = true;
}

function openClientPreset(type: DownloadClientType): void {
  clientInitialType.value = type;
  clientModalOpen.value = true;
}

function openServerPreset(type: MediaServerType): void {
  serverInitialType.value = type;
  serverModalOpen.value = true;
}

async function handleTestClient(c: DownloadClientResponse): Promise<void> {
  const key = `client-${c.id}`;
  if (testingIds.value.has(key)) return;
  setTestingKey(key, true);
  stepError.value = '';
  stepFeedback.value = '';
  try {
    const res = await testDownloadClient(String(c.id));
    stepFeedback.value = `Connected to "${c.name}" (${res.version || 'OK'}).`;
  } catch (err) {
    stepError.value = err instanceof ApiClientError ? err.message : `Test failed for "${c.name}".`;
  } finally {
    setTestingKey(key, false);
  }
}

async function handleTestIndexer(i: IndexerResponse): Promise<void> {
  const key = `idx-${i.id}`;
  if (testingIds.value.has(key)) return;
  setTestingKey(key, true);
  stepError.value = '';
  stepFeedback.value = '';
  try {
    const caps = await testIndexer(String(i.id));
    stepFeedback.value = `Indexer "${i.name}" OK (${caps.categories.length} categories).`;
  } catch (err) {
    stepError.value = err instanceof ApiClientError ? err.message : `Test failed for "${i.name}".`;
  } finally {
    setTestingKey(key, false);
  }
}

async function handleTestServer(s: MediaServerResponse): Promise<void> {
  const key = `srv-${s.id}`;
  if (testingIds.value.has(key)) return;
  setTestingKey(key, true);
  stepError.value = '';
  stepFeedback.value = '';
  try {
    const res = await testMediaServer(String(s.id));
    stepFeedback.value = `Connected to ${res.server_name} (${res.libraries.length} libraries).`;
  } catch (err) {
    stepError.value = err instanceof ApiClientError ? err.message : `Test failed for "${s.name}".`;
  } finally {
    setTestingKey(key, false);
  }
}

async function finishWizard(triggerScan: boolean): Promise<void> {
  if (triggerScan && libraries.value.length > 0 && !auth.readOnlyMode) {
    scanningOnFinish.value = true;
    try {
      await scanAllLibraries();
    } catch {
      // Non-fatal
    } finally {
      scanningOnFinish.value = false;
    }
  }
  await shell.refreshLibraries();
  await router.replace('/');
}

onMounted(() => {
  if (auth.isAuthenticated) {
    phase.value = 'wizard';
    void loadWizardResources();
  }
});
</script>

<template>
  <div class="flex min-h-dvh items-center justify-center bg-bg px-4 py-8 text-fg">
    <div class="w-full max-w-2xl border border-border-strong bg-card rounded-ui overflow-hidden">
      <header class="flex items-center justify-between gap-3 border-b border-border bg-rail px-5 py-4 text-rail-fg">
        <MarqueeLogo />
        <button
          v-if="phase === 'wizard'"
          type="button"
          class="font-mono text-xs text-rail-muted hover:text-rail-fg cursor-pointer"
          @click="finishWizard(false)"
        >
          Skip to Dashboard →
        </button>
      </header>

      <SetupAdminStep
        v-if="phase !== 'wizard'"
        v-model:wizard-mode="wizardMode"
        :phase="phase"
        :admin-error="adminError"
        :creating-admin="creatingAdmin"
        @proceed-to-admin="phase = 'admin'"
        @back-to-welcome="phase = 'welcome'"
        @submit-admin="submitAdmin"
      />

      <div v-else class="divide-y divide-border">
        <nav class="flex items-center gap-1 overflow-x-auto bg-obi px-4 py-2.5" aria-label="Setup steps">
          <button
            v-for="(s, idx) in steps"
            :key="s.id"
            type="button"
            class="inline-flex items-center gap-1.5 px-2.5 py-1 font-mono text-[11px] rounded-ui whitespace-nowrap cursor-pointer"
            :class="
              s.id === currentStep
                ? 'bg-card border border-border-strong text-fg font-semibold'
                : idx < currentStepIndex
                  ? 'text-ok'
                  : 'text-muted hover:text-fg'
            "
            @click="stepError = ''; stepFeedback = ''; currentStep = s.id"
          >
            <Check v-if="idx < currentStepIndex" class="h-3 w-3" />
            <span v-else>{{ idx + 1 }}.</span>
            <span>{{ s.label }}</span>
          </button>
        </nav>

        <div class="p-5 sm:p-6 space-y-4">
          <div
            v-if="stepFeedback || metadata.feedback.value"
            class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
            role="status"
          >
            <CheckCircle2 class="h-4 w-4 shrink-0" />
            <span>{{ stepFeedback || metadata.feedback.value }}</span>
          </div>
          <p v-if="stepError || metadata.error.value" class="alert alert-err" role="alert">
            {{ stepError || metadata.error.value }}
          </p>

          <SetupMetadataStep v-if="currentStep === 'metadata'" :metadata="metadata" />

          <SetupResourcesStep
            v-else
            :step="currentStep"
            :has-tmdb-key="metadata.hasTmdbKey.value"
            :tmdb-mode="metadata.tmdbMode.value"
            :tvdb-mode="metadata.tvdbMode.value"
            :libraries="libraries"
            :clients="clients"
            :indexers="indexers"
            :media-servers="mediaServers"
            :testing-ids="testingIds"
            @open-library-preset="openLibraryPreset"
            @open-client-preset="openClientPreset"
            @open-indexer-modal="indexerModalOpen = true"
            @open-server-preset="openServerPreset"
            @test-client="handleTestClient"
            @test-indexer="handleTestIndexer"
            @test-server="handleTestServer"
          />
        </div>

        <footer class="flex flex-wrap items-center justify-between gap-2 bg-obi px-5 py-3">
          <button
            type="button"
            class="btn"
            :disabled="currentStepIndex <= 0"
            @click="prevStep"
          >
            <ArrowLeft class="h-3.5 w-3.5" />
            <span>Back</span>
          </button>

          <div class="flex items-center gap-2">
            <template v-if="currentStep === 'metadata'">
              <button type="button" class="btn" @click="nextStep">Skip</button>
              <button
                type="button"
                class="btn btn-primary"
                :disabled="metadata.saving.value"
                @click="saveMetadataAndContinue"
              >
                <Loader2 v-if="metadata.saving.value" class="h-3.5 w-3.5 animate-spin" />
                <span>Save &amp; Continue</span>
              </button>
            </template>

            <template v-else-if="currentStep === 'finish'">
              <button
                v-if="libraries.length > 0 && !auth.readOnlyMode"
                type="button"
                class="btn"
                :disabled="scanningOnFinish"
                @click="finishWizard(true)"
              >
                <Loader2 v-if="scanningOnFinish" class="h-3.5 w-3.5 animate-spin" />
                <span>Scan Libraries &amp; Open Dashboard</span>
              </button>
              <button type="button" class="btn btn-primary" @click="finishWizard(false)">
                <span>Open Dashboard</span>
                <ArrowRight class="h-3.5 w-3.5" />
              </button>
            </template>

            <button v-else type="button" class="btn btn-primary" @click="nextStep">
              <span>Continue</span>
              <ArrowRight class="h-3.5 w-3.5" />
            </button>
          </div>
        </footer>
      </div>
    </div>

    <LibraryFormModal
      :open="libModalOpen"
      :profiles="profiles"
      :preset="libPreset"
      @close="libModalOpen = false"
      @saved="loadWizardResources()"
      @profiles-updated="loadWizardResources()"
    />
    <DownloadClientFormModal
      :open="clientModalOpen"
      :initial-type="clientInitialType"
      @close="clientModalOpen = false"
      @saved="loadWizardResources()"
    />
    <IndexerFormModal
      :open="indexerModalOpen"
      :download-clients="clients"
      @close="indexerModalOpen = false"
      @saved="loadWizardResources()"
    />
    <MediaServerFormModal
      :open="serverModalOpen"
      :initial-type="serverInitialType"
      @close="serverModalOpen = false"
      @saved="loadWizardResources()"
    />
  </div>
</template>
