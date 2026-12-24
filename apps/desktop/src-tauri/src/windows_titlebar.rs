//! 保留 Windows 系统边框和按钮，将主窗口客户区延伸到标题栏。
mod layout;

use std::{cell::Cell, io, ptr::null_mut, rc::Rc, sync::Mutex};

use tauri::{Manager, Theme, WebviewWindow};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{Dwm::*, Gdi::*},
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        Controls::MARGINS,
        HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

use layout::{Geometry, Layout, Snapshot};

const ID: usize = 0x4c46;
const RETRIES: u8 = 5;

pub(crate) struct Titlebar {
    snapshot: Mutex<Snapshot>,
    #[cfg(debug_assertions)]
    fail_install: bool,
}

impl Titlebar {
    pub(crate) fn from_env() -> Self {
        let mode = std::env::var("LOCAL_FIRST_WINDOWS_TITLEBAR").unwrap_or_default();
        Self {
            snapshot: Mutex::new(Snapshot::new(if mode == "custom" {
                Layout::Custom
            } else {
                Layout::Pending
            })),
            #[cfg(debug_assertions)]
            fail_install: mode == "fail",
        }
    }

    fn current(&self) -> Snapshot {
        *self.snapshot.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub(crate) fn enabled(&self) -> bool {
        self.current().layout != Layout::Custom
    }

    pub(crate) fn setup(self, app: &tauri::App) {
        let enabled = self.enabled();
        app.manage(self);
        if !enabled {
            return;
        }
        let Some(window) = app.get_webview_window("main") else {
            eprintln!("无法安装 Windows 标题栏，未找到主窗口");
            return;
        };
        let main = window.clone();
        if let Err(err) = window.with_webview(move |webview| {
            if let Err(err) = install(&main, webview) {
                fallback(&main, err);
            }
        }) {
            fallback(&window, format!("with_webview: {err}"));
        }
        // 不等待按钮边界。首次显示和从最小化还原都会重新测量。
        if let Err(err) = window.show() {
            eprintln!("显示主窗口失败：{err}");
        }
    }
}

#[tauri::command]
pub(crate) fn titlebar_layout(
    window: WebviewWindow,
    state: tauri::State<'_, Titlebar>,
    theme: Theme,
) -> Snapshot {
    if state.enabled() {
        if let Err(err) = window.set_theme(Some(theme)) {
            eprintln!("Windows 标题栏主题同步失败：{err}");
        }
        if let Ok(hwnd) = window.hwnd() {
            caption_color(hwnd.0, Some(theme));
        }
    }
    state.current()
}

fn caption_color(hwnd: HWND, theme: Option<Theme>) {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        let known = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&mut contrast as *mut HIGHCONTRASTW).cast(),
            0,
        );
        // 与 index.css 的 --surface 一致。高对比度和回退时恢复系统配色。
        let color = if known == 0 || contrast.dwFlags & HCF_HIGHCONTRASTON != 0 {
            DWMWA_COLOR_DEFAULT
        } else {
            match theme {
                Some(Theme::Dark) => 0x202020,
                Some(Theme::Light) => 0xffffff,
                _ => DWMWA_COLOR_DEFAULT,
            }
        };
        // Windows 10 不支持 DWMWA_CAPTION_COLOR，仍使用系统主题。
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR as u32,
            (&color as *const u32).cast(),
            size_of::<u32>() as u32,
        );
    }
}

fn publish(window: &WebviewWindow, layout: Layout) {
    let state = window.state::<Titlebar>();
    let next = state
        .snapshot
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .update(layout);
    if let Some(snapshot) = next {
        crate::page_events::dispatch(window.app_handle(), "titlebar-changed", &snapshot);
    }
}

fn fallback(window: &WebviewWindow, error: String) {
    eprintln!("Windows DWM 标题栏回退：{error}");
    let size = window.inner_size().ok();
    if let Err(err) = window.set_decorations(false) {
        eprintln!("恢复无边框窗口失败：{err}");
    } else if let Some(size) = size
        && !window.is_maximized().unwrap_or(false)
        && let Err(err) = window.set_size(size)
    {
        eprintln!("恢复窗口尺寸失败：{err}");
    }
    publish(window, Layout::Custom);
}

fn win32_error(stage: &str) -> String {
    format!("{stage}: {}", io::Error::last_os_error())
}

