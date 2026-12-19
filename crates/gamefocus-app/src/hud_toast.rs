use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use gamefocus_core::native::win32::{load_system_dll, to_wide_null};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    EndPaint, FillRect, GetDC, GetDeviceCaps, GetMonitorInfoW, InvalidateRect, MonitorFromPoint,
    MonitorFromWindow, ReleaseDC, SelectObject, SetBkMode, SetTextColor, SetWindowRgn,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_QUALITY, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_SWISS, LOGPIXELSX, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, GWLP_USERDATA, HWND_TOPMOST, LWA_ALPHA, MSG,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_APP,
    WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_HUD_CMD: u32 = WM_APP + 10;
const TIMER_FADE: usize = 1;

enum HudCmd {
    Show {
        title: String,
        subtitle: String,
        active_accent: bool,
    },
    Shutdown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FadePhase {
    Hidden,
    FadeIn,
    Hold,
    FadeOut,
}

struct HudState {
    cmd_rx: Receiver<HudCmd>,
    title: String,
    subtitle: String,
    active_accent: bool,
    phase: FadePhase,
    ticks_in_phase: u32,
    alpha: u8,
    dpi_scale: f32,
}

unsafe impl Send for HudState {}

pub struct HudToastService {
    hwnd_raw: usize,
    cmd_tx: Sender<HudCmd>,
    worker: Option<JoinHandle<()>>,
}

impl HudToastService {
    pub fn start() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<HudCmd>();
        let (hwnd_tx, hwnd_rx) = mpsc::sync_channel::<usize>(1);

        let worker = thread::spawn(move || {
            run_hud_loop(cmd_rx, hwnd_tx);
        });

        let hwnd_raw = hwnd_rx.recv().unwrap_or(0);
        Self {
            hwnd_raw,
            cmd_tx,
            worker: Some(worker),
        }
    }

    pub fn show(&self, title: &str, subtitle: &str, active_accent: bool) {
        if self.hwnd_raw == 0 {
            return;
        }
        let _ = self.cmd_tx.send(HudCmd::Show {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            active_accent,
        });
        unsafe {
            let _ = PostMessageW(self.hwnd_raw as HWND, WM_HUD_CMD, 0, 0);
        }
    }

    pub fn shutdown_now(&self) {
        if self.hwnd_raw != 0 {
            let _ = self.cmd_tx.send(HudCmd::Shutdown);
            unsafe {
                let _ = PostMessageW(self.hwnd_raw as HWND, WM_HUD_CMD, 0, 0);
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.shutdown_now();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        self.hwnd_raw = 0;
    }
}

impl Drop for HudToastService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn colorref(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn scale_px(base: i32, scale: f32) -> i32 {
    ((base as f32) * scale).round() as i32
}

fn query_dpi_scale() -> f32 {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
        ReleaseDC(std::ptr::null_mut(), hdc);
        if dpi > 0 {
            (dpi as f32 / 96.0).clamp(1.0, 2.5)
        } else {
            1.0
        }
    }
}

fn query_target_monitor_and_dpi() -> (RECT, f32) {
    let mut work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let mut scale = query_dpi_scale();
    unsafe {
        let fg = GetForegroundWindow();
        let hmon = if !fg.is_null() {
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        };
        if !hmon.is_null() {
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(hmon, &mut mi) != 0 {
                work = mi.rcWork;
            } else {
                let _ = SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    &mut work as *mut RECT as *mut c_void,
                    0,
                );
            }
            type GetDpiForMonitorFn =
                unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut u32) -> i32;
            let shcore = load_system_dll("shcore.dll");
            if !shcore.is_null() {
                if let Some(raw) = GetProcAddress(shcore, c"GetDpiForMonitor".as_ptr().cast()) {
                    let f: GetDpiForMonitorFn = std::mem::transmute(raw);
                    let mut dpi_x = 96u32;
                    let mut dpi_y = 96u32;
                    if f(hmon, 0, &mut dpi_x, &mut dpi_y) == 0 && dpi_x > 0 {
                        scale = (dpi_x as f32 / 96.0).clamp(1.0, 2.5);
                    }
                }
            }
        } else {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                &mut work as *mut RECT as *mut c_void,
                0,
            );
        }
    }
    (work, scale)
}

fn position_hud_window_on(hwnd: HWND, work: RECT, scale: f32) {
    let w = scale_px(360, scale);
    let h = scale_px(68, scale);
    let margin = scale_px(18, scale);
    unsafe {
        let x = (work.right - w - margin).max(work.left + 8);
        let y = work.top + margin;
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, scale_px(12, scale), scale_px(12, scale));
        if !rgn.is_null() && SetWindowRgn(hwnd, rgn, 1) == 0 {
            let _ = DeleteObject(rgn as _);
        }
    }
}

