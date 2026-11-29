use std::collections::{HashMap, HashSet};
use std::mem::{size_of, ManuallyDrop};
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Once};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, PROPERTYKEY, RPC_E_CHANGED_MODE, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, eConsole, eMultimedia, eRender,
    AudioSessionStateActive, AudioSessionStateExpired, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE, EDataFlow, ERole,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    IAgileObject, IAgileObject_Impl, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, QueryFullProcessImageNameW, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindow, IsWindowVisible,
};
use windows_core::{implement, BOOL, IUnknown, Interface, PCWSTR, PWSTR, Ref};

use super::{
    parse_window_hwnd_from_label, AudioAppInfo, AudioFormat, LoopbackTarget, PcmChunker,
    BYTES_PER_FRAME, CHANNELS, CHUNK_BYTES, SAMPLE_RATE,
};

const BUFFER_DURATION_HNS: i64 = 200_000; // 20 ms in 100-ns units
const ACTIVATION_TIMEOUT_MS: u32 = 5_000;
const CAPTURE_WAIT_MS: u32 = 20;

/// Owned Win32 event handle with automatic `CloseHandle` on drop.
struct OwnedEvent(HANDLE);

impl OwnedEvent {
    fn new(manual_reset: bool) -> Result<Self, String> {
        let handle = unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        Ok(Self(handle))
    }

    fn handle(&self) -> HANDLE {
        self.0
    }

    fn raw(&self) -> isize {
        self.0 .0 as isize
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init_mta() -> Result<Self, String> {
        static PIN_MTA: Once = Once::new();
        PIN_MTA.call_once(|| unsafe {
            let _ = CoIncrementMTAUsage();
        });
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!("CoInitializeEx failed: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// COM completion callback for `ActivateAudioInterfaceAsync`.
/// Must implement `IAgileObject` so Windows can invoke it from any MTA worker thread.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ActivationCompletionHandler {
    done_event_raw: isize,
}

impl IAgileObject_Impl for ActivationCompletionHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationCompletionHandler_Impl {
    fn ActivateCompleted(
        &self,
        _activateoperation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        unsafe {
            let _ = SetEvent(HANDLE(self.done_event_raw as *mut core::ffi::c_void));
        }
        Ok(())
    }
}

/// COM notification sink that signals the capture loop whenever Windows switches
/// the default audio playback device (used in endpoint-loopback fallback mode).
#[implement(IMMNotificationClient)]
struct DeviceChangeNotifier {
    changed_event_raw: isize,
}

impl IMMNotificationClient_Impl for DeviceChangeNotifier_Impl {
    fn OnDeviceStateChanged(
        &self,
        _pwstrdeviceid: &PCWSTR,
        _dwnewstate: DEVICE_STATE,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _pwstrdefaultdeviceid: &PCWSTR,
    ) -> windows_core::Result<()> {
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            unsafe {
                let _ = SetEvent(HANDLE(self.changed_event_raw as *mut core::ffi::c_void));
            }
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _pwstrdeviceid: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows_core::Result<()> {
        Ok(())
    }
}

fn build_stereo_f32_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * (BYTES_PER_FRAME as u32),
        nBlockAlign: BYTES_PER_FRAME as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

// -----------------------------------------------------------------------------
// Running App & Active Audio Session Enumeration (for Per-App Loopback)
// -----------------------------------------------------------------------------

pub(crate) struct ProcessEntry {
    pub(crate) parent_pid: u32,
    pub(crate) exe_stem: String,
}

fn strip_exe_suffix(filename: &str) -> String {
    filename
        .strip_suffix(".exe")
        .or_else(|| filename.strip_suffix(".EXE"))
        .unwrap_or(filename)
        .to_string()
}

pub(crate) fn snapshot_processes() -> HashMap<u32, ProcessEntry> {
    let mut map = HashMap::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return map;
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let nul_pos = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let raw_name = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);
            let exe_stem = strip_exe_suffix(&raw_name);
            map.insert(
                entry.th32ProcessID,
                ProcessEntry {
                    parent_pid: entry.th32ParentProcessID,
                    exe_stem,
                },
            );

            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }

    unsafe {
        let _ = CloseHandle(snap);
    }
    map
}

pub(crate) fn collect_descendant_pids(
    root_pid: u32,
    procs: &HashMap<u32, ProcessEntry>,
) -> HashSet<u32> {
    let mut tree = HashSet::new();
    tree.insert(root_pid);

    for &pid in procs.keys() {
        let mut cur = pid;
        let mut hops = 0;
        while cur != 0 && hops < 16 {
            if cur == root_pid {
                tree.insert(pid);
                break;
            }
            let Some(info) = procs.get(&cur) else {
                break;
            };
            if info.parent_pid == cur {
                break;
            }
            cur = info.parent_pid;
            hops += 1;
        }
    }
    tree
}

pub(crate) fn query_process_stem(
    pid: u32,
    procs: &HashMap<u32, ProcessEntry>,
) -> Option<String> {
    if let Some(entry) = procs.get(&pid) {
        if !entry.exe_stem.is_empty() {
            return Some(entry.exe_stem.clone());
        }
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let res = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if res.is_err() || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let file = full.rsplit(['\\', '/']).next().unwrap_or(&full);
    let stem = strip_exe_suffix(file);
    if stem.is_empty() {
        None
    } else {
        Some(stem)
    }
}

/// Walks up the process tree while the parent has the exact same executable name
/// (e.g. Chromium / Edge / Electron audio/renderer subprocess -> root browser PID),
/// so `INCLUDE_TARGET_PROCESS_TREE` captures all audio from the entire app.
pub(crate) fn resolve_same_exe_root_pid(
    pid: u32,
    procs: &HashMap<u32, ProcessEntry>,
) -> u32 {
    let Some(base_name) = query_process_stem(pid, procs) else {
        return pid;
    };
    let mut best = pid;
    let mut cur = pid;
    let mut hops = 0;
    while hops < 8 {
        let Some(entry) = procs.get(&cur) else {
            break;
        };
        let parent = entry.parent_pid;
        if parent == 0 || parent == cur {
            break;
        }
        let Some(parent_entry) = procs.get(&parent) else {
            break;
        };
        if parent_entry.exe_stem.eq_ignore_ascii_case(&base_name) {
            best = parent;
            cur = parent;
            hops += 1;
        } else {
            break;
        }
    }
    best
}

pub(crate) fn read_window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
        .trim()
        .to_string()
}

struct ChildPidSearch {
    host_pid: u32,
    found_pid: u32,
}

unsafe extern "system" fn find_uwp_child_pid_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut ChildPidSearch);
    let mut child_pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut child_pid));
    if child_pid != 0 && child_pid != state.host_pid {
        state.found_pid = child_pid;
        return BOOL(0); // stop
    }
    BOOL(1)
}

