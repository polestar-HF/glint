// Popup state: one translation session at a time. Events for older sessions are dropped.

import type {
  CaptureTimings,
  Mode,
  OcrTimings,
  OcrErrorEvent,
  OcrResultEvent,
  SessionSnapshot,
  SessionStart,
  SourceOrigin,
  TrDelta,
  TrDone,
  TrError,
  TrStart,
} from '../lib/types';

export type ResultStatus = 'waiting' | 'pending' | 'streaming' | 'done' | 'error';

export interface ResultView {
  engineId: string;
  engineName: string;
  status: ResultStatus;
  text: string;
  message: string;
  elapsedMs: number | null;
  collapsed: boolean;
  /** Deltas applied so far (for de-duplicating replays after a snapshot). */
  deltas: number;
  /** v0.2: engine start → first delta. */
  firstTokenMs: number | null;
  /** v0.2.2: error category and rate-limit wait (see lib/errors.ts). */
  code: string | null;
  retryAfterSecs: number | null;
}

export interface PredictedEngine {
  id: string;
  name: string;
}

function normalizeDetected(lang: string | null | undefined): string | null {
  if (!lang) return null;
  return lang === 'zh' ? 'zh-Hans' : lang;
}

export class Session {
  id = $state(0);
  mode = $state<Mode>('translate');
  origin = $state<SourceOrigin>('ocr');
  sourceLang = $state('auto');
  targetLang = $state('zh-Hans');
  /** Incremented whenever an input-mode session starts so the popup focuses the textarea. */
  focusTick = $state(0);

  ocrStatus = $state<'pending' | 'done' | 'error'>('pending');
  ocrEngine = $state('');
  ocrElapsed = $state<number | null>(null);
  ocrMessage = $state('');
  detectedLang = $state<string | null>(null);
  lineCount = $state(0);
  /** Text as OCR / selection returned it. */
  ocrText = $state('');
  /** Text the current translations were made from. */
  submittedText = $state('');
  /** Editable source. */
  text = $state('');

  results = $state<ResultView[]>([]);
  sourceCollapsed = $state(false);

  /** v0.2 timings. Kept across a `retranslate`: the capture and OCR they describe are unchanged. */
  captureTimings = $state<CaptureTimings | null>(null);
  ocrTimings = $state<OcrTimings | null>(null);

  /** Set while a `retranslate` call is in flight: the next session keeps the edited text. */
  expectRetranslate: { text: string } | null = null;
  /** Language changed while OCR was still running; translate again once text arrives. */
  langChangedEarly = false;

  dirty = $derived(
    this.ocrStatus === 'done' &&
      this.text.trim().length > 0 &&
      this.text.trim() !== this.submittedText.trim(),
  );
  edited = $derived(this.ocrStatus === 'done' && this.submittedText !== this.ocrText);
  primary = $derived(this.results.find((r) => r.text && (r.status === 'done' || r.status === 'streaming')));

  constructor(private predict: () => PredictedEngine[]) {}

  /** Returns false for events that belong to an older session. */
  private gate(sessionId: number): boolean {
    if (sessionId < this.id) return false;
    if (sessionId > this.id) {
      this.start({
        sessionId,
        mode: this.mode,
        origin: this.origin,
        sourceLang: this.sourceLang,
        targetLang: this.targetLang,
      });
    }
    return true;
  }

  private placeholders(): ResultView[] {
    return this.predict().map((e) => blank(e.id, e.name, 'waiting'));
  }

  start(p: SessionStart) {
    if (p.sessionId < this.id) return;
    if (p.sessionId === this.id) {
      // Duplicate start (already applied from a snapshot, or the backend reporting the
      // language pair it really uses once OCR/text detection has classified the text): only
      // refresh langs/mode/origin.
      this.mode = p.mode;
      if (p.origin) this.origin = p.origin;
      this.sourceLang = p.sourceLang;
      this.targetLang = p.targetLang;
      if (p.detectedLang !== undefined) this.detectedLang = normalizeDetected(p.detectedLang);
      if (p.timings) this.captureTimings = p.timings;
      return;
    }
    this.id = p.sessionId;
    this.mode = p.mode;
    this.sourceLang = p.sourceLang;
    this.targetLang = p.targetLang;
    this.langChangedEarly = false;
    const re = this.expectRetranslate;
    this.expectRetranslate = null;
    const keepCollapsed = new Map(this.results.map((r) => [r.engineId, r.collapsed]));

    if (re) {
      // Same source, new translations. OCR/origin metadata stays intact unless updated.
      if (p.origin) this.origin = p.origin;
      this.ocrStatus = 'done';
      this.submittedText = re.text;
      this.text = re.text;
      if (p.detectedLang !== undefined) this.detectedLang = normalizeDetected(p.detectedLang);
      this.results = p.mode === 'translate' ? this.placeholders() : [];
    } else {
      const origin: SourceOrigin = p.origin ?? 'ocr';
      this.origin = origin;
      this.captureTimings = p.timings ?? null;
      this.ocrTimings = null;
      this.ocrEngine = '';
      this.ocrElapsed = null;
      this.ocrMessage = '';
      this.lineCount = 0;
      this.sourceCollapsed = false;

      if (origin === 'selection') {
        const txt = p.text ?? '';
        this.ocrStatus = 'done';
        this.detectedLang = normalizeDetected(p.detectedLang);
        this.ocrText = txt;
        this.submittedText = txt;
        this.text = txt;
        this.results = p.mode === 'translate' && txt.trim() ? this.placeholders() : [];
      } else if (origin === 'input') {
        const txt = p.text ?? '';
        this.ocrStatus = 'done';
        this.detectedLang = normalizeDetected(p.detectedLang);
        this.ocrText = '';
        this.submittedText = '';
        this.text = txt;
        this.results = [];
        this.focusTick += 1;
      } else {
        this.ocrStatus = 'pending';
        this.detectedLang = null;
        this.ocrText = '';
        this.submittedText = '';
        this.text = '';
        this.results = p.mode === 'translate' ? this.placeholders() : [];
      }
    }
    for (const r of this.results) r.collapsed = keepCollapsed.get(r.engineId) ?? false;
  }

