use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ,
    HMONITOR, MONITORINFO, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    GWL_EXSTYLE, GWL_STYLE, MONITORINFOF_PRIMARY, PW_RENDERFULLCONTENT, WS_CHILD, WS_EX_TOOLWINDOW,
};
use windows_capture::monitor::Monitor;
use windows_core::BOOL;

use crate::audio::windows::{
    collect_descendant_pids, is_shell_noise, query_process_stem, read_window_title,
    resolve_same_exe_root_pid, resolve_window_owner_pid, snapshot_processes, ProcessEntry,
};

use super::signaling::{CaptureSource, CaptureSourceKind};

const THUMB_MAX_WIDTH: u32 = 320;
const THUMB_MAX_HEIGHT: u32 = 180;
const MAX_WINDOW_THUMBNAILS: usize = 24;

#[derive(Debug, Clone)]
pub enum ResolvedCaptureTarget {
    Monitor {
        hmonitor_raw: isize,
        title: String,
        width: u32,
        height: u32,
    },
    Window {
        hwnd_raw: isize,
        title: String,
        app_name: String,
        pid: u32,
        width: u32,
        height: u32,
    },
}

impl ResolvedCaptureTarget {
    pub fn kind(&self) -> CaptureSourceKind {
        match self {
            Self::Monitor { .. } => CaptureSourceKind::Monitor,
            Self::Window { .. } => CaptureSourceKind::Window,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Monitor { title, .. } => title,
            Self::Window { title, .. } => title,
        }
    }

    pub fn app_name(&self) -> Option<&str> {
        match self {
            Self::Monitor { .. } => None,
            Self::Window { app_name, .. } => Some(app_name),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::Monitor { .. } => None,
            Self::Window { pid, .. } => Some(*pid),
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Monitor { width, height, .. } => (*width, *height),
            Self::Window { width, height, .. } => (*width, *height),
        }
    }
}

struct ScreenDc(HDC);

impl ScreenDc {
    fn acquire() -> Option<Self> {
        let dc = unsafe { GetDC(None) };
        if dc.is_invalid() {
            None
        } else {
            Some(Self(dc))
        }
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDc(HDC);

impl MemDc {
    fn new(compat: HDC) -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(Some(compat)) };
        if dc.is_invalid() {
            None
        } else {
            Some(Self(dc))
        }
    }
}

impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);

impl OwnedBitmap {
    fn new(dc: HDC, width: i32, height: i32) -> Option<Self> {
        let bmp = unsafe { CreateCompatibleBitmap(dc, width, height) };
        if bmp.is_invalid() {
            None
        } else {
            Some(Self(bmp))
        }
    }
}

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

pub(crate) fn compute_thumbnail_size(src_w: u32, src_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (0, 0);
    }
    let scale_w = f64::from(THUMB_MAX_WIDTH) / f64::from(src_w);
    let scale_h = f64::from(THUMB_MAX_HEIGHT) / f64::from(src_h);
    let scale = scale_w.min(scale_h).min(1.0);
    let dst_w = ((f64::from(src_w) * scale).round() as u32).max(1);
    let dst_h = ((f64::from(src_h) * scale).round() as u32).max(1);
    (dst_w, dst_h)
}

fn encode_bgra_to_png_data_url(bgra: &[u8], width: u32, height: u32) -> Option<String> {
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    if bgra.len() < pixel_count * 4 {
        return None;
    }

    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for px in bgra.chunks_exact(4).take(pixel_count) {
        rgb.push(px[2]); // R
        rgb.push(px[1]); // G
        rgb.push(px[0]); // B
    }

    let mut png_bytes = Vec::with_capacity(pixel_count / 2);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgb).ok()?;
    }

    let encoded = BASE64_STANDARD.encode(&png_bytes);
    Some(format!("data:image/png;base64,{encoded}"))
}

fn extract_bitmap_png(dc: HDC, bmp: HBITMAP, width: u32, height: u32) -> Option<String> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Negative height requests top-down scanlines directly.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            dc,
            bmp,
            0,
            height,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }

    encode_bgra_to_png_data_url(&bgra, width, height)
}

