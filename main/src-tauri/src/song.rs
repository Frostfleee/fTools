// Song Identifier: listens to one app, the whole PC or the microphone, and
// asks Shazam which song is playing.
//
// The sound is recorded on its own thread, in memory only, as mono 16 kHz.
// While it records, a fingerprint of what was heard so far (fingerprint.rs)
// is looked up every few seconds, until there's a match or enough was heard.
// Only the fingerprint is sent, never the sound.
//
// One app's sound comes from Windows' process loopback (Windows 10 2004 and
// later), which takes a process and everything it started.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use base64::prelude::{Engine, BASE64_STANDARD};
use rand::RngCore;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use windows::core::{implement, Interface, IUnknown, Ref, HRESULT, PCWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, AudioSessionStateActive, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Variant::VT_BLOB;

use crate::fingerprint::{signature, SAMPLE_RATE};
use crate::input::{exe_of_pid, open_in_browser, path_of_pid, running_apps};

const CAPTURE_RATE: usize = 48_000;
/// Sound heard before each lookup: most songs match on the first.
const TRIES: [usize; 3] = [4 * SAMPLE_RATE, 8 * SAMPLE_RATE, 12 * SAMPLE_RATE];
/// Quieter than this counts as nothing playing.
const SILENCE: f32 = 0.0005;
/// How long to wait for something to start playing.
const SOUND_TIMEOUT: Duration = Duration::from_secs(10);
/// And for enough of it, if it keeps getting paused.
const LISTEN_TIMEOUT: Duration = Duration::from_secs(25);
const SONG_PAGE_PREFIX: &str = "https://www.shazam.com/";
const MAX_COVER_BYTES: usize = 4 * 1024 * 1024;

// ——— Apps ———

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SongApp {
    name: String,
    exe: String,
    /// Making sound right now.
    playing: bool,
}

struct Process {
    parent: u32,
    exe: String,
}

fn processes() -> HashMap<u32, Process> {
    let mut all = HashMap::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return all };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
            all.insert(entry.th32ProcessID, Process { parent: entry.th32ParentProcessID, exe });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    all
}

/// The app a process belongs to. Browsers and many other apps play sound
/// from a helper process, and apps with a web page inside do it from WebView2.
fn app_root(all: &HashMap<u32, Process>, pid: u32) -> u32 {
    let mut root = pid;
    for _ in 0..16 {
        let Some(process) = all.get(&root) else { break };
        let Some(parent) = all.get(&process.parent).filter(|_| process.parent != root) else { break };
        let helper = parent.exe.eq_ignore_ascii_case(&process.exe) || process.exe.eq_ignore_ascii_case("msedgewebview2.exe");
        if !helper {
            break;
        }
        root = process.parent;
    }
    root
}

/// Every process with sound open on any output, and whether it's playing.
fn sound_sessions() -> windows::core::Result<Vec<(u32, bool)>> {
    let mut found = Vec::new();
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let outputs = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..outputs.GetCount()? {
            let Ok(manager) = outputs.Item(i).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)) else { continue };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(j).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                let pid = session.GetProcessId().unwrap_or(0);
                // Process 0 is Windows' own sounds.
                if pid != 0 {
                    // Some apps keep their sound open while silent.
                    let audible = || session.cast::<IAudioMeterInformation>().and_then(|m| m.GetPeakValue()).is_ok_and(|peak| peak > 0.0);
                    found.push((pid, session.GetState().is_ok_and(|state| state == AudioSessionStateActive) && audible()));
                }
            }
        }
    }
    Ok(found)
}

/// The name a program gives itself ("Google Chrome"), else its file's name.
fn app_name(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
    file_description(path).unwrap_or_else(|| stem.to_string())
}