  ocrResult(p: OcrResultEvent) {
    if (!this.gate(p.sessionId)) return;
    this.ocrStatus = 'done';
    this.ocrEngine = p.engine;
    this.ocrElapsed = p.elapsedMs;
    this.ocrTimings = p.timings ?? null;
    // OCR reports a bare "zh" (it cannot tell scripts apart); the UI's language list has no such
    // code, so name it, and compare it with the target, as Simplified.
    this.detectedLang = normalizeDetected(p.detectedLang);
    this.lineCount = p.lines?.length ?? 0;
    this.ocrText = p.text;
    this.submittedText = p.text;
    this.text = p.text;
    if (!p.text.trim()) this.results = [];
  }

  ocrError(p: OcrErrorEvent) {
    if (!this.gate(p.sessionId)) return;
    this.ocrStatus = 'error';
    this.ocrMessage = p.message;
    this.results = [];
  }

  private result(engineId: string, engineName?: string): ResultView {
    let r = this.results.find((x) => x.engineId === engineId);
    if (!r) {
      this.results.push(blank(engineId, engineName ?? engineId, 'pending'));
      r = this.results[this.results.length - 1];
    }
    return r;
  }

  trStart(p: TrStart) {
    if (!this.gate(p.sessionId)) return;
    // Keep the localized / user-renamed name from config when we already have one.
    const r = this.result(p.engineId, p.engineName);
    r.engineName = r.engineName || p.engineName;
    // A replayed start must not wipe text that is already streaming in.
    if (r.status === 'streaming' || r.status === 'done') return;
    r.status = 'pending';
    r.text = '';
    r.message = '';
    r.elapsedMs = null;
    r.deltas = 0;
    r.firstTokenMs = null;
    r.code = null;
    r.retryAfterSecs = null;
  }

  trDelta(p: TrDelta) {
    if (!this.gate(p.sessionId)) return;
    const r = this.result(p.engineId);
    if (r.status === 'done' || r.status === 'error') return;
    if (p.seq != null && p.seq < r.deltas) return; // already folded in (snapshot replay)
    r.text += p.delta;
    r.deltas += 1;
    r.status = 'streaming';
  }

  trDone(p: TrDone) {
    if (!this.gate(p.sessionId)) return;
    const r = this.result(p.engineId);
    r.text = p.text;
    r.status = 'done';
    r.elapsedMs = p.elapsedMs;
    r.firstTokenMs = p.firstTokenMs ?? null;
  }

  trError(p: TrError) {
    if (!this.gate(p.sessionId)) return;
    const r = this.result(p.engineId);
    r.status = 'error';
    r.message = p.message;
    r.code = p.code ?? null;
    r.retryAfterSecs = p.retryAfterSecs ?? null;
  }

  /** Drops placeholders for engines that never started (config changed under us). */
  prune() {
    if (this.results.some((r) => r.status !== 'waiting')) {
      this.results = this.results.filter((r) => r.status !== 'waiting');
    }
  }

  fromSnapshot(s: SessionSnapshot) {
    if (s.sessionId < this.id) return;
    this.id = 0; // force a fresh start for this id
    this.expectRetranslate = null;
    this.start({
      sessionId: s.sessionId,
      mode: s.mode,
      origin: s.origin,
      sourceLang: s.sourceLang,
      targetLang: s.targetLang,
      text: s.text,
      detectedLang: s.detectedLang,
      timings: s.timings,
    });
    if (s.ocr.status === 'done' && s.ocr.result) {
      this.ocrResult({ sessionId: s.sessionId, ...s.ocr.result });
    } else if (s.ocr.status === 'done' && s.text != null) {
      this.ocrStatus = 'done';
      this.text = s.text;
      if (s.origin !== 'input' || s.translations.length > 0) {
        this.ocrText = s.text;
        this.submittedText = s.text;
      }
      if (s.detectedLang !== undefined) this.detectedLang = normalizeDetected(s.detectedLang);
    } else if (s.ocr.status === 'error') {
      this.ocrError({ sessionId: s.sessionId, message: s.ocr.message ?? '' });
    }
    if (s.mode === 'translate' && s.translations.length) {
      this.results = s.translations.map((t) => ({
        ...blank(t.engineId, t.engineName, t.status === 'pending' ? 'pending' : t.status),
        text: t.text ?? '',
        message: t.message ?? '',
        elapsedMs: t.elapsedMs ?? null,
        deltas: t.deltaCount ?? 0,
        firstTokenMs: t.firstTokenMs ?? null,
        code: t.code ?? null,
        retryAfterSecs: t.retryAfterSecs ?? null,
      }));
    }
  }
}

function blank(engineId: string, engineName: string, status: ResultStatus): ResultView {
  return {
    engineId,
    engineName,
    status,
    text: '',
    message: '',
    elapsedMs: null,
    collapsed: false,
    deltas: 0,
    firstTokenMs: null,
    code: null,
    retryAfterSecs: null,
  };
}
