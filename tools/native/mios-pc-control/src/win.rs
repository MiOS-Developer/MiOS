// AI-hint: Windows Host: Win32 cursor/keyboard/window/GDI calls and UI Automation (focused-text read-back, tree walk).
use crate::host::{Host, Rect, Screen, UiaNode, WinRow};
use crate::sendkeys::{Key, Op, ALT, CTRL, SHIFT};
use std::ffi::c_void;
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn hw(h: i64) -> HWND {
    HWND(h as isize as *mut c_void)
}
fn rc(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}
fn text_of(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        if n <= 0 {
            return String::new();
        }
        let mut b = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut b);
        String::from_utf16_lossy(&b[..got.max(0) as usize])
    }
}
fn pid_of(h: HWND) -> u32 {
    let mut p = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
    p
}

pub struct WinHost {
    uia: Option<IUIAutomation>,
}

impl WinHost {
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        WinHost { uia: None }
    }
    fn automation(&mut self) -> Result<IUIAutomation, String> {
        if self.uia.is_none() {
            let u: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|e| e.to_string())?;
            self.uia = Some(u);
        }
        Ok(self.uia.clone().unwrap())
    }
}

impl Default for WinHost {
    fn default() -> Self {
        Self::new()
    }
}

fn kbd(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
fn extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x2C | 0x6F | 0x90)
}
fn fire(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if (n as usize) != inputs.len() {
        return Err("SendInput was blocked (input desktop is not accessible)".into());
    }
    Ok(())
}
fn vk_tap(vk: u16) -> Vec<INPUT> {
    let f = if extended(vk) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    vec![kbd(vk, 0, f), kbd(vk, 0, f | KEYEVENTF_KEYUP)]
}