/// For UWP / Microsoft Store windows hosted inside `ApplicationFrameHost.exe`,
/// resolves the underlying real app's PID from its child CoreWindow.
pub(crate) fn resolve_window_owner_pid(
    hwnd: HWND,
    procs: &HashMap<u32, ProcessEntry>,
) -> u32 {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return 0;
    }
    if let Some(stem) = query_process_stem(pid, procs) {
        if stem.eq_ignore_ascii_case("ApplicationFrameHost") {
            let mut search = ChildPidSearch {
                host_pid: pid,
                found_pid: 0,
            };
            unsafe {
                let _ = EnumChildWindows(
                    Some(hwnd),
                    Some(find_uwp_child_pid_proc),
                    LPARAM(&mut search as *mut ChildPidSearch as isize),
                );
            }
            if search.found_pid != 0 {
                return search.found_pid;
            }
        }
    }
    pid
}

pub(crate) fn is_shell_noise(exe_stem: &str, title: &str) -> bool {
    let noise_exes = [
        "ApplicationFrameHost",
        "TextInputHost",
        "SearchHost",
        "ShellExperienceHost",
        "StartMenuExperienceHost",
        "LockApp",
        "NVIDIA Overlay",
    ];
    if noise_exes
        .iter()
        .any(|n| exe_stem.eq_ignore_ascii_case(n))
    {
        return true;
    }
    let noise_titles = [
        "Program Manager",
        "Windows Input Experience",
        "Default IME",
        "MSCTFIME UI",
    ];
    noise_titles.iter().any(|t| title.eq_ignore_ascii_case(t))
}

