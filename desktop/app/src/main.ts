import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type {
  CreditBalance,
  DesktopSettings,
  DesktopStatePayload,
  ProviderSnapshot,
  QuotaWindow,
  UsageMetric,
} from './types';

const PROVIDER_OPTIONS = [
  { id: 'codex', name: 'Codex', detail: 'ChatGPT OAuth' },
  { id: 'claude', name: 'Claude', detail: 'Claude Code OAuth (multi-account)' },
  { id: 'antigravity', name: 'Antigravity', detail: 'Antigravity CLI / IDE (multi-account)' },
  { id: 'devin', name: 'Devin', detail: 'Devin CLI credentials' },
  { id: 'zai', name: 'Z.ai', detail: 'API key' },
  { id: 'ollama', name: 'Ollama Cloud', detail: 'Session cookie' },
  { id: 'opencode-go', name: 'OpenCode Go', detail: 'Workspace or local database' },
  { id: 'minimax', name: 'MiniMax', detail: 'API key or session cookie' },
];
const PROVIDER_ORDER = PROVIDER_OPTIONS.map((p) => p.id);

let appState: DesktopStatePayload | null = null;
let selectedProviderId = 'codex';
let showSettings = false;
let editingLabelKey: string | null = null;
let accountBusy = false;
let pendingAuthProvider: string | null = null;
let accountNameDraft = '';
let authCodeDraft = '';
let authCodeSubmitting = false;
let accountMessage: { text: string; isError: boolean } | null = null;
let pendingRender = false;
const expandedSections = new Set<string>();

function isEditingTextInput(): boolean {
  const active = document.activeElement;
  return active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement;
}

function esc(value: unknown): string {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

function remainingPercent(w?: QuotaWindow | null): number | null {
  if (!w) return null;
  if (typeof w.remaining_percent === 'number') return clamp(w.remaining_percent, 0, 100);
  if (typeof w.limit === 'number' && w.limit <= 0) return null;
  if (typeof w.remaining === 'number' && w.limit === 100) return clamp(w.remaining, 0, 100);
  if (typeof w.used_percent === 'number') return clamp(100 - w.used_percent, 0, 100);
  return null;
}

function percentText(v: number | null): string {
  if (v === null || Number.isNaN(v)) return 'N/A';
  return `${Math.round(clamp(v, 0, 100))}%`;
}

function toneForRemaining(v: number | null): 'good' | 'warning' | 'critical' | 'unknown' {
  if (v === null || Number.isNaN(v)) return 'unknown';
  if (v <= 15) return 'critical';
  if (v <= 35) return 'warning';
  return 'good';
}

function providerKey(p?: ProviderSnapshot | null): string {
  if (!p) return '';
  return p.key || p.provider;
}

function providerBaseName(p?: ProviderSnapshot | null): string {
  if (!p) return 'Usage';
  if (p.provider === 'ollama') return 'Ollama Cloud';
  const raw = p.name || p.provider;
  return raw.replace(/\s*\([^)]*\)\s*$/, '').trim() || raw;
}

function shortAccountTag(p?: ProviderSnapshot | null): string | null {
  if (!p?.account) return null;
  const trimmed = p.account.trim();
  if (!trimmed) return null;
  return trimmed.split('@')[0] || trimmed;
}

function customLabelFor(p: ProviderSnapshot | null | undefined, settings?: DesktopSettings | null): string | null {
  if (!p || !settings?.custom_labels) return null;
  const val = settings.custom_labels[providerKey(p)]?.trim();
  return val ? val : null;
}

function providerDisplayName(p?: ProviderSnapshot | null, settings?: DesktopSettings | null): string {
  if (!p) return 'Usage';
  const custom = customLabelFor(p, settings ?? appState?.settings);
  if (custom) return custom;
  const base = providerBaseName(p);
  const tag = shortAccountTag(p);
  return tag ? `${base} · ${tag}` : base;
}

function orderedProviders(list: ProviderSnapshot[]): ProviderSnapshot[] {
  return [...list].sort((a, b) => {
    const ai = PROVIDER_ORDER.indexOf(a.provider);
    const bi = PROVIDER_ORDER.indexOf(b.provider);
    if (ai >= 0 && bi >= 0) return ai - bi;
    if (ai >= 0) return -1;
    if (bi >= 0) return 1;
    return providerDisplayName(a).localeCompare(providerDisplayName(b));
  });
}