fn capture_monitor_thumbnail(screen_dc: HDC, rect: RECT) -> Option<String> {
    let src_w = rect.right - rect.left;
    let src_h = rect.bottom - rect.top;
    if src_w <= 0 || src_h <= 0 || src_w > 16384 || src_h > 16384 {
        return None;
    }

    let (dst_w, dst_h) = compute_thumbnail_size(src_w as u32, src_h as u32);
    if dst_w == 0 || dst_h == 0 {
        return None;
    }

    let mem_dc = MemDc::new(screen_dc)?;
    let dst_bmp = OwnedBitmap::new(screen_dc, dst_w as i32, dst_h as i32)?;

    let old_obj = unsafe { SelectObject(mem_dc.0, HGDIOBJ(dst_bmp.0 .0)) };
    if old_obj.is_invalid() {
        return None;
    }

    unsafe {
        let _ = SetStretchBltMode(mem_dc.0, HALFTONE);
        let _ = SetBrushOrgEx(mem_dc.0, 0, 0, None);
    }

    let blt_ok = unsafe {
        StretchBlt(
            mem_dc.0,
            0,
            0,
            dst_w as i32,
            dst_h as i32,
            Some(screen_dc),
            rect.left,
            rect.top,
            src_w,
            src_h,
            SRCCOPY,
        )
        .as_bool()
    };

    unsafe {
        SelectObject(mem_dc.0, old_obj);
    }

    if !blt_ok {
        return None;
    }

    extract_bitmap_png(mem_dc.0, dst_bmp.0, dst_w, dst_h)
}

fn capture_window_thumbnail(screen_dc: HDC, hwnd: HWND, src_w: i32, src_h: i32) -> Option<String> {
    if src_w < 32 || src_h < 32 || src_w > 8192 || src_h > 8192 {
        return None;
    }
    let (dst_w, dst_h) = compute_thumbnail_size(src_w as u32, src_h as u32);
    if dst_w == 0 || dst_h == 0 {
        return None;
    }

    let src_dc = MemDc::new(screen_dc)?;
    let src_bmp = OwnedBitmap::new(screen_dc, src_w, src_h)?;
    let old_src = unsafe { SelectObject(src_dc.0, HGDIOBJ(src_bmp.0 .0)) };
    if old_src.is_invalid() {
        return None;
    }

    let printed = unsafe { PrintWindow(hwnd, src_dc.0, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }
        .as_bool();

    if !printed {
        unsafe {
            SelectObject(src_dc.0, old_src);
        }
        return None;
    }

    let dst_dc = MemDc::new(screen_dc)?;
    let dst_bmp = OwnedBitmap::new(screen_dc, dst_w as i32, dst_h as i32)?;
    let old_dst = unsafe { SelectObject(dst_dc.0, HGDIOBJ(dst_bmp.0 .0)) };
    if old_dst.is_invalid() {
        unsafe {
            SelectObject(src_dc.0, old_src);
        }
        return None;
    }

    unsafe {
        let _ = SetStretchBltMode(dst_dc.0, HALFTONE);
        let _ = SetBrushOrgEx(dst_dc.0, 0, 0, None);
    }

    let blt_ok = unsafe {
        StretchBlt(
            dst_dc.0,
            0,
            0,
            dst_w as i32,
            dst_h as i32,
            Some(src_dc.0),
            0,
            0,
            src_w,
            src_h,
            SRCCOPY,
        )
        .as_bool()
    };

    unsafe {
        SelectObject(dst_dc.0, old_dst);
        SelectObject(src_dc.0, old_src);
    }

    if !blt_ok {
        return None;
    }

    extract_bitmap_png(dst_dc.0, dst_bmp.0, dst_w, dst_h)
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

struct WindowEntry {
    hwnd: HWND,
    title: String,
    app_name: String,
    pid: u32,
    width: i32,
    height: i32,
    is_minimized: bool,
}

struct WindowCollector<'a> {
    procs: &'a HashMap<u32, ProcessEntry>,
    own_tree: &'a HashSet<u32>,
    entries: Vec<WindowEntry>,
}

unsafe extern "system" fn enum_capturable_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut WindowCollector<'_>);

    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }

    let styles = GetWindowLongPtrW(hwnd, GWL_STYLE);
    let ex_styles = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if (styles & (WS_CHILD.0 as isize)) != 0 || (ex_styles & (WS_EX_TOOLWINDOW.0 as isize)) != 0 {
        return BOOL(1);
    }

    if is_window_cloaked(hwnd) {
        return BOOL(1);
    }

    let title = read_window_title(hwnd);
    if title.is_empty() {
        return BOOL(1);
    }

    let raw_pid = resolve_window_owner_pid(hwnd, ctx.procs);
    if raw_pid == 0 || ctx.own_tree.contains(&raw_pid) {
        return BOOL(1);
    }

    let root_pid = resolve_same_exe_root_pid(raw_pid, ctx.procs);
    if ctx.own_tree.contains(&root_pid) {
        return BOOL(1);
    }

    let Some(app_name) = query_process_stem(root_pid, ctx.procs) else {
        return BOOL(1);
    };

    if is_shell_noise(&app_name, &title) {
        return BOOL(1);
    }

    let is_minimized = IsIconic(hwnd).as_bool();
    let mut rect = RECT::default();
    let (width, height) = if is_minimized {
        (0, 0)
    } else if GetWindowRect(hwnd, &mut rect).is_ok() {
        (rect.right - rect.left, rect.bottom - rect.top)
    } else {
        (0, 0)
    };

    if !is_minimized && (width < 60 || height < 40) {
        return BOOL(1);
    }

    ctx.entries.push(WindowEntry {
        hwnd,
        title,
        app_name,
        pid: root_pid,
        width,
        height,
        is_minimized,
    });

    BOOL(1)
}

