<script setup lang="ts">
import { computed, ref } from 'vue';
import { useI18n } from 'vue-i18n';
import {
  ArchitecturalModal,
  CommandBar,
  ObiPosterPlate,
  PageTabs,
  SignalChainCard,
  SlideOverInspector,
  type LifecycleTone,
  type ObiVersionChip,
} from '@/components/primitives';
import { useAuthStore } from '@/stores/auth';

const { t } = useI18n();
const auth = useAuthStore();

interface PreviewItem {
  id: string;
  title: string;
  year: number;
  mediaType: string;
  status: LifecycleTone;
  progress?: string;
  versions: ObiVersionChip[];
  targets: Array<{
    label: string;
    profileName: string;
    status: LifecycleTone;
    statusLabel: string;
    sizeLabel: string;
    specs: string;
    releaseGroup: string;
    cfScore: number;
    cfCutoff: number;
  }>;
}

const PREVIEW_ITEMS: PreviewItem[] = [
  {
    id: 'dune2',
    title: 'Dune: Part Two',
    year: 2024,
    mediaType: 'MOVIE',
    status: 'ok',
    versions: [
      { label: '2160p DV', status: 'ok' },
      { label: '1080p', status: 'ok' },
    ],
    targets: [
      {
        label: '4K Remux',
        profileName: 'UHD Bluray + Remux (TRaSH)',
        status: 'ok',
        statusLabel: 'Cutoff Met',
        sizeLabel: '78.4 GB',
        specs: '2160p · HEVC 10b · DV HDR10 · TrueHD Atmos 7.1',
        releaseGroup: 'FraMeSToR',
        cfScore: 2450,
        cfCutoff: 1800,
      },
      {
        label: '1080p Stream',
        profileName: 'HD-1080p WEB',
        status: 'ok',
        statusLabel: 'Cutoff Met',
        sizeLabel: '12.1 GB',
        specs: '1080p · x264 · DD+ 5.1',
        releaseGroup: 'DON',
        cfScore: 1120,
        cfCutoff: 1000,
      },
    ],
  },
  {
    id: 'br2049',
    title: 'Blade Runner 2049',
    year: 2017,
    mediaType: 'MOVIE',
    status: 'warn',
    versions: [{ label: '2160p HDR', status: 'warn' }],
    targets: [
      {
        label: '4K Remux',
        profileName: 'UHD Bluray + Remux (TRaSH)',
        status: 'warn',
        statusLabel: 'Upgrade',
        sizeLabel: '24.6 GB',
        specs: '2160p · HEVC 10b · DTS-HD MA 7.1',
        releaseGroup: 'SPARKS',
        cfScore: 920,
        cfCutoff: 1800,
      },
    ],
  },
  {
    id: 'andor',
    title: 'Andor',
    year: 2022,
    mediaType: 'TV',
    status: 'err',
    progress: '18/24',
    versions: [{ label: '2160p DV', status: 'err' }],
    targets: [
      {
        label: '2160p WEB-DL',
        profileName: 'UHD WEB-DL',
        status: 'err',
        statusLabel: 'Missing (6)',
        sizeLabel: '52.0 GB',
        specs: '2160p · HEVC · DV · DD+ Atmos',
        releaseGroup: 'NTb',
        cfScore: 1410,
        cfCutoff: 1200,
      },
    ],
  },
];

const previewTab = ref<'all' | 'upgrades' | 'missing'>('all');
const previewSelectionMode = ref(false);
const previewCheckedIds = ref<string[]>(['dune2']);
const inspectorOpen = ref(false);
const selectedPreviewId = ref<string>('dune2');
const modalOpen = ref(false);

const previewTabs = computed(() => [
  { id: 'all', label: t('appearance.preview.tabs.all'), count: PREVIEW_ITEMS.length },
  { id: 'upgrades', label: t('appearance.preview.tabs.upgrades'), count: 1, tone: 'warn' as const },
  { id: 'missing', label: t('appearance.preview.tabs.missing'), count: 1, tone: 'err' as const },
]);

const filteredPreviewItems = computed(() => {
  if (previewTab.value === 'upgrades') {
    return PREVIEW_ITEMS.filter((item) => item.status === 'warn');
  }
  if (previewTab.value === 'missing') {
    return PREVIEW_ITEMS.filter((item) => item.status === 'err');
  }
  return PREVIEW_ITEMS;
});

const activePreviewItem = computed(
  () => PREVIEW_ITEMS.find((i) => i.id === selectedPreviewId.value) ?? PREVIEW_ITEMS[0],
);

function selectPreviewItem(id: string): void {
  selectedPreviewId.value = id;
  inspectorOpen.value = true;
}