function healthWindow(p: ProviderSnapshot): QuotaWindow | null {
  const known = p.windows
    .filter((w) => remainingPercent(w) !== null)
    .sort((a, b) => (remainingPercent(a) ?? 100) - (remainingPercent(b) ?? 100));
  return known[0] ?? p.windows[0] ?? null;
}

function windowParts(w: QuotaWindow): { label: string; group: string | null } {
  const raw = (w.label || w.type || 'Window').trim();
  const m = raw.match(/^(.*?)\s*\(([^)]+)\)\s*$/);
  if (!m) return { label: raw, group: null };
  return { label: m[1].trim() || raw, group: m[2].trim() || null };
}

function formatGroupTitle(group: string): string {
  const gpt = group.match(/^GPT-([0-9.]+)-(.+)$/i);
  if (gpt) return `GPT-${gpt[1]} ${gpt[2].replace(/-/g, ' ')}`;
  return group.replace(/-/g, ' ');
}

function resetText(w: QuotaWindow): string {
  if (!w.resets_at_epoch) return 'No reset time';
  const now = Math.floor(Date.now() / 1000);
  const seconds = Math.max(0, Math.floor(w.resets_at_epoch - now));
  if (seconds <= 0) return 'Resets now';
  const minutes = Math.max(1, Math.floor(seconds / 60));
  const days = Math.floor(minutes / 1440);
  const hours = Math.floor((minutes % 1440) / 60);
  const mins = minutes % 60;
  if (days > 0) return `Resets in ${days}d ${hours}h`;
  if (hours > 0) return `Resets in ${hours}h ${mins}m`;
  return `Resets in ${mins}m`;
}

function compactResetText(w: QuotaWindow): string | null {
  if (!w.resets_at_epoch) return null;
  const now = Math.floor(Date.now() / 1000);
  const seconds = Math.max(0, Math.floor(w.resets_at_epoch - now));
  if (seconds <= 0) return 'now';
  const minutes = Math.max(1, Math.floor(seconds / 60));
  const days = Math.floor(minutes / 1440);
  const hours = Math.floor((minutes % 1440) / 60);
  const mins = minutes % 60;
  if (days > 0) return `${days}d`;
  if (hours > 0) return `${hours}h`;
  return `${mins}m`;
}

function formatQuantity(value: number | null, unit: string): string {
  if (value === null || value === undefined || Number.isNaN(value)) return 'N/A';
  if (unit === 'usd') return `$${value.toFixed(2)}`;
  if (unit === 'percent') return percentText(value);
  const abs = Math.abs(value);
  let num = '';
  if (abs >= 1e9) num = `${(value / 1e9).toFixed(1).replace(/\.0$/, '')}B`;
  else if (abs >= 1e6) num = `${(value / 1e6).toFixed(1).replace(/\.0$/, '')}M`;
  else if (abs >= 1e3) num = `${(value / 1e3).toFixed(1).replace(/\.0$/, '')}K`;
  else if (Math.abs(value % 1) > 0.001) num = value.toFixed(2).replace(/\.00$/, '');
  else num = Math.round(value).toLocaleString();
  const suffix = unit === 'minutes' ? 'min' : unit === 'percent' ? '' : unit;
  return suffix ? `${num} ${suffix}` : num;
}

function windowAmountText(w: QuotaWindow): string | null {
  if (w.unit !== 'percent') {
    if (w.remaining_units !== null && w.limit_units !== null && w.limit_units > 0) {
      return `${formatQuantity(w.remaining_units, w.unit)} left / ${formatQuantity(w.limit_units, w.unit)}`;
    }
    if (w.remaining_units !== null) {
      return `${formatQuantity(w.remaining_units, w.unit)} left`;
    }
  }
  if (typeof w.used_percent === 'number') return `Used ${percentText(w.used_percent)}`;
  return null;
}

function statusText(status: ProviderSnapshot['status']): string {
  switch (status) {
    case 'available':
      return 'Available';
    case 'auth_required':
      return 'Auth required';
    case 'network_error':
      return 'Network error';
    case 'unavailable':
      return 'Unavailable';
    default:
      return 'Unknown';
  }
}

function expiryText(epoch?: number): string | null {
  if (!epoch) return null;
  const d = new Date(epoch * 1000);
  const pad = (n: number) => String(n).padStart(2, '0');
  const local = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const sec = Math.max(0, Math.floor(epoch - Date.now() / 1000));
  const days = Math.ceil(sec / 86400);
  if (sec <= 0) return `Expires now · ${local}`;
  if (days <= 1) return `Expires today · ${local}`;
  return `Expires in ${days}d · ${local}`;
}