pub fn list_capture_sources_impl(own_pid: u32) -> Result<Vec<CaptureSource>, String> {
    let screen_dc = ScreenDc::acquire();
    let mut sources: Vec<CaptureSource> = Vec::new();

    // 1. Monitors
    let monitors = Monitor::enumerate().map_err(|e| format!("Failed to enumerate monitors: {e}"))?;
    let mut monitor_sources: Vec<CaptureSource> = Vec::new();

    for (idx, mon) in monitors.iter().enumerate() {
        let hmonitor_raw = mon.as_raw_hmonitor() as isize;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let has_info = unsafe { GetMonitorInfoW(HMONITOR(mon.as_raw_hmonitor()), &mut info) }.as_bool();
        let is_primary = has_info && (info.dwFlags & MONITORINFOF_PRIMARY) != 0;

        let width = mon.width().unwrap_or_else(|_| {
            if has_info {
                (info.rcMonitor.right - info.rcMonitor.left).max(0) as u32
            } else {
                1920
            }
        });
        let height = mon.height().unwrap_or_else(|_| {
            if has_info {
                (info.rcMonitor.bottom - info.rcMonitor.top).max(0) as u32
            } else {
                1080
            }
        });

        let friendly = mon
            .name()
            .ok()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());
        let display_num = mon.index().unwrap_or(idx + 1);
        let title = match friendly {
            Some(name) if is_primary => format!("Screen {display_num} — {name} (Primary)"),
            Some(name) => format!("Screen {display_num} — {name}"),
            None if is_primary => format!("Screen {display_num} (Primary)"),
            None => format!("Screen {display_num}"),
        };

        let thumbnail = if has_info {
            screen_dc
                .as_ref()
                .and_then(|dc| capture_monitor_thumbnail(dc.0, info.rcMonitor))
        } else {
            None
        };

        monitor_sources.push(CaptureSource {
            id: format!("monitor:{hmonitor_raw}"),
            kind: CaptureSourceKind::Monitor,
            title,
            app_name: "Display".to_string(),
            pid: None,
            width,
            height,
            is_primary,
            thumbnail,
        });
    }

    // Sort monitors: primary first, then by title.
    monitor_sources.sort_by(|a, b| b.is_primary.cmp(&a.is_primary).then_with(|| a.title.cmp(&b.title)));
    sources.extend(monitor_sources);

    // 2. Visible top-level windows (excluding Ribbit Live's own process tree).
    let procs = snapshot_processes();
    let own_tree = collect_descendant_pids(own_pid, &procs);
    let mut collector = WindowCollector {
        procs: &procs,
        own_tree: &own_tree,
        entries: Vec::new(),
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_capturable_windows_proc),
            LPARAM(&mut collector as *mut WindowCollector<'_> as isize),
        );
    }

    let mut thumb_count = 0usize;
    for entry in collector.entries {
        let thumbnail = if !entry.is_minimized && thumb_count < MAX_WINDOW_THUMBNAILS {
            let captured = screen_dc
                .as_ref()
                .and_then(|dc| capture_window_thumbnail(dc.0, entry.hwnd, entry.width, entry.height));
            if captured.is_some() {
                thumb_count += 1;
            }
            captured
        } else {
            None
        };

        sources.push(CaptureSource {
            id: format!("window:{}", entry.hwnd.0 as isize),
            kind: CaptureSourceKind::Window,
            title: entry.title,
            app_name: entry.app_name,
            pid: Some(entry.pid),
            width: entry.width.max(0) as u32,
            height: entry.height.max(0) as u32,
            is_primary: false,
            thumbnail,
        });
    }

    Ok(sources)
}

