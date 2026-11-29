<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { api } from '../../lib/ipc';
  import { t } from '../../lib/i18n.svelte';
  import type { UiLanguage } from '../../lib/types';
  import Group from '../controls/Group.svelte';
  import Row from '../controls/Row.svelte';
  import Select from '../controls/Select.svelte';
  import Toggle from '../controls/Toggle.svelte';
  import { store } from '../store.svelte';

  const c = $derived(store.config!);
  const languages: Array<{ value: UiLanguage; label: string }> = [
    { value: 'zh-CN', label: '简体中文' },
    { value: 'en-US', label: 'English' },
  ];
  const idle = $derived([
    { value: 60, label: t('time.after1m') },
    { value: 600, label: t('time.after10m') },
    { value: 1800, label: t('time.after30m') },
    { value: 0, label: t('time.never') },
  ]);
  const historyLimits = $derived([
    { value: 50, label: t('general.historyLimitOpt', { n: 50 }) },
    { value: 100, label: t('general.historyLimitOpt', { n: 100 }) },
    { value: 200, label: t('general.historyLimitOpt', { n: 200 }) },
  ]);

  let historyCount = $state<number | null>(null);
  let confirmingClear = $state(false);
  let cancelBtn = $state<HTMLButtonElement>();

  async function refreshHistoryCount() {
    try {
      const list = await api.getHistory();
      historyCount = list.length;
    } catch {
      historyCount = 0;
    }
  }

  onMount(() => {
    void refreshHistoryCount();
  });

  async function askClearHistory() {
    confirmingClear = true;
    await tick();
    cancelBtn?.focus();
  }

  async function clearHistory() {
    confirmingClear = false;
    try {
      await api.clearHistory();
      historyCount = 0;
    } catch {
      await refreshHistoryCount();
    }
  }
</script>

<Group title={t('general.groupStart')}>
  <Row title={t('general.uiLanguage')} id="g-lang">
    <Select labelledby="g-lang" value={c.general.uiLanguage} options={languages} onchange={(v) => (c.general.uiLanguage = v)} />
  </Row>
  <Row title={t('general.autostart')} desc={t('general.autostartDesc')} id="g-auto">
    <Toggle labelledby="g-auto" checked={c.general.autostart} onchange={(v) => (c.general.autostart = v)} />
  </Row>
  <Row title={t('general.checkUpdates')} desc={t('general.checkUpdatesDesc')} id="g-update">
    <Toggle labelledby="g-update" checked={c.general.checkUpdates} onchange={(v) => (c.general.checkUpdates = v)} />
  </Row>
</Group>

<Group title={t('general.groupCapture')}>
  <Row title={t('general.snap')} desc={t('general.snapDesc')} id="g-snap">
    <Toggle labelledby="g-snap" checked={c.overlay.snapWindows} onchange={(v) => (c.overlay.snapWindows = v)} />
  </Row>
  <Row title={t('general.magnifier')} desc={t('general.magnifierDesc')} id="g-mag">
    <Toggle labelledby="g-mag" checked={c.overlay.magnifier} onchange={(v) => (c.overlay.magnifier = v)} />
  </Row>
</Group>

<Group title={t('general.groupHistory')}>
  <Row title={t('general.historyEnabled')} desc={t('general.historyEnabledDesc')} id="g-hist-on">
    <Toggle labelledby="g-hist-on" checked={c.history.enabled} onchange={(v) => (c.history.enabled = v)} />
  </Row>
  <Row title={t('general.historyLimit')} desc={t('general.historyLimitDesc')} id="g-hist-limit">
    <Select
      labelledby="g-hist-limit"
      width={140}
      value={historyLimits.some((o) => o.value === c.history.maxEntries) ? c.history.maxEntries : 100}
      options={historyLimits}
      onchange={(v) => {
        c.history.maxEntries = v;
        if (historyCount != null && historyCount > v) historyCount = v;
      }}
    />
  </Row>
  <Row
    title={t('general.historyData')}
    desc={historyCount == null ? undefined : historyCount > 0 ? t('general.historyCount', { n: historyCount }) : t('general.historyEmpty')}
  >
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="inline-actions"
      onkeydown={(e) => {
        if (confirmingClear && e.key === 'Escape') {
          e.stopPropagation();
          confirmingClear = false;
        }
      }}
    >
      {#if confirmingClear}
        <span class="confirm-text" role="alert">{t('general.historyClearConfirm')}</span>
        <button class="btn sm danger" onclick={clearHistory}>{t('general.historyClear')}</button>
        <button class="btn sm subtle" bind:this={cancelBtn} onclick={() => (confirmingClear = false)}>{t('tr.cancel')}</button>
      {:else}
        <button class="btn sm subtle" disabled={!historyCount} onclick={askClearHistory}>{t('general.historyClear')}</button>
      {/if}
    </div>
  </Row>
</Group>

<Group title={t('general.groupMemory')}>
  <Row title={t('general.popupIdle')} desc={t('general.popupIdleDesc')} id="g-idle">
    <Select
      labelledby="g-idle"
      width={160}
      value={idle.some((o) => o.value === c.ui.popupIdleDestroySecs) ? c.ui.popupIdleDestroySecs : 600}
      options={idle}
      onchange={(v) => (c.ui.popupIdleDestroySecs = v)}
    />
  </Row>
</Group>

<style>
  .inline-actions {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .confirm-text {
    font-size: 13px;
    color: var(--text-1);
    white-space: nowrap;
  }
  .btn.danger {
    color: var(--critical);
  }
</style>
