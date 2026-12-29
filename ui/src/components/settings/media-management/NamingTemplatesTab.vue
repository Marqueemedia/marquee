<script setup lang="ts">
/**
 * Settings tab for movie/episode naming templates, custom colon replacement, presets, token insertion, and live path preview.
 */
import { computed, ref } from 'vue';
import {
  ChevronDown,
  ChevronUp,
  Eye,
  Loader2,
  Save,
  Sparkles,
} from 'lucide-vue-next';
import type {
  MediaManagementConfig,
  NamingPresetsResponse,
  NamingPreviewSet,
  TokenDoc,
} from '@/api/mediaManagement';

const COMMON_TOKENS = [
  '{Movie Title}',
  '{Release Year}',
  '{tmdb-{TmdbId}}',
  '{edition-{Edition}}',
  '{Series Title}',
  '{Season:00}',
  '{Episode:00}',
  '{Episode Title}',
  '{Quality Full}',
  '{MediaInfo VideoCodec}',
  '{MediaInfo AudioCodec}',
  '{Release Group}',
];

type TemplateFieldKey =
  | 'movie_folder_format'
  | 'movie_file_format'
  | 'series_folder_format'
  | 'season_folder_format'
  | 'specials_folder_format'
  | 'standard_episode_format'
  | 'daily_episode_format'
  | 'anime_episode_format';

const TEMPLATE_FIELD_LABELS: Record<TemplateFieldKey, string> = {
  movie_folder_format: 'Movie Folder Format',
  movie_file_format: 'Movie File Format',
  series_folder_format: 'Series Folder Format',
  season_folder_format: 'Season Folder Format',
  specials_folder_format: 'Specials Folder Format',
  standard_episode_format: 'Standard Episode Format',
  daily_episode_format: 'Daily Episode Format',
  anime_episode_format: 'Anime Episode Format',
};

const TOKEN_CATEGORIES = [
  { id: 'all', label: 'All' },
  { id: 'movie', label: 'Movie' },
  { id: 'tv', label: 'TV & Anime' },
  { id: 'media', label: 'Media' },
  { id: 'common', label: 'Common' },
] as const;

type TokenCategoryFilter = (typeof TOKEN_CATEGORIES)[number]['id'];

const props = defineProps<{
  config: MediaManagementConfig;
  preview: NamingPreviewSet | null;
  tokens: TokenDoc[];
  presets: NamingPresetsResponse | null;
  isDirty: boolean;
  saving: boolean;
}>();

const emit = defineEmits<{
  save: [];
  applyPreset: [name: 'trash' | 'plex' | 'jellyfin'];
  preview: [];
  insertedToken: [message: string];
}>();

const showAllTokens = ref(false);
const tokenCategory = ref<TokenCategoryFilter>('all');
const activeTemplateField = ref<TemplateFieldKey>('movie_file_format');

const filteredTokens = computed(() => {
  if (tokenCategory.value === 'all') return props.tokens;
  return props.tokens.filter((t) => t.category === tokenCategory.value);
});

const movieMultiVersionHint = computed(() => {
  const fmt = props.config.movie_file_format?.toLowerCase() ?? '';
  if (!fmt.trim()) return null;
  const hasQuality = fmt.includes('{quality') || fmt.includes('{mediainfo');
  const hasEdition = fmt.includes('{edition');
  if (hasQuality && hasEdition) return null;
  const missing: string[] = [];
  if (!hasQuality) missing.push('{Quality Full}');
  if (!hasEdition) missing.push('{edition-{Edition}}');
  return `Tip: Including ${missing.join(' and ')} helps prevent filename collisions when storing multiple versions or editions of the same movie.`;
});

function handleTokenTabKeydown(ev: KeyboardEvent, idx: number): void {
  const len = TOKEN_CATEGORIES.length;
  let nextIdx = idx;
  if (ev.key === 'ArrowRight') {
    ev.preventDefault();
    nextIdx = (idx + 1) % len;
  } else if (ev.key === 'ArrowLeft') {
    ev.preventDefault();
    nextIdx = (idx - 1 + len) % len;
  } else if (ev.key === 'Home') {
    ev.preventDefault();
    nextIdx = 0;
  } else if (ev.key === 'End') {
    ev.preventDefault();
    nextIdx = len - 1;
  } else {
    return;
  }
  const cat = TOKEN_CATEGORIES[nextIdx];
  if (!cat) return;
  tokenCategory.value = cat.id;
  const tabs = (ev.currentTarget as HTMLElement)?.parentElement?.querySelectorAll<HTMLButtonElement>('[role="tab"]');
  tabs?.[nextIdx]?.focus();
}

function insertToken(token: string): void {
  const key = activeTemplateField.value;
  const current = props.config[key] ?? '';
  const sep =
    current.length > 0 && !current.endsWith(' ') && !current.endsWith('[') && !current.endsWith('-')
      ? ' '
      : '';
  props.config[key] = `${current}${sep}${token}`;
  emit('insertedToken', `Inserted ${token} into ${TEMPLATE_FIELD_LABELS[key]}.`);
}
</script>