fn file_description(path: &str) -> Option<String> {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let path = wide(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut info = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, info.as_mut_ptr().cast()).ok()?;
        let query = |key: &str| {
            let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
            let key = wide(key);
            let ok = VerQueryValueW(info.as_ptr().cast(), PCWSTR(key.as_ptr()), &mut at, &mut len).as_bool();
            (ok && !at.is_null() && len > 0).then_some((at as *const u16, len as usize))
        };
        let (language, len) = query("\\VarFileInfo\\Translation")?;
        if len < 4 {
            return None;
        }
        let (lang, page) = (language.read_unaligned(), language.add(1).read_unaligned());
        let (text, len) = query(&format!("\\StringFileInfo\\{lang:04x}{page:04x}\\FileDescription"))?;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

fn is_java(exe: &str) -> bool {
    ["java.exe", "javaw.exe"].iter().any(|java| java.eq_ignore_ascii_case(exe))
}

/// Runs something that needs COM on a thread of its own.
fn with_com<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> std::thread::JoinHandle<R> {
    std::thread::spawn(move || unsafe {
        let ready = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let result = work();
        if ready {
            CoUninitialize();
        }
        result
    })
}

/// Apps with sound open first (the ones playing on top), then the other
/// apps with a window.
fn list_apps() -> Vec<SongApp> {
    // Parts of Windows that have windows but aren't apps.
    const SKIP: [&str; 5] = ["explorer.exe", "applicationframehost.exe", "textinputhost.exe", "systemsettings.exe", "shellexperiencehost.exe"];
    let all = processes();
    let own = std::process::id();
    let mut apps: Vec<SongApp> = Vec::new();
    for (pid, playing) in sound_sessions().unwrap_or_default() {
        let root = app_root(&all, pid);
        if root == own {
            continue;
        }
        let Some(exe) = exe_of_pid(root).or_else(|| all.get(&root).map(|p| p.exe.clone())) else { continue };
        match apps.iter_mut().find(|a| a.exe.eq_ignore_ascii_case(&exe)) {
            Some(app) => app.playing |= playing,
            None => apps.push(SongApp { name: path_of_pid(root).map_or_else(|| app_name(&exe), |path| app_name(&path)), exe, playing }),
        }
    }
    let windows = running_apps();
    // Java programs, Minecraft for one, all carry Java's name.
    for app in apps.iter_mut().filter(|a| is_java(&a.exe)) {
        if let Some(window) = windows.iter().find(|w| w.exe.eq_ignore_ascii_case(&app.exe)) {
            app.name = window.title.clone();
        }
    }
    apps.sort_by_key(|a| (!a.playing, a.name.to_lowercase()));
    let mut quiet: Vec<SongApp> = Vec::new();
    for window in windows {
        let exe = window.exe;
        if SKIP.contains(&exe.to_lowercase().as_str()) || apps.iter().any(|a| a.exe.eq_ignore_ascii_case(&exe)) {
            continue;
        }
        let path = all.iter().find(|(_, p)| p.exe.eq_ignore_ascii_case(&exe)).and_then(|(pid, _)| path_of_pid(*pid));
        let name = if is_java(&exe) { window.title } else { app_name(path.as_deref().unwrap_or(&exe)) };
        quiet.push(SongApp { name, exe, playing: false });
    }
    quiet.sort_by_key(|a| a.name.to_lowercase());
    apps.extend(quiet);
    apps
}

/// The process to listen to for an app: one that's playing if any is.
fn pid_for(exe: &str) -> Option<u32> {
    let all = processes();
    let is_app = |pid: &u32| all.get(pid).is_some_and(|p| p.exe.eq_ignore_ascii_case(exe));
    let mut sessions = sound_sessions().unwrap_or_default();
    sessions.sort_by_key(|(_, playing)| !playing);
    sessions
        .into_iter()
        .map(|(pid, _)| app_root(&all, pid))
        .find(is_app)
        .or_else(|| all.keys().copied().filter(is_app).map(|pid| app_root(&all, pid)).find(is_app))
}

// ——— Recording ———

#[derive(Clone, Debug, PartialEq)]
enum Source {
    App(String),
    Pc,
    Mic,
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _operation: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// The sound of one process and its children, or of everything but them.
fn process_client(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> windows::core::Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: pid, ProcessLoopbackMode: mode },
        },
    };
    // Never dropped: that would free `params`, which is on the stack.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB { cbSize: std::mem::size_of_val(&params) as u32, pBlobData: (&raw mut params).cast() },
                },
                ..Default::default()
            }),
        },
    });
    let (done, wait) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
    unsafe {
        let operation =
            ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*variant), &handler)?;
        let _ = wait.recv_timeout(Duration::from_secs(5));
        let mut result = HRESULT(0);
        let mut client: Option<IUnknown> = None;
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        client.ok_or_else(windows::core::Error::empty)?.cast()
    }
}

