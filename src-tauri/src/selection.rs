//! System-wide selected text capture (划词取词).
//!
//! Two-tier acquisition strategy on Windows:
//! 1. **UI Automation (`IUIAutomationTextPattern::GetSelection`)** — reads the focused
//!    element's active text selection and bounding rectangle directly with zero clipboard
//!    interference (~3–15 ms). Never falls back to `ValuePattern`, so unfocused or unselected
//!    fields are never grabbed by mistake.
//! 2. **Simulated copy fallback (`SendInput` + clipboard snapshot/restore)** — used when the
//!    target app (e.g. Electron, PDF readers, custom-drawn controls) does not expose UIA text
//!    selection. Waits for hotkey modifiers to release, uses `Ctrl+Insert` on terminal
//!    windows so `SIGINT` (`^C`) is never sent, snapshots standard `HGLOBAL` clipboard
//!    formats, polls `GetClipboardSequenceNumber()`, reads `CF_UNICODETEXT`, and restores
//!    the prior clipboard marked to skip Windows Clipboard History (`Win+V`).

use glint_overlay::PhysRect;

/// How the selected text was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMethod {
    Uia,
    Clipboard,
    None,
}

/// Result of one selection-capture attempt.
#[derive(Debug, Clone)]
pub struct SelectionCapture {
    pub text: Option<String>,
    /// Physical-pixel bounding rectangle of the selection when UIA provided one.
    pub rect: Option<PhysRect>,
    pub method: CaptureMethod,
}

impl SelectionCapture {
    pub fn empty() -> Self {
        Self {
            text: None,
            rect: None,
            method: CaptureMethod::None,
        }
    }
}

/// Captures the currently selected text from the foreground application.
///
/// Blocking call: run on a blocking worker thread (`tokio::task::spawn_blocking`), never on
/// the Tauri UI thread or a tokio async worker.
pub fn capture_selected_text() -> SelectionCapture {
    #[cfg(windows)]
    {
        win_selection::capture()
    }
    #[cfg(not(windows))]
    {
        SelectionCapture::empty()
    }
}

/// Normalizes line endings and trims outer whitespace/blank lines from captured text.
/// Returns `None` if nothing non-whitespace remains.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_selected_text(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Returns true for known console/terminal window classes where sending `Ctrl+C` without an
/// active selection could deliver `SIGINT` (`^C`) to a running command.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_terminal_window_class(class_name: &str) -> bool {
    const TERMINALS: &[&str] = &[
        "ConsoleWindowClass",
        "CASCADIA_HOSTING_WINDOW_CLASS",
        "mintty",
        "PuTTY",
        "VirtualConsoleClass",
        "org.wezfurlong.wezterm",
        "Alacritty",
    ];
    TERMINALS
        .iter()
        .any(|t| t.eq_ignore_ascii_case(class_name.trim()))
}

/// Computes the union bounding rectangle from a flat UIA `GetBoundingRectangles` coordinate
/// array `[left, top, width, height, ...]`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn union_bounding_rects(coords: &[f64]) -> Option<PhysRect> {
    let mut min_l = f64::INFINITY;
    let mut min_t = f64::INFINITY;
    let mut max_r = f64::NEG_INFINITY;
    let mut max_b = f64::NEG_INFINITY;

    for &[l, t, w, h] in coords.as_chunks::<4>().0 {
        if !l.is_finite() || !t.is_finite() || !w.is_finite() || !h.is_finite() {
            continue;
        }
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        min_l = min_l.min(l);
        min_t = min_t.min(t);
        max_r = max_r.max(l + w);
        max_b = max_b.max(t + h);
    }

    if !min_l.is_finite() || !max_r.is_finite() || max_r <= min_l || max_b <= min_t {
        return None;
    }
    let width = (max_r - min_l).round().clamp(1.0, u32::MAX as f64) as u32;
    let height = (max_b - min_t).round().clamp(1.0, u32::MAX as f64) as u32;
    Some(PhysRect {
        x: min_l.round() as i32,
        y: min_t.round() as i32,
        width,
        height,
    })
}

/// Whether a Win32 clipboard format stores plain `HGLOBAL` bytes that are safe to snapshot
/// and restore verbatim (skipping GDI handles, owner-display, and private formats).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn should_snapshot_format(fmt: u32) -> bool {
    const CF_TEXT: u32 = 1;
    const CF_OEMTEXT: u32 = 7;
    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const CF_LOCALE: u32 = 16;
    const CF_DIBV5: u32 = 17;

    matches!(
        fmt,
        CF_TEXT | CF_OEMTEXT | CF_DIB | CF_UNICODETEXT | CF_HDROP | CF_LOCALE | CF_DIBV5
    ) || (0xC000..=0xFFFF).contains(&fmt)
}

