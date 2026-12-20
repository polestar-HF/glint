import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

const UI_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

let server;
let hotkeys;
let engines;
let theme;
let errors;
let langs;
let i18n;
let sessionMod;

before(async () => {
  server = await createServer({
    root: UI_ROOT,
    server: { middlewareMode: true },
    appType: 'custom',
    logLevel: 'silent',
  });
  hotkeys = await server.ssrLoadModule('/src/lib/hotkeys.ts');
  engines = await server.ssrLoadModule('/src/lib/engines.ts');
  theme = await server.ssrLoadModule('/src/lib/theme.ts');
  errors = await server.ssrLoadModule('/src/lib/errors.ts');
  langs = await server.ssrLoadModule('/src/lib/langs.ts');
  i18n = await server.ssrLoadModule('/src/lib/i18n.svelte.ts');
  sessionMod = await server.ssrLoadModule('/src/popup/session.svelte.ts');
});

after(async () => {
  await server?.close();
});

function relativeLuminance(hex) {
  const clean = hex.replace('#', '');
  const toLinear = (c) => {
    const s = parseInt(c, 16) / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const r = toLinear(clean.slice(0, 2));
  const g = toLinear(clean.slice(2, 4));
  const b = toLinear(clean.slice(4, 6));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastOnWhite(hex) {
  return (1.0 + 0.05) / (relativeLuminance(hex) + 0.05);
}

describe('hotkeys contract', () => {
  it('normalizes modifier order and formats Super as Win for display', () => {
    const c = hotkeys.parseChord('shift+win+ctrl+KeyA');
    assert.equal(hotkeys.formatChord(c), 'Ctrl+Shift+Super+A');
    assert.deepEqual(hotkeys.chordParts('Super+Alt+ArrowUp'), ['Alt', 'Win', '↑']);
  });

  it('enforces local validation rules (modifiers, shift-only, reserved, editing, duplicates)', () => {
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Q'), [])?.key, 'hk.needModifier');
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('F13'), []), null);
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('PrintScreen'), []), null);
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Pause'), []), null);
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Shift+A'), [])?.key, 'hk.shiftOnly');
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Shift+F5'), []), null);
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Super+Shift+S'), [])?.key, 'hk.reserved');
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Alt+Tab'), [])?.key, 'hk.reserved');
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Ctrl+C'), [])?.key, 'hk.editing');
    assert.equal(
      hotkeys.validateChord(hotkeys.parseChord('Alt+Q'), [{ name: 'Translate', acc: 'alt+q' }])?.key,
      'hk.duplicate',
    );
    assert.equal(hotkeys.validateChord(hotkeys.parseChord('Alt+Q'), []), null);
  });
});

describe('engines contract (v0.2 multi-LLM validation)', () => {
  it('mirrors backend validation rules for openai and anthropic', () => {
    assert.deepEqual(engines.requiredFields({ id: 'openai', kind: 'openai', enabled: true }), ['apiKey']);
    assert.deepEqual(
      engines.requiredFields({ id: 'o1', kind: 'openai', enabled: true, baseUrl: 'https://api.openai.com/v1' }),
      ['apiKey'],
    );
    assert.deepEqual(
      engines.requiredFields({ id: 'o2', kind: 'openai', enabled: true, baseUrl: 'http://localhost:11434/v1' }),
      ['model'],
    );
    assert.deepEqual(
      engines.requiredFields({ id: 'o3', kind: 'openai', enabled: true, baseUrl: 'https://api.deepseek.com/v1' }),
      ['apiKey', 'model'],
    );
    assert.deepEqual(engines.requiredFields({ id: 'claude', kind: 'anthropic', enabled: true }), ['apiKey']);
    assert.deepEqual(
      engines.requiredFields({ id: 'a1', kind: 'anthropic', enabled: true, baseUrl: 'https://proxy.example/v1' }),
      [],
    );
  });

  it('generates unique user engine ids in <kind>-<6 [a-z0-9]> format and protects built-ins', () => {
    const id = engines.newEngineId('openai', ['openai-000000']);
    assert.match(id, /^openai-[a-z0-9]{6}$/);
    assert.equal(engines.isUserAdded({ id: 'google' }), false);
    assert.equal(engines.isUserAdded({ id }), true);
  });

  it('normalizes partial configs without losing defaults', () => {
    const cfg = engines.normalizeConfig({ ui: { fontSize: 18 } });
    assert.equal(cfg.ui.fontSize, 18);
    assert.equal(cfg.ui.accent, theme.DEFAULT_ACCENT);
    assert.equal(cfg.translate.engines.length, 7);
  });
});

