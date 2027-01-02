<script setup lang="ts">
/**
 * Signed-in user's personal "Marquee Rewind" watch recap view (`/account/rewind`).
 *
 * Displays hours watched, completion counts, format mix, top genres, #1 Actor & Director,
 * fastest series binge, oldest/newest releases, and privacy-safe household Tastemaker stats.
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { useI18n } from 'vue-i18n';
import {
  Clock,
  Clapperboard,
  Flame,
  Film,
  Loader2,
  Sparkles,
  Tv,
  User,
  Users,
} from 'lucide-vue-next';
import { getPersonalRewind, type PersonalRewindResponse } from '@/api/rewind';
import { errorMessage } from '@/lib/api';
import { resolveMediaImageUrl } from '@/lib/artwork';

const { t } = useI18n();

const selectedPeriod = ref<string>('year');
const loading = ref(true);
const errorMsg = ref('');
const rewind = ref<PersonalRewindResponse | null>(null);

const periodOptions = computed(() => {
  const opts: Array<{ value: string; label: string }> = [
    { value: 'year', label: t('account.rewind.thisYear') },
  ];
  const years = rewind.value?.available_years ?? [];
  const currentYear = String(new Date().getFullYear());
  for (const y of years) {
    const ys = String(y);
    if (ys !== currentYear) {
      opts.push({ value: ys, label: ys });
    }
  }
  opts.push({ value: 'month', label: t('account.rewind.last30Days') });
  opts.push({ value: 'all', label: t('account.rewind.allTime') });
  return opts;
});

const maxGenreCount = computed(() =>
  Math.max(1, ...(rewind.value?.top_genres.map((g) => g.count) ?? [1])),
);

const FORMAT_COLORS: Record<string, string> = {
  '4K HDR': 'bg-accent',
  '4K SDR': 'bg-info',
  '1080p': 'bg-ok',
  '720p & SD': 'bg-warn',
  Other: 'bg-muted',
};

let requestSeq = 0;
let activeController: AbortController | null = null;

async function loadRewind(period = selectedPeriod.value): Promise<void> {
  selectedPeriod.value = period;
  const seq = ++requestSeq;
  if (activeController) {
    activeController.abort();
  }
  const controller = new AbortController();
  activeController = controller;
  loading.value = true;
  errorMsg.value = '';
  try {
    const res = await getPersonalRewind(period, controller.signal);
    if (seq !== requestSeq || controller.signal.aborted) return;
    rewind.value = res;
  } catch (err) {
    if (seq !== requestSeq || controller.signal.aborted) return;
    errorMsg.value = errorMessage(err, 'Unable to load Marquee Rewind.');
  } finally {
    if (seq === requestSeq) {
      loading.value = false;
      activeController = null;
    }
  }
}

onBeforeUnmount(() => {
  requestSeq += 1;
  activeController?.abort();
  activeController = null;
});

onMounted(() => {
  void loadRewind();
});
</script>

<template>
  <div class="space-y-5 min-w-0">
    <header class="flex flex-wrap items-start justify-between gap-3">
      <div class="space-y-1 min-w-0">
        <h1 class="text-lg font-semibold tracking-tight text-fg flex items-center gap-2">
          <Sparkles class="h-4.5 w-4.5 text-accent shrink-0" />
          <span>{{ t('account.rewind.title') }}</span>
        </h1>
        <p class="text-xs text-muted">{{ t('account.rewind.subtitle') }}</p>
      </div>
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          v-for="opt in periodOptions"
          :key="opt.value"
          type="button"
          class="px-3 py-1.5 text-xs font-mono border rounded-chip cursor-pointer transition-colors"
          :class="
            selectedPeriod === opt.value
              ? 'border-accent bg-accent text-accent-fg'
              : 'border-border bg-card text-muted hover:text-fg'
          "
          @click="loadRewind(opt.value)"
        >
          {{ opt.label }}
        </button>
      </div>
    </header>

    <div v-if="errorMsg" role="alert" class="border border-err/50 bg-err-soft px-3.5 py-2.5 text-xs text-err rounded-ui">
      {{ errorMsg }}
    </div>

    <div v-if="loading" class="py-16 flex items-center justify-center gap-2 text-xs font-mono text-muted">
      <Loader2 class="h-4 w-4 animate-spin text-accent" />
      <span>Loading recap…</span>
    </div>

    <template v-else-if="rewind">
      <section
        v-if="!rewind.has_watch_history"
        class="border border-border bg-card rounded-ui p-8 text-center space-y-2"
      >
        <Film class="h-7 w-7 mx-auto text-subtle" />
        <h2 class="text-sm font-semibold text-fg">{{ t('account.rewind.emptyTitle') }}</h2>
        <p class="text-xs text-muted max-w-md mx-auto">{{ t('account.rewind.emptyDesc') }}</p>
      </section>

      <template v-else>
        <!-- Hero KPI Strip -->
        <section class="grid gap-3 grid-cols-2 lg:grid-cols-5">
          <div class="border border-border bg-card rounded-ui p-4 space-y-1">
            <div class="flex items-center gap-1.5 font-mono text-[10px] uppercase text-muted">
              <Clock class="h-3.5 w-3.5" />
              <span>{{ t('account.rewind.hoursWatched') }}</span>
            </div>
            <div class="text-2xl font-semibold font-mono text-fg">{{ rewind.total_hours.toFixed(1) }}</div>
          </div>
          <div class="border border-border bg-card rounded-ui p-4 space-y-1">
            <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.titlesCompleted') }}</div>
            <div class="text-2xl font-semibold font-mono text-fg">{{ rewind.titles_completed }}</div>
          </div>
          <div class="border border-border bg-card rounded-ui p-4 space-y-1">
            <div class="flex items-center gap-1.5 font-mono text-[10px] uppercase text-muted">
              <Clapperboard class="h-3.5 w-3.5" />
              <span>{{ t('account.rewind.movies') }}</span>
            </div>
            <div class="text-2xl font-semibold font-mono text-fg">{{ rewind.movies_completed }}</div>
          </div>
          <div class="border border-border bg-card rounded-ui p-4 space-y-1">
            <div class="flex items-center gap-1.5 font-mono text-[10px] uppercase text-muted">
              <Tv class="h-3.5 w-3.5" />
              <span>{{ t('account.rewind.episodes') }}</span>
            </div>
            <div class="text-2xl font-semibold font-mono text-fg">{{ rewind.episodes_completed }}</div>
          </div>
          <div class="border border-border bg-card rounded-ui p-4 space-y-1 col-span-2 lg:col-span-1">
            <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.totalPlays') }}</div>
            <div class="text-2xl font-semibold font-mono text-fg">{{ rewind.total_plays }}</div>
          </div>
        </section>

        <!-- Format Mix & Top Genres -->
        <section class="grid gap-4 lg:grid-cols-2">
          <div class="border border-border bg-card rounded-ui p-4 space-y-3">
            <h2 class="micro-label">{{ t('account.rewind.formatMix') }}</h2>
            <div v-if="rewind.format_mix.length === 0" class="text-xs text-muted">No format telemetry yet.</div>
            <template v-else>
              <div class="flex h-3 w-full overflow-hidden rounded-chip bg-obi">
                <div
                  v-for="b in rewind.format_mix"
                  :key="b.label"
                  class="h-full transition-all"
                  :class="FORMAT_COLORS[b.label] ?? 'bg-muted'"
                  :style="{ width: `${Math.max(b.pct, 2)}%` }"
                  :title="`${b.label}: ${b.pct}%`"
                />
              </div>
              <div class="flex flex-wrap gap-3 text-xs font-mono">
                <div v-for="b in rewind.format_mix" :key="`leg-${b.label}`" class="flex items-center gap-1.5">
                  <span class="h-2.5 w-2.5 rounded-full" :class="FORMAT_COLORS[b.label] ?? 'bg-muted'" />
                  <span class="text-fg">{{ b.label }}</span>
                  <span class="text-muted">{{ b.pct }}% ({{ b.count }})</span>
                </div>
              </div>
            </template>
          </div>

          <div class="border border-border bg-card rounded-ui p-4 space-y-3">
            <h2 class="micro-label">{{ t('account.rewind.topGenres') }}</h2>
            <div v-if="rewind.top_genres.length === 0" class="text-xs text-muted">No genre data yet.</div>
            <ul v-else class="space-y-2">
              <li v-for="g in rewind.top_genres" :key="g.name" class="space-y-1">
                <div class="flex items-center justify-between text-xs font-mono">
                  <span class="text-fg">{{ g.name }}</span>
                  <span class="text-muted">{{ g.count }}</span>
                </div>
                <div class="h-2 w-full rounded-chip bg-obi overflow-hidden">
                  <div
                    class="h-full bg-accent"
                    :style="{ width: `${Math.max((g.count / maxGenreCount) * 100, 6)}%` }"
                  />
                </div>
              </li>
            </ul>
          </div>
        </section>

        <!-- People & Binge Highlights -->
        <section class="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <RouterLink
            v-if="rewind.top_actor"
            :to="`/person/${rewind.top_actor.tmdb_person_id}`"
            class="border border-border bg-card rounded-ui p-4 flex items-center gap-3 hover:border-border-strong transition-colors"
          >
            <img
              v-if="rewind.top_actor.profile_url"
              :src="resolveMediaImageUrl(rewind.top_actor.profile_url) ?? undefined"
              :alt="rewind.top_actor.name"
              class="h-14 w-14 rounded-full object-cover shrink-0 bg-obi"
            />
            <div v-else class="h-14 w-14 rounded-full bg-obi flex items-center justify-center shrink-0">
              <User class="h-5 w-5 text-subtle" />
            </div>
            <div class="min-w-0">
              <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.topActor') }}</div>
              <div class="truncate text-sm font-semibold text-fg">{{ rewind.top_actor.name }}</div>
              <div class="font-mono text-xs text-accent">{{ rewind.top_actor.title_count }} titles</div>
            </div>
          </RouterLink>

          <RouterLink
            v-if="rewind.top_director"
            :to="`/person/${rewind.top_director.tmdb_person_id}`"
            class="border border-border bg-card rounded-ui p-4 flex items-center gap-3 hover:border-border-strong transition-colors"
          >
            <img
              v-if="rewind.top_director.profile_url"
              :src="resolveMediaImageUrl(rewind.top_director.profile_url) ?? undefined"
              :alt="rewind.top_director.name"
              class="h-14 w-14 rounded-full object-cover shrink-0 bg-obi"
            />
            <div v-else class="h-14 w-14 rounded-full bg-obi flex items-center justify-center shrink-0">
              <User class="h-5 w-5 text-subtle" />
            </div>
            <div class="min-w-0">
              <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.topDirector') }}</div>
              <div class="truncate text-sm font-semibold text-fg">{{ rewind.top_director.name }}</div>
              <div class="font-mono text-xs text-accent">{{ rewind.top_director.title_count }} titles</div>
            </div>
          </RouterLink>

          <RouterLink
            v-if="rewind.fastest_binge"
            :to="`/media/${rewind.fastest_binge.media_item_id}`"
            class="border border-border bg-card rounded-ui p-4 flex items-center gap-3 hover:border-border-strong transition-colors"
          >
            <div class="h-14 w-10 rounded-ui bg-obi flex items-center justify-center overflow-hidden shrink-0">
              <img
                v-if="rewind.fastest_binge.poster_url"
                :src="resolveMediaImageUrl(rewind.fastest_binge.poster_url) ?? undefined"
                :alt="rewind.fastest_binge.title"
                class="h-full w-full object-cover"
              />
              <Flame v-else class="h-5 w-5 text-warn" />
            </div>
            <div class="min-w-0">
              <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.fastestBinge') }}</div>
              <div class="truncate text-sm font-semibold text-fg">{{ rewind.fastest_binge.title }}</div>
              <div class="font-mono text-xs text-warn">
                {{ rewind.fastest_binge.episodes_watched }} eps · {{ rewind.fastest_binge.episodes_per_day }}/day
              </div>
            </div>
          </RouterLink>
        </section>

        <!-- Oldest vs Newest -->
        <section v-if="rewind.oldest_release || rewind.newest_release" class="grid gap-4 sm:grid-cols-2">
          <RouterLink
            v-if="rewind.oldest_release"
            :to="`/media/${rewind.oldest_release.media_item_id}`"
            class="border border-border bg-card rounded-ui p-4 flex items-center gap-3 hover:border-border-strong"
          >
            <div class="min-w-0 flex-1">
              <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.oldest') }}</div>
              <div class="truncate text-sm font-semibold text-fg">{{ rewind.oldest_release.title }}</div>
              <div class="font-mono text-xs text-muted">{{ rewind.oldest_release.year }}</div>
            </div>
          </RouterLink>
          <RouterLink
            v-if="rewind.newest_release"
            :to="`/media/${rewind.newest_release.media_item_id}`"
            class="border border-border bg-card rounded-ui p-4 flex items-center gap-3 hover:border-border-strong"
          >
            <div class="min-w-0 flex-1">
              <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.newest') }}</div>
              <div class="truncate text-sm font-semibold text-fg">{{ rewind.newest_release.title }}</div>
              <div class="font-mono text-xs text-muted">{{ rewind.newest_release.year }}</div>
            </div>
          </RouterLink>
        </section>
      </template>

      <!-- Privacy-Safe Tastemaker Card (always shown even if caller has 0 personal plays) -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <div class="flex items-center gap-2 border-b border-border bg-obi px-4 py-2.5">
          <Users class="h-3.5 w-3.5 text-muted shrink-0" />
          <h2 class="micro-label">{{ t('account.rewind.tastemaker') }}</h2>
        </div>
        <div class="p-4 space-y-4">
          <p v-if="rewind.tastemaker.requests_fulfilled === 0" class="text-xs text-muted">
            {{ t('account.rewind.tastemakerEmpty') }}
          </p>
          <template v-else>
            <div class="grid gap-3 sm:grid-cols-3">
              <div class="border border-border bg-bg rounded-ui p-3">
                <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.requestsFulfilled') }}</div>
                <div class="text-xl font-semibold font-mono text-fg">{{ rewind.tastemaker.requests_fulfilled }}</div>
              </div>
              <div class="border border-border bg-bg rounded-ui p-3">
                <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.householdPlays') }}</div>
                <div class="text-xl font-semibold font-mono text-fg">{{ rewind.tastemaker.total_household_plays }}</div>
              </div>
              <div class="border border-border bg-bg rounded-ui p-3">
                <div class="font-mono text-[10px] uppercase text-muted">{{ t('account.rewind.distinctViewers') }}</div>
                <div class="text-xl font-semibold font-mono text-fg">{{ rewind.tastemaker.distinct_household_viewers }}</div>
              </div>
            </div>
            <RouterLink
              v-if="rewind.tastemaker.top_crowd_pleaser"
              :to="`/media/${rewind.tastemaker.top_crowd_pleaser.media_item_id}`"
              class="flex items-center gap-3 border border-accent/30 bg-accent-soft rounded-ui p-3 hover:border-accent"
            >
              <img
                v-if="rewind.tastemaker.top_crowd_pleaser.poster_url"
                :src="resolveMediaImageUrl(rewind.tastemaker.top_crowd_pleaser.poster_url) ?? undefined"
                :alt="rewind.tastemaker.top_crowd_pleaser.title"
                class="h-14 w-10 rounded-ui object-cover shrink-0 bg-obi"
              />
              <div class="min-w-0">
                <div class="font-mono text-[10px] uppercase text-accent">{{ t('account.rewind.crowdPleaser') }}</div>
                <div class="truncate text-sm font-semibold text-fg">
                  {{ rewind.tastemaker.top_crowd_pleaser.title }}
                </div>
                <div class="font-mono text-xs text-muted">
                  {{ rewind.tastemaker.top_crowd_pleaser.distinct_viewers }} viewers ·
                  {{ rewind.tastemaker.top_crowd_pleaser.total_plays }} plays
                </div>
              </div>
            </RouterLink>
          </template>
        </div>
      </section>
    </template>
  </div>
</template>