#[cfg(windows)]
mod win_selection {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::copy_nonoverlapping;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{
        GlobalFree, HANDLE, HGLOBAL, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
        GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows::Win32::System::Ole::{
        SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
        SafeArrayUnaccessData, CF_UNICODETEXT,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_C, VK_CONTROL, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
        VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};

    use super::{
        is_terminal_window_class, normalize_selected_text, should_snapshot_format,
        union_bounding_rects, CaptureMethod, SelectionCapture,
    };
    use glint_overlay::PhysRect;

    const MAX_UIA_CHARS: i32 = 32_768;
    const MAX_CLIPBOARD_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
    const MODIFIER_WAIT: Duration = Duration::from_millis(250);
    const CLIPBOARD_POLL_TIMEOUT: Duration = Duration::from_millis(220);
    const POLL_STEP: Duration = Duration::from_millis(10);

    pub(super) fn capture() -> SelectionCapture {
        if let Some((text, rect)) = try_uia_selection() {
            log::debug!(
                "selection captured via UIA ({} chars, rect={rect:?})",
                text.chars().count()
            );
            return SelectionCapture {
                text: Some(text),
                rect,
                method: CaptureMethod::Uia,
            };
        }
        if let Some(text) = try_clipboard_selection() {
            log::debug!(
                "selection captured via clipboard fallback ({} chars)",
                text.chars().count()
            );
            return SelectionCapture {
                text: Some(text),
                rect: None,
                method: CaptureMethod::Clipboard,
            };
        }
        SelectionCapture::empty()
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init_mta() -> Option<Self> {
            // SAFETY: thread-local COM initialization; COINIT_MULTITHREADED is safe on worker threads.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Some(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // Thread is already STA-initialized; UIA still works, do not uninitialize.
                Some(Self {
                    should_uninit: false,
                })
            } else {
                log::debug!("CoInitializeEx failed: {hr:?}");
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: paired with a successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn try_uia_selection() -> Option<(String, Option<PhysRect>)> {
        let _com = ComGuard::init_mta()?;
        // SAFETY: COM is initialized on this thread; CUIAutomation is an in-proc server.
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let focused = unsafe { automation.GetFocusedElement() }.ok()?;
        let pattern: IUIAutomationTextPattern =
            unsafe { focused.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
        let ranges = unsafe { pattern.GetSelection() }.ok()?;
        let count = unsafe { ranges.Length() }.ok()?;
        if count <= 0 {
            return None;
        }

        let mut combined = String::new();
        let mut coords: Vec<f64> = Vec::new();
        for i in 0..count {
            let Ok(range) = (unsafe { ranges.GetElement(i) }) else {
                continue;
            };
            if let Ok(bstr) = unsafe { range.GetText(MAX_UIA_CHARS) } {
                let s = bstr.to_string();
                if !s.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&s);
                }
            }
            if let Ok(sa) = unsafe { range.GetBoundingRectangles() } {
                read_and_destroy_safearray_f64(sa, &mut coords);
            }
        }
        let text = normalize_selected_text(&combined)?;
        let rect = union_bounding_rects(&coords);
        Some((text, rect))
    }

    fn read_and_destroy_safearray_f64(
        sa: *mut windows::Win32::System::Com::SAFEARRAY,
        out: &mut Vec<f64>,
    ) {
        if sa.is_null() {
            return;
        }
        // SAFETY: `sa` is a 1-D SAFEARRAY of VT_R8 owned by us from GetBoundingRectangles;
        // we always unaccess and destroy it before returning.
        unsafe {
            if let (Ok(lb), Ok(ub)) = (SafeArrayGetLBound(sa, 1), SafeArrayGetUBound(sa, 1)) {
                if ub >= lb {
                    let len = (ub - lb + 1) as usize;
                    let mut ptr: *mut c_void = std::ptr::null_mut();
                    if SafeArrayAccessData(sa, &mut ptr).is_ok() {
                        if !ptr.is_null() {
                            let slice = std::slice::from_raw_parts(ptr.cast::<f64>(), len);
                            out.extend_from_slice(slice);
                        }
                        let _ = SafeArrayUnaccessData(sa);
                    }
                }
            }
            let _ = SafeArrayDestroy(sa);
        }
    }

    fn foreground_class_name() -> Option<String> {
        // SAFETY: GetForegroundWindow has no preconditions.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_invalid() {
            return None;
        }
        let mut buf = [0u16; 256];
        // SAFETY: `buf` is a valid writable UTF-16 buffer of length 256.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn is_key_down(vk: VIRTUAL_KEY) -> bool {
        // SAFETY: GetAsyncKeyState takes a virtual key code and has no preconditions.
        unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
    }

