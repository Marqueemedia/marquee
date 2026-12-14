export interface ProxyPreset {
  id: string;
  label: string;
  cidrs: string;
  tip: string;
  snippet?: string;
}

export interface InstanceFormState {
  instance_name: string;
  timezone: string;
  language: string;
  log_level: string;
  analytics_enabled: boolean;
}