struct EnumWindowsCollector<'a> {
    procs: &'a HashMap<u32, ProcessEntry>,
    own_tree: &'a HashSet<u32>,
    windows_by_pid: HashMap<u32, (String, String)>, // root_pid -> (exe_stem, title)
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumWindowsCollector<'_>);
    if !IsWindowVisible(hwnd).as_bool() {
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

    let Some(exe_stem) = query_process_stem(root_pid, ctx.procs) else {
        return BOOL(1);
    };

    if is_shell_noise(&exe_stem, &title) {
        return BOOL(1);
    }

    ctx.windows_by_pid
        .entry(root_pid)
        .and_modify(|(_, existing_title)| {
            if title.len() > existing_title.len() {
                *existing_title = title.clone();
            }
        })
        .or_insert((exe_stem, title));

    BOOL(1)
}

fn collect_audio_sessions(
    procs: &HashMap<u32, ProcessEntry>,
    own_tree: &HashSet<u32>,
) -> HashMap<u32, (bool, Option<String>)> {
    // root_pid -> (is_playing, optional display name)
    let mut sessions: HashMap<u32, (bool, Option<String>)> = HashMap::new();
    let Ok(_com) = ComGuard::init_mta() else {
        return sessions;
    };

    let Ok(enumerator): windows_core::Result<IMMDeviceEnumerator> =
        (unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) })
    else {
        return sessions;
    };

    let Ok(device) = (unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) })
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
    else {
        return sessions;
    };

    let Ok(manager): windows_core::Result<IAudioSessionManager2> =
        (unsafe { device.Activate(CLSCTX_ALL, None) })
    else {
        return sessions;
    };

    let Ok(session_enum) = (unsafe { manager.GetSessionEnumerator() }) else {
        return sessions;
    };

    let Ok(count) = (unsafe { session_enum.GetCount() }) else {
        return sessions;
    };

    for idx in 0..count {
        let Ok(control) = (unsafe { session_enum.GetSession(idx) }) else {
            continue;
        };
        let Ok(state) = (unsafe { control.GetState() }) else {
            continue;
        };
        if state == AudioSessionStateExpired {
            continue;
        }
        let Ok(control2): windows_core::Result<IAudioSessionControl2> = control.cast() else {
            continue;
        };
        // S_OK (0) means this is the Windows System Sounds session, not a specific app.
        if unsafe { control2.IsSystemSoundsSession() }.0 == 0 {
            continue;
        }
        let Ok(raw_pid) = (unsafe { control2.GetProcessId() }) else {
            continue;
        };
        if raw_pid == 0 || own_tree.contains(&raw_pid) {
            continue;
        }

        let root_pid = resolve_same_exe_root_pid(raw_pid, procs);
        if own_tree.contains(&root_pid) {
            continue;
        }

        let is_active = state == AudioSessionStateActive;
        let display_name = unsafe { control.GetDisplayName() }.ok().and_then(|pwstr| {
            let s = unsafe {
                let text = pwstr.to_string().ok().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
                text
            };
            let trimmed = s.trim();
            // Skip indirect DLL resource strings like "@%SystemRoot%\..."
            if trimmed.is_empty() || trimmed.starts_with('@') {
                None
            } else {
                Some(trimmed.to_string())
            }
        });

        sessions
            .entry(root_pid)
            .and_modify(|(playing, name)| {
                *playing = *playing || is_active;
                if name.is_none() && display_name.is_some() {
                    *name = display_name.clone();
                }
            })
            .or_insert((is_active, display_name));
    }

    sessions
}

