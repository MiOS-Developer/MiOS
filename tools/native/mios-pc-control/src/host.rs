// AI-hint: Platform seam: every OS side effect the executor performs; Windows implements it, tests fake it.
use crate::sendkeys::Op;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinRow {
    pub hwnd: i64,
    pub pid: i64,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub device: String,
    pub primary: bool,
    pub bounds: Rect,
    pub work: Rect,
}

/// One UI Automation element as the dumper needs it.
pub trait UiaNode {
    fn name(&self) -> String;
    fn control_type(&self) -> String;
    fn automation_id(&self) -> String;
    /// None when the element has no bounding rectangle.
    fn rect(&self) -> Option<Rect>;
    fn offscreen(&self) -> bool;
    fn children(&self) -> Vec<Box<dyn UiaNode>>;
}

pub trait Host {
    fn sleep_ms(&mut self, ms: u64);
    fn set_cursor(&mut self, x: i32, y: i32);
    /// button is "left" | "right" | "middle"; one down+up pair.
    fn mouse_click(&mut self, button: &str);
    fn send(&mut self, ops: &[Op]) -> Result<(), String>;
    fn fg_title(&mut self) -> String;
    fn focused_text(&mut self) -> Option<String>;
    fn screenshot(&mut self, out: &str) -> Result<(i32, i32), String>;
    fn windows(&mut self) -> Vec<WinRow>;
    fn screens(&mut self) -> Vec<Screen>;
    /// pid -> main window when val < 1_000_000, else (or on failure) the value itself.
    fn resolve_hwnd(&mut self, val: i64) -> i64;
    /// Restore-if-minimised, raise, foreground, undoing any size change the activation caused.
    fn focus(&mut self, hwnd: i64);
    fn set_foreground(&mut self, hwnd: i64);
    fn window_rect(&mut self, hwnd: i64) -> Option<Rect>;
    fn move_window(&mut self, hwnd: i64, r: Rect);
    /// Work area of the monitor nearest hwnd, per-monitor DPI aware; restores minimised windows.
    fn work_area_for(&mut self, hwnd: i64) -> Result<Rect, String>;
    /// Ok(true) graceful, Ok(false) fell back to PostMessage.
    fn close_graceful(&mut self, hwnd: i64) -> bool;
    /// Ok(pid) of the ended process.
    fn close_force(&mut self, hwnd: i64) -> Result<u32, String>;
    fn uia_root(
        &mut self,
        process_id: i64,
        foreground: bool,
    ) -> Result<Option<Box<dyn UiaNode>>, String>;
}
