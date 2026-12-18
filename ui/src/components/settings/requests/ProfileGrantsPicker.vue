<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { ChevronDown, RotateCcw, Zap } from 'lucide-vue-next';
import type { QualityProfileResponse } from '@/api/quality';
import type {
  RoleProfileGrantSpec,
  UserProfileGrantOverrideSpec,
} from '@/api/requests';

type MediaGroup = 'movie' | 'series' | 'anime';

interface GroupDef {
  key: MediaGroup;
  label: string;
  profiles: QualityProfileResponse[];
}

interface EffectiveRowState {
  allowed: boolean;
  autoApprove: boolean;
  inherited: boolean;
  inheritedAutoApprove: boolean;
  overridden: boolean;
}

const props = withDefaults(
  defineProps<{
    profiles: QualityProfileResponse[];
    mode: 'role' | 'user';
    roleGrants?: RoleProfileGrantSpec[];
    inheritedGrants?: RoleProfileGrantSpec[];
    userOverrides?: UserProfileGrantOverrideSpec[];
    roleLabel?: string;
    placeholder?: string;
  }>(),
  {
    roleGrants: () => [],
    inheritedGrants: () => [],
    userOverrides: () => [],
    roleLabel: 'Role',
    placeholder: 'Select allowed profiles…',
  },
);

const emit = defineEmits<{
  'update:roleGrants': [grants: RoleProfileGrantSpec[]];
  'update:userOverrides': [overrides: UserProfileGrantOverrideSpec[]];
}>();

const open = ref(false);
const rootRef = ref<HTMLElement | null>(null);

const groups = computed<GroupDef[]>(() => {
  const forType = (mt: MediaGroup) =>
    props.profiles.filter((p) => p.media_type === mt || p.media_type === 'any');
  const all: GroupDef[] = [
    { key: 'movie', label: 'Movies', profiles: forType('movie') },
    { key: 'series', label: 'Series / TV', profiles: forType('series') },
    { key: 'anime', label: 'Anime', profiles: forType('anime') },
  ];
  return all.filter((g) => g.profiles.length > 0);
});

function rowState(mediaType: MediaGroup, profileId: string): EffectiveRowState {
  if (props.mode === 'role') {
    const match = props.roleGrants.find(
      (g) => g.media_type === mediaType && String(g.quality_profile_id) === profileId,
    );
    return {
      allowed: Boolean(match),
      autoApprove: match?.auto_approve === true,
      inherited: false,
      inheritedAutoApprove: false,
      overridden: false,
    };
  }

  const inh = props.inheritedGrants.find(
    (g) => g.media_type === mediaType && String(g.quality_profile_id) === profileId,
  );
  const ov = props.userOverrides.find(
    (o) => o.media_type === mediaType && String(o.quality_profile_id) === profileId,
  );
  const inherited = Boolean(inh);
  const inheritedAutoApprove = inh?.auto_approve === true;

  if (!ov) {
    return {
      allowed: inherited,
      autoApprove: inheritedAutoApprove,
      inherited,
      inheritedAutoApprove,
      overridden: false,
    };
  }
  if (ov.effect === 'deny') {
    return {
      allowed: false,
      autoApprove: false,
      inherited,
      inheritedAutoApprove,
      overridden: true,
    };
  }
  return {
    allowed: true,
    autoApprove: ov.auto_approve === null || ov.auto_approve === undefined ? inheritedAutoApprove : ov.auto_approve,
    inherited,
    inheritedAutoApprove,
    overridden: true,
  };
}

const summaryPills = computed(() => {
  const out: { key: string; label: string; auto: boolean; prefix: string }[] = [];
  for (const g of groups.value) {
    const prefix = g.key === 'movie' ? 'Movies' : g.key === 'series' ? 'TV' : 'Anime';
    for (const p of g.profiles) {
      const st = rowState(g.key, String(p.id));
      if (st.allowed) {
        out.push({
          key: `${g.key}:${p.id}`,
          prefix,
          label: p.name,
          auto: st.autoApprove,
        });
      }
    }
  }
  return out;
});

