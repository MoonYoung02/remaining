import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import type { DesktopStatePayload, ProviderSnapshot, QuotaWindow } from './types';

const widgetEl = document.getElementById('widget') as HTMLElement;
let dragging = false;
let moved = false;

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

function remainingPercent(w?: QuotaWindow | null): number | null {
  if (!w) return null;
  if (typeof w.remaining_percent === 'number') return clamp(w.remaining_percent, 0, 100);
  if (typeof w.used_percent === 'number') return clamp(100 - w.used_percent, 0, 100);
  return null;
}

function toneClass(pct: number | null): string {
  if (pct === null) return 'tone-unknown';
  if (pct <= 15) return 'tone-critical';
  if (pct <= 35) return 'tone-warning';
  return 'tone-good';
}

function providerName(p: ProviderSnapshot, customLabels: Record<string, string>): string {
  const key = p.key || p.provider;
  const custom = customLabels[key]?.trim();
  if (custom) return custom;
  const raw = p.provider === 'ollama' ? 'Ollama Cloud' : p.name || p.provider;
  const base = raw.replace(/\s*\([^)]*\)\s*$/, '').trim() || raw;
  if (p.account) {
    const short = p.account.split('@')[0] || p.account;
    return `${base} (${short})`;
  }
  return base;
}

function renderWidget(payload: DesktopStatePayload): void {
  const list = payload.cache.providers;
  const active =
    list.find((p) => (p.key || p.provider) === payload.settings.panel_provider) ??
    list.find((p) => p.provider === payload.settings.panel_provider) ??
    list.find((p) => p.provider === 'codex') ??
    list[0];

  if (!active) {
    widgetEl.innerHTML = `<span class="widget-dot tone-unknown"></span><span class="widget-text">Remaining ...</span>`;
    return;
  }

  const five = active.windows.find((w) => w.type === '5h');
  const weekly = active.windows.find((w) => w.type === 'weekly');
  const primaryPct = remainingPercent(five ?? active.windows[0]);
  const parts: string[] = [];
  if (five) {
    const p = remainingPercent(five);
    parts.push(`5h ${p === null ? 'N/A' : Math.round(p) + '%'}`);
  }
  if (weekly) {
    const p = remainingPercent(weekly);
    parts.push(`W ${p === null ? 'N/A' : Math.round(p) + '%'}`);
  }
  if (parts.length === 0 && active.windows[0]) {
    parts.push(`${primaryPct === null ? 'N/A' : Math.round(primaryPct) + '%'}`);
  }
  const label = providerName(active, payload.settings.custom_labels || {});
  const summary = active.error ? `${label} ?` : `${label} ${parts.join(' | ')}`;

  widgetEl.innerHTML = `
    <span class="widget-dot ${toneClass(primaryPct)}"></span>
    <span class="widget-text">${summary}</span>
  `;
}

widgetEl.addEventListener('mousedown', async (e) => {
  if (e.button !== 0) return;
  dragging = true;
  moved = false;
  const win = getCurrentWindow();
  const startPos = await win.outerPosition();
  try {
    await win.startDragging();
  } catch {
    // ignore
  }
  const endPos = await win.outerPosition();
  if (startPos.x !== endPos.x || startPos.y !== endPos.y) {
    moved = true;
    await invoke('save_widget_position', { x: endPos.x, y: endPos.y });
  }
  dragging = false;
});

widgetEl.addEventListener('click', async () => {
  if (dragging || moved) {
    moved = false;
    return;
  }
  await invoke('open_main_flyout');
});

async function init() {
  const initial = await invoke<DesktopStatePayload>('get_state');
  renderWidget(initial);
  await listen<DesktopStatePayload>('remaining:state', (event) => {
    renderWidget(event.payload);
  });
}

void init();
