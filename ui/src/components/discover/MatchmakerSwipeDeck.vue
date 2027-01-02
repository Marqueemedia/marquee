<script setup lang="ts">
/**
 * Interactive swipe deck for Movie Night Matchmaker live rooms.
 *
 * Renders the current unwatched title card, accessible Pass / Maybe / Yes voting buttons
 * (plus keyboard arrows and touch swipe gestures), and the unanimous Matches tray.
 * Mobile-first layout (`390px` & `768px`) with zero hover-only controls.
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { Check, Clock, Film, Heart, HelpCircle, Sparkles, Star, X } from 'lucide-vue-next';
import { resolveMediaImageUrl } from '@/lib/artwork';
import type {
  MatchmakerMatchResponse,
  MatchmakerOverlapItemResponse,
  MatchmakerVoteChoiceDto,
} from '@/api/matchmaker';

const props = defineProps<{
  deck: MatchmakerOverlapItemResponse[];
  myVotes: Record<string, MatchmakerVoteChoiceDto>;
  matches: MatchmakerMatchResponse[];
  voting?: boolean;
}>();

const emit = defineEmits<{
  vote: [payload: { media_type: string; tmdb_id: number; choice: MatchmakerVoteChoiceDto }];
}>();

const { t } = useI18n();
const touchStartX = ref<number | null>(null);
const touchStartY = ref<number | null>(null);

function cardKey(item: MatchmakerOverlapItemResponse): string {
  return `${item.media_type}:${item.tmdb_id}`;
}

const currentIndex = computed(() => {
  const idx = props.deck.findIndex((item) => !(cardKey(item) in props.myVotes));
  return idx;
});

const currentCard = computed<MatchmakerOverlapItemResponse | null>(() =>
  currentIndex.value >= 0 ? props.deck[currentIndex.value] ?? null : null,
);

const votedCount = computed(() =>
  props.deck.filter((item) => cardKey(item) in props.myVotes).length,
);

function submitVote(choice: MatchmakerVoteChoiceDto): void {
  if (!currentCard.value || props.voting) return;
  emit('vote', {
    media_type: currentCard.value.media_type,
    tmdb_id: currentCard.value.tmdb_id,
    choice,
  });
}

function handleKeydown(ev: KeyboardEvent): void {
  if (ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
  const target = ev.target as HTMLElement | null;
  if (
    target &&
    (target.tagName === 'INPUT' ||
      target.tagName === 'TEXTAREA' ||
      target.tagName === 'SELECT' ||
      target.isContentEditable)
  ) {
    return;
  }
  if (!currentCard.value || props.voting) return;
  if (ev.key === 'ArrowLeft') {
    ev.preventDefault();
    submitVote('pass');
  } else if (ev.key === 'ArrowDown') {
    ev.preventDefault();
    submitVote('maybe');
  } else if (ev.key === 'ArrowRight') {
    ev.preventDefault();
    submitVote('yes');
  }
}

function onTouchStart(ev: TouchEvent): void {
  const touch = ev.touches[0];
  if (!touch) return;
  touchStartX.value = touch.clientX;
  touchStartY.value = touch.clientY;
}

function onTouchEnd(ev: TouchEvent): void {
  if (touchStartX.value === null || touchStartY.value === null) return;
  const touch = ev.changedTouches[0];
  if (!touch) return;
  const dx = touch.clientX - touchStartX.value;
  const dy = touch.clientY - touchStartY.value;
  touchStartX.value = null;
  touchStartY.value = null;

  if (Math.abs(dx) >= 64 && Math.abs(dx) > Math.abs(dy) * 1.4) {
    submitVote(dx > 0 ? 'yes' : 'pass');
  } else if (dy >= 72 && Math.abs(dy) > Math.abs(dx) * 1.4) {
    submitVote('maybe');
  }
}

function cardLink(item: {
  is_available_now: boolean;
  media_item_id?: string | null;
  media_type: string;
  tmdb_id: number;
}): string {
  if (item.is_available_now && item.media_item_id) {
    return `/media/${item.media_item_id}`;
  }
  const routeType = item.media_type === 'tv' ? 'series' : 'movie';
  return `/discover/${routeType}/${item.tmdb_id}`;
}

onMounted(() => {
  window.addEventListener('keydown', handleKeydown);
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', handleKeydown);
});
</script>

<template>
  <div class="grid gap-5 lg:grid-cols-[minmax(0,1fr)_320px] min-w-0">
    <!-- Active Card Column -->
    <div class="min-w-0 space-y-3">
      <div class="flex items-center justify-between text-xs font-mono text-muted">
        <span>Card {{ Math.min(votedCount + 1, deck.length) }} / {{ deck.length }}</span>
        <span>{{ votedCount }} voted</span>
      </div>

      <article
        v-if="currentCard"
        class="border border-border-strong bg-card rounded-ui overflow-hidden select-none"
        @touchstart.passive="onTouchStart"
        @touchend.passive="onTouchEnd"
      >
        <div class="grid sm:grid-cols-[200px_minmax(0,1fr)]">
          <div class="relative bg-obi aspect-[2/3] sm:aspect-auto sm:min-h-[300px] flex items-center justify-center overflow-hidden">
            <img
              v-if="currentCard.poster_url"
              :src="resolveMediaImageUrl(currentCard.poster_url) ?? undefined"
              :alt="currentCard.title"
              class="h-full w-full object-cover"
            />
            <Film v-else class="h-10 w-10 text-subtle" />
            <span
              v-if="currentCard.is_available_now"
              class="absolute top-2 left-2 inline-flex items-center gap-1 rounded-chip border border-ok/40 bg-ok-soft px-2 py-0.5 font-mono text-[10px] font-medium text-ok"
            >
              <Check class="h-3 w-3" />
              Available
            </span>
          </div>

          <div class="p-4 sm:p-5 flex flex-col justify-between gap-4 min-w-0">
            <div class="space-y-3 min-w-0">
              <div class="space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <span class="rounded-chip border border-border bg-chip px-2 py-0.5 font-mono text-[10px] uppercase text-fg">
                    {{ currentCard.media_type === 'tv' ? 'Series' : 'Movie' }}
                  </span>
                  <span v-if="currentCard.year" class="font-mono text-xs text-muted">
                    {{ currentCard.year }}
                  </span>
                  <span v-if="currentCard.runtime_mins" class="inline-flex items-center gap-1 font-mono text-xs text-muted">
                    <Clock class="h-3 w-3" />
                    {{ currentCard.runtime_mins }}m
                  </span>
                  <span
                    v-if="currentCard.imdb_rating || currentCard.tmdb_rating"
                    class="inline-flex items-center gap-1 font-mono text-xs text-warn"
                  >
                    <Star class="h-3 w-3 fill-current" />
                    {{ (currentCard.imdb_rating ?? currentCard.tmdb_rating)?.toFixed(1) }}
                  </span>
                </div>
                <h2 class="text-lg font-semibold tracking-tight text-fg break-words">
                  {{ currentCard.title }}
                </h2>
              </div>

              <p v-if="currentCard.overview" class="text-xs leading-relaxed text-muted line-clamp-5">
                {{ currentCard.overview }}
              </p>

              <div v-if="currentCard.genres?.length" class="flex flex-wrap gap-1.5">
                <span
                  v-for="genre in currentCard.genres"
                  :key="genre"
                  class="rounded-chip border border-border bg-bg px-2 py-0.5 font-mono text-[10px] text-muted"
                >
                  {{ genre }}
                </span>
              </div>

              <div
                v-if="currentCard.shared_usernames?.length"
                class="rounded-ui border border-accent/30 bg-accent-soft px-2.5 py-1.5 text-[11px] font-mono text-accent"
              >
                On watchlist: {{ currentCard.shared_usernames.join(', ') }}
              </div>
            </div>

            <div class="grid grid-cols-3 gap-2 pt-2 border-t border-border">
              <button
                type="button"
                class="btn min-h-[44px] justify-center border-err/40 text-err hover:bg-err-soft"
                :disabled="voting"
                aria-label="Pass (Left Arrow)"
                @click="submitVote('pass')"
              >
                <X class="h-4 w-4" />
                <span>{{ t('discover.matchmaker.swipePass') }}</span>
              </button>
              <button
                type="button"
                class="btn min-h-[44px] justify-center border-warn/40 text-warn hover:bg-warn-soft"
                :disabled="voting"
                aria-label="Maybe (Down Arrow)"
                @click="submitVote('maybe')"
              >
                <HelpCircle class="h-4 w-4" />
                <span>{{ t('discover.matchmaker.swipeMaybe') }}</span>
              </button>
              <button
                type="button"
                class="btn btn-primary min-h-[44px] justify-center"
                :disabled="voting"
                aria-label="Yes (Right Arrow)"
                @click="submitVote('yes')"
              >
                <Heart class="h-4 w-4" />
                <span>{{ t('discover.matchmaker.swipeYes') }}</span>
              </button>
            </div>
            <p class="hidden sm:block text-center font-mono text-[10px] text-subtle">
              Keys: ← Pass · ↓ Maybe · → Yes
            </p>
          </div>
        </div>
      </article>

      <div
        v-else
        class="border border-border bg-card rounded-ui p-8 text-center space-y-2"
      >
        <Sparkles class="h-6 w-6 mx-auto text-accent" />
        <p class="text-sm font-medium text-fg">{{ t('discover.matchmaker.deckDone') }}</p>
        <p class="text-xs text-muted">{{ t('discover.matchmaker.waitingMatches') }}</p>
      </div>
    </div>

    <!-- Matches Tray -->
    <aside class="border border-border bg-card rounded-ui overflow-hidden h-fit">
      <div class="flex items-center justify-between border-b border-border bg-obi px-4 py-2.5">
        <div class="flex items-center gap-1.5">
          <Heart class="h-3.5 w-3.5 text-ok" />
          <h3 class="micro-label">{{ t('discover.matchmaker.matchesTitle') }}</h3>
        </div>
        <span class="font-mono text-xs text-muted">{{ matches.length }}</span>
      </div>

      <div v-if="matches.length === 0" class="p-4 text-xs text-muted">
        {{ t('discover.matchmaker.waitingMatches') }}
      </div>

      <ul v-else class="divide-y divide-border">
        <li
          v-for="m in matches"
          :key="`${m.media_type}:${m.tmdb_id}`"
          class="flex items-center gap-3 p-3"
        >
          <img
            v-if="m.poster_url"
            :src="resolveMediaImageUrl(m.poster_url) ?? undefined"
            :alt="m.title"
            class="h-14 w-10 rounded-ui object-cover shrink-0 bg-obi"
          />
          <div v-else class="h-14 w-10 rounded-ui bg-obi flex items-center justify-center shrink-0">
            <Film class="h-4 w-4 text-subtle" />
          </div>
          <div class="min-w-0 flex-1 space-y-0.5">
            <div class="truncate text-xs font-semibold text-fg">{{ m.title }}</div>
            <div class="flex items-center gap-2 font-mono text-[10px] text-muted">
              <span v-if="m.year">{{ m.year }}</span>
              <span v-if="m.is_available_now" class="text-ok">Available</span>
              <span v-else>Requestable</span>
            </div>
            <RouterLink
              :to="cardLink(m)"
              class="inline-block text-[11px] font-medium text-accent hover:underline"
            >
              {{ m.is_available_now ? 'Open in Library →' : 'View / Request →' }}
            </RouterLink>
          </div>
        </li>
      </ul>
    </aside>
  </div>
</template>
