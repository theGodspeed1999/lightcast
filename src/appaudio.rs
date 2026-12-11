//! Application Audio Capture: records the sound of one program (and the programs it starts) only,
//! through Windows process loopback. Needs Windows 10 version 2004 (build 19041) or newer.
//! The program is saved by its exe name, so the choice still works after it restarts.

use crate::audio::AudioBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub const NO_PROGRAM: &str = "app audio: no program chosen";
pub const TOO_OLD: &str = "app audio needs Windows 10 version 2004 (build 19041) or newer";
pub const NOT_RUNNING: &str = "app audio: program not running; trying again every 3 s";
pub const FAILED: &str = "app audio could not start; trying again every 3 s";

/// The file-name part of an exe path, lower case: `C:\x\Chrome.EXE` and `chrome.exe` give the same key.
pub fn exe_key(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or("").trim().to_lowercase()
}

/// Whether a running program's exe path is the saved choice (an empty choice matches nothing).
pub fn same_exe(saved: &str, path: &str) -> bool {
    let k = exe_key(saved);
    !k.is_empty() && k == exe_key(path)
}

/// A running capture; dropping it stops it.
pub struct AppCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join(); // the thread checks `stop` at least every 100 ms
        }
    }
}

/// Start capturing the program saved as `exe`. Its sound goes into `buf` as 48 kHz stereo;
/// `failed` is set when the capture stops by itself (program closed, audio device gone).
pub fn open(exe: &str, buf: Arc<AudioBuf>, failed: Arc<AtomicBool>) -> Result<AppCapture, &'static str> {
    if exe.trim().is_empty() {
        return Err(NO_PROGRAM);
    }
    if !supported() {
        return Err(TOO_OLD);
    }
    let pid = find_pid(exe).ok_or(NOT_RUNNING)?;
    open_pid(pid, buf, failed)
}

#[cfg(windows)]
pub use win::{find_pid, list_programs, open_pid, supported};

