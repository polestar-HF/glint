//! Lightweight native Win32 + Direct2D floating pill toast.
//!
//! Designed for silent workflows (`Alt+Shift+W` silent OCR, overlay `Ctrl+C`, empty
//! selection feedback, hotkey conflict warnings) where creating a WebView2 window would
//! break Glint's latency and idle-memory budgets.
//!
//! - Uses a single lazily-started background thread (`glint-toast`) that holds zero
//!   windows or graphics objects while idle.
//! - Click-through (`WS_EX_TRANSPARENT`), non-activating (`WS_EX_NOACTIVATE`), hidden from
//!   taskbar and Alt+Tab (`WS_EX_TOOLWINDOW`), always on top (`WS_EX_TOPMOST`).
//! - Rendered into a premultiplied 32-bpp ARGB DIB via CPU-backed `ID2D1DCRenderTarget`
//!   and presented via `UpdateLayeredWindow`, so it works identically on Windows 10 and 11
//!   with crisp anti-aliased pill corners, soft shadow, and zero GPU VRAM allocation.

use crate::PhysRect;

/// Semantic tone of a native toast (determines its vector icon and accent color).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastTone {
    Success,
    #[default]
    Info,
    Warning,
    Error,
}

/// Theme preference for the native toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastTheme {
    /// Follow Windows `AppsUseLightTheme`.
    #[default]
    System,
    Light,
    Dark,
}

/// Options for [`show_toast`].
#[derive(Debug, Clone)]
pub struct ToastOptions {
    pub text: String,
    pub tone: ToastTone,
    pub theme: ToastTheme,
    /// Visible duration in milliseconds (including fade-in and fade-out).
    pub duration_ms: u32,
    /// Monitor work area (physical px). When `None`, uses the monitor under the cursor.
    pub work_area: Option<PhysRect>,
    /// Monitor DPI scale factor (`1.0` = 96 DPI). When `None`, uses the cursor monitor.
    pub scale: Option<f32>,
}

impl Default for ToastOptions {
    fn default() -> Self {
        Self {
            text: String::new(),
            tone: ToastTone::Info,
            theme: ToastTheme::System,
            duration_ms: 1800,
            work_area: None,
            scale: None,
        }
    }
}

/// Shows a non-blocking native toast notification. If a toast is already visible, its
/// content is replaced in place and its dismiss timer resets.
pub fn show_toast(opts: ToastOptions) {
    if opts.text.trim().is_empty() {
        return;
    }
    #[cfg(windows)]
    win_toast::show(opts);
    #[cfg(not(windows))]
    let _ = opts;
}

/// RGBA color with components in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    const fn hex(rgb: u32, a: f32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as f32 / 255.0,
            g: ((rgb >> 8) & 0xFF) as f32 / 255.0,
            b: (rgb & 0xFF) as f32 / 255.0,
            a,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ToastPalette {
    pub bg: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub icon: Rgba,
    pub shadow_alpha: f32,
}

/// Selects the inverse-surface palette matching `ui/src/styles/tokens.css`.
///
/// Light app theme uses a dark inverse pill (`#2B2B2B`); dark app theme uses a light
/// inverse pill (`#F0F0F0`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn palette(tone: ToastTone, dark_mode: bool) -> ToastPalette {
    if dark_mode {
        ToastPalette {
            bg: Rgba::hex(0xF0F0F0, 0.97),
            border: Rgba::hex(0x000000, 0.12),
            text: Rgba::hex(0x1F1F1F, 1.0),
            icon: match tone {
                ToastTone::Success => Rgba::hex(0x0F7B0F, 1.0),
                ToastTone::Info => Rgba::hex(0x1E6AC5, 1.0),
                ToastTone::Warning => Rgba::hex(0x9D5D00, 1.0),
                ToastTone::Error => Rgba::hex(0xC42B1C, 1.0),
            },
            shadow_alpha: 0.24,
        }
    } else {
        ToastPalette {
            bg: Rgba::hex(0x2B2B2B, 0.96),
            border: Rgba::hex(0xFFFFFF, 0.12),
            text: Rgba::hex(0xF5F5F5, 1.0),
            icon: match tone {
                ToastTone::Success => Rgba::hex(0x6CCB5F, 1.0),
                ToastTone::Info => Rgba::hex(0x80B4F9, 1.0),
                ToastTone::Warning => Rgba::hex(0xE3B341, 1.0),
                ToastTone::Error => Rgba::hex(0xFF99A4, 1.0),
            },
            shadow_alpha: 0.28,
        }
    }
}