function renderProgressBar(pct: number | null, compact = false): string {
  const tone = toneForRemaining(pct);
  const width = clamp(pct ?? 0, 0, 100);
  return `
    <div class="progress-track ${compact ? 'progress-track-compact' : ''}">
      <div class="progress-fill tone-bg-${tone}" style="width: ${width}%"></div>
    </div>
  `;
}

function renderWindowTile(w: QuotaWindow, label: string, compact = false): string {
  const rem = remainingPercent(w);
  const tone = toneForRemaining(rem);
  const amount = windowAmountText(w);
  return `
    <div class="window-tile ${compact ? 'window-tile-compact' : ''}">
      <div class="window-top">
        <span class="window-label">${esc(label)}</span>
        <span class="window-percent tone-text-${tone}">${esc(percentText(rem))} left</span>
      </div>
      ${renderProgressBar(rem, compact)}
      ${w.blocked_by ? `<div class="window-detail tone-text-critical">Blocked by ${esc(w.blocked_by)}</div>` : ''}
      ${amount ? `<div class="window-detail">${esc(amount)}</div>` : ''}
      <div class="window-reset">${esc(resetText(w))}</div>
    </div>
  `;
}

function renderCollapsible(key: string, title: string, summary: string, bodyHtml: string): string {
  const open = expandedSections.has(key);
  return `
    <div class="collapsible ${open ? 'collapsible-open' : ''}">
      <button class="collapsible-btn" data-toggle-section="${esc(key)}">
        <span class="collapsible-icon">⚙</span>
        <span class="collapsible-copy">
          <span class="collapsible-title">${esc(title)}</span>
          <span class="collapsible-summary">${esc(summary)}</span>
        </span>
        <span class="collapsible-chevron">${open ? '⌄' : '›'}</span>
      </button>
      ${open ? `<div class="collapsible-body">${bodyHtml}</div>` : ''}
    </div>
  `;
}

function renderCreditsPanel(p: ProviderSnapshot): string {
  const sorted = [...p.credits].sort(
    (a, b) => (a.expires_at_epoch ?? Number.MAX_SAFE_INTEGER) - (b.expires_at_epoch ?? Number.MAX_SAFE_INTEGER),
  );
  const avail = sorted.filter((c) => Number(c.remaining ?? 0) > 0).length;
  const nextExp = expiryText(sorted[0]?.expires_at_epoch);
  const summary = `${avail} available${nextExp ? ' · ' + nextExp.toLowerCase() : ''}`;
  const rows = sorted
    .map((c: CreditBalance) => {
      const val =
        c.unit === 'credits' && c.remaining === 1 && c.total === 1
          ? 'Available'
          : c.remaining !== null && c.total !== null
            ? `${formatQuantity(c.remaining, c.unit)} / ${formatQuantity(c.total, c.unit)}`
            : formatQuantity(c.remaining, c.unit);
      const meta = [c.source, expiryText(c.expires_at_epoch)].filter(Boolean).join(' · ');
      return `
        <div class="detail-row">
          <div class="detail-row-copy">
            <div class="detail-row-label">${esc(c.label)}</div>
            ${meta ? `<div class="detail-row-meta">${esc(meta)}</div>` : ''}
          </div>
          <div class="detail-row-value">${esc(val)}</div>
        </div>
      `;
    })
    .join('');
  return renderCollapsible(`${p.provider}:credits`, 'Full reset credits', summary, rows);
}

function renderMetricsPanel(p: ProviderSnapshot): string {
  const total = p.metrics.reduce((acc, m) => acc + (Number.isFinite(m.value) ? m.value : 0), 0);
  const unit = p.metrics[0]?.unit ?? 'units';
  const summary = `${p.metrics.length} metrics · ${formatQuantity(total, unit)}`;
  const rows = p.metrics
    .map((m: UsageMetric) => {
      const meta = [m.period, m.source].filter(Boolean).join(' · ');
      return `
        <div class="detail-row">
          <div class="detail-row-copy">
            <div class="detail-row-label">${esc(m.label)}</div>
            ${meta ? `<div class="detail-row-meta">${esc(meta)}</div>` : ''}
          </div>
          <div class="detail-row-value">${esc(formatQuantity(m.value, m.unit))}</div>
        </div>
      `;
    })
    .join('');
  return renderCollapsible(`${p.provider}:metrics`, 'Tool metrics', summary, rows);
}