/// A Windows device: the default microphone, or what the default output plays.
fn device_client(mic: bool) -> windows::core::Result<IAudioClient> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        devices.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)?.Activate(CLSCTX_ALL, None)
    }
}

fn open(source: &Source) -> Result<(IAudioClient, IAudioCaptureClient), String> {
    let (client, loopback) = match source {
        Source::App(exe) => {
            let pid = pid_for(exe).ok_or("That app isn't open.")?;
            let client = process_client(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)
                .map_err(|_| "Windows can't listen to that app.")?;
            (client, true)
        }
        // Everything but fTools hears every output; older versions of
        // Windows only have the default one.
        Source::Pc => {
            let client = process_client(std::process::id(), PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)
                .or_else(|_| device_client(false))
                .map_err(|_| "Couldn't listen to this PC's sound.")?;
            (client, true)
        }
        Source::Mic => (device_client(true).map_err(|_| "No microphone found.")?, false),
    };
    let format = WAVEFORMATEX {
        wFormatTag: 3, // 32-bit float
        nChannels: 2,
        nSamplesPerSec: CAPTURE_RATE as u32,
        nAvgBytesPerSec: CAPTURE_RATE as u32 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    let started: windows::core::Result<IAudioCaptureClient> = (|| unsafe {
        // A 200 ms buffer, in 100 ns units.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let capture = client.GetService()?;
        client.Start()?;
        Ok(capture)
    })();
    match started {
        Ok(capture) => Ok((client, capture)),
        // Windows' privacy settings can turn the microphone off for apps.
        Err(_) if *source == Source::Mic => Err("Couldn't use the microphone. Check Windows' microphone privacy settings.".to_string()),
        Err(_) => Err("Couldn't start listening.".to_string()),
    }
}

/// 48 kHz to 16 kHz: every third sample, after removing what's too high to
/// fit (it would come back as noise).
struct Downsampler {
    filter: [f32; Self::TAPS],
    /// The end of what came before, and samples still waiting.
    pending: Vec<f32>,
}

impl Downsampler {
    const TAPS: usize = 63;

    fn new() -> Self {
        let middle = (Self::TAPS / 2) as f32;
        let cutoff = 7000.0 / CAPTURE_RATE as f32;
        let mut filter = std::array::from_fn(|i| {
            let x = i as f32 - middle;
            let sinc = if x == 0.0 { 2.0 * cutoff } else { (2.0 * std::f32::consts::PI * cutoff * x).sin() / (std::f32::consts::PI * x) };
            sinc * (0.54 + 0.46 * (std::f32::consts::PI * x / middle).cos())
        });
        let sum: f32 = filter.iter().sum();
        filter.iter_mut().for_each(|f| *f /= sum);
        Downsampler { filter, pending: vec![0.0; Self::TAPS - 1] }
    }

    fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        self.pending.extend(samples);
        let mut at = 0;
        while at + Self::TAPS <= self.pending.len() {
            out.push(self.pending[at..at + Self::TAPS].iter().zip(&self.filter).map(|(s, f)| s * f).sum());
            at += CAPTURE_RATE / SAMPLE_RATE;
        }
        self.pending.drain(..at.min(self.pending.len()));
    }
}

/// What was heard so far: 16 kHz mono, from the first sound on.
#[derive(Default)]
struct Heard {
    samples: Vec<f32>,
    /// The loudest sample since the page was last told.
    level: f32,
    error: Option<String>,
}

