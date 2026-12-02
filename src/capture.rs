//! Screen and window capture with plain Windows GDI (runs on the CPU, no graphics card needed),
//! plus small Windows helpers (monitors, windows, local time).

use std::sync::Arc;

/// One picture in BGRA order, top row first.
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
    /// Every pixel is fully opaque (captures): drawing can copy instead of blend.
    pub opaque: bool,
    /// A single colour (colour source): drawing just fills.
    pub solid: Option<[u8; 4]>,
}

impl Frame {
    pub fn new(w: u32, h: u32, opaque: bool) -> Self {
        Frame { w, h, data: vec![0; (w * h * 4) as usize], opaque, solid: None }
    }
    pub fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Self {
        Frame { w, h, data: vec![], opaque: bgra[3] == 255, solid: Some(bgra) }
    }
}

/// Reuses frame buffers so a 30 fps capture doesn't allocate 30 big buffers a second.
pub struct FramePool {
    spare: Vec<Arc<Frame>>,
}

impl FramePool {
    pub fn new() -> Self {
        FramePool { spare: Vec::new() }
    }
    /// A frame of this size that nobody else is holding any more.
    pub fn get(&mut self, w: u32, h: u32, opaque: bool) -> Arc<Frame> {
        self.spare.retain(|f| f.w == w && f.h == h);
        if let Some(i) = self.spare.iter().position(|f| Arc::strong_count(f) == 1) {
            let f = self.spare.remove(i);
            return f;
        }
        Arc::new(Frame::new(w, h, opaque))
    }
    pub fn give_back(&mut self, f: Arc<Frame>) {
        if self.spare.len() < 4 {
            self.spare.push(f);
        }
    }
}

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::BOOL;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Dwm::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::UI::WindowsAndMessaging::*;

    pub fn monitors() -> Vec<MonitorInfo> {
        unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
            let list = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
                let r = info.rcMonitor;
                list.push(MonitorInfo {
                    x: r.left,
                    y: r.top,
                    w: (r.right - r.left).max(1) as u32,
                    h: (r.bottom - r.top).max(1) as u32,
                    primary: info.dwFlags & 1 != 0,
                });
            }
            true.into()
        }
        let mut list: Vec<MonitorInfo> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize));
        }
        // Primary first, like the original's "Display 1".
        list.sort_by_key(|m| (!m.primary, m.x, m.y));
        list
    }

    fn window_title(h: HWND) -> String {
        unsafe {
            let n = GetWindowTextLengthW(h);
            if n <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; n as usize + 1];
            let got = GetWindowTextW(h, &mut buf);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }

    fn is_capturable(h: HWND) -> bool {
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                return false;
            }
            let mut cloaked: u32 = 0;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
            if cloaked != 0 {
                return false;
            }
            let style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            style & WS_EX_TOOLWINDOW.0 == 0
        }
    }

    pub fn windows() -> Vec<String> {
        unsafe extern "system" fn cb(h: HWND, data: LPARAM) -> BOOL {
            let list = unsafe { &mut *(data.0 as *mut Vec<String>) };
            if is_capturable(h) {
                let t = window_title(h);
                if !t.trim().is_empty() && t != "Program Manager" && !list.contains(&t) {
                    list.push(t);
                }
            }
            true.into()
        }
        let mut list: Vec<String> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut list as *mut _ as isize));
        }
        list
    }

    fn find_window(title: &str) -> Option<HWND> {
        struct Search<'a> {
            title: &'a str,
            exact: Option<HWND>,
            partial: Option<HWND>,
        }
        unsafe extern "system" fn cb(h: HWND, data: LPARAM) -> BOOL {
            let s = unsafe { &mut *(data.0 as *mut Search) };
            if is_capturable(h) {
                let t = window_title(h);
                if t == s.title {
                    s.exact = Some(h);
                    return false.into();
                }
                if s.partial.is_none() && !s.title.is_empty() && t.contains(s.title) {
                    s.partial = Some(h);
                }
            }
            true.into()
        }
        let mut s = Search { title, exact: None, partial: None };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut s as *mut _ as isize));
        }
        s.exact.or(s.partial)
    }

    /// A memory bitmap we draw the screen into, kept between frames.
    struct Dib {
        dc: HDC,
        bmp: HBITMAP,
        old: HGDIOBJ,
        bits: *mut u8,
        w: i32,
        h: i32,
    }

    impl Dib {
        fn new(w: i32, h: i32) -> Option<Dib> {
            unsafe {
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                ReleaseDC(None, screen);
                let bi = BITMAPINFO {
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
                let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
                let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
                let old = SelectObject(dc, bmp.into());
                Some(Dib { dc, bmp, old, bits: bits as *mut u8, w, h })
            }
        }
    }

    impl Drop for Dib {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp.into());
                let _ = DeleteDC(self.dc);
            }
        }
    }

    fn draw_cursor(dc: HDC, origin_x: i32, origin_y: i32) {
        unsafe {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 {
                return;
            }
            let mut ii = ICONINFO::default();
            if GetIconInfo(ci.hCursor.into(), &mut ii).is_err() {
                return;
            }
            let x = ci.ptScreenPos.x - ii.xHotspot as i32 - origin_x;
            let y = ci.ptScreenPos.y - ii.yHotspot as i32 - origin_y;
            let _ = DrawIconEx(dc, x, y, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask.into());
            }
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor.into());
            }
        }
    }

    fn copy_out(dib: &Dib, pool: &mut FramePool) -> Arc<Frame> {
        let (w, h) = (dib.w as u32, dib.h as u32);
        let mut f = pool.get(w, h, true);
        let frame = Arc::get_mut(&mut f).expect("pool frame is unshared");
        let len = (w * h * 4) as usize;
        let src = unsafe { std::slice::from_raw_parts(dib.bits, len) };
        frame.data.copy_from_slice(src);
        // GDI leaves alpha undefined; captures are opaque.
        for px in frame.data.chunks_exact_mut(4) {
            px[3] = 255;
        }
        f
    }

    pub struct DisplayCapturer {
        dib: Option<Dib>,
        pool: FramePool,
    }

    impl DisplayCapturer {
        pub fn new() -> Self {
            DisplayCapturer { dib: None, pool: FramePool::new() }
        }
        pub fn grab(&mut self, monitor: usize, cursor: bool) -> Option<Arc<Frame>> {
            let mons = monitors();
            let m = mons.get(monitor).or(mons.first())?.clone();
            let (w, h) = (m.w as i32, m.h as i32);
            if self.dib.as_ref().map(|d| (d.w, d.h)) != Some((w, h)) {
                self.dib = Dib::new(w, h);
            }
            let dib = self.dib.as_ref()?;
            unsafe {
                let screen = GetDC(None);
                let ok = BitBlt(dib.dc, 0, 0, w, h, Some(screen), m.x, m.y, SRCCOPY | CAPTUREBLT).is_ok();
                ReleaseDC(None, screen);
                if !ok {
                    return None;
                }
            }
            if cursor {
                draw_cursor(dib.dc, m.x, m.y);
            }
            let f = copy_out(dib, &mut self.pool);
            self.pool.give_back(f.clone());
            Some(f)
        }
    }

    pub struct WindowCapturer {
        dib: Option<Dib>,
        pool: FramePool,
        hwnd: Option<isize>,
        last_lookup: Option<std::time::Instant>,
    }

    impl WindowCapturer {
        pub fn new() -> Self {
            WindowCapturer { dib: None, pool: FramePool::new(), hwnd: None, last_lookup: None }
        }
        pub fn grab(&mut self, title: &str, cursor: bool) -> Option<Arc<Frame>> {
            let stale = self.last_lookup.map_or(true, |t| t.elapsed().as_secs() >= 2);
            let alive = self.hwnd.map_or(false, |h| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() });
            if !alive && stale {
                self.last_lookup = Some(std::time::Instant::now());
                self.hwnd = find_window(title).map(|h| h.0 as isize);
            }
            let hwnd = HWND(self.hwnd? as *mut _);
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    return None;
                }
                let mut r = RECT::default();
                GetClientRect(hwnd, &mut r).ok()?;
                let (w, h) = ((r.right - r.left) & !1, (r.bottom - r.top) & !1);
                if w < 2 || h < 2 {
                    return None;
                }
                if self.dib.as_ref().map(|d| (d.w, d.h)) != Some((w, h)) {
                    self.dib = Dib::new(w, h);
                }
                let dib = self.dib.as_ref()?;
                // Client area only, and ask the window to render its full content (works for
                // hardware-accelerated windows too).
                if !PrintWindow(hwnd, dib.dc, PRINT_WINDOW_FLAGS(1 | 2)).as_bool() {
                    return None;
                }
                if cursor {
                    let mut p = POINT::default();
                    let _ = ClientToScreen(hwnd, &mut p);
                    draw_cursor(dib.dc, p.x, p.y);
                }
                let f = copy_out(dib, &mut self.pool);
                self.pool.give_back(f.clone());
                Some(f)
            }
        }
    }

    pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn monitors() -> Vec<MonitorInfo> {
        vec![MonitorInfo { x: 0, y: 0, w: 1920, h: 1080, primary: true }]
    }
    pub fn windows() -> Vec<String> {
        vec![]
    }
    pub struct DisplayCapturer;
    impl DisplayCapturer {
        pub fn new() -> Self {
            DisplayCapturer
        }
        pub fn grab(&mut self, _: usize, _: bool) -> Option<Arc<Frame>> {
            None
        }
    }
    pub struct WindowCapturer;
    impl WindowCapturer {
        pub fn new() -> Self {
            WindowCapturer
        }
        pub fn grab(&mut self, _: &str, _: bool) -> Option<Arc<Frame>> {
            None
        }
    }
    pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
        (2000, 1, 1, 0, 0, 0)
    }
}

#[cfg(not(windows))]
pub use other::*;

pub fn primary_monitor_size() -> (u32, u32) {
    monitors().first().map(|m| (m.w & !1, m.h & !1)).unwrap_or((1920, 1080))
}