pub fn list_audio_apps_impl(own_pid: u32) -> Result<Vec<AudioAppInfo>, String> {
    let procs = snapshot_processes();
    let own_tree = collect_descendant_pids(own_pid, &procs);

    let mut collector = EnumWindowsCollector {
        procs: &procs,
        own_tree: &own_tree,
        windows_by_pid: HashMap::new(),
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_proc),
            LPARAM(&mut collector as *mut EnumWindowsCollector<'_> as isize),
        );
    }

    let sessions = collect_audio_sessions(&procs, &own_tree);

    let mut by_pid: HashMap<u32, AudioAppInfo> = HashMap::new();

    for (pid, (name, title)) in collector.windows_by_pid {
        let (is_playing, has_audio_session) = match sessions.get(&pid) {
            Some((active, _)) => (*active, true),
            None => (false, false),
        };
        by_pid.insert(
            pid,
            AudioAppInfo {
                pid,
                name,
                title,
                is_playing,
                has_audio_session,
            },
        );
    }

    // Include apps that have an active/inactive WASAPI audio session even if
    // minimized to system tray (no visible top-level window).
    for (pid, (is_playing, session_label)) in sessions {
        if by_pid.contains_key(&pid) {
            continue;
        }
        let Some(name) = query_process_stem(pid, &procs) else {
            continue;
        };
        if is_shell_noise(&name, "") {
            continue;
        }
        let title = session_label.unwrap_or_default();
        by_pid.insert(
            pid,
            AudioAppInfo {
                pid,
                name,
                title,
                is_playing,
                has_audio_session: true,
            },
        );
    }

    let mut apps: Vec<AudioAppInfo> = by_pid.into_values().collect();
    apps.sort_by(|a, b| {
        b.is_playing
            .cmp(&a.is_playing)
            .then_with(|| b.has_audio_session.cmp(&a.has_audio_session))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    Ok(apps)
}

pub fn resolve_capture_target_impl(own_pid: u32, track_label: &str) -> Option<AudioAppInfo> {
    let trimmed = track_label.trim();
    if trimmed.is_empty() || trimmed.starts_with("screen:") || trimmed.starts_with("web-contents") {
        return None;
    }

    let procs = snapshot_processes();
    let own_tree = collect_descendant_pids(own_pid, &procs);

    // Strategy 1: Chromium/WebView2 DesktopMediaID format "window:<HWND>:<id>".
    if let Some(raw_hwnd) = parse_window_hwnd_from_label(trimmed) {
        let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            let raw_pid = resolve_window_owner_pid(hwnd, &procs);
            if raw_pid != 0 && !own_tree.contains(&raw_pid) {
                let root_pid = resolve_same_exe_root_pid(raw_pid, &procs);
                if !own_tree.contains(&root_pid) {
                    if let Some(name) = query_process_stem(root_pid, &procs) {
                        let title = read_window_title(hwnd);
                        return Some(AudioAppInfo {
                            pid: root_pid,
                            name,
                            title,
                            is_playing: false,
                            has_audio_session: false,
                        });
                    }
                }
            }
        }
        return None;
    }

    // Strategy 2: Fallback if WebView2 returns the window title as track.label.
    let apps = list_audio_apps_impl(own_pid).ok()?;
    apps.into_iter()
        .find(|app| !app.title.is_empty() && app.title.eq_ignore_ascii_case(trimmed))
}

// -----------------------------------------------------------------------------
// WASAPI Loopback Capture Engine
// -----------------------------------------------------------------------------

struct ActiveStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event_driven: bool,
}