fn record(source: &Source, heard: &Mutex<Heard>, stop: &AtomicBool) {
    let lock = || heard.lock().unwrap_or_else(|e| e.into_inner());
    let (client, capture) = match open(source) {
        Ok(opened) => opened,
        Err(e) => {
            lock().error = Some(e);
            return;
        }
    };
    let mut downsampler = Downsampler::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut ready: Vec<f32> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(20));
        mono.clear();
        let read: windows::core::Result<()> = (|| unsafe {
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    mono.resize(mono.len() + frames as usize, 0.0);
                } else {
                    let samples = std::slice::from_raw_parts(data as *const f32, frames as usize * 2);
                    mono.extend(samples.chunks_exact(2).map(|pair| (pair[0] + pair[1]) / 2.0));
                }
                capture.ReleaseBuffer(frames)?;
            }
            Ok(())
        })();
        if read.is_err() {
            // Unplugged, or the output changed.
            lock().error = Some("The sound was cut off. Try again.".to_string());
            break;
        }
        ready.clear();
        downsampler.push(&mono, &mut ready);
        let level = ready.iter().fold(0f32, |max, s| max.max(s.abs()));
        let mut heard = lock();
        heard.level = heard.level.max(level);
        if !heard.samples.is_empty() || level > SILENCE {
            heard.samples.extend(&ready);
        }
    }
    unsafe {
        let _ = client.Stop();
    }
}

// ——— Lookup ———

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Song {
    title: String,
    artist: String,
    album: Option<String>,
    year: Option<String>,
    /// The album cover, as a data URI.
    cover: Option<String>,
    /// The song's page on Shazam.
    url: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Outcome {
    Match { song: Song },
    /// Heard enough, and no song matched.
    Unknown,
    /// Nothing was playing.
    Silent,
    Stopped,
}

fn uuid() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// The song in the service's reply and the address of its cover.
fn parse_reply(reply: &Value) -> Option<(Song, Option<String>)> {
    let track = &reply["track"];
    let text = |v: &Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let details = |name: &str| {
        track["sections"].as_array()?.iter().filter_map(|s| s["metadata"].as_array()).flatten().find(|m| m["title"] == name).and_then(|m| text(&m["text"]))
    };
    let song = Song {
        title: text(&track["title"])?,
        artist: text(&track["subtitle"]).unwrap_or_default(),
        album: details("Album"),
        year: details("Released"),
        cover: None,
        url: text(&track["url"]).filter(|url| url.starts_with(SONG_PAGE_PREFIX)),
    };
    Some((song, text(&track["images"]["coverart"])))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("fTools/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Couldn't start the search: {e}"))
}

async fn look_up(client: &reqwest::Client, samples: &[f32]) -> Result<Option<Song>, String> {
    let Some(uri) = signature(samples) else { return Ok(None) };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let body = json!({
        "geolocation": { "altitude": 0, "latitude": 0, "longitude": 0 },
        "signature": { "samplems": samples.len() * 1000 / SAMPLE_RATE, "timestamp": now, "uri": uri },
        "timestamp": now,
        "timezone": "UTC",
    });
    let url = format!(
        "https://amp.shazam.com/discovery/v5/en/US/android/-/tag/{}/{}?sync=true&webv3=true&sampling=true&connected=&shazamapiversion=v3&sharehub=true&video=v3",
        uuid(),
        uuid()
    );
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|_| "Couldn't reach the song search. Check your connection.")?;
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err("Too many searches. Try again in a minute.".to_string());
    }
    let reply = response.error_for_status().map_err(|_| "The song search isn't working right now.")?;
    let reply = reply.text().await.map_err(|_| "Couldn't reach the song search. Check your connection.")?;
    let reply: Value = serde_json::from_str(&reply).map_err(|_| "The song search isn't working right now.")?;
    let Some((mut song, cover)) = parse_reply(&reply) else { return Ok(None) };
    if let Some(cover) = cover {
        song.cover = download_cover(client, &cover).await;
    }
    Ok(Some(song))
}

/// Covers are on Apple's image servers; nothing else is downloaded.
fn is_cover_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        let known = |host: &str| [".mzstatic.com", ".shazam.com"].iter().any(|end| host.ends_with(end));
        url.scheme() == "https" && url.host_str().is_some_and(known)
    })
}