    fn wait_modifiers_release() {
        const MODS: &[VIRTUAL_KEY] = &[
            VK_LMENU,
            VK_RMENU,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LWIN,
            VK_RWIN,
        ];
        let deadline = Instant::now() + MODIFIER_WAIT;
        while Instant::now() < deadline {
            if !MODS.iter().any(|&vk| is_key_down(vk)) {
                return;
            }
            thread::sleep(POLL_STEP);
        }
    }

    fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: if key_up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                    ..Default::default()
                },
            },
        }
    }

    fn send_copy_chord(use_ctrl_insert: bool) {
        let mut inputs: Vec<INPUT> = Vec::with_capacity(12);
        // Press Ctrl first: if Alt is still physically down, releasing Alt while Ctrl is
        // held masks Windows WM_SYSKEYUP menu-bar activation.
        inputs.push(key_input(VK_CONTROL, false));
        for vk in [VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN] {
            if is_key_down(vk) {
                inputs.push(key_input(vk, true));
            }
        }
        let copy_key = if use_ctrl_insert { VK_INSERT } else { VK_C };
        inputs.push(key_input(copy_key, false));
        inputs.push(key_input(copy_key, true));
        inputs.push(key_input(VK_CONTROL, true));
        // SAFETY: `inputs` is a valid contiguous slice of INPUT structs.
        unsafe {
            let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }

    struct ClipboardLock;
    impl ClipboardLock {
        fn open() -> Option<Self> {
            for _ in 0..5 {
                // SAFETY: OpenClipboard(None) associates with the current task.
                if unsafe { OpenClipboard(None) }.is_ok() {
                    return Some(Self);
                }
                thread::sleep(POLL_STEP);
            }
            None
        }
    }
    impl Drop for ClipboardLock {
        fn drop(&mut self) {
            // SAFETY: paired with a successful OpenClipboard.
            let _ = unsafe { CloseClipboard() };
        }
    }

    struct ClipboardSnapshot {
        entries: Vec<(u32, Vec<u8>)>,
    }

    impl ClipboardSnapshot {
        fn capture(exclude_history: u32, exclude_monitor: u32) -> Option<Self> {
            let _lock = ClipboardLock::open()?;
            let mut entries = Vec::new();
            let mut total_bytes = 0usize;
            let mut fmt = 0u32;

            loop {
                // SAFETY: clipboard is open on this thread.
                fmt = unsafe { EnumClipboardFormats(fmt) };
                if fmt == 0 {
                    break;
                }
                if fmt == exclude_history || fmt == exclude_monitor || !should_snapshot_format(fmt)
                {
                    continue;
                }
                // SAFETY: clipboard is open; GetClipboardData returns a borrowed HANDLE.
                let Ok(handle) = (unsafe { GetClipboardData(fmt) }) else {
                    continue;
                };
                if handle.is_invalid() {
                    continue;
                }
                let hglobal = HGLOBAL(handle.0);
                // SAFETY: `hglobal` is valid while clipboard is open.
                let size = unsafe { GlobalSize(hglobal) };
                if size == 0 || total_bytes.saturating_add(size) > MAX_CLIPBOARD_SNAPSHOT_BYTES {
                    continue;
                }
                let ptr = unsafe { GlobalLock(hglobal) };
                if ptr.is_null() {
                    continue;
                }
                let mut bytes = vec![0u8; size];
                // SAFETY: GlobalLock succeeded for `size` bytes; unlocked immediately below.
                unsafe {
                    copy_nonoverlapping(ptr.cast::<u8>(), bytes.as_mut_ptr(), size);
                    let _ = GlobalUnlock(hglobal);
                }
                total_bytes += size;
                entries.push((fmt, bytes));
            }
            Some(Self { entries })
        }

        fn restore(self, exclude_history: u32, exclude_monitor: u32) {
            let Some(_lock) = ClipboardLock::open() else {
                return;
            };
            // SAFETY: clipboard is open on this thread.
            if unsafe { EmptyClipboard() }.is_err() {
                return;
            }
            for (fmt, bytes) in self.entries {
                put_hglobal(fmt, &bytes);
            }
            // Mark restored data so Windows Clipboard History (Win+V) does not record a duplicate.
            if exclude_history != 0 {
                put_hglobal(exclude_history, &0u32.to_ne_bytes());
            }
            if exclude_monitor != 0 {
                put_hglobal(exclude_monitor, &0u32.to_ne_bytes());
            }
        }
    }

    fn put_hglobal(fmt: u32, bytes: &[u8]) {
        // SAFETY: GlobalAlloc(GMEM_MOVEABLE) allocates a movable block; ownership transfers to
        // the OS on successful SetClipboardData, otherwise we free it.
        let Ok(hglobal) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
            return;
        };
        let ptr = unsafe { GlobalLock(hglobal) };
        if ptr.is_null() {
            let _ = unsafe { GlobalFree(Some(hglobal)) };
            return;
        }
        unsafe {
            copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hglobal);
            if SetClipboardData(fmt, Some(HANDLE(hglobal.0))).is_err() {
                let _ = GlobalFree(Some(hglobal));
            }
        }
    }

    fn read_clipboard_unicode() -> Option<String> {
        let _lock = ClipboardLock::open()?;
        // SAFETY: clipboard is open; CF_UNICODETEXT stores a NUL-terminated UTF-16 HGLOBAL.
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }.ok()?;
        if handle.is_invalid() {
            return None;
        }
        let hglobal = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hglobal) };
        if size < 2 {
            return None;
        }
        let ptr = unsafe { GlobalLock(hglobal) };
        if ptr.is_null() {
            return None;
        }
        let len_u16 = size / 2;
        // SAFETY: locked `size` bytes; find first NUL terminator within bounds.
        let text = unsafe {
            let slice = std::slice::from_raw_parts(ptr.cast::<u16>(), len_u16);
            let end = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..end]);
            let _ = GlobalUnlock(hglobal);
            s
        };
        Some(text)
    }

    fn register_format(name: PCWSTR) -> u32 {
        // SAFETY: `name` is a static NUL-terminated wide string literal.
        unsafe { RegisterClipboardFormatW(name) }
    }

    fn try_clipboard_selection() -> Option<String> {
        let use_ctrl_insert = foreground_class_name()
            .as_deref()
            .is_some_and(is_terminal_window_class);
        let exclude_history = register_format(w!("CanIncludeInClipboardHistory"));
        let exclude_monitor = register_format(w!("ExcludeClipboardContentFromMonitorProcessing"));

        wait_modifiers_release();

        let snapshot = ClipboardSnapshot::capture(exclude_history, exclude_monitor);
        // SAFETY: GetClipboardSequenceNumber has no preconditions.
        let seq_before = unsafe { GetClipboardSequenceNumber() };

        send_copy_chord(use_ctrl_insert);

        let deadline = Instant::now() + CLIPBOARD_POLL_TIMEOUT;
        let mut seq_after = seq_before;
        while Instant::now() < deadline {
            seq_after = unsafe { GetClipboardSequenceNumber() };
            if seq_after != seq_before {
                break;
            }
            thread::sleep(POLL_STEP);
        }
        if seq_after == seq_before {
            return None;
        }

        let copied = read_clipboard_unicode();

        // Only restore if nothing else modified the clipboard since our simulated copy.
        if let Some(snap) = snapshot {
            if unsafe { GetClipboardSequenceNumber() } == seq_after {
                snap.restore(exclude_history, exclude_monitor);
            }
        }

        copied.and_then(|s| normalize_selected_text(&s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_crlf_and_rejects_blank() {
        assert_eq!(normalize_selected_text("   \r\n\t "), None);
        assert_eq!(
            normalize_selected_text("\r\n  First line\r\n\r\nSecond line \r "),
            Some("First line\n\nSecond line".into())
        );
    }

    #[test]
    fn recognizes_terminal_window_classes() {
        assert!(is_terminal_window_class("CASCADIA_HOSTING_WINDOW_CLASS"));
        assert!(is_terminal_window_class("consolewindowclass"));
        assert!(is_terminal_window_class("mintty"));
        assert!(!is_terminal_window_class("Chrome_WidgetWin_1"));
        assert!(!is_terminal_window_class("Notepad"));
    }

    #[test]
    fn unions_uia_bounding_rects_and_ignores_degenerate_entries() {
        let coords = [
            100.0,
            200.0,
            120.0,
            20.0, // line 1
            100.0,
            224.0,
            80.0,
            20.0, // line 2
            0.0,
            0.0,
            0.0,
            0.0, // degenerate
            f64::NAN,
            0.0,
            10.0,
            10.0, // NaN
        ];
        assert_eq!(
            union_bounding_rects(&coords),
            Some(PhysRect {
                x: 100,
                y: 200,
                width: 120,
                height: 44,
            })
        );
        assert_eq!(union_bounding_rects(&[0.0, 0.0, 0.0, 10.0]), None);
    }

    #[test]
    fn snapshots_only_safe_hglobal_clipboard_formats() {
        assert!(should_snapshot_format(13)); // CF_UNICODETEXT
        assert!(should_snapshot_format(8)); // CF_DIB
        assert!(should_snapshot_format(15)); // CF_HDROP
        assert!(should_snapshot_format(0xC042)); // registered format (e.g. HTML)
        assert!(!should_snapshot_format(2)); // CF_BITMAP (GDI handle)
        assert!(!should_snapshot_format(14)); // CF_ENHMETAFILE (GDI handle)
        assert!(!should_snapshot_format(0x0201)); // CF_PRIVATEFIRST+1
    }
}
