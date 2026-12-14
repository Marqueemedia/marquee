<script setup lang="ts">
import { RouterLink } from 'vue-router';
import { AlertTriangle } from 'lucide-vue-next';
import GroupRoleMappingEditor from './GroupRoleMappingEditor.vue';
import { FORWARD_AUTH_PRESETS, type AuthFormState } from './types';

const props = defineProps<{
  form: AuthFormState;
  trustedProxiesConfigured: boolean;
  roleOptions: string[];
}>();

function selectForwardPreset(presetId: string): void {
  const preset = FORWARD_AUTH_PRESETS.find((p) => p.id === presetId);
  props.form.forward_auth.preset = presetId;
  if (preset && preset.id !== 'custom') {
    props.form.forward_auth.user_header = preset.userHeader;
    props.form.forward_auth.email_header = preset.emailHeader;
    props.form.forward_auth.groups_header = preset.groupsHeader;
    props.form.forward_auth.group_delimiter = preset.delimiter;
  }
}
</script>

<template>
  <div class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="space-y-0.5">
      <div class="text-sm font-semibold text-fg">Reverse Proxy Forward-Auth</div>
      <p class="text-xs text-muted">
        Trust authenticated identity headers injected by a reverse proxy (only honored from Trusted Proxies).
      </p>
    </div>
    <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer shrink-0">
      <input v-model="form.forward_auth.enabled" type="checkbox" class="accent-[var(--accent)]" />
      <span>{{ form.forward_auth.enabled ? 'Enabled' : 'Disabled' }}</span>
    </label>
  </div>

  <div
    v-if="!trustedProxiesConfigured"
    class="flex flex-wrap items-start justify-between gap-3 rounded-ui border border-warn/40 bg-warn-soft p-3.5 text-xs"
    role="alert"
  >
    <div class="flex items-start gap-2 min-w-0">
      <AlertTriangle class="h-4 w-4 shrink-0 text-warn mt-0.5" />
      <div class="space-y-0.5">
        <div class="font-semibold text-warn">No Trusted Proxies configured</div>
        <p class="text-fg/90">
          Forward-Auth headers are ignored until your reverse proxy or tunnel peer IP / CIDR is added to Trusted Proxies.
        </p>
      </div>
    </div>
    <RouterLink to="/settings/general" class="btn btn-sm shrink-0">
      Open Network &amp; URLs
    </RouterLink>
  </div>

  <div class="space-y-2">
    <span class="micro-label block">PROXY / IDENTITY PROVIDER PRESET</span>
    <div class="flex flex-wrap gap-1.5">
      <button
        v-for="p in FORWARD_AUTH_PRESETS"
        :key="p.id"
        type="button"
        class="px-2.5 py-1.5 rounded-ui border text-xs transition-colors cursor-pointer"
        :class="
          form.forward_auth.preset === p.id
            ? 'border-accent bg-accent text-accent-fg font-semibold'
            : 'border-border bg-bg text-fg hover:border-accent/60'
        "
        @click="selectForwardPreset(p.id)"
      >
        {{ p.label }}
      </button>
    </div>
    <p class="text-[11px] text-muted">
      {{ FORWARD_AUTH_PRESETS.find((p) => p.id === form.forward_auth.preset)?.description }}
    </p>
  </div>

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <label class="block space-y-1">
      <span class="micro-label">User Header</span>
      <input
        v-model="form.forward_auth.user_header"
        type="text"
        class="field font-mono text-base sm:text-sm"
        @input="form.forward_auth.preset = 'custom'"
      />
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Email Header</span>
      <input
        v-model="form.forward_auth.email_header"
        type="text"
        class="field font-mono text-base sm:text-sm"
        @input="form.forward_auth.preset = 'custom'"
      />
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Groups Header (optional)</span>
      <input
        v-model="form.forward_auth.groups_header"
        type="text"
        class="field font-mono text-base sm:text-sm"
        placeholder="Remote-Groups"
        @input="form.forward_auth.preset = 'custom'"
      />
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Group Delimiter</span>
      <input
        v-model="form.forward_auth.group_delimiter"
        type="text"
        maxlength="4"
        class="field font-mono text-base sm:text-sm"
        placeholder=","
        @input="form.forward_auth.preset = 'custom'"
      />
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Default Role</span>
      <select v-model="form.forward_auth.default_role" class="field text-base sm:text-sm">
        <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
      </select>
    </label>
  </div>

  <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
    <input v-model="form.forward_auth.auto_provision" type="checkbox" class="accent-[var(--accent)]" />
    <span>Auto-provision new users from trusted proxy headers</span>
  </label>

  <GroupRoleMappingEditor
    description="Map proxy group header values to Marquee roles (highest matching role wins)."
    placeholder="e.g. admins"
    :default-role="form.forward_auth.default_role"
    :role-options="roleOptions"
    :rows="form.forward_group_rows"
    @add="form.forward_group_rows.push({ group: '', role: 'Viewer' })"
    @remove="form.forward_group_rows.splice($event, 1)"
  />
</template>