impl ActiveStream {
    fn stop(&self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Primary capture mode (Windows 10 build 20348+ / Windows 11):
/// - `LoopbackTarget::AllExceptSelf(own_pid)`: captures all system audio EXCEPT Ribbit Live + WebView2.
/// - `LoopbackTarget::IncludeProcessTree(app_pid)`: captures ONLY `app_pid` + its child tree
///   (e.g. VLC only, excluding Discord, browsers, and system notifications).
fn open_process_loopback(
    target: LoopbackTarget,
    audio_event: HANDLE,
) -> Result<ActiveStream, String> {
    let done_event = OwnedEvent::new(true)?;
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationCompletionHandler {
        done_event_raw: done_event.raw(),
    }
    .into();

    let (target_pid, loopback_mode) = match target {
        LoopbackTarget::AllExceptSelf(own_pid) => (
            own_pid,
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        ),
        LoopbackTarget::IncludeProcessTree(app_pid) => (
            app_pid,
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
        ),
    };

    let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: target_pid,
                ProcessLoopbackMode: loopback_mode,
            },
        },
    };

    // Wrap PROPVARIANT in ManuallyDrop because windows-rs implements Drop via
    // PropVariantClear(), which would call CoTaskMemFree() on our stack-borrowed
    // `activation_params` pointer (`VT_BLOB`).
    let prop_variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&mut activation_params as *mut AUDIOCLIENT_ACTIVATION_PARAMS)
                            as *mut u8,
                    },
                },
            }),
        },
    });

    let async_op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop_variant),
            &handler,
        )
    }
    .map_err(|e| format!("ActivateAudioInterfaceAsync failed: {e}"))?;

    let wait_res = unsafe { WaitForSingleObject(done_event.handle(), ACTIVATION_TIMEOUT_MS) };
    if wait_res != WAIT_OBJECT_0 {
        return Err("Timed out waiting for Windows process loopback activation".to_string());
    }

    // Keep activation_params alive until activation completes.
    let _keep_alive = &activation_params;

    let mut activate_hr = windows_core::HRESULT(0);
    let mut activated_unknown: Option<IUnknown> = None;
    unsafe { async_op.GetActivateResult(&mut activate_hr, &mut activated_unknown) }
        .map_err(|e| format!("GetActivateResult failed: {e}"))?;
    activate_hr
        .ok()
        .map_err(|e| format!("Process loopback activation returned error: {e}"))?;

    let client: IAudioClient = activated_unknown
        .ok_or_else(|| "Process loopback returned null interface".to_string())?
        .cast()
        .map_err(|e| format!("Failed to cast to IAudioClient: {e}"))?;

    let format = build_stereo_f32_format();
    let event_flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;

    let mut event_driven = true;
    let init_res = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            event_flags,
            BUFFER_DURATION_HNS,
            0,
            &format,
            None,
        )
    }
    .or_else(|_| unsafe {
        // Retry with default engine buffer duration
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, event_flags, 0, 0, &format, None)
    })
    .or_else(|_| {
        // Retry without event callback (poll at 20 ms)
        event_driven = false;
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                BUFFER_DURATION_HNS,
                0,
                &format,
                None,
            )
        }
    });

    init_res.map_err(|e| format!("Process loopback Initialize failed: {e}"))?;

    if event_driven {
        unsafe { client.SetEventHandle(audio_event) }
            .map_err(|e| format!("Process loopback SetEventHandle failed: {e}"))?;
    }

    let capture: IAudioCaptureClient = unsafe { client.GetService() }
        .map_err(|e| format!("Process loopback GetService(IAudioCaptureClient) failed: {e}"))?;

    unsafe { client.Start() }.map_err(|e| format!("Process loopback Start failed: {e}"))?;

    Ok(ActiveStream {
        client,
        capture,
        event_driven,
    })
}

/// Fallback capture mode (older Windows 10 builds < 20348, all-system mode only):
/// Captures the default playback endpoint using `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`,
/// so Windows automatically downmixes 5.1/7.1 devices (e.g. 8-ch headsets) to 48 kHz stereo f32.
fn open_endpoint_loopback(
    enumerator: &IMMDeviceEnumerator,
    audio_event: HANDLE,
) -> Result<ActiveStream, String> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
        .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;

    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("IMMDevice::Activate(IAudioClient) failed: {e}"))?;

    let format = build_stereo_f32_format();
    let base_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

    let mut event_driven = true;
    let init_res = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            BUFFER_DURATION_HNS,
            0,
            &format,
            None,
        )
    }
    .or_else(|_| {
        // Some Windows drivers reject EVENTCALLBACK on endpoint loopback; fall back to polling.
        event_driven = false;
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                base_flags,
                BUFFER_DURATION_HNS,
                0,
                &format,
                None,
            )
        }
    });

    init_res.map_err(|e| format!("Endpoint loopback Initialize failed: {e}"))?;

    if event_driven {
        unsafe { client.SetEventHandle(audio_event) }
            .map_err(|e| format!("Endpoint loopback SetEventHandle failed: {e}"))?;
    }

    let capture: IAudioCaptureClient = unsafe { client.GetService() }
        .map_err(|e| format!("Endpoint loopback GetService(IAudioCaptureClient) failed: {e}"))?;

    unsafe { client.Start() }.map_err(|e| format!("Endpoint loopback Start failed: {e}"))?;

    Ok(ActiveStream {
        client,
        capture,
        event_driven,
    })
}