const hasUserOverrides = computed(() => props.mode === 'user' && props.userOverrides.length > 0);

function toggleProfile(mediaType: MediaGroup, profileId: string): void {
  const st = rowState(mediaType, profileId);
  if (props.mode === 'role') {
    const rest = props.roleGrants.filter(
      (g) => !(g.media_type === mediaType && String(g.quality_profile_id) === profileId),
    );
    if (!st.allowed) {
      rest.push({
        media_type: mediaType,
        quality_profile_id: profileId,
        auto_approve: false,
      });
    }
    emit('update:roleGrants', rest);
    return;
  }

  const rest = props.userOverrides.filter(
    (o) => !(o.media_type === mediaType && String(o.quality_profile_id) === profileId),
  );
  if (st.allowed) {
    // Unticking: if inherited from role, add an explicit deny override; otherwise just drop the grant override.
    if (st.inherited) {
      rest.push({
        media_type: mediaType,
        quality_profile_id: profileId,
        effect: 'deny',
        auto_approve: null,
      });
    }
  } else {
    // Ticking: if inherited (was previously denied), dropping the deny restores inheritance;
    // otherwise add an explicit grant override (manual approval by default).
    if (!st.inherited) {
      rest.push({
        media_type: mediaType,
        quality_profile_id: profileId,
        effect: 'grant',
        auto_approve: false,
      });
    }
  }
  emit('update:userOverrides', rest);
}

function toggleAutoApprove(mediaType: MediaGroup, profileId: string): void {
  const st = rowState(mediaType, profileId);
  if (!st.allowed) return;
  const nextAuto = !st.autoApprove;

  if (props.mode === 'role') {
    const next = props.roleGrants.map((g) =>
      g.media_type === mediaType && String(g.quality_profile_id) === profileId
        ? { ...g, auto_approve: nextAuto }
        : g,
    );
    emit('update:roleGrants', next);
    return;
  }

  const rest = props.userOverrides.filter(
    (o) => !(o.media_type === mediaType && String(o.quality_profile_id) === profileId),
  );
  // If toggling brings it back into exact match with the inherited role grant, drop the override cleanly.
  if (st.inherited && nextAuto === st.inheritedAutoApprove) {
    emit('update:userOverrides', rest);
    return;
  }
  rest.push({
    media_type: mediaType,
    quality_profile_id: profileId,
    effect: 'grant',
    auto_approve: nextAuto,
  });
  emit('update:userOverrides', rest);
}

function resetUserOverrides(): void {
  emit('update:userOverrides', []);
}

function onDocClick(ev: MouseEvent): void {
  if (!open.value) return;
  if (rootRef.value && !rootRef.value.contains(ev.target as Node)) {
    open.value = false;
  }
}

function onKeyDown(ev: KeyboardEvent): void {
  if (open.value && ev.key === 'Escape') {
    open.value = false;
  }
}

onMounted(() => {
  document.addEventListener('mousedown', onDocClick);
  document.addEventListener('keydown', onKeyDown);
});

onBeforeUnmount(() => {
  document.removeEventListener('mousedown', onDocClick);
  document.removeEventListener('keydown', onKeyDown);
});
</script>