#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn supported() -> bool {
        false
    }
    pub fn find_pid(_: &str) -> Option<u32> {
        None
    }
    pub fn list_programs() -> Vec<(String, u32)> {
        vec![]
    }
    pub fn open_pid(_: u32, _: Arc<AudioBuf>, _: Arc<AtomicBool>) -> Result<AppCapture, &'static str> {
        Err(TOO_OLD)
    }
}
#[cfg(not(windows))]
pub use other::*;

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;
    use windows::core::{Interface, BOOL, HRESULT, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, BLOB, COINIT_MULTITHREADED};
    use windows::Win32::System::ProcessStatus::K32EnumProcesses;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows::Win32::System::Threading::*;
    use windows::Win32::System::Variant::VT_BLOB;
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible};

    /// Process loopback arrived in Windows 10 version 2004 (build 19041).
    pub fn supported() -> bool {
        windows_core::link!("ntdll.dll" "system" fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32);
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        unsafe { RtlGetVersion(&mut v) == 0 && (v.dwMajorVersion > 10 || (v.dwMajorVersion == 10 && v.dwBuildNumber >= 19041)) }
    }

    fn exe_path(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    /// Processes that own a visible, titled window, in window order (front first).
    fn window_pids() -> Vec<u32> {
        unsafe extern "system" fn cb(h: HWND, data: LPARAM) -> BOOL {
            let list = unsafe { &mut *(data.0 as *mut Vec<u32>) };
            unsafe {
                if IsWindowVisible(h).as_bool() && GetWindowTextLengthW(h) > 0 {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    if pid != 0 && !list.contains(&pid) {
                        list.push(pid);
                    }
                }
            }
            true.into()
        }
        let mut list: Vec<u32> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut list as *mut _ as isize));
        }
        list
    }

    /// Programs with a visible window, as (exe name, process id), one entry per exe, sorted by name.
    pub fn list_programs() -> Vec<(String, u32)> {
        let me = std::process::id();
        let mut out: Vec<(String, u32)> = Vec::new();
        for pid in window_pids().into_iter().filter(|p| *p != me) {
            if let Some(path) = exe_path(pid) {
                let name = path.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                if !name.is_empty() && !out.iter().any(|(n, _)| same_exe(n, &name)) {
                    out.push((name, pid));
                }
            }
        }
        out.sort_by_key(|(n, _)| n.to_lowercase());
        out
    }

    /// The running process for a saved exe name. A process with a window comes first (for a
    /// browser that is the main process; its sound helpers are its children, which are captured too).
    pub fn find_pid(exe: &str) -> Option<u32> {
        if let Some(p) = window_pids().into_iter().find(|p| exe_path(*p).is_some_and(|x| same_exe(exe, &x))) {
            return Some(p);
        }
        let mut pids = vec![0u32; 4096];
        let mut got = 0u32;
        unsafe {
            if !K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut got).as_bool() {
                return None;
            }
        }
        pids.truncate(got as usize / 4);
        pids.into_iter().filter(|p| *p != 0).find(|p| exe_path(*p).is_some_and(|x| same_exe(exe, &x)))
    }

    // Agile (callable from any thread) by default, as ActivateAudioInterfaceAsync requires.
    #[windows_core::implement(IActivateAudioInterfaceCompletionHandler)]
    struct Done(mpsc::SyncSender<()>);

    impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
        fn ActivateCompleted(&self, _: windows_core::Ref<IActivateAudioInterfaceAsyncOperation>) -> windows_core::Result<()> {
            let _ = self.0.try_send(());
            Ok(())
        }
    }

    struct Cap {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        event: HANDLE,
        process: HANDLE,
        float: bool,
    }

    impl Drop for Cap {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
                let _ = CloseHandle(self.event);
                let _ = CloseHandle(self.process);
            }
        }
    }

    fn format(float: bool) -> WAVEFORMATEX {
        let bits: u16 = if float { 32 } else { 16 };
        let align = 2 * bits / 8;
        WAVEFORMATEX {
            wFormatTag: if float { 3 } else { WAVE_FORMAT_PCM as u16 }, // 3 = IEEE float
            nChannels: 2,
            nSamplesPerSec: crate::audio::RATE,
            nAvgBytesPerSec: crate::audio::RATE * align as u32,
            nBlockAlign: align,
            wBitsPerSample: bits,
            cbSize: 0,
        }
    }

    unsafe fn start(pid: u32) -> windows_core::Result<Cap> {
        unsafe {
            let params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            };
            // Never dropped: PROPVARIANT's Drop would free the blob, which points at `params` on the stack.
            let mut pv = std::mem::ManuallyDrop::new(PROPVARIANT::default());
            (*pv.Anonymous.Anonymous).vt = VT_BLOB;
            (*pv.Anonymous.Anonymous).Anonymous.blob = BLOB {
                cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                pBlobData: &params as *const _ as *mut u8,
            };
            let (tx, rx) = mpsc::sync_channel(1);
            let handler: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
            let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*pv), &handler)?;
            rx.recv_timeout(Duration::from_secs(5)).map_err(|_| windows_core::Error::from(E_FAIL))?;
            let mut hr = HRESULT(0);
            let mut unk = None;
            op.GetActivateResult(&mut hr, &mut unk)?;
            hr.ok()?;
            let client: IAudioClient = unk.ok_or_else(|| windows_core::Error::from(E_FAIL))?.cast()?;
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // The mixer's own format (48 kHz stereo float); 16-bit if float is refused.
            let mut float = true;
            if client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format(true), None).is_err() {
                float = false;
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format(false), None)?;
            }
            let event = CreateEventW(None, false, false, None)?;
            let process = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                Ok(p) => p,
                Err(e) => {
                    let _ = CloseHandle(event);
                    return Err(e);
                }
            };
            let capture: IAudioCaptureClient = client.GetService()?;
            let cap = Cap { client, capture, event, process, float };
            cap.client.SetEventHandle(cap.event)?;
            cap.client.Start()?;
            Ok(cap)
        }
    }

    /// Moves sound into `buf` until asked to stop (Ok) or the capture ends by itself (Err).
    unsafe fn pump(cap: &Cap, buf: &AudioBuf, stop: &AtomicBool) -> windows_core::Result<()> {
        let mut out: Vec<f32> = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            unsafe {
                WaitForSingleObject(cap.event, 100);
                if WaitForSingleObject(cap.process, 0) == WAIT_OBJECT_0 {
                    return Err(E_FAIL.into()); // the program closed
                }
                while cap.capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                    cap.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let n = frames as usize * 2;
                    out.clear();
                    if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        out.resize(n, 0.0);
                    } else if cap.float {
                        out.extend_from_slice(std::slice::from_raw_parts(data as *const f32, n));
                    } else {
                        out.extend(std::slice::from_raw_parts(data as *const i16, n).iter().map(|&v| v as f32 / 32768.0));
                    }
                    cap.capture.ReleaseBuffer(frames)?;
                    buf.push(&out);
                }
            }
        }
        Ok(())
    }

    /// Start capturing one process (and its children) by id.
    pub fn open_pid(pid: u32, buf: Arc<AudioBuf>, failed: Arc<AtomicBool>) -> Result<AppCapture, &'static str> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let st = stop.clone();
        let thread = std::thread::Builder::new()
            .name("app-audio".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                match start(pid) {
                    Ok(cap) => {
                        let _ = tx.send(true);
                        if pump(&cap, &buf, &st).is_err() {
                            failed.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(false);
                    }
                }
                CoUninitialize();
            })
            .map_err(|_| FAILED)?;
        match rx.recv_timeout(Duration::from_secs(6)) {
            Ok(true) => Ok(AppCapture { stop, thread: Some(thread) }),
            _ => {
                stop.store(true, Ordering::Relaxed);
                Err(FAILED)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_names_match_by_file_name() {
        assert_eq!(exe_key(r"C:\Program Files\App\Chrome.EXE"), "chrome.exe");
        assert!(same_exe("chrome.exe", r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(same_exe("Chrome.exe", "CHROME.EXE"));
        assert!(!same_exe("chrome.exe", r"C:\x\chromedriver.exe"));
        assert!(!same_exe("", r"C:\x\chrome.exe"));
        assert!(!same_exe("  ", ""));
    }

    /// Child side of `captures_only_the_chosen_program`: plays a tone (or stays silent) for a few seconds.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn tone_child() {
        let Some(mode) = std::env::var_os("LIGHTCAST_TONE_CHILD") else { return };
        if mode == "silent" {
            std::thread::sleep(std::time::Duration::from_secs(8));
            return;
        }
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let dev = cpal::default_host().default_output_device().expect("output device");
        let cfg = dev.default_output_config().expect("output config");
        assert_eq!(cfg.sample_format(), cpal::SampleFormat::F32);
        let (ch, rate) = (cfg.channels() as usize, cfg.sample_rate() as f32);
        let mut t = 0f32;
        let stream = dev
            .build_output_stream::<f32, _, _>(
                cfg.config(),
                move |data: &mut [f32], _| {
                    for fr in data.chunks_mut(ch) {
                        let v = (t * 440.0 * std::f32::consts::TAU / rate).sin() * 0.05; // quiet 440 Hz
                        fr.iter_mut().for_each(|s| *s = v);
                        t += 1.0;
                    }
                },
                |_| {},
                None,
            )
            .expect("output stream");
        stream.play().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(8));
    }

    /// Real capture check (plays a quiet tone for a few seconds, so it is not run by default):
    /// `cargo test captures_only_the_chosen_program -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn captures_only_the_chosen_program() {
        assert!(supported(), "needs Windows 10 build 19041+");
        let child = |mode: &str| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "appaudio::tests::tone_child", "--ignored", "--nocapture"])
                .env("LIGHTCAST_TONE_CHILD", mode)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut tone, mut silent) = (child("tone"), child("silent"));
        std::thread::sleep(std::time::Duration::from_millis(800));
        let peak = |pid: u32| {
            let buf = Arc::new(AudioBuf::default());
            let cap = open_pid(pid, buf.clone(), Arc::new(AtomicBool::new(false))).expect("capture starts");
            std::thread::sleep(std::time::Duration::from_secs(2));
            drop(cap);
            let mut s = vec![0f32; crate::audio::RATE as usize]; // the buffer keeps at most 0.5 s
            buf.pull(&mut s);
            s.iter().fold(0f32, |m, v| m.max(v.abs()))
        };
        let (heard, other) = (peak(tone.id()), peak(silent.id()));
        // Found again by exe name, and a closed program is reported so the mixer can look for it again.
        let me = std::env::current_exe().unwrap();
        assert!(find_pid(me.file_name().unwrap().to_str().unwrap()).is_some());
        let failed = Arc::new(AtomicBool::new(false));
        let cap = open_pid(tone.id(), Arc::new(AudioBuf::default()), failed.clone()).expect("capture starts");
        let _ = tone.kill();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(failed.load(std::sync::atomic::Ordering::Relaxed), "a closed program was not noticed");
        drop(cap);
        let _ = (tone.kill(), silent.kill());
        let _ = (tone.wait(), silent.wait());
        eprintln!("tone program peak {heard}, silent program peak {other}");
        assert!(heard > 0.01, "the tone program's sound was not captured");
        assert!(other < 1e-4, "another program's sound leaked in");
    }
}
