import { computed, ref, type Ref } from 'vue';
import { getGeneralSettings } from '@/api/settings';
import { resolveLocalOrigin, resolvePublicOrigin } from '@/lib/formUtils';

export type ConnectionOriginMode = 'public' | 'local';

export function useConnectionOrigin(options?: {
  defaultMode?: ConnectionOriginMode;
  fallbackLocal?: string;
  externalPublicUrl?: Ref<string>;
}) {
  const internalPublicUrl = ref('');
  const publicUrl = options?.externalPublicUrl ?? internalPublicUrl;
  const originMode = ref<ConnectionOriginMode>(options?.defaultMode ?? 'public');
  const fallbackLocal = options?.fallbackLocal ?? 'http://marquee:9898';

  const publicOrigin = computed(
    () => resolvePublicOrigin(publicUrl.value) || 'http://localhost:9898',
  );
  const localOriginInfo = computed(() => resolveLocalOrigin(fallbackLocal));
  const localOrigin = computed(() => localOriginInfo.value.origin);
  const isLocalFallback = computed(() => localOriginInfo.value.isFallback);
  const hasDistinctOrigins = computed(
    () => publicOrigin.value.toLowerCase() !== localOrigin.value.toLowerCase(),
  );
  const activeOrigin = computed(() =>
    hasDistinctOrigins.value && originMode.value === 'local'
      ? localOrigin.value
      : publicOrigin.value,
  );

  async function loadPublicUrl(): Promise<void> {
    try {
      const gen = await getGeneralSettings();
      publicUrl.value = gen.public_url ?? '';
    } catch {
      // Non-fatal: fall back to current browser origin / Docker default
    }
  }

  return {
    publicUrl,
    originMode,
    publicOrigin,
    localOrigin,
    isLocalFallback,
    hasDistinctOrigins,
    activeOrigin,
    loadPublicUrl,
  };
}