<template>
  <div ref="rootRef" class="relative">
    <button
      type="button"
      class="flex w-full min-h-[2.5rem] items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-1.5 text-left text-sm text-fg hover:border-border-strong cursor-pointer transition-colors"
      :aria-expanded="open"
      @click="open = !open"
    >
      <div class="flex flex-wrap items-center gap-1.5 min-w-0 py-0.5">
        <template v-if="summaryPills.length > 0">
          <span
            v-for="pill in summaryPills.slice(0, 6)"
            :key="pill.key"
            class="inline-flex items-center gap-1 rounded-chip border px-1.5 py-0.5 font-mono text-[11px]"
            :class="
              pill.auto
                ? 'border-ok/40 bg-ok-soft text-ok'
                : 'border-border bg-card text-fg'
            "
          >
            <span class="text-muted text-[10px]">{{ pill.prefix }}:</span>
            <span>{{ pill.label }}</span>
            <Zap v-if="pill.auto" class="h-2.5 w-2.5 shrink-0" />
          </span>
          <span
            v-if="summaryPills.length > 6"
            class="font-mono text-[11px] text-muted"
          >
            +{{ summaryPills.length - 6 }} more
          </span>
        </template>
        <span v-else class="text-xs text-muted">{{ placeholder }}</span>
      </div>
      <ChevronDown
        class="h-4 w-4 shrink-0 text-muted transition-transform"
        :class="{ 'rotate-180': open }"
      />
    </button>

    <div
      v-if="open"
      class="mt-1.5 w-full rounded-ui border border-border-strong bg-card shadow-lg overflow-hidden"
    >
      <div
        v-if="groups.length === 0"
        class="p-3 text-xs text-muted"
      >
        No quality profiles configured yet.
      </div>
      <div v-else class="max-h-72 overflow-y-auto divide-y divide-border">
        <div
          v-for="group in groups"
          :key="group.key"
          class="p-2.5 space-y-1"
        >
          <div class="micro-label px-1.5 pb-0.5">{{ group.label }}</div>
          <div
            v-for="prof in group.profiles"
            :key="`${group.key}-${prof.id}`"
            class="flex items-center justify-between gap-2 rounded-ui px-2 py-1.5 hover:bg-bg transition-colors"
          >
            <label class="flex items-center gap-2.5 min-w-0 flex-1 cursor-pointer">
              <input
                type="checkbox"
                class="h-4 w-4 accent-accent shrink-0"
                :checked="rowState(group.key, String(prof.id)).allowed"
                @change="toggleProfile(group.key, String(prof.id))"
              />
              <span class="truncate text-xs font-medium text-fg">{{ prof.name }}</span>
              <span
                v-if="mode === 'user' && rowState(group.key, String(prof.id)).inherited && !rowState(group.key, String(prof.id)).overridden"
                class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted shrink-0"
              >
                from {{ roleLabel }}
              </span>
              <span
                v-else-if="mode === 'user' && rowState(group.key, String(prof.id)).overridden"
                class="rounded-chip border border-accent/40 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] text-accent shrink-0"
              >
                override
              </span>
            </label>

            <button
              v-if="rowState(group.key, String(prof.id)).allowed"
              type="button"
              class="inline-flex items-center gap-1 rounded-chip border px-2 py-0.5 font-mono text-[10px] font-medium shrink-0 cursor-pointer transition-colors"
              :class="
                rowState(group.key, String(prof.id)).autoApprove
                  ? 'border-ok/50 bg-ok-soft text-ok'
                  : 'border-border bg-bg text-muted hover:text-fg'
              "
              :title="
                rowState(group.key, String(prof.id)).autoApprove
                  ? 'Auto-approved immediately'
                  : 'Requires manual admin approval'
              "
              @click.stop="toggleAutoApprove(group.key, String(prof.id))"
            >
              <Zap class="h-2.5 w-2.5" />
              <span>{{ rowState(group.key, String(prof.id)).autoApprove ? 'Auto' : 'Manual' }}</span>
            </button>
          </div>
        </div>
      </div>

      <div
        class="flex flex-wrap items-center justify-between gap-2 border-t border-border bg-obi px-3 py-2 text-[11px] text-muted"
      >
        <span class="flex items-center gap-1">
          <Zap class="h-3 w-3 text-ok" />
          <span>Click Auto/Manual on any ticked profile to control approval.</span>
        </span>
        <div class="flex items-center gap-2">
          <button
            v-if="hasUserOverrides"
            type="button"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline cursor-pointer"
            @click="resetUserOverrides"
          >
            <RotateCcw class="h-3 w-3" />
            <span>Reset to role defaults</span>
          </button>
          <button
            type="button"
            class="font-mono text-[11px] font-medium text-fg hover:underline cursor-pointer"
            @click="open = false"
          >
            Done
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