fn window_rect(hwnd: HWND) -> Result<RECT, String> {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Err(win32_error("GetWindowRect"));
    }
    Ok(rect)
}

fn install(window: &WebviewWindow, webview: tauri::webview::PlatformWebview) -> Result<(), String> {
    let hwnd = window.hwnd().map_err(|err| format!("hwnd: {err}"))?.0;
    let mut child = Default::default();
    // with_webview 在窗口线程调用，Controller 返回 Wry 容器而非 Chromium 渲染窗口。
    unsafe { webview.controller().ParentWindow(&mut child) }
        .map_err(|err| format!("ParentWindow: {err}"))?;
    let view = child.0;
    if view.is_null() || unsafe { GetParent(view) } != hwnd {
        return Err("WebView2 容器不是主窗口的直接子窗口".into());
    }
    let outer = window_rect(hwnd)?;
    let original = window_rect(view)?;
    let frame = Rc::new(Frame {
        hwnd,
        view,
        window: window.clone(),
        active: Cell::new(true),
        clip: Cell::new(None),
        retries: Cell::new(0),
    });
    // 子类持有一份引用。移除子类时释放，嵌套窗口消息各自持有临时引用。
    let data = Rc::into_raw(frame.clone());
    unsafe {
        if SetWindowSubclass(hwnd, Some(subclass), ID, data as usize) == 0 {
            drop(Rc::from_raw(data));
            return Err(win32_error("SetWindowSubclass"));
        }
    }
    let result = frame.extend().and_then(|()| {
        // Tao 已将标准标题栏计入外窗。只减去上沿差值，保留原客户区宽高。
        let ok = unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                outer.right - outer.left,
                outer.bottom - original.top,
                SWP_NOMOVE | SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        if ok == 0 {
            Err(win32_error("SWP_FRAMECHANGED"))
        } else {
            Ok(())
        }
    });
    if result.is_err() {
        frame.detach(false);
    }
    result
}

struct Frame {
    hwnd: HWND,
    view: HWND,
    window: WebviewWindow,
    active: Cell<bool>,
    clip: Cell<Option<Geometry>>,
    retries: Cell<u8>,
}

impl Frame {
    fn extend(&self) -> Result<(), String> {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let margins = MARGINS {
            cyTopHeight: (40 * dpi).div_ceil(96) as i32,
            ..Default::default()
        };
        let hr = unsafe { DwmExtendFrameIntoClientArea(self.hwnd, &margins) };
        if hr < 0 {
            return Err(format!("DwmExtendFrameIntoClientArea: {hr:#x}"));
        }
        Ok(())
    }

    fn detach(self: &Rc<Self>, destroying: bool) {
        if !self.active.replace(false) && !destroying {
            return;
        }
        // 先停用回调，防止恢复样式触发新的测量或再次回退。
        unsafe {
            self.cancel_retry();
            if RemoveWindowSubclass(self.hwnd, Some(subclass), ID) != 0 || destroying {
                drop(Rc::from_raw(Rc::as_ptr(self)));
            } else {
                eprintln!("{}", win32_error("RemoveWindowSubclass"));
            }
            if !destroying {
                caption_color(self.hwnd, None);
                if self.clip.take().is_some()
                    && GetParent(self.view) == self.hwnd
                    && let Err(err) = set_region(self.view, null_mut())
                {
                    eprintln!("清除 WebView2 裁剪失败：{err}");
                }
                let hr = DwmExtendFrameIntoClientArea(self.hwnd, &MARGINS::default());
                if hr < 0 {
                    eprintln!("撤销 DWM 框架扩展失败：{hr:#x}");
                }
            }
        }
    }

    fn cancel_retry(&self) {
        if self.retries.replace(0) != 0 {
            unsafe {
                KillTimer(self.hwnd, ID);
            }
        }
    }