function renderDetail(p: ProviderSnapshot, settings: DesktopSettings): string {
  const key = providerKey(p);
  const tone = toneForRemaining(remainingPercent(healthWindow(p)));
  const source = [p.source?.replace(/_/g, ' '), p.source_label].filter(Boolean).join(' · ') || 'No source';
  const custom = customLabelFor(p, settings);
  const displayTitle = custom ?? providerBaseName(p);
  const subTag = custom ? providerBaseName(p) + (p.account ? ` (${p.account})` : '') : p.account;
  const isEditing = editingLabelKey === key;

  const titleBlock = isEditing
    ? `
      <div class="label-edit-row">
        <input id="inline-label-input" class="label-edit-input" type="text" maxlength="32" value="${esc(custom ?? '')}" placeholder="${esc(providerDisplayName(p, { ...settings, custom_labels: {} }))}" />
        <button class="label-save-btn" data-save-label="${esc(key)}">Save</button>
        <button class="label-cancel-btn" id="btn-cancel-label">✕</button>
      </div>
    `
    : `
      <div class="detail-title-row">
        <span class="detail-title">${esc(displayTitle)}</span>
        <button class="rename-btn" data-edit-label="${esc(key)}" title="Rename display label">✎</button>
      </div>
    `;

  const header = `
    <div class="detail-header">
      <div class="detail-identity">
        <span class="detail-dot-wrap"><span class="detail-dot tone-bg-${tone}"></span></span>
        <div class="detail-copy">
          ${titleBlock}
          ${subTag ? `<div class="detail-account-sub">${esc(subTag)}</div>` : ''}
          <div class="detail-source">${esc(source)}</div>
        </div>
      </div>
      <div class="detail-meta">
        <span class="pill">${esc(statusText(p.status))}</span>
        ${p.plan ? `<span class="pill">${esc(p.plan)}</span>` : ''}
      </div>
    </div>
  `;

  if (p.error) {
    return `${header}<div class="error-box">${esc(p.error)}</div>`;
  }

  const groups: Array<{ key: string | null; items: Array<{ w: QuotaWindow; label: string }> }> = [];
  for (const w of p.windows) {
    const parts = windowParts(w);
    let g = groups.find((x) => x.key === parts.group);
    if (!g) {
      g = { key: parts.group, items: [] };
      groups.push(g);
    }
    g.items.push({ w, label: parts.label });
  }

  const primary = groups.find((g) => !g.key);
  const primaryHtml = primary
    ? `<div class="window-grid">${primary.items.map((x) => renderWindowTile(x.w, x.label)).join('')}</div>`
    : '';

  const morePanels: string[] = [];
  for (const g of groups.filter((x) => x.key)) {
    const summary = g.items.map((x) => `${x.label} ${percentText(remainingPercent(x.w))}`).join(' · ');
    const grid = `<div class="window-grid window-grid-compact">${g.items
      .map((x) => renderWindowTile(x.w, x.label, true))
      .join('')}</div>`;
    morePanels.push(renderCollapsible(`${p.provider}:win:${g.key}`, formatGroupTitle(g.key!), summary, grid));
  }
  if (p.credits.length > 0) morePanels.push(renderCreditsPanel(p));
  if (p.metrics.length > 0) morePanels.push(renderMetricsPanel(p));

  const moreHtml =
    morePanels.length > 0
      ? `<div class="more-section"><div class="more-title">More</div>${morePanels.join('')}</div>`
      : '';

  return `${header}${primaryHtml}${moreHtml}`;
}