pub fn resolve_source_target(
    source_id: &str,
    own_pid: u32,
) -> Result<ResolvedCaptureTarget, String> {
    if let Some(raw_str) = source_id.strip_prefix("monitor:") {
        let raw = raw_str
            .parse::<isize>()
            .map_err(|_| format!("Invalid monitor source ID: {source_id}"))?;
        let monitors =
            Monitor::enumerate().map_err(|e| format!("Failed to enumerate monitors: {e}"))?;
        let mon = monitors
            .into_iter()
            .find(|m| m.as_raw_hmonitor() as isize == raw)
            .ok_or_else(|| "Selected monitor is no longer available.".to_string())?;
        let width = mon.width().unwrap_or(1920);
        let height = mon.height().unwrap_or(1080);
        let title = mon
            .name()
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Screen".to_string());
        return Ok(ResolvedCaptureTarget::Monitor {
            hmonitor_raw: raw,
            title,
            width,
            height,
        });
    }

    if let Some(raw_str) = source_id.strip_prefix("window:") {
        let raw = raw_str
            .parse::<isize>()
            .map_err(|_| format!("Invalid window source ID: {source_id}"))?;
        if raw == 0 {
            return Err("Invalid window handle (0).".to_string());
        }
        let hwnd = HWND(raw as *mut c_void);
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err("Selected window has been closed.".to_string());
        }

        let procs = snapshot_processes();
        let own_tree = collect_descendant_pids(own_pid, &procs);
        let raw_pid = resolve_window_owner_pid(hwnd, &procs);
        if raw_pid == 0 {
            return Err("Could not determine process for the selected window.".to_string());
        }
        if own_tree.contains(&raw_pid) {
            return Err("Cannot capture Ribbit Live's own window.".to_string());
        }
        let root_pid = resolve_same_exe_root_pid(raw_pid, &procs);
        if own_tree.contains(&root_pid) {
            return Err("Cannot capture Ribbit Live's own window.".to_string());
        }

        let app_name = query_process_stem(root_pid, &procs).unwrap_or_else(|| "App".to_string());
        let title = {
            let t = read_window_title(hwnd);
            if t.is_empty() {
                app_name.clone()
            } else {
                t
            }
        };

        let mut rect = RECT::default();
        let (width, height) = if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            (
                (rect.right - rect.left).max(0) as u32,
                (rect.bottom - rect.top).max(0) as u32,
            )
        } else {
            (1280, 720)
        };

        return Ok(ResolvedCaptureTarget::Window {
            hwnd_raw: raw,
            title,
            app_name,
            pid: root_pid,
            width,
            height,
        });
    }

    Err(format!("Unsupported capture source ID: {source_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_size_preserves_aspect_ratio_and_never_upscales() {
        assert_eq!(compute_thumbnail_size(1920, 1080), (320, 180));
        assert_eq!(compute_thumbnail_size(2560, 1440), (320, 180));
        assert_eq!(compute_thumbnail_size(1680, 1050), (288, 180));
        assert_eq!(compute_thumbnail_size(200, 100), (200, 100));
        assert_eq!(compute_thumbnail_size(0, 100), (0, 0));
    }

    #[test]
    fn list_capture_sources_returns_monitor_and_excludes_self() {
        let own_pid = std::process::id();
        let sources = list_capture_sources_impl(own_pid).expect("list_capture_sources should succeed");
        let monitors: Vec<_> = sources
            .iter()
            .filter(|s| s.kind == CaptureSourceKind::Monitor)
            .collect();
        assert!(!monitors.is_empty(), "expected at least one monitor");
        assert!(
            sources.iter().all(|s| s.pid != Some(own_pid)),
            "capture sources must never include Ribbit Live's own PID"
        );
    }

    #[test]
    fn png_encoder_produces_valid_data_url() {
        let bgra = vec![255u8; 4 * 4 * 4];
        let url = encode_bgra_to_png_data_url(&bgra, 4, 4).expect("encode png");
        assert!(url.starts_with("data:image/png;base64,"));
    }
}
