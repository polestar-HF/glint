<script lang="ts">
  import { tick } from 'svelte';
  import Icon from '../lib/Icon.svelte';
  import { api } from '../lib/ipc';
  import { i18n, t } from '../lib/i18n.svelte';
  import { langName } from '../lib/langs';
  import type { HistoryEntry } from '../lib/types';

  interface Props {
    open?: boolean;
    /** Reports how tall the window must be while the menu is open (0 when closed). */
    onneed: (px: number) => void;
    onselect?: () => void;
  }
  let { open = $bindable(false), onneed, onselect }: Props = $props();

  let entries = $state<HistoryEntry[]>([]);
  let loading = $state(false);
  let query = $state('');
  let confirming = $state(false);

  let anchorEl = $state<HTMLButtonElement>();
  let menuEl = $state<HTMLDivElement>();
  let searchEl = $state<HTMLInputElement>();

  const filtered = $derived.by(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return entries;
    return entries.filter(
      (e) =>
        e.text.toLowerCase().includes(needle) ||
        e.translations.some((tr) => tr.text.toLowerCase().includes(needle)),
    );
  });

  export function toggle() {
    if (open) close(true);
    else openMenu();
  }

  function openMenu() {
    open = true;
    query = '';
    confirming = false;
    loading = true;
    api
      .getHistory()
      .then((list) => {
        entries = list;
      })
      .catch(() => {
        entries = [];
      })
      .finally(() => {
        loading = false;
        void tick().then(() => {
          reportHeight();
          if (entries.length > 0) searchEl?.focus();
        });
      });
  }

  function close(refocus = true) {
    if (!open) return;
    open = false;
    confirming = false;
    onneed(0);
    if (refocus) anchorEl?.focus();
  }

  function reportHeight() {
    if (!open || !menuEl) return;
    onneed(menuEl.offsetTop + menuEl.offsetHeight + 8);
  }

  async function pick(entry: HistoryEntry) {
    close(false);
    try {
      await api.loadHistoryEntry(entry.id);
      onselect?.();
    } catch {
      /* ignore */
    }
  }

  async function remove(id: number) {
    entries = entries.filter((e) => e.id !== id);
    try {
      await api.deleteHistoryEntry(id);
    } catch {
      /* ignore */
    }
    void tick().then(reportHeight);
  }

  async function clearAll() {
    confirming = false;
    entries = [];
    try {
      await api.clearHistory();
    } catch {
      /* ignore */
    }
    void tick().then(reportHeight);
  }

  function oneLine(text: string): string {
    return text.replace(/\s+/g, ' ').trim();
  }

  function pairLabel(e: HistoryEntry): string {
    if (e.mode === 'ocr') return t('popup.ocrTitle');
    const src = e.sourceLang === 'auto' && e.detectedLang ? e.detectedLang : e.sourceLang;
    return `${langName(src, true)} → ${langName(e.targetLang, true)}`;
  }

  function relativeTime(atSec: number): string {
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - atSec);
    if (diff < 60) return t('popup.historyJustNow');
    if (diff < 3600) return t('popup.historyMinsAgo', { n: Math.floor(diff / 60) });
    if (diff < 86400) return t('popup.historyHoursAgo', { n: Math.floor(diff / 3600) });
    if (diff < 86400 * 7) return t('popup.historyDaysAgo', { n: Math.floor(diff / 86400) });
    return new Intl.DateTimeFormat(i18n.locale, { month: 'short', day: 'numeric' }).format(new Date(atSec * 1000));
  }

  function onMenuKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      if (confirming) confirming = false;
      else close(true);
    }
  }

  $effect(() => {
    if (!open || !menuEl) return;
    const el = menuEl;
    reportHeight();
    const ro = new ResizeObserver(() => reportHeight());
    ro.observe(el);
    const away = (e: PointerEvent) => {
      const target = e.target as Node;
      if (!el.contains(target) && !anchorEl?.contains(target)) close(false);
    };
    const blur = () => close(false);
    window.addEventListener('pointerdown', away, true);
    window.addEventListener('blur', blur);
    return () => {
      ro.disconnect();
      window.removeEventListener('pointerdown', away, true);
      window.removeEventListener('blur', blur);
    };
  });
</script>

<button
  class="icon-btn"
  bind:this={anchorEl}
  aria-haspopup="dialog"
  aria-expanded={open}
  title={t('popup.history')}
  aria-label={t('popup.history')}
  onclick={toggle}
>
  <Icon name="history" solid={open} />
</button>

{#if open}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="history-menu"
    bind:this={menuEl}
    role="dialog"
    aria-label={t('popup.historyTitle')}
    tabindex="-1"
    onkeydown={onMenuKey}
  >
    <div class="history-head">
      <span class="history-title">
        {t('popup.historyTitle')}
        {#if entries.length > 0}<span class="history-count tnum">{entries.length}</span>{/if}
      </span>
      <span class="grow"></span>
      {#if entries.length > 0}
        {#if confirming}
          <span class="history-confirm-label">{t('popup.historyClearConfirm')}</span>
          <button class="text-btn history-danger" onclick={clearAll}>{t('popup.historyClear')}</button>
          <button class="text-btn" onclick={() => (confirming = false)}>{t('tr.cancel')}</button>
        {:else}
          <button class="text-btn" onclick={() => (confirming = true)}>{t('popup.historyClear')}</button>
        {/if}
      {/if}
    </div>

    {#if entries.length > 0}
      <div class="history-search-wrap">
        <input
          class="history-search"
          bind:this={searchEl}
          bind:value={query}
          type="search"
          spellcheck="false"
          placeholder={t('popup.historySearch')}
          aria-label={t('popup.historySearch')}
        />
      </div>
    {/if}

    <div class="history-list">
      {#if loading && entries.length === 0}
        <div class="history-empty">{t('popup.historyTitle')}…</div>
      {:else if entries.length === 0}
        <div class="history-empty">{t('popup.historyEmpty')}</div>
      {:else if filtered.length === 0}
        <div class="history-empty">{t('popup.historyNoMatch')}</div>
      {:else}
        {#each filtered as entry (entry.id)}
          <div class="history-row">
            <button class="history-pick" onclick={() => pick(entry)}>
              <span class="history-src">{oneLine(entry.text)}</span>
              {#if entry.mode === 'translate' && entry.translations[0]?.text}
                <span class="history-tr">{oneLine(entry.translations[0].text)}</span>
              {/if}
              <span class="history-meta tnum">
                <span>{pairLabel(entry)}</span>
                <span>·</span>
                <span>{relativeTime(entry.at)}</span>
              </span>
            </button>
            <button
              class="icon-btn sm history-del"
              title={t('popup.historyDelete')}
              aria-label={t('popup.historyDelete')}
              onclick={() => remove(entry.id)}
            >
              <Icon name="trash" />
            </button>
          </div>
        {/each}
      {/if}
    </div>
  </div>
{/if}