function renderSummaryCard(p: ProviderSnapshot, settings: DesktopSettings): string {
  const key = providerKey(p);
  const selected = key === selectedProviderId;
  const pinned = key === settings.panel_provider || (!p.account && p.provider === settings.panel_provider);
  const tone = toneForRemaining(remainingPercent(healthWindow(p)));
  const five = p.windows.find((w) => w.type === '5h');
  const weekly = p.windows.find((w) => w.type === 'weekly');
  const summaryWindows = [five, weekly].filter((w): w is QuotaWindow => Boolean(w));
  const windows = summaryWindows.length > 0 ? summaryWindows : p.windows.slice(0, 2);
  const custom = customLabelFor(p, settings);
  const tag = custom ? null : shortAccountTag(p);
  const cardTitle = custom ?? providerBaseName(p);

  const metricsHtml =
    windows.length === 0
      ? `<div class="card-empty">${esc(statusText(p.status))}</div>`
      : windows
          .map((w) => {
            const rem = remainingPercent(w);
            const wt = toneForRemaining(rem);
            const reset = compactResetText(w);
            return `
              <div class="card-metric">
                <div class="card-metric-top">
                  <span class="card-metric-label">${esc(windowParts(w).label)}</span>
                  <span class="card-metric-val tone-text-${wt}">${esc(percentText(rem))}</span>
                </div>
                ${renderProgressBar(rem, true)}
                ${reset ? `<div class="card-metric-reset">↻ ${esc(reset)}</div>` : ''}
              </div>
            `;
          })
          .join('');

  return `
    <div class="summary-card ${selected ? 'summary-card-selected' : ''}" data-select-provider="${esc(key)}">
      <div class="summary-card-header">
        <div class="summary-card-id">
          <span class="status-dot tone-bg-${tone}"></span>
          <span class="summary-card-name" title="${esc(providerDisplayName(p, settings))}">${esc(cardTitle)}</span>
          ${tag ? `<span class="account-pill" title="${esc(p.account ?? tag)}">${esc(tag)}</span>` : ''}
        </div>
        <button class="pin-btn ${pinned ? 'pin-btn-active' : ''}" data-pin-provider="${esc(key)}" title="Pin to tray">📌</button>
      </div>
      <div class="summary-card-metrics">${metricsHtml}</div>
    </div>
  `;
}

function renderSwitchRow(key: string, title: string, subtitle: string, checked: boolean): string {
  return `
    <button class="settings-row" data-toggle-setting="${esc(key)}">
      <span class="settings-copy">
        <span class="settings-title">${esc(title)}</span>
        <span class="settings-sub">${esc(subtitle)}</span>
      </span>
      <span class="switch ${checked ? 'switch-on' : ''}"><span class="switch-knob"></span></span>
    </button>
  `;
}