enum DrainStatus {
    Continue,
    ConsumerClosed,
    DeviceInvalidated,
}

fn drain_capture_packets<F>(
    capture: &IAudioCaptureClient,
    chunker: &mut PcmChunker,
    emit: &mut F,
) -> DrainStatus
where
    F: FnMut(Vec<u8>) -> bool,
{
    loop {
        let packet_frames = match unsafe { capture.GetNextPacketSize() } {
            Ok(frames) => frames,
            Err(e)
                if e.code() == AUDCLNT_E_DEVICE_INVALIDATED
                    || e.code() == AUDCLNT_E_RESOURCES_INVALIDATED =>
            {
                return DrainStatus::DeviceInvalidated;
            }
            Err(_) => return DrainStatus::Continue,
        };

        if packet_frames == 0 {
            return DrainStatus::Continue;
        }

        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;

        match unsafe {
            capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
        } {
            Ok(()) => {}
            Err(e)
                if e.code() == AUDCLNT_E_DEVICE_INVALIDATED
                    || e.code() == AUDCLNT_E_RESOURCES_INVALIDATED =>
            {
                return DrainStatus::DeviceInvalidated;
            }
            Err(_) => return DrainStatus::Continue,
        }

        let byte_len = (num_frames as usize) * BYTES_PER_FRAME;
        let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

        let keep_going = if byte_len == 0 {
            true
        } else if is_silent {
            chunker.push_silence(byte_len, emit)
        } else {
            let bytes = unsafe { slice::from_raw_parts(data_ptr, byte_len) };
            chunker.push_bytes(bytes, emit)
        };

        let _ = unsafe { capture.ReleaseBuffer(num_frames) };

        if !keep_going {
            return DrainStatus::ConsumerClosed;
        }
    }
}

pub struct CaptureHandle {
    stop_flag: Arc<AtomicBool>,
    stop_event_raw: isize,
    join: Option<JoinHandle<()>>,
}

impl CaptureHandle {
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if self.stop_event_raw != 0 {
            unsafe {
                let _ = SetEvent(HANDLE(self.stop_event_raw as *mut core::ffi::c_void));
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        if self.stop_event_raw != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.stop_event_raw as *mut core::ffi::c_void));
            }
            self.stop_event_raw = 0;
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureMode {
    AppLoopback,
    ProcessLoopback,
    EndpointLoopback,
}

impl CaptureMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::AppLoopback => "app-loopback",
            Self::ProcessLoopback => "process-loopback",
            Self::EndpointLoopback => "endpoint-loopback",
        }
    }
}

pub fn start_capture<F>(
    target: LoopbackTarget,
    on_chunk: F,
) -> Result<(CaptureHandle, AudioFormat), String>
where
    F: FnMut(Vec<u8>) -> bool + Send + 'static,
{
    start_capture_with_preference(target, true, on_chunk)
}

