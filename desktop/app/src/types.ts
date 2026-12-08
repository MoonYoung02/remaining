export interface QuotaWindow {
  type: '5h' | 'weekly' | 'monthly' | 'other';
  label: string;
  used_percent: number | null;
  usage_known: boolean;
  is_synthetic: boolean;
  remaining: number;
  limit: number;
  remaining_percent: number | null;
  used_units: number | null;
  remaining_units: number | null;
  limit_units: number | null;
  unit: string;
  resets_at?: string;
  resets_at_epoch?: number;
  blocked_by?: string | null;
}

export interface CreditBalance {
  label: string;
  remaining: number | null;
  total: number | null;
  unit: string;
  source?: string | null;
  expires_at_epoch?: number;
}

export interface UsageMetric {
  label: string;
  value: number;
  unit: string;
  period?: string | null;
  source?: string | null;
}

export interface ProviderSnapshot {
  schema_version: number;
  provider: string;
  name: string;
  account?: string | null;
  key?: string;
  status: 'available' | 'auth_required' | 'network_error' | 'unavailable';
  plan: string | null;
  source: string;
  source_label: string | null;
  error: string | null;
  windows: QuotaWindow[];
  credits: CreditBalance[];
  metrics: UsageMetric[];
  fetched_at: string;
}

export interface DesktopSettings {
  panel_provider: string;
  enabled_providers: string[];
  show_tray_gauge: boolean;
  show_menubar_text: boolean;
  show_tray_tooltip: boolean;
  show_floating_widget: boolean;
  widget_position: [number, number] | null;
  allow_browser_cookies: boolean;
  allow_custom_endpoints: boolean;
  auto_refresh_claude: boolean;
  launch_at_login: boolean;
  refresh_interval_secs: number;
  custom_labels: Record<string, string>;
}

export interface SnapshotCache {
  providers: ProviderSnapshot[];
  refreshing: boolean;
  last_error: string | null;
  updated_at: string | null;
}

export interface AccountSummary {
  provider: string;
  name: string;
  detail: string;
}

export interface DesktopStatePayload {
  settings: DesktopSettings;
  cache: SnapshotCache;
  accounts: AccountSummary[];
  platform: 'windows' | 'macos' | 'linux';
}