function renderSettingsView(state: DesktopStatePayload): string {
  const s = state.settings;
  const providerRows = PROVIDER_OPTIONS.map((opt) => {
    const active = s.enabled_providers.includes(opt.id);
    return `
      <button class="settings-row" data-toggle-provider="${esc(opt.id)}">
        <span class="settings-copy">
          <span class="settings-title">${esc(opt.name)}</span>
          <span class="settings-sub">${esc(opt.detail)}</span>
        </span>
        <span class="switch ${active ? 'switch-on' : ''}"><span class="switch-knob"></span></span>
      </button>
    `;
  }).join('');

  const displayRows = [
    renderSwitchRow('show_tray_gauge', 'Tray gauge icon', 'Render live 5h & weekly ring meter in tray icon', s.show_tray_gauge),
    state.platform === 'macos'
      ? renderSwitchRow('show_menubar_text', 'Menu bar summary text', 'Show inline usage text beside the menu bar icon', s.show_menubar_text)
      : '',
    renderSwitchRow('show_tray_tooltip', 'Tray summary tooltip', 'Show remaining summary on tray icon hover', s.show_tray_tooltip),
    renderSwitchRow('show_floating_widget', 'Floating mini widget', 'Show always-on-top compact pill bar on desktop', s.show_floating_widget),
  ].join('');

  const accessRows = [
    renderSwitchRow('auto_refresh_claude', 'Keep Claude signed in', 'Auto-refresh expired ~/.claude OAuth tokens across reboots', s.auto_refresh_claude),
    renderSwitchRow('allow_browser_cookies', 'Browser cookies', 'Read supported cookies from local browser profiles', s.allow_browser_cookies),
    renderSwitchRow('allow_custom_endpoints', 'Custom endpoints', 'Allow credentials on non-official HTTPS endpoints', s.allow_custom_endpoints),
    renderSwitchRow('launch_at_login', 'Launch at login', 'Start Remaining automatically when signing in', s.launch_at_login),
  ].join('');

  const accountRows =
    state.accounts.length === 0
      ? `<div class="account-empty">No extra accounts added yet. Default CLI logins are detected automatically.</div>`
      : state.accounts
          .map((acct) => {
            const labelKey = `${acct.provider}:${acct.name}`;
            const customLabel = s.custom_labels?.[labelKey]?.trim();
            const displayTag = customLabel ? `${customLabel} (${acct.name})` : acct.name;
            return `
          <div class="account-row">
            <span class="settings-copy">
              <span class="settings-title">${esc(acct.provider === 'antigravity' ? 'Antigravity' : 'Claude')} · ${esc(displayTag)}</span>
              <span class="settings-sub">${esc(acct.detail)}</span>
            </span>
            <button class="account-remove-btn" data-remove-account="${esc(acct.provider)}:${esc(acct.name)}" ${accountBusy ? 'disabled' : ''}>Remove</button>
          </div>
        `;
          })
          .join('');

  return `
    <div class="scroll-area">
      <div class="settings-section-title">Providers</div>
      <div class="settings-list">${providerRows}</div>
      <div class="divider"></div>
      <div class="settings-section-title">Accounts (multi-account)</div>
      <div class="settings-list">
        ${accountRows}
        <div class="account-add-box">
          <input id="account-name-input" class="account-input" type="text" maxlength="40" value="${esc(accountNameDraft)}" placeholder="Account label (optional, e.g. work)" ${accountBusy ? 'disabled' : ''} />
          <div class="account-add-actions">
            <button class="account-add-btn" data-add-account="claude" ${accountBusy ? 'disabled' : ''}>+ Add Claude</button>
            <button class="account-add-btn" data-add-account="antigravity" ${accountBusy ? 'disabled' : ''}>+ Add Antigravity</button>
          </div>
          ${
            accountBusy && pendingAuthProvider === 'antigravity'
              ? `
            <div class="auth-code-box">
              <div class="auth-code-hint">If Google shows an authorization code (e.g. 4/0A...), paste it here:</div>
              <div class="auth-code-row">
                <input id="auth-code-input" class="account-input" type="text" value="${esc(authCodeDraft)}" placeholder="Paste authorization code..." ${authCodeSubmitting ? 'disabled' : ''} />
                <button class="account-add-btn auth-code-submit-btn" id="btn-submit-auth-code" ${authCodeSubmitting ? 'disabled' : ''}>Submit</button>
              </div>
            </div>
          `
              : ''
          }
          ${accountMessage ? `<div class="account-msg ${accountMessage.isError ? 'tone-text-critical' : 'tone-text-good'}">${esc(accountMessage.text)}</div>` : ''}
        </div>
      </div>
      <div class="divider"></div>
      <div class="settings-section-title">Display options</div>
      <div class="settings-list">${displayRows}</div>
      <div class="divider"></div>
      <div class="settings-section-title">Data access & startup</div>
      <div class="settings-list">${accessRows}</div>
    </div>
  `;
}

function render(): void {
  const root = document.getElementById('app') as HTMLElement;
  if (!appState) {
    root.innerHTML = `<div class="empty-card">Loading Remaining...</div>`;
    return;
  }

  const { settings, cache } = appState;
  const providers = orderedProviders(cache.providers);
  if (!providers.some((p) => providerKey(p) === selectedProviderId)) {
    const matched =
      providers.find((p) => providerKey(p) === settings.panel_provider) ??
      providers.find((p) => p.provider === settings.panel_provider) ??
      providers[0];
    selectedProviderId = matched ? providerKey(matched) : 'codex';
  }

  const subtitle = showSettings
    ? `${settings.enabled_providers.length} providers enabled`
    : cache.refreshing
      ? providers.length > 0
        ? 'Updating providers... · showing previous data'
        : 'Updating providers...'
      : cache.updated_at
        ? `Updated ${cache.updated_at} · ${providers.length} providers`
        : 'Waiting for usage data';

  const headerHtml = `
    <div class="header-row">
      <div>
        <div class="header-title">${showSettings ? 'Settings' : 'Remaining'}</div>
        <div class="header-subtitle">${esc(subtitle)}</div>
      </div>
      <div class="header-actions">
        <button class="icon-btn" id="btn-settings" title="${showSettings ? 'Back' : 'Settings'}">${showSettings ? '←' : '⚙'}</button>
        ${!showSettings ? `<button class="icon-btn ${cache.refreshing ? 'spinning' : ''}" id="btn-refresh" title="Refresh">↻</button>` : ''}
      </div>
    </div>
  `;

  if (showSettings) {
    root.innerHTML = `${headerHtml}${renderSettingsView(appState)}`;
    bindEvents();
    return;
  }

  if (providers.length === 0) {
    root.innerHTML = `
      ${headerHtml}
      <div class="empty-card">${cache.refreshing ? 'Fetching AI usage quotas...' : 'No provider data available.'}</div>
    `;
    bindEvents();
    return;
  }

  const pinned =
    providers.find((p) => providerKey(p) === settings.panel_provider) ??
    providers.find((p) => p.provider === settings.panel_provider) ??
    providers[0];
  const selected = providers.find((p) => providerKey(p) === selectedProviderId) ?? providers[0];

  root.innerHTML = `
    ${headerHtml}
    <div class="scroll-area">
      <div class="selector-heading">
        <span class="selector-title">Panel display</span>
        <span class="pinned-badge">📌 ${esc(providerDisplayName(pinned, settings))}</span>
      </div>
      <div class="summary-grid">
        ${providers.map((p) => renderSummaryCard(p, settings)).join('')}
      </div>
      <div class="divider"></div>
      <div class="detail-container">
        ${renderDetail(selected, settings)}
      </div>
    </div>
  `;
  bindEvents();
}