async fn download_cover(client: &reqwest::Client, url: &str) -> Option<String> {
    if !is_cover_url(url) {
        return None;
    }
    let response = client.get(url).send().await.ok()?.error_for_status().ok()?;
    if response.content_length().is_some_and(|len| len > MAX_COVER_BYTES as u64) {
        return None;
    }
    let bytes = response.bytes().await.ok().filter(|b| b.len() <= MAX_COVER_BYTES)?;
    let kind = match bytes.get(..4)? {
        [0xFF, 0xD8, ..] => "jpeg",
        [0x89, b'P', b'N', b'G'] => "png",
        _ => return None,
    };
    Some(format!("data:image/{kind};base64,{}", BASE64_STANDARD.encode(&bytes)))
}

// ——— Commands ———

/// Goes up with every listen and every stop, which ends the one before.
static CURRENT: AtomicU32 = AtomicU32::new(0);

/// Stops the recording however the listening ends.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

async fn identify(source: Source, current: impl Fn() -> bool, level: impl Fn(f32)) -> Result<Outcome, String> {
    let client = client()?;
    let heard = Arc::new(Mutex::new(Heard::default()));
    let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
    {
        let (heard, stop) = (heard.clone(), stop.0.clone());
        with_com(move || record(&source, &heard, &stop));
    }
    let started = Instant::now();
    let mut tries = TRIES.into_iter().peekable();
    while let Some(needed) = tries.peek().copied() {
        tokio::time::sleep(Duration::from_millis(80)).await;
        if !current() {
            return Ok(Outcome::Stopped);
        }
        let (loudest, enough, count) = {
            let mut heard = heard.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(error) = heard.error.take() {
                return Err(error);
            }
            let enough = (heard.samples.len() >= needed).then(|| heard.samples[..needed].to_vec());
            (std::mem::take(&mut heard.level), enough, heard.samples.len())
        };
        level(loudest);
        if let Some(samples) = enough {
            tries.next();
            let found = look_up(&client, &samples).await?;
            if !current() {
                return Ok(Outcome::Stopped);
            }
            if let Some(song) = found {
                return Ok(Outcome::Match { song });
            }
        } else if count == 0 && started.elapsed() > SOUND_TIMEOUT {
            return Ok(Outcome::Silent);
        } else if started.elapsed() > LISTEN_TIMEOUT {
            break;
        }
    }
    Ok(Outcome::Unknown)
}

#[tauri::command]
pub async fn song_apps() -> Vec<SongApp> {
    tauri::async_runtime::spawn_blocking(|| with_com(list_apps).join().unwrap_or_default()).await.unwrap_or_default()
}

#[tauri::command]
pub async fn song_identify(app: AppHandle, source: String, exe: Option<String>) -> Result<Outcome, String> {
    let source = match (source.as_str(), exe) {
        ("app", Some(exe)) if !exe.is_empty() => Source::App(exe),
        ("app", _) => return Err("Choose an app first.".to_string()),
        ("pc", _) => Source::Pc,
        ("mic", _) => Source::Mic,
        _ => return Err("Couldn't start listening.".to_string()),
    };
    let run = CURRENT.fetch_add(1, Ordering::SeqCst) + 1;
    identify(
        source,
        || CURRENT.load(Ordering::SeqCst) == run,
        |level| {
            let _ = app.emit("song-level", level);
        },
    )
    .await
}

#[tauri::command]
pub fn song_stop() {
    CURRENT.fetch_add(1, Ordering::SeqCst);
}

