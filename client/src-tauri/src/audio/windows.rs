use std::mem::{size_of, ManuallyDrop};
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, WAIT_OBJECT_0,
};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, eConsole, eMultimedia, eRender,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE, EDataFlow, ERole,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl, BLOB,
    CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{implement, IUnknown, Interface, PCWSTR, Ref};

use super::{AudioFormat, PcmChunker, BYTES_PER_FRAME, CHANNELS, CHUNK_BYTES, SAMPLE_RATE};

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
/// Captures all system audio EXCEPT `exclude_pid` and its child process tree
/// (including WebView2 child processes), preventing remote viewer echo and
/// handling any playback channel layout (stereo, 5.1, 7.1) automatically.
fn open_process_loopback(
    exclude_pid: u32,
    audio_event: HANDLE,
) -> Result<ActiveStream, String> {
    let done_event = OwnedEvent::new(true)?;
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationCompletionHandler {
        done_event_raw: done_event.raw(),
    }
    .into();

    let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: exclude_pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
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

/// Fallback capture mode (older Windows 10 builds < 20348):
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
    ProcessLoopback,
    EndpointLoopback,
}

impl CaptureMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::ProcessLoopback => "process-loopback",
            Self::EndpointLoopback => "endpoint-loopback",
        }
    }
}

pub fn start_capture<F>(exclude_pid: u32, on_chunk: F) -> Result<(CaptureHandle, AudioFormat), String>
where
    F: FnMut(Vec<u8>) -> bool + Send + 'static,
{
    start_capture_with_preference(exclude_pid, true, on_chunk)
}

fn start_capture_with_preference<F>(
    exclude_pid: u32,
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
        .name("ssp-wasapi-capture".to_string())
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

            let (mut stream, mode) = if prefer_process_loopback {
                match open_process_loopback(exclude_pid, audio_event.handle()) {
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
            } else {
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
                        CaptureMode::ProcessLoopback => {
                            open_process_loopback(exclude_pid, audio_event.handle())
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
            let (handle, fmt) = start_capture(std::process::id(), |_chunk| true)
                .expect("process loopback should initialize on Windows 10 2004+ / Windows 11");
            assert_eq!(fmt.sample_rate, 48_000);
            assert_eq!(fmt.channels, 2);
            assert_eq!(fmt.mode, "process-loopback");
            thread::sleep(Duration::from_millis(60));
            handle.stop();
        }
    }

    #[test]
    fn endpoint_loopback_autoconvert_starts_cleanly_on_multichannel_device() {
        let (handle, fmt) =
            start_capture_with_preference(std::process::id(), false, |_chunk| true)
                .expect("endpoint loopback + AUTOCONVERTPCM should initialize even on 7.1 devices");
        assert_eq!(fmt.sample_rate, 48_000);
        assert_eq!(fmt.channels, 2);
        assert_eq!(fmt.mode, "endpoint-loopback");
        thread::sleep(Duration::from_millis(60));
        handle.stop();
    }
}