fn start_capture_with_preference<F>(
    target: LoopbackTarget,
    prefer_process_loopback: bool,
    mut on_chunk: F,
) -> Result<(CaptureHandle, AudioFormat), String>
where
    F: FnMut(Vec<u8>) -> bool + Send + 'static,
{
    let stop_event = OwnedEvent::new(true)?;
    let stop_event_raw = stop_event.raw();
    // Transfer ownership of stop_event handle to CaptureHandle so it stays valid
    // until after the capture thread joins.
    std::mem::forget(stop_event);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);
    let (ready_tx, ready_rx) = mpsc::channel::<Result<CaptureMode, String>>();

    let join = thread::Builder::new()
        .name("ribbit-live-wasapi-capture".to_string())
        .spawn(move || {
            let _com = match ComGuard::init_mta() {
                Ok(g) => g,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };

            let audio_event = match OwnedEvent::new(false) {
                Ok(e) => e,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let device_changed_event = match OwnedEvent::new(false) {
                Ok(e) => e,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };

            let enumerator: Option<IMMDeviceEnumerator> =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();

            let (mut stream, mode) = match target {
                LoopbackTarget::IncludeProcessTree(_) => {
                    // Explicit single-app target: do NOT silently fall back to system-wide
                    // endpoint loopback (which would leak Discord/other apps' audio).
                    match open_process_loopback(target, audio_event.handle()) {
                        Ok(s) => (s, CaptureMode::AppLoopback),
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!(
                                "Per-app audio loopback failed ({e}). Ensure Windows 10 2004+ / Windows 11 and that the target app is still running."
                            )));
                            return;
                        }
                    }
                }
                LoopbackTarget::AllExceptSelf(_) if prefer_process_loopback => {
                    match open_process_loopback(target, audio_event.handle()) {
                        Ok(s) => (s, CaptureMode::ProcessLoopback),
                        Err(proc_err) => {
                            let Some(ref enum_ref) = enumerator else {
                                let _ = ready_tx.send(Err(format!(
                                    "Process loopback failed ({proc_err}) and MMDeviceEnumerator unavailable"
                                )));
                                return;
                            };
                            match open_endpoint_loopback(enum_ref, audio_event.handle()) {
                                Ok(s) => (s, CaptureMode::EndpointLoopback),
                                Err(ep_err) => {
                                    let _ = ready_tx.send(Err(format!(
                                        "WASAPI loopback failed (process: {proc_err}; endpoint: {ep_err})"
                                    )));
                                    return;
                                }
                            }
                        }
                    }
                }
                LoopbackTarget::AllExceptSelf(_) => {
                    let Some(ref enum_ref) = enumerator else {
                        let _ = ready_tx.send(Err("MMDeviceEnumerator unavailable".to_string()));
                        return;
                    };
                    match open_endpoint_loopback(enum_ref, audio_event.handle()) {
                        Ok(s) => (s, CaptureMode::EndpointLoopback),
                        Err(ep_err) => {
                            let _ = ready_tx.send(Err(ep_err));
                            return;
                        }
                    }
                }
            };

            // Register default-device change listener for endpoint-loopback fallback mode
            // so switching headsets/speakers mid-share seamlessly re-opens capture.
            let notifier: Option<IMMNotificationClient> =
                if mode == CaptureMode::EndpointLoopback {
                    if let Some(ref enum_ref) = enumerator {
                        let n: IMMNotificationClient = DeviceChangeNotifier {
                            changed_event_raw: device_changed_event.raw(),
                        }
                        .into();
                        if unsafe { enum_ref.RegisterEndpointNotificationCallback(&n) }.is_ok() {
                            Some(n)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

            let _ = ready_tx.send(Ok(mode));

            let stop_handle = HANDLE(stop_event_raw as *mut core::ffi::c_void);
            let mut chunker = PcmChunker::new(CHUNK_BYTES);

            while !thread_stop.load(Ordering::Relaxed) {
                let wait_result = if stream.event_driven {
                    let handles = [
                        stop_handle,
                        audio_event.handle(),
                        device_changed_event.handle(),
                    ];
                    unsafe { WaitForMultipleObjects(&handles, false, CAPTURE_WAIT_MS) }
                } else {
                    let handles = [stop_handle, device_changed_event.handle()];
                    unsafe { WaitForMultipleObjects(&handles, false, CAPTURE_WAIT_MS) }
                };

                if thread_stop.load(Ordering::Relaxed) || wait_result == WAIT_OBJECT_0 {
                    break;
                }

                let device_changed_index = if stream.event_driven { 2 } else { 1 };
                let mut need_reopen = wait_result.0 == WAIT_OBJECT_0.0 + device_changed_index;

                if !need_reopen {
                    match drain_capture_packets(&stream.capture, &mut chunker, &mut on_chunk) {
                        DrainStatus::Continue => {}
                        DrainStatus::ConsumerClosed => break,
                        DrainStatus::DeviceInvalidated => {
                            need_reopen = true;
                        }
                    }
                }

                if need_reopen {
                    stream.stop();
                    chunker.clear();

                    // Brief settle delay (interruptible by stop_handle) before reopening.
                    let w = unsafe { WaitForSingleObject(stop_handle, 75) };
                    if thread_stop.load(Ordering::Relaxed) || w == WAIT_OBJECT_0 {
                        break;
                    }

                    let reopened = match mode {
                        CaptureMode::AppLoopback | CaptureMode::ProcessLoopback => {
                            open_process_loopback(target, audio_event.handle())
                        }
                        CaptureMode::EndpointLoopback => enumerator
                            .as_ref()
                            .ok_or_else(|| "No enumerator".to_string())
                            .and_then(|e| open_endpoint_loopback(e, audio_event.handle())),
                    };

                    match reopened {
                        Ok(next_stream) => {
                            stream = next_stream;
                        }
                        Err(_) => {
                            // Wait slightly longer and retry on next iteration unless stopped.
                            let w2 = unsafe { WaitForSingleObject(stop_handle, 250) };
                            if thread_stop.load(Ordering::Relaxed) || w2 == WAIT_OBJECT_0 {
                                break;
                            }
                        }
                    }
                }
            }

            stream.stop();

            if let (Some(ref enum_ref), Some(ref n)) = (&enumerator, &notifier) {
                unsafe {
                    let _ = enum_ref.UnregisterEndpointNotificationCallback(n);
                }
            }
        })
        .map_err(|e| format!("Failed to spawn WASAPI capture thread: {e}"))?;

    let target_pid = match target {
        LoopbackTarget::IncludeProcessTree(pid) => Some(pid),
        LoopbackTarget::AllExceptSelf(_) => None,
    };

    match ready_rx.recv() {
        Ok(Ok(mode)) => {
            let handle = CaptureHandle {
                stop_flag,
                stop_event_raw,
                join: Some(join),
            };
            Ok((
                handle,
                AudioFormat {
                    sample_rate: SAMPLE_RATE,
                    channels: CHANNELS,
                    mode: mode.as_str(),
                    target_pid,
                },
            ))
        }
        Ok(Err(err)) => {
            let _ = join.join();
            unsafe {
                let _ = CloseHandle(HANDLE(stop_event_raw as *mut core::ffi::c_void));
            }
            Err(err)
        }
        Err(_) => {
            let _ = join.join();
            unsafe {
                let _ = CloseHandle(HANDLE(stop_event_raw as *mut core::ffi::c_void));
            }
            Err("WASAPI capture thread terminated unexpectedly during startup".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn process_loopback_starts_and_cycles_cleanly() {
        for _ in 0..5 {
            let (handle, fmt) =
                start_capture(LoopbackTarget::AllExceptSelf(std::process::id()), |_chunk| true)
                    .expect("process loopback should initialize on Windows 10 2004+ / Windows 11");
            assert_eq!(fmt.sample_rate, 48_000);
            assert_eq!(fmt.channels, 2);
            assert_eq!(fmt.mode, "process-loopback");
            assert_eq!(fmt.target_pid, None);
            thread::sleep(Duration::from_millis(40));
            handle.stop();
        }
    }

    #[test]
    fn include_process_tree_loopback_starts_cleanly() {
        let pid = std::process::id();
        let (handle, fmt) =
            start_capture(LoopbackTarget::IncludeProcessTree(pid), |_chunk| true)
                .expect("per-app INCLUDE_TARGET_PROCESS_TREE loopback should initialize cleanly");
        assert_eq!(fmt.sample_rate, 48_000);
        assert_eq!(fmt.channels, 2);
        assert_eq!(fmt.mode, "app-loopback");
        assert_eq!(fmt.target_pid, Some(pid));
        thread::sleep(Duration::from_millis(40));
        handle.stop();
    }

    #[test]
    fn endpoint_loopback_autoconvert_starts_cleanly_on_multichannel_device() {
        let (handle, fmt) = start_capture_with_preference(
            LoopbackTarget::AllExceptSelf(std::process::id()),
            false,
            |_chunk| true,
        )
        .expect("endpoint loopback + AUTOCONVERTPCM should initialize even on 7.1 devices");
        assert_eq!(fmt.sample_rate, 48_000);
        assert_eq!(fmt.channels, 2);
        assert_eq!(fmt.mode, "endpoint-loopback");
        thread::sleep(Duration::from_millis(40));
        handle.stop();
    }

    #[test]
    fn list_audio_apps_excludes_self_and_succeeds() {
        let own_pid = std::process::id();
        let apps = list_audio_apps_impl(own_pid).expect("list_audio_apps should succeed");
        assert!(
            apps.iter().all(|a| a.pid != own_pid),
            "list_audio_apps must never include Ribbit Live's own PID"
        );
    }
}
