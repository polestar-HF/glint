#!/usr/bin/env node
// Executable architecture, IPC, config, security, and design-system contract checks.
// Replaces unstructured prose rules with fast, deterministic CI verification.
//
// Usage:
//   node scripts/check-contracts.mjs              # source-level checks
//   node scripts/check-contracts.mjs --check-dist # also verify built ui/dist bundle budgets

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const checkDist = process.argv.includes('--check-dist');

const errors = [];
let checksPassed = 0;

function read(rel) {
  return fs.readFileSync(path.join(ROOT, rel), 'utf8').replace(/\r\n/g, '\n');
}

function walk(rel, exts) {
  const out = [];
  const normRel = rel.replace(/\\/g, '/');
  const start = path.join(ROOT, normRel);
  if (!fs.existsSync(start)) return out;
  for (const entry of fs.readdirSync(start, { withFileTypes: true })) {
    const childRel = path.posix.join(normRel, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === 'node_modules' || entry.name === 'dist' || entry.name === 'target') continue;
      out.push(...walk(childRel, exts));
    } else if (!exts || exts.some((e) => entry.name.endsWith(e))) {
      out.push(childRel);
    }
  }
  return out.sort();
}

function check(name, fn) {
  const before = errors.length;
  fn();
  if (errors.length === before) checksPassed += 1;
}

function fail(msg) {
  errors.push(msg);
}