    fn measure(&self, dpi: u32) -> Result<Geometry, String> {
        let mut buttons = RECT::default();
        let hr = unsafe {
            DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_CAPTION_BUTTON_BOUNDS as u32,
                (&mut buttons as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
        };
        if hr < 0 {
            return Err(format!("DWMWA_CAPTION_BUTTON_BOUNDS: {hr:#x}"));
        }
        let outer = window_rect(self.hwnd)?;
        if unsafe { GetParent(self.view) } != self.hwnd {
            return Err("Wry 容器已脱离主窗口".into());
        }
        let view = window_rect(self.view)?;
        let (work_top, resize) = unsafe {
            if IsZoomed(self.hwnd) != 0 {
                let mut monitor = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(
                    MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                ) == 0
                {
                    return Err(win32_error("GetMonitorInfoW"));
                }
                (Some(monitor.rcWork.top), 0)
            } else {
                (None, GetSystemMetricsForDpi(SM_CYFRAME, dpi))
            }
        };
        Geometry::measure(outer, view, buttons, work_top, resize, dpi).ok_or_else(|| {
            format!(
                "DWM 按钮边界无效 ({}, {}, {}, {})",
                buttons.left, buttons.top, buttons.right, buttons.bottom
            )
        })
    }

    fn refresh(&self, retry: bool) -> Result<(), String> {
        if unsafe { IsWindowVisible(self.hwnd) == 0 || IsIconic(self.hwnd) != 0 } {
            self.cancel_retry();
            return Ok(());
        }
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let clip = match self.measure(dpi) {
            Ok(clip) => clip,
            Err(error) => {
                let count = self.retries.get();
                if count >= RETRIES && retry {
                    return Err(error);
                }
                if count == 0 && unsafe { SetTimer(self.hwnd, ID, 100, None) } == 0 {
                    return Err(win32_error("SetTimer"));
                }
                // 只有定时器消耗重试次数，连续 WM_SIZE 不会提前触发回退。
                if count == 0 || retry {
                    self.retries.set(count + 1);
                }
                return Ok(());
            }
        };
        self.cancel_retry();
        // 设置区域会同步触发窗口消息，先更新缓存，避免重复设置。
        if self.clip.replace(Some(clip)) != Some(clip) {
            clip.apply(self.view)?;
            #[cfg(debug_assertions)]
            if self.window.state::<Titlebar>().fail_install {
                return Err("模拟安装裁剪后失败".into());
            }
            // WebView2 的不透明像素会盖住 DWM。将刚露出的区域 alpha 清零。
            unsafe {
                let dc = GetDC(self.hwnd);
                if dc.is_null() {
                    return Err(win32_error("GetDC"));
                }
                clip.clear(dc);
                ReleaseDC(self.hwnd, dc);
            }
        }
        publish(&self.window, clip.layout(dpi));
        Ok(())
    }

    fn resize_hit(&self, lp: LPARAM) -> Option<u32> {
        let clip = self.clip.get()?;
        if clip.resize == 0 {
            return None;
        }
        let mut pt = POINT {
            x: lp as i16 as i32,
            y: (lp >> 16) as i16 as i32,
        };
        if unsafe { ScreenToClient(self.hwnd, &mut pt) } == 0 || !(0..clip.resize).contains(&pt.y) {
            return None;
        }
        Some(if pt.x < clip.resize {
            HTTOPLEFT
        } else if pt.x >= clip.width - clip.resize {
            HTTOPRIGHT
        } else {
            HTTOP
        })
    }
}

impl Geometry {
    fn apply(self, view: HWND) -> Result<(), String> {
        // 一个 L 形区域同时让出上沿缩放条和右上角按钮。不移动 WebView 原点。
        let points = [
            (0, self.resize),
            (self.left, self.resize),
            (self.left, self.bottom),
            (self.width, self.bottom),
            (self.width, self.height),
            (0, self.height),
        ]
        .map(|(x, y)| POINT { x, y });
        unsafe {
            let region = CreatePolygonRgn(points.as_ptr(), points.len() as i32, WINDING);
            if region.is_null() {
                return Err(win32_error("CreatePolygonRgn"));
            }
            set_region(view, region)
        }
    }

    fn clear(self, dc: HDC) {
        let strip = RECT {
            right: self.width,
            bottom: self.resize,
            ..Default::default()
        };
        let buttons = RECT {
            left: self.left,
            top: self.resize,
            right: self.width,
            bottom: self.bottom,
        };
        unsafe {
            let brush = GetStockObject(BLACK_BRUSH);
            FillRect(dc, &strip, brush);
            FillRect(dc, &buttons, brush);
        }
    }
}

// 成功后区域所有权归系统，失败时仍由调用方释放。传空句柄撤销裁剪。
fn set_region(view: HWND, region: HRGN) -> Result<(), String> {
    if unsafe { SetWindowRgn(view, region, 1) } != 0 {
        return Ok(());
    }
    let err = win32_error("SetWindowRgn");
    if !region.is_null() {
        unsafe {
            DeleteObject(region);
        }
    }
    Err(err)
}

// 只在主窗口线程执行。DefSubclassProc 可能同步重入，甚至在返回前销毁窗口。
unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        let ptr = data as *const Frame;
        Rc::increment_strong_count(ptr);
        let frame = Rc::from_raw(ptr);
        if msg == WM_NCDESTROY {
            frame.detach(true);
            return DefSubclassProc(hwnd, msg, wp, lp);
        }
        if !frame.active.get() {
            return DefSubclassProc(hwnd, msg, wp, lp);
        }