/// Opens a found song's page. Only Shazam's pages are allowed, so the page
/// can't be used to open arbitrary links.
#[tauri::command]
pub fn song_open(url: String) -> Result<(), String> {
    if !url.starts_with(SONG_PAGE_PREFIX) || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("That link can't be opened.".to_string());
    }
    open_in_browser(&url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_belong_to_the_app_that_started_them() {
        let process = |parent, exe: &str| Process { parent, exe: exe.to_string() };
        let all = HashMap::from([
            (1, process(0, "explorer.exe")),
            (10, process(1, "chrome.exe")),
            (11, process(10, "Chrome.exe")),
            (12, process(11, "chrome.exe")),
            (20, process(1, "app.exe")),
            (21, process(20, "msedgewebview2.exe")),
            (22, process(21, "msedgewebview2.exe")),
            (30, process(30, "loop.exe")),
            (40, process(999, "orphan.exe")),
        ]);
        assert_eq!(app_root(&all, 12), 10);
        assert_eq!(app_root(&all, 10), 10);
        assert_eq!(app_root(&all, 22), 20);
        assert_eq!(app_root(&all, 30), 30);
        assert_eq!(app_root(&all, 40), 40);
        assert_eq!(app_root(&all, 777), 777);
    }

    #[test]
    fn downsampling_keeps_music_and_drops_what_doesnt_fit() {
        let level_of = |hz: f32| {
            let tone: Vec<f32> = (0..CAPTURE_RATE).map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / CAPTURE_RATE as f32).sin()).collect();
            let (mut whole, mut parts) = (Vec::new(), Vec::new());
            Downsampler::new().push(&tone, &mut whole);
            let mut down = Downsampler::new();
            tone.chunks(961).for_each(|chunk| down.push(chunk, &mut parts));
            assert_eq!(whole, parts, "the packet size doesn't matter");
            assert_eq!(whole.len(), SAMPLE_RATE);
            whole[100..].iter().fold(0f32, |max, s| max.max(s.abs()))
        };
        assert!(level_of(1000.0) > 0.98);
        assert!(level_of(5000.0) > 0.95);
        assert!(level_of(11000.0) < 0.01);
    }

    #[test]
    fn replies() {
        let reply = json!({ "track": {
            "title": "Song", "subtitle": "Artist", "url": "https://www.shazam.com/track/1/song",
            "images": { "coverart": "https://is1-ssl.mzstatic.com/a.jpg" },
            "sections": [{ "type": "SONG", "metadata": [{ "title": "Album", "text": "LP" }, { "title": "Released", "text": "2019" }] }, { "type": "LYRICS" }],
        }});
        let (song, cover) = parse_reply(&reply).unwrap();
        assert_eq!((song.title.as_str(), song.artist.as_str()), ("Song", "Artist"));
        assert_eq!((song.album.as_deref(), song.year.as_deref()), (Some("LP"), Some("2019")));
        assert!(song.url.is_some() && cover.is_some());
        assert_eq!(parse_reply(&json!({ "matches": [] })), None);
        let (song, _) = parse_reply(&json!({ "track": { "title": "x", "url": "https://example.com/" } })).unwrap();
        assert_eq!(song.url, None);
    }

    #[test]
    fn only_known_addresses_are_used() {
        assert!(is_cover_url("https://is1-ssl.mzstatic.com/image/a.jpg"));
        assert!(!is_cover_url("http://is1-ssl.mzstatic.com/image/a.jpg"));
        assert!(!is_cover_url("https://mzstatic.com.example.com/a.jpg"));
        assert!(song_open("https://example.com/".into()).is_err());
        assert!(song_open("https://www.shazam.com/track/1 x".into()).is_err());
    }

    /// Listens to this PC and looks up what's playing, so it's only run by
    /// hand: SONG_SOURCE=chrome.exe (or pc, mic) cargo test live_song -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_song() {
        println!("{:#?}", with_com(list_apps).join().unwrap());
        let source = match std::env::var("SONG_SOURCE").as_deref() {
            Err(_) | Ok("pc") => Source::Pc,
            Ok("mic") => Source::Mic,
            Ok(exe) => Source::App(exe.to_string()),
        };
        let started = Instant::now();
        let mut result = tauri::async_runtime::block_on(identify(source.clone(), || true, |_| {}));
        if let Ok(Outcome::Match { song }) = &mut result {
            song.cover = song.cover.take().map(|c| format!("{} characters", c.len()));
        }
        println!("{source:?} after {:?}: {result:#?}", started.elapsed());
    }
}