<template>
  <form
    class="border border-border bg-card rounded-ui overflow-hidden"
    @submit.prevent="emit('save')"
  >
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <div class="flex items-center gap-2">
        <span class="micro-label">NAMING TEMPLATES</span>
        <span
          v-if="isDirty"
          class="px-2 py-0.5 text-[10px] font-mono border border-warn/40 bg-warn-soft text-warn rounded-chip"
        >
          Unsaved changes
        </span>
      </div>
      <div class="flex flex-wrap items-center gap-1.5">
        <template v-if="presets">
          <button type="button" class="btn btn-sm" @click="emit('applyPreset', 'trash')">
            <Sparkles class="h-3.5 w-3.5" />
            <span>TRaSH Recommended</span>
          </button>
          <button type="button" class="btn btn-sm" @click="emit('applyPreset', 'plex')">
            <span>Plex Standard</span>
          </button>
          <button type="button" class="btn btn-sm" @click="emit('applyPreset', 'jellyfin')">
            <span>Jellyfin / Emby</span>
          </button>
        </template>
        <button type="button" class="btn btn-sm" @click="emit('preview')">
          <Eye class="h-3.5 w-3.5" />
          <span>Preview Output</span>
        </button>
      </div>
    </header>

    <div class="p-4 space-y-5">
      <div class="space-y-2">
        <div class="flex flex-wrap gap-4">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="config.rename_movies" type="checkbox" class="accent-[var(--accent)]" />
            <span>Rename Movies</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="config.rename_episodes" type="checkbox" class="accent-[var(--accent)]" />
            <span>Rename Episodes</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="config.replace_illegal_characters" type="checkbox" class="accent-[var(--accent)]" />
            <span>Replace Illegal Characters</span>
          </label>
        </div>
        <p class="text-xs text-muted">
          Folder formats are always used when organizing or importing new items.
        </p>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Colon Replacement</span>
          <select v-model="config.colon_replacement" class="field text-base sm:text-sm">
            <option value="smart">Smart</option>
            <option value="space_dash_space">Space Dash Space ( - )</option>
            <option value="space_dash">Space Dash ( -)</option>
            <option value="dash">Dash (-)</option>
            <option value="delete">Delete</option>
            <option value="custom">Custom</option>
          </select>
          <input
            v-if="config.colon_replacement === 'custom'"
            v-model="config.custom_colon_replacement"
            type="text"
            maxlength="16"
            placeholder="Replacement text (e.g. ' - ')"
            aria-label="Custom colon replacement"
            class="field font-mono text-base sm:text-sm mt-1.5"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Multi-Episode Style</span>
          <select v-model="config.multi_episode_style" class="field text-base sm:text-sm">
            <option value="prefixed_range">Prefixed Range (S01E01-E03)</option>
            <option value="range">Range (S01E01-03)</option>
            <option value="extend">Extend (S01E01-02-03)</option>
            <option value="scene">Scene (S01E01-E02-E03)</option>
            <option value="repeat">Repeat (S01E01E02)</option>
            <option value="duplicate">Duplicate (S01E01.S01E02)</option>
          </select>
        </label>
      </div>

      <!-- Movies -->
      <div class="space-y-3 border-t border-border pt-4">
        <h3 class="micro-label">MOVIES</h3>
        <label class="block space-y-1">
          <span class="micro-label">Movie Folder Format</span>
          <input
            v-model="config.movie_folder_format"
            type="text"
            class="field font-mono text-base sm:text-sm"
            @focus="activeTemplateField = 'movie_folder_format'"
          />
        </label>
        <div class="space-y-1.5">
          <label class="block space-y-1">
            <span class="micro-label">Movie File Format</span>
            <input
              v-model="config.movie_file_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'movie_file_format'"
            />
          </label>
          <p
            v-if="movieMultiVersionHint"
            class="border border-warn/40 bg-warn-soft text-warn rounded-ui px-3 py-2 text-xs"
          >
            {{ movieMultiVersionHint }}
          </p>
        </div>
      </div>

      <!-- TV & Anime -->
      <div class="space-y-3 border-t border-border pt-4">
        <h3 class="micro-label">TV &amp; ANIME</h3>
        <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Series Folder Format</span>
            <input
              v-model="config.series_folder_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'series_folder_format'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Season Folder Format</span>
            <input
              v-model="config.season_folder_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'season_folder_format'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Specials Folder Format</span>
            <input
              v-model="config.specials_folder_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'specials_folder_format'"
            />
          </label>
        </div>
        <label class="block space-y-1">
          <span class="micro-label">Standard Episode Format</span>
          <input
            v-model="config.standard_episode_format"
            type="text"
            class="field font-mono text-base sm:text-sm"
            @focus="activeTemplateField = 'standard_episode_format'"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Daily Episode Format</span>
          <input
            v-model="config.daily_episode_format"
            type="text"
            class="field font-mono text-base sm:text-sm"
            @focus="activeTemplateField = 'daily_episode_format'"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Anime Episode Format</span>
          <input
            v-model="config.anime_episode_format"
            type="text"
            class="field font-mono text-base sm:text-sm"
            @focus="activeTemplateField = 'anime_episode_format'"
          />
        </label>
      </div>

      <!-- Live Preview -->
      <div v-if="preview" class="border border-border bg-bg rounded-ui p-3.5 space-y-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label text-[10px]">LIVE PREVIEW</span>
          <button
            type="button"
            class="btn btn-sm"
            @click="showAllTokens = !showAllTokens"
          >
            <ChevronUp v-if="showAllTokens" class="h-3.5 w-3.5" />
            <ChevronDown v-else class="h-3.5 w-3.5" />
            <span>{{ showAllTokens ? 'Hide All Tokens' : `Show All Tokens (${tokens.length})` }}</span>
          </button>
        </div>
        <div class="grid gap-1.5 font-mono text-xs">
          <div class="min-w-0 break-all">
            <span class="text-muted">Movie:</span> {{ preview.movie_folder }}/{{ preview.movie_file }}
          </div>
          <div class="min-w-0 break-all">
            <span class="text-muted">TV Standard:</span> {{ preview.series_folder }}/{{ preview.season_folder }}/{{ preview.standard_episode }}
          </div>
          <div class="min-w-0 break-all">
            <span class="text-muted">TV Multi-Ep:</span> {{ preview.multi_episode }}
          </div>
          <div class="min-w-0 break-all">
            <span class="text-muted">TV Daily:</span> {{ preview.daily_episode }}
          </div>
          <div class="min-w-0 break-all">
            <span class="text-muted">Anime:</span> {{ preview.anime_episode }}
          </div>
        </div>
      </div>

      <!-- Common Tokens Strip + Full Token Reference Drawer -->
      <div class="space-y-2.5 border-t border-border pt-4">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">
            COMMON TOKENS — CLICK TO INSERT INTO {{ TEMPLATE_FIELD_LABELS[activeTemplateField].toUpperCase() }}
          </span>
          <button
            v-if="!preview"
            type="button"
            class="btn btn-sm"
            @click="showAllTokens = !showAllTokens"
          >
            <ChevronUp v-if="showAllTokens" class="h-3.5 w-3.5" />
            <ChevronDown v-else class="h-3.5 w-3.5" />
            <span>{{ showAllTokens ? 'Hide All Tokens' : `Show All Tokens (${tokens.length})` }}</span>
          </button>
        </div>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="tok in COMMON_TOKENS"
            :key="tok"
            type="button"
            class="px-2 py-0.5 font-mono text-[11px] border border-border bg-bg hover:border-accent text-muted hover:text-fg rounded-chip cursor-pointer"
            @click="insertToken(tok)"
          >
            {{ tok }}
          </button>
        </div>

        <div v-if="showAllTokens" class="space-y-3 border border-border bg-bg rounded-ui p-3.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <p class="text-xs text-muted">
              Click any token to insert into
              <span class="font-mono text-fg">{{ TEMPLATE_FIELD_LABELS[activeTemplateField] }}</span>
              ({{ filteredTokens.length }} shown):
            </p>
            <div class="flex flex-wrap gap-1" role="tablist" aria-label="Filter naming tokens by category">
              <button
                v-for="(cat, catIdx) in TOKEN_CATEGORIES"
                :key="cat.id"
                type="button"
                role="tab"
                :aria-selected="tokenCategory === cat.id"
                :tabindex="tokenCategory === cat.id ? 0 : -1"
                class="px-2 py-0.5 text-[11px] font-mono rounded-chip border cursor-pointer transition-colors"
                :class="
                  tokenCategory === cat.id
                    ? 'border-accent bg-accent/15 text-fg'
                    : 'border-border bg-card text-muted hover:text-fg hover:border-accent/50'
                "
                @click="tokenCategory = cat.id"
                @keydown="handleTokenTabKeydown($event, catIdx)"
              >
                {{ cat.label }}
              </button>
            </div>
          </div>
          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-1.5 text-xs">
            <button
              v-for="tok in filteredTokens"
              :key="tok.token"
              type="button"
              class="min-w-0 break-words rounded-ui border border-border bg-card px-2.5 py-2 text-left transition-colors hover:border-accent cursor-pointer"
              @click="insertToken(tok.token)"
            >
              <div class="font-mono text-[11px] font-medium text-fg break-all">{{ tok.token }}</div>
              <div class="text-[11px] text-muted mt-0.5">
                {{ tok.description }} <span class="font-mono text-[10px] opacity-80">({{ tok.example }})</span>
              </div>
            </button>
          </div>
        </div>
      </div>
    </div>

    <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
      <button type="submit" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Naming Settings</span>
      </button>
    </footer>
  </form>
</template>