function togglePreviewChecked(id: string): void {
  if (previewCheckedIds.value.includes(id)) {
    previewCheckedIds.value = previewCheckedIds.value.filter((x) => x !== id);
  } else {
    previewCheckedIds.value = [...previewCheckedIds.value, id];
  }
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label">{{ t('appearance.preview.title') }}</span>
      <div class="flex flex-wrap items-center gap-2">
        <button
          v-if="auth.demoPreview"
          type="button"
          class="h-10 sm:h-8 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:bg-obi rounded-ui cursor-pointer"
          @click="auth.toggleDemoReadOnly()"
        >
          {{ t('appearance.preview.toggleReadOnly') }}
        </button>
        <button
          type="button"
          class="h-10 sm:h-8 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:bg-obi rounded-ui cursor-pointer"
          @click="previewSelectionMode = !previewSelectionMode"
        >
          {{ t('appearance.preview.selectMode') }}
        </button>
        <button
          type="button"
          class="h-10 sm:h-8 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
          @click="modalOpen = true"
        >
          {{ t('appearance.preview.openModal') }}
        </button>
      </div>
    </header>

    <div class="p-4 space-y-4">
      <p class="text-xs text-muted">
        {{ t('appearance.preview.description') }}
      </p>

      <CommandBar
        :metrics="[
          { label: `${filteredPreviewItems.length} TITLES`, tone: 'ok' },
          { label: '229.3 GB' },
        ]"
        :show-secondary-toggle="true"
        :secondary-filter-count="previewSelectionMode ? previewCheckedIds.length : 0"
      >
        <template #filters>
          <PageTabs v-model="previewTab" :tabs="previewTabs" aria-label="Preview filter tabs" />
        </template>
        <template #secondary>
          <div class="text-xs text-muted font-mono">
            {{ t('appearance.preview.inspectorSubtitle') }}
          </div>
        </template>
      </CommandBar>

      <div class="grid grid-cols-1 gap-5 xl:grid-cols-12 items-start">
        <div class="xl:col-span-7 grid grid-cols-2 sm:grid-cols-3 gap-3.5">
          <ObiPosterPlate
            v-for="item in filteredPreviewItems"
            :key="item.id"
            :title="item.title"
            :year="item.year"
            :media-type="item.mediaType"
            :status="item.status"
            :progress="item.progress"
            :versions="item.versions"
            :selectable="previewSelectionMode"
            :checked="previewCheckedIds.includes(item.id)"
            :selected="inspectorOpen && selectedPreviewId === item.id"
            @select="selectPreviewItem(item.id)"
            @toggle-check="togglePreviewChecked(item.id)"
          />
        </div>

        <div class="xl:col-span-5 space-y-2.5">
          <div class="micro-label">
            {{ t('appearance.preview.inspectorTitle') }} — {{ activePreviewItem.title }}
          </div>
          <SignalChainCard
            v-for="target in activePreviewItem.targets"
            :key="target.label"
            :label="target.label"
            :profile-name="target.profileName"
            :status="target.status"
            :status-label="target.statusLabel"
            :size-label="target.sizeLabel"
            :specs="target.specs"
            :release-group="target.releaseGroup"
            :cf-score="target.cfScore"
            :cf-cutoff="target.cfCutoff"
          />
        </div>
      </div>
    </div>

    <SlideOverInspector
      :open="inspectorOpen"
      :title="activePreviewItem.title"
      :subtitle="`${activePreviewItem.mediaType} · ${activePreviewItem.year}`"
      mode="overlay"
      @close="inspectorOpen = false"
    >
      <div class="space-y-3">
        <SignalChainCard
          v-for="target in activePreviewItem.targets"
          :key="`drawer-${target.label}`"
          :label="target.label"
          :profile-name="target.profileName"
          :status="target.status"
          :status-label="target.statusLabel"
          :size-label="target.sizeLabel"
          :specs="target.specs"
          :release-group="target.releaseGroup"
          :cf-score="target.cfScore"
          :cf-cutoff="target.cfCutoff"
        />
      </div>
    </SlideOverInspector>

    <ArchitecturalModal
      :open="modalOpen"
      :title="t('appearance.preview.modalTitle')"
      :subtitle="t('appearance.preview.modalSubtitle')"
      @close="modalOpen = false"
    >
      <p class="text-sm text-fg leading-relaxed">
        {{ t('appearance.preview.modalBody') }}
      </p>
      <template #footer>
        <button
          type="button"
          class="h-10 sm:h-8 border border-border bg-card px-3 text-xs font-medium text-fg hover:bg-obi rounded-ui cursor-pointer"
          @click="modalOpen = false"
        >
          {{ t('common.cancel') }}
        </button>
        <button
          type="button"
          class="h-10 sm:h-8 bg-accent px-3.5 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
          @click="modalOpen = false"
        >
          {{ t('common.save') }}
        </button>
      </template>
    </ArchitecturalModal>
  </section>
</template>
