export type LifecycleTone = 'ok' | 'warn' | 'err' | 'info' | 'muted' | 'accent';

export interface ObiVersionChip {
  label: string;
  status: LifecycleTone;
}

export interface CommandMetric {
  label: string;
  tone?: LifecycleTone;
}

export interface PageTabItem {
  id: string;
  label: string;
  count?: number | string;
  tone?: LifecycleTone;
  disabled?: boolean;
}

export function toneColorVar(tone: LifecycleTone): string {
  switch (tone) {
    case 'ok':
      return 'var(--ok)';
    case 'warn':
      return 'var(--warn)';
    case 'err':
      return 'var(--err)';
    case 'info':
      return 'var(--info)';
    case 'accent':
      return 'var(--accent)';
    case 'muted':
    default:
      return 'var(--muted)';
  }
}

export function toneSoftVar(tone: LifecycleTone): string {
  switch (tone) {
    case 'ok':
      return 'var(--ok-soft)';
    case 'warn':
      return 'var(--warn-soft)';
    case 'err':
      return 'var(--err-soft)';
    case 'info':
      return 'var(--info-soft)';
    case 'accent':
      return 'var(--accent-soft)';
    case 'muted':
    default:
      return 'var(--chip)';
  }
}