async function applySettings(mutator: (draft: DesktopSettings) => void): Promise<void> {
  if (!appState) return;
  const draft: DesktopSettings = JSON.parse(JSON.stringify(appState.settings));
  mutator(draft);
  appState = await invoke<DesktopStatePayload>('update_settings', { newSettings: draft });
  render();
}

function bindEvents(): void {
  document.getElementById('btn-settings')?.addEventListener('click', () => {
    showSettings = !showSettings;
    render();
  });

  document.getElementById('btn-refresh')?.addEventListener('click', async () => {
    appState = await invoke<DesktopStatePayload>('refresh_now');
    render();
  });

  document.querySelectorAll<HTMLElement>('[data-pin-provider]').forEach((el) => {
    el.addEventListener('click', async (e) => {
      e.stopPropagation();
      const id = el.dataset.pinProvider;
      if (!id) return;
      await applySettings((s) => {
        s.panel_provider = id;
      });
    });
  });

  document.querySelectorAll<HTMLElement>('[data-select-provider]').forEach((el) => {
    el.addEventListener('click', () => {
      const id = el.dataset.selectProvider;
      if (!id || id === selectedProviderId) return;
      selectedProviderId = id;
      editingLabelKey = null;
      render();
    });
  });

  document.querySelectorAll<HTMLElement>('[data-edit-label]').forEach((el) => {
    el.addEventListener('click', () => {
      const key = el.dataset.editLabel;
      if (!key) return;
      editingLabelKey = key;
      render();
      const input = document.getElementById('inline-label-input') as HTMLInputElement | null;
      input?.focus();
      input?.select();
    });
  });

  document.getElementById('btn-cancel-label')?.addEventListener('click', () => {
    editingLabelKey = null;
    render();
  });

  const commitInlineLabel = async (key: string) => {
    const input = document.getElementById('inline-label-input') as HTMLInputElement | null;
    const nextVal = input?.value.trim() ?? '';
    editingLabelKey = null;
    await applySettings((s) => {
      if (!s.custom_labels) s.custom_labels = {};
      if (nextVal) s.custom_labels[key] = nextVal;
      else delete s.custom_labels[key];
    });
  };

  document.querySelectorAll<HTMLElement>('[data-save-label]').forEach((el) => {
    el.addEventListener('click', async () => {
      const key = el.dataset.saveLabel;
      if (key) await commitInlineLabel(key);
    });
  });

  document.getElementById('inline-label-input')?.addEventListener('keydown', async (e) => {
    if (e.key === 'Enter' && editingLabelKey) {
      e.preventDefault();
      await commitInlineLabel(editingLabelKey);
    } else if (e.key === 'Escape') {
      editingLabelKey = null;
      render();
    }
  });

  document.querySelectorAll<HTMLElement>('[data-toggle-section]').forEach((el) => {
    el.addEventListener('click', () => {
      const key = el.dataset.toggleSection;
      if (!key) return;
      if (expandedSections.has(key)) expandedSections.delete(key);
      else expandedSections.add(key);
      render();
    });
  });

  document.querySelectorAll<HTMLElement>('[data-toggle-provider]').forEach((el) => {
    el.addEventListener('click', async () => {
      const id = el.dataset.toggleProvider;
      if (!id || !appState) return;
      await applySettings((s) => {
        const exists = s.enabled_providers.includes(id);
        if (exists) {
          if (s.enabled_providers.length <= 1) return;
          s.enabled_providers = s.enabled_providers.filter((x) => x !== id);
        } else {
          s.enabled_providers = PROVIDER_ORDER.filter(
            (p) => p === id || s.enabled_providers.includes(p),
          );
        }
      });
    });
  });

  document.querySelectorAll<HTMLElement>('[data-toggle-setting]').forEach((el) => {
    el.addEventListener('click', async () => {
      const key = el.dataset.toggleSetting as keyof DesktopSettings | undefined;
      if (!key) return;
      await applySettings((s) => {
        (s[key] as boolean) = !(s[key] as boolean);
      });
    });
  });

  const accountInput = document.getElementById('account-name-input') as HTMLInputElement | null;
  accountInput?.addEventListener('input', () => {
    accountNameDraft = accountInput.value;
  });
  accountInput?.addEventListener('blur', (e) => {
    if (pendingRender && !(e.relatedTarget instanceof HTMLButtonElement)) {
      pendingRender = false;
      render();
    }
  });

  const authCodeInput = document.getElementById('auth-code-input') as HTMLInputElement | null;
  authCodeInput?.addEventListener('input', () => {
    authCodeDraft = authCodeInput.value;
  });
  authCodeInput?.addEventListener('blur', (e) => {
    if (pendingRender && !(e.relatedTarget instanceof HTMLButtonElement)) {
      pendingRender = false;
      render();
    }
  });

  const submitAuthCode = async () => {
    const input = document.getElementById('auth-code-input') as HTMLInputElement | null;
    const code = (input ? input.value : authCodeDraft).trim();
    if (!code || authCodeSubmitting) return;
    authCodeDraft = code;
    authCodeSubmitting = true;
    accountMessage = { text: 'Submitting authorization code...', isError: false };
    render();
    try {
      await invoke('submit_auth_code', { code });
      authCodeDraft = '';
      accountMessage = { text: 'Code sent! Finishing Antigravity sign-in...', isError: false };
    } catch (err) {
      accountMessage = { text: String(err), isError: true };
    } finally {
      authCodeSubmitting = false;
      render();
    }
  };

  document.getElementById('btn-submit-auth-code')?.addEventListener('click', () => {
    void submitAuthCode();
  });

  authCodeInput?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      void submitAuthCode();
    }
  });

  document.querySelectorAll<HTMLElement>('[data-add-account]').forEach((el) => {
    el.addEventListener('click', async () => {
      const provider = el.dataset.addAccount;
      if (!provider || accountBusy) return;
      const input = document.getElementById('account-name-input') as HTMLInputElement | null;
      const rawValue = input ? input.value : accountNameDraft;
      accountNameDraft = rawValue;
      const name = rawValue.trim() || null;
      accountBusy = true;
      pendingAuthProvider = provider;
      authCodeDraft = '';
      authCodeSubmitting = false;
      pendingRender = false;
      accountMessage = {
        text:
          provider === 'antigravity'
            ? 'Opening Google sign-in... copy the code from the browser and paste it below.'
            : `Opening ${provider} login... complete sign-in in the window.`,
        isError: false,
      };
      render();
      try {
        appState = await invoke<DesktopStatePayload>('add_account', { provider, name });
        accountNameDraft = '';
        authCodeDraft = '';
        accountMessage = { text: `Added ${provider} account successfully.`, isError: false };
      } catch (err) {
        accountMessage = { text: String(err), isError: true };
      } finally {
        accountBusy = false;
        pendingAuthProvider = null;
        authCodeSubmitting = false;
        render();
      }
    });
  });

  document.querySelectorAll<HTMLElement>('[data-remove-account]').forEach((el) => {
    el.addEventListener('click', async () => {
      const spec = el.dataset.removeAccount;
      if (!spec || accountBusy) return;
      const [provider, ...rest] = spec.split(':');
      const name = rest.join(':');
      accountBusy = true;
      accountMessage = { text: `Removing ${provider} · ${name}...`, isError: false };
      render();
      try {
        appState = await invoke<DesktopStatePayload>('remove_account', { provider, name });
        accountMessage = { text: `Removed ${provider} · ${name}.`, isError: false };
      } catch (err) {
        accountMessage = { text: String(err), isError: true };
      } finally {
        accountBusy = false;
        render();
      }
    });
  });
}

async function init(): Promise<void> {
  appState = await invoke<DesktopStatePayload>('get_state');
  render();
  await listen<DesktopStatePayload>('remaining:state', (event) => {
    appState = event.payload;
    if (isEditingTextInput()) {
      pendingRender = true;
      return;
    }
    render();
  });
}

void init();
