/**
 * Coordinates the admin Update-Available shell banner and per-user "What's New" modal.
 *
 * Uses `usePreferencesStore` (`release.last_seen_version`) to show structured `New / Improved / Fixed`
 * release notes once on first login after an update, and fetches `GET /api/v1/system/update-check`
 * (admin-only `system.settings`) to display a dismissible banner when a newer build is available.
 */
import { computed, ref, watch } from 'vue';
import {
  getChangelog,
  getUpdateCheck,
  type ChangelogEntryDto,
  type UpdateCheckResponse,
} from '@/api/system';
import { useAuthStore } from '@/stores/auth';
import { usePreferencesStore } from '@/stores/preferences';

const DISMISSED_UPDATE_KEY = 'marquee:dismissed-update-token';

interface ReleasePrefs {
  last_seen_version?: string;
}

function readDismissedToken(): string | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage.getItem(DISMISSED_UPDATE_KEY) : null;
  } catch {
    return null;
  }
}

function writeDismissedToken(token: string): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(DISMISSED_UPDATE_KEY, token);
    }
  } catch {
    // Ignore storage quota / private-mode restrictions.
  }
}

export function useReleaseAlerts() {
  const auth = useAuthStore();
  const prefs = usePreferencesStore();

  const updateInfo = ref<UpdateCheckResponse | null>(null);
  const dismissedToken = ref<string | null>(readDismissedToken());
  const changelogEntries = ref<ChangelogEntryDto[]>([]);
  const currentVersion = ref('');

  const modalOpen = ref(false);
  const modalTitle = ref("What's New");
  const modalSubtitle = ref<string | null>(null);
  const modalEntries = ref<ChangelogEntryDto[]>([]);
  const modalCommitUrl = ref<string | null>(null);
  const modalIsPreview = ref(false);

  let checkedForUser: string | null = null;

  const updateToken = computed(() => {
    const info = updateInfo.value;
    if (!info || !info.update_available) return null;
    return `${info.branch}:${info.latest_sha || info.latest_version || ''}`;
  });

  const showUpdateBanner = computed(() => {
    if (!auth.hasPermission('system.settings')) return false;
    if (!updateInfo.value?.update_available) return false;
    if (updateToken.value && dismissedToken.value === updateToken.value) return false;
    return true;
  });

  function dismissUpdateBanner(): void {
    if (!updateToken.value) return;
    dismissedToken.value = updateToken.value;
    writeDismissedToken(updateToken.value);
  }

  function openUpdatePreview(): void {
    const info = updateInfo.value;
    if (!info) return;
    modalIsPreview.value = true;
    modalTitle.value = info.latest_version
      ? `Update Available · v${info.latest_version}`
      : `Update Available on ${info.branch}`;
    modalSubtitle.value = info.latest_sha
      ? `Branch ${info.branch} · commit ${info.latest_sha.slice(0, 8)}`
      : `Branch ${info.branch}`;
    modalCommitUrl.value = info.commit_url ?? null;
    if (info.latest_changelog) {
      modalEntries.value = [info.latest_changelog];
    } else {
      modalEntries.value = [
        {
          version: info.latest_version || info.branch,
          date: info.latest_commit_date ? info.latest_commit_date.slice(0, 10) : '',
          title: info.latest_commit_message ?? `Latest commit on ${info.branch}`,
          new: [],
          improved: info.latest_commit_message ? [info.latest_commit_message] : [],
          fixed: [],
        },
      ];
    }
    modalOpen.value = true;
  }

  function openWhatsNew(entries: ChangelogEntryDto[], version: string): void {
    modalIsPreview.value = false;
    modalTitle.value = `What's New in Marquee v${version}`;
    modalSubtitle.value =
      entries.length > 1
        ? `${entries.length} releases since your last visit`
        : entries[0]?.title ?? null;
    modalEntries.value = entries;
    modalCommitUrl.value = null;
    modalOpen.value = true;
  }

  function closeModal(): void {
    modalOpen.value = false;
    if (!modalIsPreview.value && currentVersion.value) {
      prefs.setSection('release', { last_seen_version: currentVersion.value });
    }
  }

  async function hydrateForAuthenticatedUser(): Promise<void> {
    const userId = auth.principal?.user_id;
    if (!userId || checkedForUser === userId) return;
    checkedForUser = userId;

    // 1. Check embedded changelog vs per-user last_seen_version.
    try {
      const [, cl] = await Promise.all([prefs.load(), getChangelog()]);
      if (auth.principal?.user_id !== userId) return;
      currentVersion.value = cl.current_version;
      changelogEntries.value = cl.entries;

      const releasePrefs = prefs.getSection<ReleasePrefs>('release');
      const lastSeen = releasePrefs?.last_seen_version;
      if (cl.entries.length > 0 && lastSeen !== cl.current_version) {
        let unseen: ChangelogEntryDto[];
        if (lastSeen) {
          const idx = cl.entries.findIndex((e) => e.version === lastSeen);
          unseen = idx > 0 ? cl.entries.slice(0, idx) : [cl.entries[0]!];
        } else {
          unseen = [cl.entries[0]!];
        }
        openWhatsNew(unseen, cl.current_version);
      }
    } catch {
      // Non-critical: never block app shell rendering.
    }

    if (auth.principal?.user_id !== userId) return;

    // 2. For admins (`system.settings`), check tracked GitHub branch for updates.
    if (auth.hasPermission('system.settings')) {
      try {
        const result = await getUpdateCheck();
        if (auth.principal?.user_id !== userId) return;
        updateInfo.value = result;
      } catch {
        // Offline / unreachable GitHub degrades silently.
      }
    }
  }

  watch(
    () => auth.principal?.user_id,
    (uid) => {
      if (!uid) {
        checkedForUser = null;
        updateInfo.value = null;
        modalOpen.value = false;
        return;
      }
      void hydrateForAuthenticatedUser();
    },
    { immediate: true },
  );

  return {
    updateInfo,
    showUpdateBanner,
    changelogEntries,
    currentVersion,
    modalOpen,
    modalTitle,
    modalSubtitle,
    modalEntries,
    modalCommitUrl,
    modalIsPreview,
    dismissUpdateBanner,
    openUpdatePreview,
    openWhatsNew,
    closeModal,
  };
}