function assertEq(actual, expected, label) {
  if (actual !== expected) {
    fail(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
  }
}

function assertSetEq(actualSet, expectedSet, label) {
  const missing = [...expectedSet].filter((x) => !actualSet.has(x)).sort();
  const extra = [...actualSet].filter((x) => !expectedSet.has(x)).sort();
  if (missing.length) fail(`${label}: missing ${JSON.stringify(missing)}`);
  if (extra.length) fail(`${label}: unexpected ${JSON.stringify(extra)}`);
}

// ── 1. Workspace crate boundaries, profiles, lints, and version sync ──────────

check('crate-boundaries', () => {
  const libCrates = ['crates/glint-overlay', 'crates/glint-ocr', 'crates/glint-translate'];
  for (const crate of libCrates) {
    const toml = read(`${crate}/Cargo.toml`);
    if (/^\s*tauri\b/m.test(toml) || /tauri-/m.test(toml)) {
      fail(`${crate}/Cargo.toml must not depend on tauri`);
    }
    if (/^\s*anyhow\b/m.test(toml)) {
      fail(`${crate}/Cargo.toml must use thiserror, not anyhow (anyhow is src-tauri only)`);
    }
    if (!/\[lints\]\s*\n\s*workspace\s*=\s*true/m.test(toml)) {
      fail(`${crate}/Cargo.toml must inherit [lints] workspace = true`);
    }
  }

  for (const manifest of ['Cargo.toml', ...libCrates.map((c) => `${c}/Cargo.toml`), 'src-tauri/Cargo.toml']) {
    const toml = read(manifest);
    if (/^\s*winapi\b/m.test(toml)) {
      fail(`${manifest} must not use winapi (use the windows crate)`);
    }
  }

  const rootToml = read('Cargo.toml');
  if (/\[profile\.release\][\s\S]*?panic\s*=\s*"abort"/.test(rootToml)) {
    fail('Cargo.toml [profile.release] must keep unwinding (no panic = "abort")');
  }
  for (const pkg of ['glint-overlay', 'glint-ocr']) {
    const re = new RegExp(`\\[profile\\.dev\\.package\\.${pkg}\\][\\s\\S]*?opt-level\\s*=\\s*3`);
    if (!re.test(rootToml)) {
      fail(`Cargo.toml must set [profile.dev.package.${pkg}] opt-level = 3`);
    }
  }
  if (!/\[workspace\.lints\.clippy\][\s\S]*?unwrap_used\s*=\s*"deny"/.test(rootToml)) {
    fail('Cargo.toml must deny clippy::unwrap_used in [workspace.lints.clippy]');
  }
  if (!/\[lints\]\s*\n\s*workspace\s*=\s*true/m.test(read('src-tauri/Cargo.toml'))) {
    fail('src-tauri/Cargo.toml must inherit [lints] workspace = true');
  }
});

check('version-sync', () => {
  const rootToml = read('Cargo.toml');
  const cargoVer = rootToml.match(/\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m)?.[1];
  const tauriConf = JSON.parse(read('src-tauri/tauri.conf.json'));
  const uiPkg = JSON.parse(read('ui/package.json'));
  const ipcTs = read('ui/src/lib/ipc.ts');
  const ipcFallbackVer = ipcTs.match(/appVersion:\s*\(\)\s*=>[\s\S]*?Promise\.resolve\('([^']+)'\)/)?.[1];

  if (!cargoVer) fail('Could not read [workspace.package].version from Cargo.toml');
  assertEq(tauriConf.version, cargoVer, 'src-tauri/tauri.conf.json version');
  assertEq(uiPkg.version, cargoVer, 'ui/package.json version');
  assertEq(ipcFallbackVer, cargoVer, 'ui/src/lib/ipc.ts fallback appVersion()');
});

// ── 2. IPC command & event parity (Rust ↔ TypeScript) ─────────────────────────

check('ipc-commands-parity', () => {
  const libRs = read('src-tauri/src/lib.rs');
  const handlerBlock = libRs.match(/tauri::generate_handler!\[([\s\S]*?)\]/)?.[1] ?? '';
  const rustCmds = new Set([...handlerBlock.matchAll(/commands::([a-z0-9_]+)/g)].map((m) => m[1]));

  const ipcTs = read('ui/src/lib/ipc.ts');
  const tsCmds = new Set(
    [...ipcTs.matchAll(/call<[^>]+>\('([^']+)'/g)]
      .map((m) => m[1])
      .filter((name) => !name.startsWith('plugin:')),
  );

  if (rustCmds.size === 0) fail('No Tauri commands parsed from src-tauri/src/lib.rs');
  assertSetEq(tsCmds, rustCmds, 'IPC commands (ui/src/lib/ipc.ts vs src-tauri/src/lib.rs)');
});

check('ipc-events-parity', () => {
  const typesTs = read('ui/src/lib/types.ts');
  const eventMapBlock = typesTs.match(/export interface EventMap \{([\s\S]*?)\}/)?.[1] ?? '';
  const tsEvents = new Set([...eventMapBlock.matchAll(/'([^']+)':/g)].map((m) => m[1]));

  const rustEvents = new Set();
  for (const f of walk('src-tauri/src', ['.rs'])) {
    const src = read(f);
    for (const m of src.matchAll(/\.emit\(\s*"([^"]+)"/g)) rustEvents.add(m[1]);
  }
  if (tsEvents.size === 0) fail('No EventMap keys parsed from ui/src/lib/types.ts');
  assertSetEq(tsEvents, rustEvents, 'IPC events (EventMap vs src-tauri .emit)');
});

// ── 3. Error code, language, engine, and default config parity ────────────────

check('error-codes-parity', () => {
  const trLib = read('crates/glint-translate/src/lib.rs');
  const codeFn = trLib.match(/pub fn code\(&self\)[\s\S]*?\n    \}/)?.[0] ?? '';
  const rustCodes = new Set(
    [...codeFn.matchAll(/=>\s*"([a-z_]+)"/g)].map((m) => m[1]).filter((c) => c !== 'failed'),
  );

  const errorsTs = read('ui/src/lib/errors.ts');
  const knownBlock = errorsTs.match(/const KNOWN = new Set\(\[([\s\S]*?)\]\);/)?.[1] ?? '';
  const uiCodes = new Set([...knownBlock.matchAll(/'([a-z_]+)'/g)].map((m) => m[1]));

  if (rustCodes.size === 0) fail('No TranslateError::code values parsed');
  assertSetEq(uiCodes, rustCodes, 'TranslateError::code vs ui/src/lib/errors.ts KNOWN');

  const i18n = read('ui/src/lib/i18n.svelte.ts');
  for (const c of rustCodes) {
    if (!i18n.includes(`'err.${c}':`)) {
      fail(`ui/src/lib/i18n.svelte.ts missing localization key 'err.${c}'`);
    }
  }
});

check('language-codes-parity', () => {
  const langsRs = read('crates/glint-translate/src/langs.rs');
  const codeFn = langsRs.match(/pub fn code\(self\)[\s\S]*?\n    \}/)?.[0] ?? '';
  const rustLangs = new Set(
    [...codeFn.matchAll(/Lang::\w+\s*=>\s*"([^"]+)"/g)].map((m) => m[1]).filter((l) => l !== 'auto'),
  );

  const langsTs = read('ui/src/lib/langs.ts');
  const arr = langsTs.match(/export const LANGS = \[([\s\S]*?)\] as const;/)?.[1] ?? '';
  const uiLangs = new Set([...arr.matchAll(/'([^']+)'/g)].map((m) => m[1]));

  if (rustLangs.size === 0) fail('No Lang::code values parsed');
  assertSetEq(uiLangs, rustLangs, 'BCP-47 LANGS (ui/src/lib/langs.ts vs glint-translate/src/langs.rs)');
});

check('builtin-engines-and-defaults-parity', () => {
  const trLib = read('crates/glint-translate/src/lib.rs');
  const defFn = trLib.match(/pub fn default_engines\(\)[\s\S]*?\n\}/)?.[0] ?? '';
  const rustIds = [...defFn.matchAll(/mk\(\s*"([^"]+)"/g)].map((m) => m[1]);

  const enginesTs = read('ui/src/lib/engines.ts');
  const builtinBlock = enginesTs.match(/export const BUILTIN_IDS[\s\S]*?new Set\(\[([^\]]+)\]\)/)?.[1] ?? '';
  const uiBuiltinIds = [...builtinBlock.matchAll(/'([^']+)'/g)].map((m) => m[1]);
  assertEq(JSON.stringify(uiBuiltinIds), JSON.stringify(rustIds), 'BUILTIN_IDS order/set vs default_engines()');

  // Accent sync across Rust config, overlay default, CSS tokens, theme.ts, and engines.ts
  const configRs = read('src-tauri/src/config.rs');
  const overlayRs = read('crates/glint-overlay/src/lib.rs');
  const tokensCss = read('ui/src/styles/tokens.css');
  const themeTs = read('ui/src/lib/theme.ts');

  const cfgAccent = configRs.match(/accent:\s*"(#[0-9a-fA-F]{6})"\.into\(\)/)?.[1]?.toUpperCase();
  const cfgFallbackRgb = configRs.match(/accent_rgb\(&self\)[\s\S]*?0x([0-9a-fA-F]{6})/)?.[1]?.toUpperCase();
  const overlayRgb = overlayRs.match(/impl Default for OverlayOptions[\s\S]*?accent:\s*0x([0-9a-fA-F]{6})/)?.[1]?.toUpperCase();
  const cssAccent = tokensCss.match(/--accent-base:\s*(#[0-9a-fA-F]{6})/)?.[1]?.toUpperCase();
  const themeAccent = themeTs.match(/export const DEFAULT_ACCENT = '(#[0-9a-fA-F]{6})'/)?.[1]?.toUpperCase();
  const uiCfgAccent = enginesTs.match(/ui:\s*\{[^}]*accent:\s*'(#[0-9a-fA-F]{6})'/)?.[1]?.toUpperCase();

  assertEq(cfgAccent ? cfgAccent.slice(1) : null, cfgFallbackRgb, 'config.rs accent vs accent_rgb() fallback');
  assertEq(overlayRgb, cfgFallbackRgb, 'glint-overlay OverlayOptions::default().accent vs config.rs');
  assertEq(cssAccent, cfgAccent, 'tokens.css --accent-base vs config.rs');
  assertEq(themeAccent, cfgAccent, 'theme.ts DEFAULT_ACCENT vs config.rs');
  assertEq(uiCfgAccent, cfgAccent, 'engines.ts defaultConfig().ui.accent vs config.rs');

  // Key numeric & hotkey defaults sync between config.rs and engines.ts defaultConfig()
  const rustIdleUnload = Number(configRs.match(/idle_unload_secs:\s*(\d+)/)?.[1]);
  const uiIdleUnload = Number(enginesTs.match(/idleUnloadSecs:\s*(\d+)/)?.[1]);
  assertEq(uiIdleUnload, rustIdleUnload, 'defaultConfig().ocr.idleUnloadSecs vs config.rs');

  const rustPopupIdle = Number(configRs.match(/popup_idle_destroy_secs:\s*(\d+)/)?.[1]);
  const uiPopupIdle = Number(enginesTs.match(/popupIdleDestroySecs:\s*(\d+)/)?.[1]);
  assertEq(uiPopupIdle, rustPopupIdle, 'defaultConfig().ui.popupIdleDestroySecs vs config.rs');

  const rustMaxHistory = Number(configRs.match(/max_entries:\s*(\d+)/)?.[1]);
  const uiMaxHistory = Number(enginesTs.match(/maxEntries:\s*(\d+)/)?.[1]);
  assertEq(uiMaxHistory, rustMaxHistory, 'defaultConfig().history.maxEntries vs config.rs');

  for (const [rustKey, uiKey] of [
    ['translate', 'translate'],
    ['ocr', 'ocr'],
    ['silent_ocr', 'silentOcr'],
    ['selection', 'selection'],
    ['input', 'input'],
  ]) {
    const rVal = configRs.match(new RegExp(`impl Default for Hotkeys[\\s\\S]*?${rustKey}:\\s*"([^"]+)"`))?.[1];
    const uVal = enginesTs.match(new RegExp(`hotkeys:\\s*\\{[^}]*${uiKey}:\\s*'([^']+)'`))?.[1];
    assertEq(uVal, rVal, `default hotkey ${uiKey} vs config.rs`);
  }
});

// ── 4. i18n completeness, placeholder parity & tone lint ──────────────────────

check('i18n-parity-and-voice', () => {
  const src = read('ui/src/lib/i18n.svelte.ts');
  const zhBlock = src.match(/const zh = \{([\s\S]*?)\} as const;/)?.[1];
  const enBlock = src.match(/const en: Record<MessageKey, string> = \{([\s\S]*?)\};/)?.[1];
  if (!zhBlock || !enBlock) {
    fail('Could not parse zh/en dictionaries in ui/src/lib/i18n.svelte.ts');
    return;
  }

  const parseDict = (block) => {
    const map = new Map();
    for (const m of block.matchAll(/^\s*'([^']+)':\s*'((?:\\'|[^'])*)',/gm)) {
      map.set(m[1], m[2]);
    }
    return map;
  };
  const zh = parseDict(zhBlock);
  const en = parseDict(enBlock);
  assertSetEq(new Set(en.keys()), new Set(zh.keys()), 'i18n en keys vs zh keys');

  const placeholders = (s) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort().join(',');
  for (const [key, zVal] of zh) {
    const eVal = en.get(key);
    if (eVal === undefined) continue;
    if (placeholders(zVal) !== placeholders(eVal)) {
      fail(`i18n placeholder mismatch for '${key}': zh={${placeholders(zVal)}} vs en={${placeholders(eVal)}}`);
    }
    for (const [locale, val] of [['zh-CN', zVal], ['en-US', eVal]]) {
      if (/[!！✨]/.test(val) || val.includes('智能')) {
        fail(`i18n voice rule violation in ${locale} '${key}': ${JSON.stringify(val)}`);
      }
    }
  }
});

// ── 5. Security (CSP), window config, iconography, and UI invariants ──────────

check('csp-and-no-inline-styles', () => {
  const conf = JSON.parse(read('src-tauri/tauri.conf.json'));
  const sec = conf.app?.security ?? {};
  const csp = sec.csp ?? '';
  if (!csp) fail('src-tauri/tauri.conf.json must define app.security.csp');
  if (csp.includes('unsafe-inline') || csp.includes('unsafe-eval')) {
    fail(`CSP must not allow unsafe-inline or unsafe-eval: ${csp}`);
  }
  if (sec.dangerousDisableAssetCspModification) {
    fail('Do not enable dangerousDisableAssetCspModification');
  }

  for (const rel of ['ui/popup.html', 'ui/settings.html', ...walk('ui/src', ['.svelte'])]) {
    const txt = read(rel);
    if (/\bstyle\s*=\s*["']/.test(txt)) {
      fail(`${rel}: inline style="..." attribute violates strict CSP (use CSS classes or Svelte style: directives)`);
    }
  }
});

check('no-web-fonts-and-reduced-motion', () => {
  for (const rel of ['ui/popup.html', 'ui/settings.html', ...walk('ui/src', ['.css', '.svelte', '.ts'])]) {
    const txt = read(rel);
    if (/@font-face\b/i.test(txt) || /fonts\.googleapis\.com/i.test(txt)) {
      fail(`${rel}: web fonts are forbidden (system font stack only for instant first paint)`);
    }
  }
  const tokens = read('ui/src/styles/tokens.css');
  if (!/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{[\s\S]*?--dur-1:\s*0ms;[\s\S]*?--dur-2:\s*0ms;/m.test(tokens)) {
    fail('ui/src/styles/tokens.css must zero --dur-1 and --dur-2 under prefers-reduced-motion: reduce');
  }
});

check('iconography-sync-and-single-family', () => {
  const builder = read('scripts/build-ui-icons.cjs');
  const mapBlock = builder.match(/const MAP = \{([\s\S]*?)\};/)?.[1] ?? '';
  const mapKeys = new Set(
    [...mapBlock.matchAll(/^\s*(?:'([^']+)'|([a-z]+))\s*:/gm)].map((m) => m[1] ?? m[2]),
  );

  const iconsTs = read('ui/src/lib/icons.ts');
  const iconsBlock = iconsTs.match(/export const icons = \{([\s\S]*?)\} satisfies/m)?.[1] ?? '';
  const iconKeys = new Set(
    [...iconsBlock.matchAll(/^  (?:'([^']+)'|([a-z]+)): \{/gm)].map((m) => m[1] ?? m[2]),
  );
  if (mapKeys.size === 0) fail('Could not parse MAP from scripts/build-ui-icons.cjs');
  assertSetEq(iconKeys, mapKeys, 'ui/src/lib/icons.ts keys vs scripts/build-ui-icons.cjs MAP');

  // Allow <svg> only in Icon.svelte, BrandMark.svelte, and browser-preview caption chrome in Settings.svelte
  const allowedSvg = new Set([
    'ui/src/lib/Icon.svelte',
    'ui/src/lib/BrandMark.svelte',
    'ui/src/settings/Settings.svelte',
  ]);
  for (const rel of walk('ui/src', ['.svelte'])) {
    if (!allowedSvg.has(rel) && /<svg\b/i.test(read(rel))) {
      fail(`${rel}: raw <svg> found; use <Icon name="..."> from the qingicon family`);
    }
  }
});

check('popup-never-writes-config', () => {
  for (const rel of walk('ui/src/popup', ['.ts', '.svelte'])) {
    const txt = read(rel);
    if (/\bsaveConfig\b|\bsave_config\b/.test(txt)) {
      fail(`${rel}: popup must never write config (session-only language overrides)`);
    }
  }
});

check('window-flags-and-capabilities', () => {
  const cap = JSON.parse(read('src-tauri/capabilities/default.json'));
  const perms = new Set(
    (cap.permissions ?? []).map((p) => (typeof p === 'string' ? p : p.identifier)),
  );
  for (const req of ['core:default', 'core:window:allow-start-dragging', 'core:window:allow-set-theme', 'opener:allow-open-url']) {
    if (!perms.has(req)) fail(`src-tauri/capabilities/default.json missing required permission '${req}'`);
  }

  const popupRs = read('src-tauri/src/popup.rs');
  for (const call of ['.decorations(false)', '.maximizable(false)', '.shadow(true)', '.skip_taskbar(true)', '.always_on_top(true)']) {
    if (!popupRs.includes(call)) fail(`src-tauri/src/popup.rs must configure ${call}`);
  }
});

check('no-dead-doc-refs', () => {
  const files = [
    'README.md',
    'AGENTS.md',
    ...walk('crates', ['.rs']),
    ...walk('src-tauri/src', ['.rs']),
    ...walk('ui/src', ['.ts', '.svelte', '.css']),
    ...walk('.github/workflows', ['.yml']),
  ];
  for (const rel of files) {
    if (!fs.existsSync(path.join(ROOT, rel))) continue;
    const txt = read(rel);
    for (const m of txt.matchAll(/\bdocs\/[A-Za-z0-9_.-]+\.md\b/g)) {
      const target = m[0];
      if (!fs.existsSync(path.join(ROOT, target))) {
        fail(`${rel}: broken reference to missing doc '${target}'`);
      }
    }
  }
});

// ── 6. Built UI bundle budget & lazy mock isolation (--check-dist) ────────────

if (checkDist) {
  check('ui-bundle-budget', () => {
    const distDir = path.join(ROOT, 'ui/dist');
    if (!fs.existsSync(distDir)) {
      fail('ui/dist does not exist; run `npm run build` in ui/ first');
      return;
    }
    const maxGzipBytes = 60 * 1024;
    for (const page of ['popup.html', 'settings.html']) {
      const html = read(`ui/dist/${page}`);
      const scripts = [
        ...[...html.matchAll(/<script[^>]+src="\/([^"]+\.js)"/g)].map((m) => m[1]),
        ...[...html.matchAll(/<link[^>]+rel="modulepreload"[^>]+href="\/([^"]+\.js)"/g)].map((m) => m[1]),
      ];
      const uniqueScripts = [...new Set(scripts)];
      if (uniqueScripts.length === 0) {
        fail(`ui/dist/${page}: no entry JS scripts found`);
        continue;
      }
      let totalGz = 0;
      for (const s of uniqueScripts) {
        if (/assets\/mock-/.test(s)) {
          fail(`ui/dist/${page}: mock chunk (${s}) must be lazy-loaded, never eagerly referenced`);
        }
        const buf = fs.readFileSync(path.join(distDir, s));
        totalGz += zlib.gzipSync(buf).length;
      }
      if (totalGz > maxGzipBytes) {
        fail(`ui/dist/${page}: eager JS gzip size ${(totalGz / 1024).toFixed(1)} KiB exceeds 60 KiB budget`);
      }
    }
  });
}

if (errors.length > 0) {
  console.error(`Contract check FAILED (${errors.length} issue(s)):`);
  for (const e of errors) console.error(`  - ${e}`);
  process.exit(1);
}

console.log(`Contract checks passed (${checksPassed} suites${checkDist ? ', including ui/dist budgets' : ''}).`);