impl Host for WinHost {
    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    fn set_cursor(&mut self, x: i32, y: i32) {
        unsafe {
            let _ = SetCursorPos(x, y);
        }
    }
    fn mouse_click(&mut self, button: &str) {
        let (d, u) = match button {
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        };
        unsafe {
            mouse_event(d, 0, 0, 0, 0);
            mouse_event(u, 0, 0, 0, 0);
        }
    }
    fn send(&mut self, ops: &[Op]) -> Result<(), String> {
        for op in ops {
            match *op {
                Op::Down(m) => fire(&[kbd(m, 0, KEYBD_EVENT_FLAGS(0))])?,
                Op::Up(m) => fire(&[kbd(m, 0, KEYEVENTF_KEYUP)])?,
                Op::Press(Key::Vk(vk), _) => fire(&vk_tap(vk))?,
                Op::Press(Key::Ch(u), false) => fire(&[
                    kbd(0, u, KEYEVENTF_UNICODE),
                    kbd(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                ])?,
                Op::Press(Key::Ch(u), true) => {
                    let r = unsafe { VkKeyScanW(u) };
                    if r == -1 {
                        return Err(format!("no virtual key for U+{u:04X}"));
                    }
                    let (vk, st) = ((r & 0xff) as u16, ((r >> 8) & 0xff) as u8);
                    let mods: Vec<u16> = [(1u8, SHIFT), (2, CTRL), (4, ALT)]
                        .iter()
                        .filter(|(b, _)| st & b != 0)
                        .map(|(_, v)| *v)
                        .collect();
                    for m in &mods {
                        fire(&[kbd(*m, 0, KEYBD_EVENT_FLAGS(0))])?;
                    }
                    fire(&vk_tap(vk))?;
                    for m in mods.iter().rev() {
                        fire(&[kbd(*m, 0, KEYEVENTF_KEYUP)])?;
                    }
                }
            }
        }
        Ok(())
    }
    fn fg_title(&mut self) -> String {
        unsafe { text_of(GetForegroundWindow()) }
    }
    fn focused_text(&mut self) -> Option<String> {
        let ua = self.automation().ok()?;
        unsafe {
            let fe = ua.GetFocusedElement().ok()?;
            if let Ok(p) = fe.GetCurrentPattern(UIA_ValuePatternId) {
                if let Ok(vp) = p.cast::<IUIAutomationValuePattern>() {
                    return vp.CurrentValue().ok().map(|b| b.to_string());
                }
            }
            if let Ok(p) = fe.GetCurrentPattern(UIA_TextPatternId) {
                if let Ok(tp) = p.cast::<IUIAutomationTextPattern>() {
                    return tp
                        .DocumentRange()
                        .ok()?
                        .GetText(4096)
                        .ok()
                        .map(|b| b.to_string());
                }
            }
        }
        None
    }
    fn screenshot(&mut self, out: &str) -> Result<(i32, i32), String> {
        unsafe {
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(mem, bmp);
            let blt = BitBlt(mem, 0, 0, w, h, screen, 0, 0, SRCCOPY | CAPTUREBLT);
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (w as usize) * (h as usize) * 4];
            let lines = GetDIBits(
                mem,
                bmp,
                0,
                h as u32,
                Some(px.as_mut_ptr() as *mut c_void),
                &mut bi,
                DIB_RGB_COLORS,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            blt.map_err(|e| e.to_string())?;
            if lines == 0 {
                return Err("screenshot: GetDIBits failed".into());
            }
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            let png = crate::png::encode(w as u32, h as u32, &px)?;
            std::fs::write(out, png).map_err(|e| format!("{out}: {e}"))?;
            Ok((w, h))
        }
    }
    fn windows(&mut self) -> Vec<WinRow> {
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
            let rows = &mut *(l.0 as *mut Vec<WinRow>);
            if IsWindowVisible(h).as_bool() && GetWindowTextLengthW(h) > 0 {
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                let r = rc(r);
                rows.push(WinRow {
                    hwnd: h.0 as isize as i64,
                    pid: pid_of(h) as i64,
                    title: text_of(h),
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                });
            }
            TRUE
        }
        let mut rows: Vec<WinRow> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut rows as *mut _ as isize));
        }
        rows
    }
    fn screens(&mut self) -> Vec<Screen> {
        unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
            let v = &mut *(l.0 as *mut Vec<Screen>);
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
                let n = mi
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(mi.szDevice.len());
                v.push(Screen {
                    device: String::from_utf16_lossy(&mi.szDevice[..n]),
                    primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    bounds: rc(mi.monitorInfo.rcMonitor),
                    work: rc(mi.monitorInfo.rcWork),
                });
            }
            TRUE
        }
        let mut v: Vec<Screen> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
        }
        v
    }
    fn resolve_hwnd(&mut self, val: i64) -> i64 {
        // Get-Process.MainWindowHandle: the first visible, unowned top-level window of the pid.
        struct Q {
            pid: u32,
            hit: i64,
        }
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
            let q = &mut *(l.0 as *mut Q);
            if pid_of(h) == q.pid
                && IsWindowVisible(h).as_bool()
                && GetWindow(h, GW_OWNER)
                    .map(|o| o.0.is_null())
                    .unwrap_or(true)
            {
                q.hit = h.0 as isize as i64;
                return BOOL(0);
            }
            TRUE
        }
        let mut q = Q {
            pid: val as u32,
            hit: 0,
        };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut q as *mut _ as isize));
        }
        if q.hit != 0 {
            q.hit
        } else {
            val
        }
    }
    fn focus(&mut self, hwnd: i64) {
        let h = hw(hwnd);
        unsafe {
            let was_zoomed = IsZoomed(h).as_bool();
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let mut before = RECT::default();
            let _ = GetWindowRect(h, &mut before);
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
            if !was_zoomed && before.right > before.left && before.bottom > before.top {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let mut after = RECT::default();
                let _ = GetWindowRect(h, &mut after);
                if IsZoomed(h).as_bool() || after != before {
                    let _ = ShowWindow(h, SW_SHOWNORMAL);
                    let _ = MoveWindow(
                        h,
                        before.left,
                        before.top,
                        before.right - before.left,
                        before.bottom - before.top,
                        true,
                    );
                }
            }
        }
    }
    fn set_foreground(&mut self, hwnd: i64) {
        unsafe {
            let _ = SetForegroundWindow(hw(hwnd));
        }
    }
    fn window_rect(&mut self, hwnd: i64) -> Option<Rect> {
        let mut r = RECT::default();
        unsafe { GetWindowRect(hw(hwnd), &mut r) }
            .ok()
            .map(|_| rc(r))
    }
    fn move_window(&mut self, hwnd: i64, r: Rect) {
        unsafe {
            let _ = MoveWindow(hw(hwnd), r.x, r.y, r.w, r.h, true);
        }
    }
    fn work_area_for(&mut self, hwnd: i64) -> Result<Rect, String> {
        let h = hw(hwnd);
        unsafe {
            let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let ok =
                GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool();
            let _ = SetThreadDpiAwarenessContext(prev);
            if !ok {
                return Err("window-center: could not read monitor work area".into());
            }
            Ok(rc(mi.rcWork))
        }
    }
    fn close_graceful(&mut self, hwnd: i64) -> bool {
        unsafe {
            let mut res = 0usize;
            let rc = SendMessageTimeoutW(
                hw(hwnd),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                5000,
                Some(&mut res),
            );
            if rc.0 == 0 {
                let _ = PostMessageW(hw(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                return false;
            }
            true
        }
    }
    fn close_force(&mut self, hwnd: i64) -> Result<u32, String> {
        let pid = pid_of(hw(hwnd));
        if pid == 0 {
            return Err(format!("window-close --force: no process owns hwnd={hwnd}"));
        }
        unsafe {
            let p = OpenProcess(PROCESS_TERMINATE, false, pid).map_err(|e| e.to_string())?;
            let r = TerminateProcess(p, 1);
            let _ = windows::Win32::Foundation::CloseHandle(p);
            r.map_err(|e| e.to_string())?;
        }
        Ok(pid)
    }
    fn uia_root(
        &mut self,
        process_id: i64,
        foreground: bool,
    ) -> Result<Option<Box<dyn UiaNode>>, String> {
        let ua = self.automation()?;
        let el = unsafe {
            if process_id > 0 {
                let h = self.resolve_hwnd(process_id);
                if h == process_id {
                    return Err(format!("Could not find window for PID {process_id}"));
                }
                ua.ElementFromHandle(hw(h))
            } else if foreground {
                let h = GetForegroundWindow();
                if h.0.is_null() {
                    return Ok(None);
                }
                ua.ElementFromHandle(h)
            } else {
                ua.GetRootElement()
            }
        }
        .map_err(|e| e.to_string())?;
        let walker = unsafe { ua.ControlViewWalker() }.map_err(|e| e.to_string())?;
        Ok(Some(Box::new(Node { el, walker })))
    }
}

struct Node {
    el: IUIAutomationElement,
    walker: IUIAutomationTreeWalker,
}

fn type_name(id: i32) -> String {
    const N: [&str; 39] = [
        "Button",
        "Calendar",
        "CheckBox",
        "ComboBox",
        "Edit",
        "Hyperlink",
        "Image",
        "ListItem",
        "List",
        "Menu",
        "MenuBar",
        "MenuItem",
        "ProgressBar",
        "RadioButton",
        "ScrollBar",
        "Slider",
        "Spinner",
        "StatusBar",
        "Tab",
        "TabItem",
        "Text",
        "ToolBar",
        "ToolTip",
        "Tree",
        "TreeItem",
        "Custom",
        "Group",
        "Thumb",
        "DataGrid",
        "DataItem",
        "Document",
        "SplitButton",
        "Window",
        "Pane",
        "Header",
        "HeaderItem",
        "Table",
        "TitleBar",
        "Separator",
    ];
    N.get((id - 50000) as usize)
        .map(|s| s.to_string())
        .unwrap_or_default()
}

impl UiaNode for Node {
    fn name(&self) -> String {
        unsafe { self.el.CurrentName() }
            .map(|b: BSTR| b.to_string())
            .unwrap_or_default()
    }
    fn control_type(&self) -> String {
        unsafe { self.el.CurrentControlType() }
            .map(|t| type_name(t.0))
            .unwrap_or_default()
    }
    fn automation_id(&self) -> String {
        unsafe { self.el.CurrentAutomationId() }
            .map(|b: BSTR| b.to_string())
            .unwrap_or_default()
    }
    fn rect(&self) -> Option<Rect> {
        let r = unsafe { self.el.CurrentBoundingRectangle() }.ok()?;
        let r = rc(r);
        (r.w > 0 || r.h > 0).then_some(r)
    }
    fn offscreen(&self) -> bool {
        unsafe { self.el.CurrentIsOffscreen() }
            .map(|b| b.as_bool())
            .unwrap_or(false)
    }
    fn children(&self) -> Vec<Box<dyn UiaNode>> {
        let mut out: Vec<Box<dyn UiaNode>> = Vec::new();
        let mut cur = unsafe { self.walker.GetFirstChildElement(&self.el) }.ok();
        while let Some(c) = cur {
            cur = unsafe { self.walker.GetNextSiblingElement(&c) }.ok();
            out.push(Box::new(Node {
                el: c,
                walker: self.walker.clone(),
            }));
        }
        out
    }
}