fn paint_hud(hwnd: HWND, state: &HudState) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_null() {
            return;
        }

        let s = state.dpi_scale;
        let w = scale_px(360, s);
        let h = scale_px(68, s);

        let bg_brush = CreateSolidBrush(colorref(18, 22, 30));
        let border_brush = CreateSolidBrush(colorref(44, 52, 70));
        let accent_brush = if state.active_accent {
            CreateSolidBrush(colorref(52, 211, 153))
        } else {
            CreateSolidBrush(colorref(96, 165, 250))
        };

        let full_rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let inner_rc = RECT {
            left: 1,
            top: 1,
            right: w - 1,
            bottom: h - 1,
        };
        let bar_rc = RECT {
            left: 0,
            top: 0,
            right: scale_px(5, s),
            bottom: h,
        };

        FillRect(hdc, &full_rc, border_brush);
        FillRect(hdc, &inner_rc, bg_brush);
        FillRect(hdc, &bar_rc, accent_brush);

        SetBkMode(hdc, TRANSPARENT as i32);
        let face_w = to_wide_null("Segoe UI");

        let title_font = CreateFontW(
            -scale_px(14, s),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            DEFAULT_QUALITY as u32,
            FF_SWISS as u32,
            face_w.as_ptr(),
        );
        let sub_font = CreateFontW(
            -scale_px(12, s),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            DEFAULT_QUALITY as u32,
            FF_SWISS as u32,
            face_w.as_ptr(),
        );

        let old_font = SelectObject(hdc, title_font as _);
        SetTextColor(hdc, colorref(241, 245, 249));
        let mut title_rc = RECT {
            left: scale_px(16, s),
            top: scale_px(10, s),
            right: w - scale_px(14, s),
            bottom: scale_px(34, s),
        };
        let mut title_w = to_wide_null(&state.title);
        DrawTextW(
            hdc,
            title_w.as_mut_ptr(),
            -1,
            &mut title_rc,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        SelectObject(hdc, sub_font as _);
        SetTextColor(hdc, colorref(156, 163, 175));
        let mut sub_rc = RECT {
            left: scale_px(16, s),
            top: scale_px(34, s),
            right: w - scale_px(14, s),
            bottom: h - scale_px(10, s),
        };
        let mut sub_w = to_wide_null(&state.subtitle);
        DrawTextW(
            hdc,
            sub_w.as_mut_ptr(),
            -1,
            &mut sub_rc,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        SelectObject(hdc, old_font);
        DeleteObject(title_font as _);
        DeleteObject(sub_font as _);
        DeleteObject(bg_brush as _);
        DeleteObject(border_brush as _);
        DeleteObject(accent_brush as _);

        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<HudState>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            if let Ok(state) = cell.try_borrow() {
                paint_hud(hwnd, &state);
                0
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_HUD_CMD => {
            loop {
                let next_cmd = cell.borrow().cmd_rx.try_recv().ok();
                let Some(cmd) = next_cmd else {
                    break;
                };
                match cmd {
                    HudCmd::Show {
                        title,
                        subtitle,
                        active_accent,
                    } => {
                        let (work, target_dpi) = query_target_monitor_and_dpi();
                        let (alpha, dpi_scale) = {
                            let mut st = cell.borrow_mut();
                            st.title = title;
                            st.subtitle = subtitle;
                            st.active_accent = active_accent;
                            st.dpi_scale = target_dpi;
                            st.phase = FadePhase::FadeIn;
                            st.ticks_in_phase = 0;
                            st.alpha = 20;
                            (st.alpha, st.dpi_scale)
                        };
                        let _ = SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
                        position_hud_window_on(hwnd, work, dpi_scale);
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        let _ = InvalidateRect(hwnd, std::ptr::null(), 1);
                        let _ = SetTimer(hwnd, TIMER_FADE, 25, None);
                    }
                    HudCmd::Shutdown => {
                        let _ = KillTimer(hwnd, TIMER_FADE);
                        let _ = DestroyWindow(hwnd);
                        return 0;
                    }
                }
            }
            0
        }
        WM_TIMER if wparam == TIMER_FADE => {
            enum TimerWinAction {
                None,
                SetAlpha(u8),
                Hide,
            }
            let action = {
                let mut st = cell.borrow_mut();
                match st.phase {
                    FadePhase::FadeIn => {
                        st.alpha = st.alpha.saturating_add(40).min(238);
                        if st.alpha >= 238 {
                            st.phase = FadePhase::Hold;
                            st.ticks_in_phase = 0;
                        }
                        TimerWinAction::SetAlpha(st.alpha)
                    }
                    FadePhase::Hold => {
                        st.ticks_in_phase += 1;
                        // ~2.6s hold at 25 ms tick
                        if st.ticks_in_phase >= 104 {
                            st.phase = FadePhase::FadeOut;
                            st.ticks_in_phase = 0;
                        }
                        TimerWinAction::None
                    }
                    FadePhase::FadeOut => {
                        if st.alpha <= 24 {
                            st.alpha = 0;
                            st.phase = FadePhase::Hidden;
                            TimerWinAction::Hide
                        } else {
                            st.alpha = st.alpha.saturating_sub(24);
                            TimerWinAction::SetAlpha(st.alpha)
                        }
                    }
                    FadePhase::Hidden => TimerWinAction::Hide,
                }
            };
            match action {
                TimerWinAction::None => {}
                TimerWinAction::SetAlpha(a) => {
                    let _ = SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
                }
                TimerWinAction::Hide => {
                    let _ = KillTimer(hwnd, TIMER_FADE);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            0
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_FADE);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_hud_loop(cmd_rx: Receiver<HudCmd>, hwnd_tx: mpsc::SyncSender<usize>) {
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class_name = to_wide_null("GameFocusHudToastClass");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(hud_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let ex_style = WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
            | WS_EX_TRANSPARENT
            | WS_EX_LAYERED;

        let title_w = to_wide_null("GameFocus HUD");
        let hwnd = CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP,
            0,
            0,
            360,
            68,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        if hwnd.is_null() {
            let _ = hwnd_tx.send(0);
            return;
        }

        let boxed = Box::new(RefCell::new(HudState {
            cmd_rx,
            title: String::new(),
            subtitle: String::new(),
            active_accent: true,
            phase: FadePhase::Hidden,
            ticks_in_phase: 0,
            alpha: 0,
            dpi_scale: query_dpi_scale(),
        }));
        let raw_ptr = Box::into_raw(boxed);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);

        let _ = SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        let _ = hwnd_tx.send(hwnd as usize);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(raw_ptr));
    }
}