/// Shadow margin around the pill inside the layered window bitmap (logical px).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SHADOW_PAD_X: f32 = 12.0;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SHADOW_PAD_TOP: f32 = 8.0;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SHADOW_PAD_BOTTOM: f32 = 16.0;
#[cfg_attr(not(windows), allow(dead_code))]
const BOTTOM_MARGIN: f32 = 28.0;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const FADE_IN_MS: u32 = 140;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const FADE_OUT_MS: u32 = 120;

/// Computes the layered window top-left position `(x, y)` in physical pixels: horizontally
/// centered in `work_area`, with the pill's bottom sitting `BOTTOM_MARGIN * scale` above
/// the bottom edge of `work_area`, clamped inside `work_area`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn place_toast(work_area: PhysRect, scale: f32, win_w: i32, win_h: i32) -> (i32, i32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let wa_l = work_area.x;
    let wa_t = work_area.y;
    let wa_w = i32::try_from(work_area.width).unwrap_or(i32::MAX);
    let wa_h = i32::try_from(work_area.height).unwrap_or(i32::MAX);
    let wa_r = wa_l.saturating_add(wa_w);
    let wa_b = wa_t.saturating_add(wa_h);

    let margin = (BOTTOM_MARGIN * scale).round() as i32;
    let pad_b = (SHADOW_PAD_BOTTOM * scale).round() as i32;
    let desired_x = wa_l + (wa_w - win_w) / 2;
    let desired_y = wa_b - margin - (win_h - pad_b);

    let max_x = (wa_r - win_w).max(wa_l);
    let max_y = (wa_b - win_h).max(wa_t);
    (desired_x.clamp(wa_l, max_x), desired_y.clamp(wa_t, max_y))
}

/// Computes the layered window's overall opacity (`0..=255`) at `elapsed_ms`, or `None`
/// once the toast has finished exiting.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn alpha_for_phase(
    elapsed_ms: u32,
    duration_ms: u32,
    skip_fade_in: bool,
    reduced_motion: bool,
) -> Option<u8> {
    let total = duration_ms.max(FADE_IN_MS + FADE_OUT_MS + 100);
    if elapsed_ms >= total {
        return None;
    }
    if reduced_motion {
        return Some(255);
    }
    if !skip_fade_in && elapsed_ms < FADE_IN_MS {
        let t = elapsed_ms as f32 / FADE_IN_MS as f32;
        // Decelerate ease-out: 1 - (1 - t)^2.
        let eased = 1.0 - (1.0 - t) * (1.0 - t);
        return Some((eased * 255.0).round().clamp(1.0, 255.0) as u8);
    }
    let fade_out_start = total.saturating_sub(FADE_OUT_MS);
    if elapsed_ms >= fade_out_start {
        let remain = (total - elapsed_ms) as f32 / FADE_OUT_MS as f32;
        // Accelerate ease-in on exit.
        let eased = remain * remain;
        return Some((eased * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    Some(255)
}

/// Summarizes copied text for a single-line silent toast preview.
///
/// Returns `(non_whitespace_char_count, preview)` where newlines and runs of whitespace are
/// collapsed to a single space and the preview is bounded to `max_cols` display columns
/// (CJK / wide characters count as 2, Latin / narrow as 1), ending with `…` if truncated.
pub fn format_copy_preview(text: &str, max_cols: usize) -> (usize, String) {
    let char_count = text.chars().filter(|c| !c.is_whitespace()).count();
    let mut out = String::new();
    let mut cols = 0usize;
    let mut prev_space = true;
    let mut truncated = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                if cols + 1 > max_cols {
                    truncated = true;
                    break;
                }
                out.push(' ');
                cols += 1;
                prev_space = true;
            }
            continue;
        }
        prev_space = false;
        let w = char_display_width(ch);
        if cols + w > max_cols {
            truncated = true;
            break;
        }
        out.push(ch);
        cols += w;
    }

    let trimmed = out.trim_end();
    if truncated {
        let mut s = trimmed.to_string();
        s.push('…');
        (char_count, s)
    } else {
        (char_count, trimmed.to_string())
    }
}