describe('theme and accessibility contrast contract', () => {
  it('ensures curated accents meet WCAG AA contrast on white (>= 3:1 UI; >= 4.5:1 classic set)', () => {
    for (const a of theme.ACCENTS) {
      const ratio = contrastOnWhite(a.hex);
      const min = a.id === 'prism' ? 3.0 : 4.5;
      assert.ok(ratio >= min, `Accent ${a.id} (${a.hex}) contrast ${ratio.toFixed(2)}:1 < ${min}:1`);
    }
  });

  it('normalizes 3- and 6-digit hex and clamps font size to [12, 22]', () => {
    assert.equal(theme.normalizeHex('#0af'), '#00AAFF');
    assert.equal(theme.normalizeHex('invalid'), null);
    assert.equal(theme.clampFontSize(8), 12);
    assert.equal(theme.clampFontSize(40), 22);
    assert.equal(theme.clampFontSize(15), 15);
  });
});

describe('popup session state machine contract', () => {
  it('ignores stale session events and deduplicates replayed deltas by seq', () => {
    const s = new sessionMod.Session(() => [{ id: 'google', name: 'Google' }]);
    s.start({ sessionId: 5, mode: 'translate', origin: 'ocr', sourceLang: 'auto', targetLang: 'zh-Hans' });
    s.trStart({ sessionId: 5, engineId: 'google', engineName: 'Google' });
    s.trDelta({ sessionId: 5, engineId: 'google', delta: '你好', seq: 0 });
    // Replay seq 0 and older session event must be ignored
    s.trDelta({ sessionId: 5, engineId: 'google', delta: '你好', seq: 0 });
    s.trDelta({ sessionId: 4, engineId: 'google', delta: 'STALE', seq: 1 });
    // Replayed trStart must not wipe streaming text
    s.trStart({ sessionId: 5, engineId: 'google', engineName: 'Google' });
    assert.equal(s.results[0].text, '你好');
    assert.equal(s.results[0].status, 'streaming');
  });

  it('resets transient flags and collapsed state when starting a new session', () => {
    const s = new sessionMod.Session(() => [{ id: 'google', name: 'Google' }]);
    s.start({ sessionId: 1, mode: 'translate', origin: 'ocr', sourceLang: 'auto', targetLang: 'zh-Hans' });
    s.sourceCollapsed = true;
    s.langChangedEarly = true;
    s.start({ sessionId: 2, mode: 'translate', origin: 'input', sourceLang: 'auto', targetLang: 'zh-Hans' });
    assert.equal(s.sourceCollapsed, false);
    assert.equal(s.langChangedEarly, false);
    assert.equal(s.expectRetranslate, null);
    assert.ok(s.focusTick > 0);
  });

  it('normalizes BCP-47 region/case/underscore variants in langName and htmlLang', () => {
    assert.equal(langs.htmlLang('zh-Hans'), 'zh-CN');
    assert.equal(langs.htmlLang('zh-hans'), 'zh-CN');
    assert.equal(langs.htmlLang('zh-Hant'), 'zh-TW');
    assert.equal(langs.htmlLang('ja'), 'ja');
    assert.equal(langs.htmlLang('en_GB'), 'en-GB');
    assert.equal(langs.htmlLang(' AUTO '), undefined);
    assert.equal(langs.htmlLang(''), undefined);

    const prev = i18n.i18n.locale;
    try {
      i18n.setLocale('zh-CN');
      assert.equal(langs.langName('en_GB'), '英语');
      assert.equal(langs.langName(' EN-us '), '英语');
      assert.equal(langs.langName('zh-hans'), '简体中文');
      assert.equal(langs.langName('toString'), 'toString');
      i18n.setLocale('en-US');
      assert.equal(langs.langName('en_GB'), 'English');
      assert.equal(langs.langName('zh-Hans', true), 'Chinese (S)');
      assert.equal(langs.langName('zh-hant', true), 'Chinese (T)');
      assert.equal(langs.langName(' AUTO '), 'Detect');
    } finally {
      i18n.setLocale(prev);
    }
  });

  it('localizes known error codes in both zh-CN and en-US', () => {
    const prev = i18n.i18n.locale;
    try {
      for (const locale of ['zh-CN', 'en-US']) {
        i18n.setLocale(locale);
        const res = errors.describeError({ code: 'rate_limited', message: 'raw', retryAfterSecs: 30 }, true);
        assert.ok(res.text && res.text !== 'raw');
        assert.ok(res.hint);
      }
    } finally {
      i18n.setLocale(prev);
    }
  });
});
