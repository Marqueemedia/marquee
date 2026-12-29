<script setup lang="ts">
/**
 * Horizontal "Leaving Soon" shelf rendered on Dashboard and Discover views.
 *
 * Fetches active retention grace-window candidates from `GET /api/v1/retention/leaving-soon`
 * and hides cleanly when empty. Displays countdown badges, reclaimable size, and a TV-remote
 * rescue hint; gates the 1-click "Keep Permanently" action on `library.manage || requests.manage`.
 */
import { computed, onMounted, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { Clock, Film, ShieldCheck, Tv } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import {
  keepLeavingSoonItem,
  listLeavingSoon,
  type LeavingSoonItemResponse,
} from '@/api/retention';
import { errorMessage } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

const { t } = useI18n();
const auth = useAuthStore();
const toasts = useToastStore();

const items = ref<LeavingSoonItemResponse[]>([]);
const loading = ref(false);
const keepingId = ref<number | null>(null);

const canKeep = computed(
  () =>
    auth.canWrite &&
    (auth.hasPermission('library.manage') || auth.hasPermission('requests.manage')),
);

async function load(): Promise<void> {
  if (!auth.hasPermission('library.view')) return;
  loading.value = true;
  try {
    items.value = await listLeavingSoon();
  } catch {
    items.value = [];
  } finally {
    loading.value = false;
  }
}

async function handleKeep(item: LeavingSoonItemResponse): Promise<void> {
  keepingId.value = item.id;
  try {
    await keepLeavingSoonItem(item.id);
    items.value = items.value.filter((c) => c.version_target_id !== item.version_target_id);
    toasts.success(t('retention.leavingSoon.keptToast'));
  } catch (err) {
    toasts.error('Keep failed', errorMessage(err, 'Could not tag item to keep.'));
  } finally {
    keepingId.value = null;
  }
}

function countdownLabel(item: LeavingSoonItemResponse): string {
  if (item.state === 'awaiting_downgrade_import') {
    return t('retention.leavingSoon.awaitingDowngrade');
  }
  if (item.days_remaining <= 0) {
    return t('retention.leavingSoon.dueNow');
  }
  return t('retention.leavingSoon.leavesIn', { days: item.days_remaining });
}

onMounted(() => {
  void load();
});
</script>

<template>
  <section
    v-if="!loading && items.length > 0"
    data-leaving-soon-shelf
    class="border border-border bg-card rounded-ui overflow-hidden min-w-0"
  >
    <div
      class="border-b border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
    >
      <div class="flex items-center gap-2 min-w-0">
        <Clock class="h-3.5 w-3.5 text-warn shrink-0" />
        <h2 class="micro-label text-fg">{{ t('retention.leavingSoon.title') }}</h2>
        <span class="font-mono text-[11px] text-muted tabular-nums">{{ items.length }}</span>
      </div>
      <span class="text-[11px] text-muted">{{ t('retention.leavingSoon.rescueHint') }}</span>
    </div>

    <div class="flex gap-3 overflow-x-auto p-3 sm:p-4">
      <article
        v-for="item in items"
        :key="item.id"
        data-leaving-soon-card
        class="w-[148px] sm:w-[164px] shrink-0 flex flex-col gap-2"
      >
        <RouterLink
          :to="`/media/${item.media_item_id}`"
          class="relative block aspect-[2/3] w-full overflow-hidden rounded-ui border border-border bg-bg"
        >
          <img
            v-if="item.poster_url"
            :src="item.poster_url"
            :alt="item.title"
            class="h-full w-full object-cover"
            loading="lazy"
          />
          <div v-else class="flex h-full w-full items-center justify-center text-muted">
            <Film v-if="item.media_type === 'movie'" class="h-8 w-8" />
            <Tv v-else class="h-8 w-8" />
          </div>
          <span
            class="absolute top-1.5 left-1.5 rounded-chip px-2 py-0.5 font-mono text-[10px] font-semibold"
            :class="
              item.state === 'awaiting_downgrade_import'
                ? 'bg-accent text-accent-fg'
                : 'bg-warn text-bg'
            "
          >
            {{ countdownLabel(item) }}
          </span>
        </RouterLink>

        <div class="min-w-0 space-y-0.5">
          <RouterLink
            :to="`/media/${item.media_item_id}`"
            class="block truncate text-xs font-medium text-fg hover:underline"
          >
            {{ item.title }}
          </RouterLink>
          <p class="font-mono text-[10px] text-muted tabular-nums">
            <span v-if="item.year">{{ item.year }} · </span>{{ formatBytes(item.reclaimable_bytes) }}
          </p>
        </div>

        <button
          v-if="canKeep"
          type="button"
          data-keep-permanently
          class="inline-flex h-8 w-full items-center justify-center gap-1 rounded-ui border border-border bg-bg px-2 text-[11px] font-medium text-fg hover:border-border-strong cursor-pointer disabled:opacity-50"
          :disabled="keepingId === item.id"
          @click="handleKeep(item)"
        >
          <ShieldCheck class="h-3.5 w-3.5 text-ok shrink-0" />
          <span class="truncate">{{ t('retention.leavingSoon.keepPermanently') }}</span>
        </button>
      </article>
    </div>
  </section>
</template>