fn char_display_width(ch: char) -> usize {
    let u = ch as u32;
    let wide = matches!(
        u,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    );
    if wide {
        2
    } else {
        1
    }
}

#[cfg(windows)]
mod win_toast {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, OnceLock};
    use std::time::Instant;

    use windows::core::{w, BOOL, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        D2D1_CAP_STYLE_ROUND, D2D1_DEBUG_LEVEL_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
        D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
        D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
        AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
        HDC, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
        PostMessageW, PostQuitMessage, RegisterClassW, SetTimer, ShowWindow, SystemParametersInfoW,
        TranslateMessage, UpdateLayeredWindow, MSG, SPI_GETCLIENTAREAANIMATION, SW_SHOWNOACTIVATE,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, ULW_ALPHA, WM_APP, WM_DESTROY, WM_TIMER, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    use super::{
        alpha_for_phase, palette, place_toast, Rgba, ToastOptions, ToastTheme, ToastTone,
        SHADOW_PAD_BOTTOM, SHADOW_PAD_TOP, SHADOW_PAD_X,
    };
    use crate::capture;
    use crate::win::ThreadDpiScope;
    use crate::PhysRect;

    const CLASS_NAME: PCWSTR = w!("GlintNativeToast");
    const WM_APP_REPLACE: u32 = WM_APP + 1;
    const TIMER_ID: usize = 1;
    const TICK_MS: u32 = 16;

    struct ToastHub {
        tx: Sender<ToastOptions>,
        active_hwnd: Arc<AtomicIsize>,
    }

    static HUB: OnceLock<ToastHub> = OnceLock::new();

    pub(super) fn show(opts: ToastOptions) {
        let hub = HUB.get_or_init(spawn_worker);
        if hub.tx.send(opts).is_err() {
            return;
        }
        let raw = hub.active_hwnd.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: `raw` is cleared before the window is destroyed; if a race occurs,
            // PostMessageW simply returns an error on an invalid HWND.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_APP_REPLACE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }

    fn spawn_worker() -> ToastHub {
        let (tx, rx) = mpsc::channel::<ToastOptions>();
        let active_hwnd = Arc::new(AtomicIsize::new(0));
        let active_hwnd2 = Arc::clone(&active_hwnd);
        let _ = std::thread::Builder::new()
            .name("glint-toast".into())
            .spawn(move || worker_loop(rx, active_hwnd2));
        ToastHub { tx, active_hwnd }
    }

    fn worker_loop(rx: Receiver<ToastOptions>, active_hwnd: Arc<AtomicIsize>) {
        while let Ok(mut first) = rx.recv() {
            // Coalesce burst updates before creating the window.
            while let Ok(newer) = rx.try_recv() {
                first = newer;
            }
            if let Err(e) = run_toast_session(first, &rx, &active_hwnd) {
                log::warn!("native toast failed: {e}");
            }
            active_hwnd.store(0, Ordering::Release);
        }
    }

    fn run_toast_session(
        initial: ToastOptions,
        rx: &Receiver<ToastOptions>,
        active_hwnd: &Arc<AtomicIsize>,
    ) -> windows::core::Result<()> {
        let _dpi = ThreadDpiScope::per_monitor_v2();
        ensure_class()?;
        let gfx = ToastGfx::new()?;
        let reduced_motion = !client_animations_enabled();

        let rendered = render_toast(&gfx, &initial)?;
        let hwnd = create_toast_window(rendered.x, rendered.y, rendered.w, rendered.h)?;
        active_hwnd.store(hwnd.0 as isize, Ordering::Release);

        let mut current = rendered;
        let mut duration_ms = initial.duration_ms;
        let mut skip_fade_in = false;
        let mut started = Instant::now();
        let initial_alpha = alpha_for_phase(0, duration_ms, false, reduced_motion).unwrap_or(255);
        present(&hwnd, &current, initial_alpha);
        let mut last_alpha = initial_alpha;

        // SAFETY: `hwnd` is owned by this thread; SW_SHOWNOACTIVATE never steals focus.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(hwnd), TIMER_ID, TICK_MS, None);
        }

        let mut msg = MSG::default();
        // SAFETY: standard Win32 message loop for the thread-owned toast window.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            match msg.message {
                WM_APP_REPLACE => {
                    let mut latest = None;
                    while let Ok(next) = rx.try_recv() {
                        latest = Some(next);
                    }
                    if let Some(opts) = latest {
                        match render_toast(&gfx, &opts) {
                            Ok(next_surface) => {
                                current = next_surface;
                                duration_ms = opts.duration_ms;
                                skip_fade_in = true;
                                started = Instant::now();
                                let a = alpha_for_phase(0, duration_ms, true, reduced_motion)
                                    .unwrap_or(255);
                                present(&hwnd, &current, a);
                                last_alpha = a;
                            }
                            Err(e) => log::warn!("toast update render failed: {e}"),
                        }
                    }
                    continue;
                }
                WM_TIMER if msg.wParam.0 == TIMER_ID => {
                    let elapsed = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                    match alpha_for_phase(elapsed, duration_ms, skip_fade_in, reduced_motion) {
                        Some(a) => {
                            if a != last_alpha {
                                present(&hwnd, &current, a);
                                last_alpha = a;
                            }
                        }
                        None => {
                            active_hwnd.store(0, Ordering::Release);
                            // SAFETY: timer and window belong to this thread.
                            unsafe {
                                let _ = KillTimer(Some(hwnd), TIMER_ID);
                                let _ = DestroyWindow(hwnd);
                            }
                        }
                    }
                    continue;
                }
                _ => {}
            }
            // SAFETY: valid MSG obtained from GetMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    fn ensure_class() -> windows::core::Result<()> {
        static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        let res = REGISTERED.get_or_init(|| {
            // SAFETY: GetModuleHandleW(None) returns the current executable's HMODULE.
            let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `wc` is valid and `CLASS_NAME` is a static NUL-terminated literal.
            let atom = unsafe { RegisterClassW(&wc) };
            if atom == 0 {
                return Err(format!(
                    "RegisterClassW failed: {}",
                    windows::core::Error::from_win32()
                ));
            }
            Ok(())
        });
        match res {
            Ok(()) => Ok(()),
            Err(_) => Err(windows::core::Error::from_win32()),
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_DESTROY {
            // SAFETY: signals the worker's GetMessageW loop to exit cleanly.
            unsafe { PostQuitMessage(0) };
        }
        // SAFETY: forwarding unhandled messages to DefWindowProcW.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_toast_window(x: i32, y: i32, w: i32, h: i32) -> windows::core::Result<HWND> {
        // SAFETY: GetModuleHandleW(None) returns the process HMODULE.
        let hinst = unsafe { GetModuleHandleW(None) }?;
        let ex_style =
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        // SAFETY: CLASS_NAME was registered by ensure_class; no parent or menu.
        unsafe {
            CreateWindowExW(
                ex_style,
                CLASS_NAME,
                w!(""),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
        }
    }

    fn present(hwnd: &HWND, surface: &RenderedToast, alpha: u8) {
        let dst = POINT {
            x: surface.x,
            y: surface.y,
        };
        let size = SIZE {
            cx: surface.w,
            cy: surface.h,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: `hwnd` is a WS_EX_LAYERED window owned by this thread; `surface.dc` has the
        // premultiplied 32-bpp DIB selected and sized `(surface.w, surface.h)`.
        let _ = unsafe {
            UpdateLayeredWindow(
                *hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(surface.dc.0),
                Some(&src),
                windows::Win32::Foundation::COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        };
    }

    struct ToastGfx {
        d2d: ID2D1Factory,
        dwrite: IDWriteFactory,
        variable_font: bool,
    }

    impl ToastGfx {
        fn new() -> windows::core::Result<Self> {
            let options = D2D1_FACTORY_OPTIONS {
                debugLevel: D2D1_DEBUG_LEVEL_NONE,
            };
            // SAFETY: valid factory creation calls.
            let d2d = unsafe {
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&options))
            }?;
            let dwrite =
                unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }?;
            let variable_font = has_family(&dwrite, w!("Segoe UI Variable Text"));
            Ok(Self {
                d2d,
                dwrite,
                variable_font,
            })
        }

        fn family(&self) -> PCWSTR {
            if self.variable_font {
                w!("Segoe UI Variable Text")
            } else {
                w!("Segoe UI")
            }
        }
    }

    fn has_family(dwrite: &IDWriteFactory, name: PCWSTR) -> bool {
        let mut collection = None;
        // SAFETY: out-pointers are valid locals; `name` is a static NUL-terminated literal.
        unsafe {
            if dwrite
                .GetSystemFontCollection(&mut collection, false)
                .is_err()
            {
                return false;
            }
            let Some(collection) = collection else {
                return false;
            };
            let (mut index, mut exists) = (0u32, BOOL(0));
            collection
                .FindFamilyName(name, &mut index, &mut exists)
                .is_ok()
                && exists.as_bool()
        }
    }

    struct MemDc(HDC);
    impl Drop for MemDc {
        fn drop(&mut self) {
            // SAFETY: deletes the memory DC we created (bitmap deselected first).
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }

    struct DibBitmap(HBITMAP);
    impl Drop for DibBitmap {
        fn drop(&mut self) {
            // SAFETY: deletes the DIB section we created.
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }

    struct RenderedToast {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        // Drop order matters: deselect bitmap before deleting bitmap and DC.
        old_obj: HGDIOBJ,
        _bitmap: DibBitmap,
        dc: MemDc,
    }

    impl Drop for RenderedToast {
        fn drop(&mut self) {
            // SAFETY: re-select original stock bitmap before DibBitmap and MemDc drop.
            unsafe {
                SelectObject(self.dc.0, self.old_obj);
            }
        }
    }

    fn render_toast(gfx: &ToastGfx, opts: &ToastOptions) -> windows::core::Result<RenderedToast> {
        let (work_area, scale) = resolve_monitor(opts);
        let dark = match opts.theme {
            ToastTheme::Dark => true,
            ToastTheme::Light => false,
            ToastTheme::System => system_is_dark_mode(),
        };
        let pal = palette(opts.tone, dark);

        let font_px = 12.5 * scale;
        let pill_h = (34.0 * scale).round();
        let pad_l = (12.0 * scale).round();
        let pad_r = (14.0 * scale).round();
        let icon_sz = (14.0 * scale).round();
        let icon_gap = (8.0 * scale).round();

        let max_pill_w = (work_area.width as f32 * 0.6)
            .min(420.0 * scale)
            .max(160.0 * scale);
        let max_text_w = (max_pill_w - pad_l - icon_sz - icon_gap - pad_r).max(40.0 * scale);

        let format = create_text_format(gfx, font_px)?;
        let wide: Vec<u16> = opts.text.encode_utf16().collect();
        // SAFETY: `wide` outlives CreateTextLayout; metrics is a writable local.
        let text_w = unsafe {
            let layout = gfx
                .dwrite
                .CreateTextLayout(&wide, &format, max_text_w, pill_h)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            m.widthIncludingTrailingWhitespace.ceil().min(max_text_w)
        };

        let pill_w = (pad_l + icon_sz + icon_gap + text_w + pad_r)
            .ceil()
            .min(max_pill_w);
        let shadow_x = (SHADOW_PAD_X * scale).round();
        let shadow_top = (SHADOW_PAD_TOP * scale).round();
        let shadow_bottom = (SHADOW_PAD_BOTTOM * scale).round();

        let win_w = (pill_w + shadow_x * 2.0).ceil() as i32;
        let win_h = (pill_h + shadow_top + shadow_bottom).ceil() as i32;
        let (win_x, win_y) = place_toast(work_area, scale, win_w, win_h);

        // Create premultiplied 32-bpp DIB section.
        // SAFETY: CreateCompatibleDC(None) creates a memory DC compatible with the screen.
        let raw_dc = unsafe { CreateCompatibleDC(None) };
        if raw_dc.is_invalid() {
            return Err(windows::core::Error::from_win32());
        }
        let dc = MemDc(raw_dc);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: win_w,
                biHeight: -win_h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        // SAFETY: `bmi` describes a valid 32-bpp DIB; `bits` receives the pixel buffer pointer.
        let dib =
            unsafe { CreateDIBSection(Some(dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }?;
        let bitmap = DibBitmap(dib);
        // SAFETY: both handles are valid and owned by us.
        let old_obj = unsafe { SelectObject(dc.0, bitmap.0.into()) };

        let target = create_dc_target(&gfx.d2d)?;
        let bind_rect = RECT {
            left: 0,
            top: 0,
            right: win_w,
            bottom: win_h,
        };
        // SAFETY: `dc.0` has our DIB selected and `bind_rect` matches its exact dimensions.
        unsafe { target.BindDC(dc.0, &bind_rect) }?;

        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            ..Default::default()
        };
        // SAFETY: valid stroke style properties.
        let round_stroke = unsafe { gfx.d2d.CreateStrokeStyle(&stroke_props, None) }?;
        let brush = unsafe { target.CreateSolidColorBrush(&color_f(pal.bg), None) }?;

        let pill_rect = D2D_RECT_F {
            left: shadow_x,
            top: shadow_top,
            right: shadow_x + pill_w,
            bottom: shadow_top + pill_h,
        };
        let radius = pill_h * 0.5;

        // SAFETY: BeginDraw/EndDraw are paired; every resource belongs to `target`.
        unsafe {
            target.BeginDraw();
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // Soft layered drop shadow (3 concentric rounded pills).
            for (spread, dy, frac) in [
                (6.0 * scale, 4.0 * scale, 0.22f32),
                (3.5 * scale, 2.5 * scale, 0.34f32),
                (1.5 * scale, 1.0 * scale, 0.44f32),
            ] {
                brush.SetColor(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: pal.shadow_alpha * frac,
                });
                let sr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: pill_rect.left - spread,
                        top: pill_rect.top + dy - spread * 0.5,
                        right: pill_rect.right + spread,
                        bottom: pill_rect.bottom + dy + spread * 0.75,
                    },
                    radiusX: radius + spread,
                    radiusY: radius + spread,
                };
                target.FillRoundedRectangle(&sr, &brush);
            }

            // Main pill surface.
            let pill_rr = D2D1_ROUNDED_RECT {
                rect: pill_rect,
                radiusX: radius,
                radiusY: radius,
            };
            brush.SetColor(&color_f(pal.bg));
            target.FillRoundedRectangle(&pill_rr, &brush);

            // Subtle hairline border (0.5 px inset so the 1 px stroke sits crisply inside).
            let inset = 0.5 * scale;
            let border_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: pill_rect.left + inset,
                    top: pill_rect.top + inset,
                    right: pill_rect.right - inset,
                    bottom: pill_rect.bottom - inset,
                },
                radiusX: (radius - inset).max(0.0),
                radiusY: (radius - inset).max(0.0),
            };
            brush.SetColor(&color_f(pal.border));
            target.DrawRoundedRectangle(&border_rr, &brush, 1.0 * scale, None);

            // Vector semantic icon (no emoji).
            let icon_cx = pill_rect.left + pad_l + icon_sz * 0.5;
            let icon_cy = pill_rect.top + pill_h * 0.5;
            let icon_r = icon_sz * 0.48;
            let stroke_w = (1.6 * scale).max(1.25);

            macro_rules! pt {
                ($x:expr, $y:expr) => {{
                    let mut p = D2D1_ELLIPSE::default().point;
                    p.X = $x;
                    p.Y = $y;
                    p
                }};
            }

            // Soft tinted disc behind the glyph.
            let mut tint = pal.icon;
            tint.a = 0.18;
            brush.SetColor(&color_f(tint));
            target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: pt!(icon_cx, icon_cy),
                    radiusX: icon_r,
                    radiusY: icon_r,
                },
                &brush,
            );

            brush.SetColor(&color_f(pal.icon));
            match opts.tone {
                ToastTone::Success => {
                    let p1 = pt!(icon_cx - icon_r * 0.46, icon_cy + icon_r * 0.04);
                    let p2 = pt!(icon_cx - icon_r * 0.10, icon_cy + icon_r * 0.40);
                    let p3 = pt!(icon_cx + icon_r * 0.48, icon_cy - icon_r * 0.34);
                    target.DrawLine(p1, p2, &brush, stroke_w, Some(&round_stroke));
                    target.DrawLine(p2, p3, &brush, stroke_w, Some(&round_stroke));
                }
                ToastTone::Warning | ToastTone::Error => {
                    target.DrawLine(
                        pt!(icon_cx, icon_cy - icon_r * 0.46),
                        pt!(icon_cx, icon_cy + icon_r * 0.12),
                        &brush,
                        stroke_w,
                        Some(&round_stroke),
                    );
                    let dot_r = (1.1 * scale).max(1.0);
                    target.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: pt!(icon_cx, icon_cy + icon_r * 0.48),
                            radiusX: dot_r,
                            radiusY: dot_r,
                        },
                        &brush,
                    );
                }
                ToastTone::Info => {
                    let dot_r = (1.1 * scale).max(1.0);
                    target.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: pt!(icon_cx, icon_cy - icon_r * 0.44),
                            radiusX: dot_r,
                            radiusY: dot_r,
                        },
                        &brush,
                    );
                    target.DrawLine(
                        pt!(icon_cx, icon_cy - icon_r * 0.08),
                        pt!(icon_cx, icon_cy + icon_r * 0.48),
                        &brush,
                        stroke_w,
                        Some(&round_stroke),
                    );
                }
            }

            // Text.
            let text_rect = D2D_RECT_F {
                left: pill_rect.left + pad_l + icon_sz + icon_gap,
                top: pill_rect.top,
                right: pill_rect.right - pad_r,
                bottom: pill_rect.bottom,
            };
            brush.SetColor(&color_f(pal.text));
            target.DrawText(
                &wide,
                &format,
                &text_rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            target.EndDraw(None, None)?;
        }

        Ok(RenderedToast {
            x: win_x,
            y: win_y,
            w: win_w,
            h: win_h,
            old_obj,
            _bitmap: bitmap,
            dc,
        })
    }

    fn create_dc_target(d2d: &ID2D1Factory) -> windows::core::Result<ID2D1DCRenderTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: `props` outlives the call.
        unsafe { d2d.CreateDCRenderTarget(&props) }
    }

    fn create_text_format(
        gfx: &ToastGfx,
        font_px: f32,
    ) -> windows::core::Result<IDWriteTextFormat> {
        // SAFETY: static NUL-terminated font family and locale literals.
        let format = unsafe {
            gfx.dwrite.CreateTextFormat(
                gfx.family(),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_px,
                w!(""),
            )
        }?;
        // SAFETY: plain setters on a live DirectWrite format.
        unsafe {
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if let Ok(ellipsis) = gfx.dwrite.CreateEllipsisTrimmingSign(&format) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = format.SetTrimming(&trimming, Some(&ellipsis));
            }
        }
        Ok(format)
    }

    fn resolve_monitor(opts: &ToastOptions) -> (PhysRect, f32) {
        if let (Some(wa), Some(scale)) = (opts.work_area, opts.scale) {
            if wa.width > 0 && wa.height > 0 && scale.is_finite() && scale > 0.0 {
                return (wa, scale);
            }
        }
        match capture::cursor_anchor() {
            Ok(a) => (a.work_area, a.scale),
            Err(_) => (
                PhysRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1040,
                },
                1.0,
            ),
        }
    }

    fn system_is_dark_mode() -> bool {
        let mut value: u32 = 1;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: reading a single DWORD from HKCU Personalize; `value` and `size` outlive call.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut size),
            )
        };
        status.is_ok() && value == 0
    }

    fn client_animations_enabled() -> bool {
        let mut enabled = BOOL(1);
        // SAFETY: SPI_GETCLIENTAREAANIMATION writes a BOOL to pvParam.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut enabled as *mut BOOL).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        ok.is_ok() && enabled.as_bool()
    }

    fn color_f(c: Rgba) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_toast_centered_above_work_area_bottom() {
        let wa = PhysRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let (x, y) = place_toast(wa, 1.0, 260, 58);
        assert_eq!(x, (1920 - 260) / 2);
        // Bottom of pill (excluding 16px shadow pad) sits 28px above work_area bottom.
        assert_eq!(y, 1040 - 28 - (58 - 16));
    }

    #[test]
    fn places_toast_on_negative_secondary_monitor_and_clamps() {
        let wa = PhysRect {
            x: -1280,
            y: -200,
            width: 1280,
            height: 720,
        };
        let (x, y) = place_toast(wa, 1.5, 300, 84);
        assert!(x >= wa.x && x + 300 <= wa.x + wa.width as i32);
        assert!(y >= wa.y && y + 84 <= wa.y + wa.height as i32);

        // Oversized window still clamps cleanly without underflow.
        let (cx, cy) = place_toast(wa, 1.0, 2000, 1000);
        assert_eq!((cx, cy), (wa.x, wa.y));
    }

    #[test]
    fn alpha_curve_fades_in_holds_and_fades_out() {
        let start = alpha_for_phase(0, 1800, false, false).unwrap();
        let mid_in = alpha_for_phase(70, 1800, false, false).unwrap();
        let hold = alpha_for_phase(500, 1800, false, false).unwrap();
        let mid_out = alpha_for_phase(1740, 1800, false, false).unwrap();
        assert!(start < mid_in && mid_in < hold);
        assert_eq!(hold, 255);
        assert!(mid_out < hold);
        assert_eq!(alpha_for_phase(1800, 1800, false, false), None);

        // Replacement skips fade-in.
        assert_eq!(alpha_for_phase(0, 1800, true, false), Some(255));
        // Reduced motion stays solid until duration ends.
        assert_eq!(alpha_for_phase(10, 1800, false, true), Some(255));
        assert_eq!(alpha_for_phase(1790, 1800, false, true), Some(255));
        assert_eq!(alpha_for_phase(1800, 1800, false, true), None);
    }

    #[test]
    fn formats_copy_preview_with_collapsed_whitespace_and_cjk_width() {
        let (n, p) = format_copy_preview("  Hello,\n\n  world!  ", 24);
        assert_eq!(n, 12);
        assert_eq!(p, "Hello, world!");

        let (n_zh, p_zh) =
            format_copy_preview("第一段内容\n\n第二段很长很长很长的内容需要被截断", 12);
        assert_eq!(n_zh, 22);
        assert_eq!(p_zh, "第一段内容…");
    }

    #[test]
    fn palette_uses_inverse_surfaces_for_light_and_dark() {
        let light_app = palette(ToastTone::Success, false);
        let dark_app = palette(ToastTone::Success, true);
        // Light app gets dark inverse pill; dark app gets light inverse pill.
        assert!(light_app.bg.r < 0.3 && light_app.text.r > 0.9);
        assert!(dark_app.bg.r > 0.9 && dark_app.text.r < 0.3);
    }
}