        let mut result = 0;
        if DwmDefWindowProc(hwnd, msg, wp, lp, &mut result) != 0 {
            return result;
        }
        match msg {
            WM_NCCALCSIZE => {
                // 两种参数分别是 RECT 和以 rgrc[0] 起始的 NCCALCSIZE_PARAMS。
                // 最大化也必须让客户区贴齐外窗顶部，否则 DWM 只绘制按钮却不命中。
                let rect = lp as *mut RECT;
                let top = (*rect).top;
                DefSubclassProc(hwnd, msg, wp, lp);
                (*rect).top = top;
                return 0;
            }
            WM_GETMINMAXINFO => {
                let result = DefSubclassProc(hwnd, msg, wp, lp);
                let mut border = RECT::default();
                if AdjustWindowRectExForDpi(
                    &mut border,
                    GetWindowLongW(hwnd, GWL_STYLE) as u32,
                    0,
                    GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
                    GetDpiForWindow(hwnd),
                ) != 0
                {
                    // 只扣掉 Tao 为标准上边框和标题栏多算的最小高度。
                    (*(lp as *mut MINMAXINFO)).ptMinTrackSize.y += border.top;
                }
                return result;
            }
            WM_NCHITTEST => {
                if let Some(hit) = frame.resize_hit(lp) {
                    return hit as LRESULT;
                }
            }
            WM_ERASEBKGND => {
                if let Some(clip) = frame.clip.get() {
                    clip.clear(wp as HDC);
                    return 1;
                }
            }
            _ => {}
        }

        // 先让 Tao 处理 DPI 和工作区，让 Wry 更新容器大小，再读取真实边界。
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if !frame.active.get() {
            return result;
        }
        let update = match msg {
            WM_DPICHANGED | WM_DWMCOMPOSITIONCHANGED => {
                frame.extend().and_then(|()| frame.refresh(false))
            }
            WM_SIZE => frame.refresh(false),
            WM_SETTINGCHANGE => {
                caption_color(hwnd, frame.window.theme().ok());
                frame.refresh(false)
            }
            WM_WINDOWPOSCHANGED if (*(lp as *const WINDOWPOS)).flags & SWP_SHOWWINDOW != 0 => {
                frame.refresh(false)
            }
            WM_TIMER if wp == ID && frame.retries.get() != 0 => frame.refresh(true),
            _ => return result,
        };
        if let Err(error) = update {
            frame.detach(false);
            fallback(&frame.window, error);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null;
    use windows_sys::core::w;

    #[test]
    fn failed_install_releases_region_and_rollback_unclips_the_view() {
        unsafe {
            let region = CreateRectRgn(0, 0, 800, 540);
            assert!(!region.is_null());
            assert!(set_region(null_mut(), region).is_err());
            // GDI 会批量执行 DeleteObject。
            GdiFlush();
            assert_eq!(GetObjectType(region), 0);

            // 在本线程的隐藏窗口上验收真实 GDI 区域，避免影响用户桌面。
            let view = CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                800,
                540,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!view.is_null());
            let clip = Geometry {
                width: 800,
                height: 540,
                resize: 4,
                left: 655,
                bottom: 30,
                top: 0,
            };
            clip.apply(view).unwrap();
            let copy = CreateRectRgn(0, 0, 0, 0);
            assert_eq!(GetWindowRgn(view, copy), COMPLEXREGION);
            assert_eq!(PtInRegion(copy, 40, 2), 0);
            assert_eq!(PtInRegion(copy, 720, 15), 0);
            assert_ne!(PtInRegion(copy, 630, 15), 0);
            assert_ne!(PtInRegion(copy, 720, 30), 0);
            set_region(view, null_mut()).unwrap();
            assert_eq!(GetWindowRgn(view, copy), RGN_ERROR);
            DeleteObject(copy);
            DestroyWindow(view);
        }
    }
}
