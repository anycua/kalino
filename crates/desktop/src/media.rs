//! Native Windows media session control (GSMTC) and Core Audio volume/mute control.
//!
//! Pure session-selection and state-verification helpers live outside `#[cfg(windows)]` so they are
//! unit-testable on every platform without GUI or active media players. On Windows, GSMTC and Core
//! Audio are invoked directly via standard WinRT/COM ABIs without spawning external processes or
//! adding extra Cargo dependencies.

use std::time::Duration;

/// Mirrors `Windows.Media.Control.GlobalSystemMediaTransportControlsSessionPlaybackStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackStatus {
    Closed,
    Opened,
    Changing,
    Stopped,
    Playing,
    Paused,
    Unknown,
}

impl PlaybackStatus {
    pub fn from_raw(raw: i32) -> Self {
        match raw {
            0 => Self::Closed,
            1 => Self::Opened,
            2 => Self::Changing,
            3 => Self::Stopped,
            4 => Self::Playing,
            5 => Self::Paused,
            _ => Self::Unknown,
        }
    }
}

/// Snapshot of a single GSMTC media session used for deterministic selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub index: usize,
    pub source_app: String,
    pub title: String,
    pub artist: String,
    pub status: PlaybackStatus,
    pub is_current: bool,
    pub can_pause: bool,
    pub can_play: bool,
    pub can_toggle: bool,
    pub can_next: bool,
    pub can_prev: bool,
}

impl SessionInfo {
    /// Human-friendly label for user feedback: media title if known, else cleaned app name.
    pub fn display_name(&self) -> String {
        let title = self.title.trim();
        if !title.is_empty() {
            return truncate_chars(title, 28);
        }
        friendly_app_name(&self.source_app)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaIntent {
    Pause,
    Resume,
    TogglePlayPause,
    Next,
    Prev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeIntent {
    Mute,
    Unmute,
    ToggleMute,
    StepUp,
    StepDown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionSelection {
    Selected(usize),
    NoMatch(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlOutcome {
    Done {
        reply: String,
        detail: String,
        elapsed_ms: u64,
    },
    Fallback {
        reason: String,
    },
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Normalizes a Windows executable path or UWP AUMID to a lowercase token for matching.
pub fn normalize_app_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed);
    let base = base.split('!').next().unwrap_or(base);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// Produces a concise display name from a GSMTC `SourceAppUserModelId`.
pub fn friendly_app_name(source_app: &str) -> String {
    let tok = normalize_app_token(source_app);
    if tok.is_empty() {
        return "媒体".into();
    }
    if tok.contains("msedge") || tok.contains("edge") {
        return "Edge".into();
    }
    if tok.contains("chrome") {
        return "Chrome".into();
    }
    if tok.contains("firefox") {
        return "Firefox".into();
    }
    if tok.contains("brave") {
        return "Brave".into();
    }
    if tok.contains("spotify") {
        return "Spotify".into();
    }
    if tok.contains("cloudmusic") || tok.contains("netease") {
        return "网易云音乐".into();
    }
    if tok.contains("qqmusic") {
        return "QQ音乐".into();
    }
    if tok.contains("kugou") {
        return "酷狗音乐".into();
    }
    if tok.contains("bilibili") {
        return "哔哩哔哩".into();
    }
    if tok.contains("potplayer") {
        return "PotPlayer".into();
    }
    if tok.contains("vlc") {
        return "VLC".into();
    }
    if tok.contains("foobar") {
        return "foobar2000".into();
    }
    if tok.contains("music.ui") || tok.contains("zunemusic") || tok.contains("mediaplayer") {
        return "媒体播放器".into();
    }
    let clean = tok.split('_').next().unwrap_or(&tok);
    truncate_chars(clean, 24)
}

fn canonical_family(token: &str) -> Option<&'static str> {
    if token.is_empty() {
        return None;
    }
    if token.contains("msedge") || token == "edge" || token.contains("microsoftedge") {
        return Some("edge");
    }
    if token.contains("chrome") {
        return Some("chrome");
    }
    if token.contains("firefox") {
        return Some("firefox");
    }
    if token.contains("brave") {
        return Some("brave");
    }
    if token.contains("opera") {
        return Some("opera");
    }
    if token.contains("vivaldi") {
        return Some("vivaldi");
    }
    if token.contains("spotify") {
        return Some("spotify");
    }
    if token.contains("cloudmusic") || token.contains("netease") {
        return Some("cloudmusic");
    }
    if token.contains("qqmusic") {
        return Some("qqmusic");
    }
    if token.contains("potplayer") {
        return Some("potplayer");
    }
    if token.contains("vlc") {
        return Some("vlc");
    }
    if token.contains("bilibili") {
        return Some("bilibili");
    }
    if token.contains("mpv") {
        return Some("mpv");
    }
    if token.contains("weixin") || token.contains("wechat") {
        return Some("wechat");
    }
    if token.contains("douyin") {
        return Some("douyin");
    }
    None
}

/// Checks whether a GSMTC `SourceAppUserModelId` corresponds to the current foreground process/app.
pub fn matches_foreground(source_app: &str, foreground_process: &str) -> bool {
    let s = normalize_app_token(source_app);
    let f = normalize_app_token(foreground_process);
    if s.is_empty() || f.is_empty() {
        return false;
    }
    if s == f {
        return true;
    }
    if let (Some(sf), Some(ff)) = (canonical_family(&s), canonical_family(&f)) {
        return sf == ff;
    }
    // Handle UWP AUMIDs such as `SpotifyAB.SpotifyMusic_zpdnekdrzrea0` vs `Spotify`.
    let s_head = s.split('_').next().unwrap_or(&s);
    let f_head = f.split('_').next().unwrap_or(&f);
    if s_head.len() >= 3 && f_head.len() >= 3 && (s_head.contains(f_head) || f_head.contains(s_head)) {
        return true;
    }
    false
}

/// Deterministically selects the target GSMTC session according to intent, real playback state,
/// and foreground process context. Never blindly picks session 0.
pub fn select_session(
    intent: MediaIntent,
    sessions: &[SessionInfo],
    foreground_process: Option<&str>,
) -> SessionSelection {
    if sessions.is_empty() {
        return SessionSelection::NoMatch("no_sessions");
    }
    let fg = foreground_process.map(str::trim).filter(|s| !s.is_empty());
    let is_fg = |s: &SessionInfo| fg.is_some_and(|p| matches_foreground(&s.source_app, p));

    match intent {
        MediaIntent::Pause => {
            // Only pause sessions that are genuinely Playing right now.
            let mut candidates: Vec<(usize, (u8, u8, usize))> = sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| s.status == PlaybackStatus::Playing && (s.can_pause || s.can_toggle))
                .map(|(i, s)| {
                    let fg_rank = if is_fg(s) { 0 } else { 1 };
                    let cur_rank = if s.is_current { 0 } else { 1 };
                    (i, (fg_rank, cur_rank, i))
                })
                .collect();
            candidates.sort_by_key(|(_, key)| *key);
            candidates
                .first()
                .map(|(i, _)| SessionSelection::Selected(*i))
                .unwrap_or(SessionSelection::NoMatch("no_playing_session"))
        }
        MediaIntent::Resume => {
            // Only resume sessions that are currently Paused / Stopped / Opened (never blindly toggle Playing).
            let mut candidates: Vec<(usize, (u8, u8, u8, usize))> = sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    matches!(
                        s.status,
                        PlaybackStatus::Paused | PlaybackStatus::Stopped | PlaybackStatus::Opened
                    ) && (s.can_play || s.can_toggle)
                })
                .map(|(i, s)| {
                    let status_rank = if s.status == PlaybackStatus::Paused { 0 } else { 1 };
                    let fg_rank = if is_fg(s) { 0 } else { 1 };
                    let cur_rank = if s.is_current { 0 } else { 1 };
                    (i, (status_rank, fg_rank, cur_rank, i))
                })
                .collect();
            candidates.sort_by_key(|(_, key)| *key);
            candidates
                .first()
                .map(|(i, _)| SessionSelection::Selected(*i))
                .unwrap_or(SessionSelection::NoMatch("no_paused_session"))
        }
        MediaIntent::TogglePlayPause => {
            let mut candidates: Vec<(usize, (u8, u8, u8, usize))> = sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    matches!(s.status, PlaybackStatus::Playing | PlaybackStatus::Paused)
                        && (s.can_toggle || s.can_pause || s.can_play)
                })
                .map(|(i, s)| {
                    let fg_rank = if is_fg(s) { 0 } else { 1 };
                    let status_rank = if s.status == PlaybackStatus::Playing { 0 } else { 1 };
                    let cur_rank = if s.is_current { 0 } else { 1 };
                    (i, (fg_rank, status_rank, cur_rank, i))
                })
                .collect();
            candidates.sort_by_key(|(_, key)| *key);
            candidates
                .first()
                .map(|(i, _)| SessionSelection::Selected(*i))
                .unwrap_or(SessionSelection::NoMatch("no_controllable_session"))
        }
        MediaIntent::Next | MediaIntent::Prev => {
            let can_skip = |s: &SessionInfo| match intent {
                MediaIntent::Next => s.can_next,
                MediaIntent::Prev => s.can_prev,
                _ => false,
            };
            let mut candidates: Vec<(usize, (u8, u8, u8, usize))> = sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| s.status != PlaybackStatus::Closed && can_skip(s))
                .map(|(i, s)| {
                    let status_rank = match s.status {
                        PlaybackStatus::Playing => 0,
                        PlaybackStatus::Paused => 1,
                        _ => 2,
                    };
                    let fg_rank = if is_fg(s) { 0 } else { 1 };
                    let cur_rank = if s.is_current { 0 } else { 1 };
                    (i, (status_rank, fg_rank, cur_rank, i))
                })
                .collect();
            candidates.sort_by_key(|(_, key)| *key);
            candidates
                .first()
                .map(|(i, _)| SessionSelection::Selected(*i))
                .unwrap_or(SessionSelection::NoMatch("no_skip_session"))
        }
    }
}

/// Verifies whether the observed playback state transition confirms the requested media intent.
pub fn verify_media_transition(
    intent: MediaIntent,
    before: PlaybackStatus,
    after: PlaybackStatus,
    title_before: &str,
    title_after: &str,
) -> bool {
    match intent {
        MediaIntent::Pause => matches!(after, PlaybackStatus::Paused | PlaybackStatus::Stopped),
        MediaIntent::Resume => after == PlaybackStatus::Playing,
        MediaIntent::TogglePlayPause => {
            if before == PlaybackStatus::Playing {
                matches!(after, PlaybackStatus::Paused | PlaybackStatus::Stopped)
            } else {
                after == PlaybackStatus::Playing
            }
        }
        MediaIntent::Next | MediaIntent::Prev => {
            let title_changed = !title_before.trim().is_empty()
                && !title_after.trim().is_empty()
                && title_before.trim() != title_after.trim();
            title_changed || after == PlaybackStatus::Changing
        }
    }
}

/// Formats the concise user-facing reply after verified media control.
pub fn format_media_reply(intent: MediaIntent, label: &str, after: PlaybackStatus) -> String {
    let target = if label.trim().is_empty() { "媒体" } else { label.trim() };
    match intent {
        MediaIntent::Pause => format!("已暂停 {target}"),
        MediaIntent::Resume => format!("已继续播放 {target}"),
        MediaIntent::TogglePlayPause => {
            if matches!(after, PlaybackStatus::Paused | PlaybackStatus::Stopped) {
                format!("已暂停 {target}")
            } else {
                format!("已继续播放 {target}")
            }
        }
        MediaIntent::Next => format!("已切到下一首：{target}"),
        MediaIntent::Prev => format!("已切到上一首：{target}"),
    }
}

/// Returns the current foreground process filename on Windows (e.g. `msedge.exe`), if available.
pub fn foreground_process_name() -> Option<String> {
    #[cfg(windows)]
    {
        win::foreground_process_name()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Executes a media command via native Windows GSMTC with real `PlaybackStatus` verification.
pub fn execute_media(intent: MediaIntent, foreground_hint: Option<&str>) -> ControlOutcome {
    #[cfg(windows)]
    {
        win::execute_media(intent, foreground_hint, Duration::from_millis(380))
    }
    #[cfg(not(windows))]
    {
        let _ = (intent, foreground_hint);
        ControlOutcome::Fallback {
            reason: "unsupported_platform".into(),
        }
    }
}

/// Executes a volume/mute command via native Windows Core Audio (`IAudioEndpointVolume`)
/// with real state read-back verification.
pub fn execute_volume(intent: VolumeIntent) -> ControlOutcome {
    #[cfg(windows)]
    {
        win::execute_volume(intent)
    }
    #[cfg(not(windows))]
    {
        let _ = intent;
        ControlOutcome::Fallback {
            reason: "unsupported_platform".into(),
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    type HResult = i32;
    type HString = *mut c_void;

    const S_OK: HResult = 0;
    const S_FALSE: HResult = 1;
    const RPC_E_CHANGED_MODE: HResult = 0x80010106u32 as i32;
    const RO_INIT_MULTITHREADED: u32 = 1;
    const COINIT_MULTITHREADED: u32 = 0;
    const CLSCTX_ALL: u32 = 23;
    const E_RENDER: i32 = 0;
    const E_CONSOLE: i32 = 0;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    impl Guid {
        const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
            Self { data1, data2, data3, data4 }
        }
    }

    const IID_IUNKNOWN: Guid =
        Guid::new(0x00000000, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
    const IID_IASYNC_INFO: Guid =
        Guid::new(0x00000036, 0x0000, 0x0000, [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
    const IID_SESSION_MANAGER_STATICS: Guid =
        Guid::new(0x2050c4ee, 0x11a0, 0x57de, [0xae, 0xd7, 0xc9, 0x7c, 0x70, 0x33, 0x82, 0x45]);

    const CLSID_MM_DEVICE_ENUMERATOR: Guid =
        Guid::new(0xBCDE0395, 0xE52F, 0x467C, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
    const IID_IMM_DEVICE_ENUMERATOR: Guid =
        Guid::new(0xA95664D2, 0x9614, 0x4F35, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
    const IID_IAUDIO_ENDPOINT_VOLUME: Guid =
        Guid::new(0x5CDF2C82, 0x841E, 0x4546, [0x97, 0x22, 0x0C, 0xF7, 0x40, 0x78, 0x22, 0x9A]);

    #[link(name = "runtimeobject")]
    extern "system" {
        fn RoInitialize(init_type: u32) -> HResult;
        fn RoUninitialize();
        fn RoGetActivationFactory(
            activatable_class_id: HString,
            iid: *const Guid,
            factory: *mut *mut c_void,
        ) -> HResult;
        fn WindowsCreateString(
            source_string: *const u16,
            length: u32,
            string: *mut HString,
        ) -> HResult;
        fn WindowsDeleteString(string: HString) -> HResult;
        fn WindowsGetStringRawBuffer(string: HString, length: *mut u32) -> *const u16;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HResult;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            outer: *mut c_void,
            cls_ctx: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> HResult;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[inline]
    fn succeeded(hr: HResult) -> bool {
        hr >= 0
    }

    /// Minimal RAII COM pointer wrapper that invokes `IUnknown::Release` on drop.
    struct ComPtr(*mut c_void);

    impl ComPtr {
        fn new(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        #[inline]
        fn raw(&self) -> *mut c_void {
            self.0
        }

        #[inline]
        unsafe fn vtbl(&self) -> *const *const c_void {
            *(self.0 as *const *const *const c_void)
        }

        unsafe fn query_interface(&self, iid: &Guid) -> Result<ComPtr, HResult> {
            let f: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult =
                std::mem::transmute(*self.vtbl().add(0));
            let mut out = ptr::null_mut();
            let hr = f(self.0, iid, &mut out);
            if succeeded(hr) {
                ComPtr::new(out).ok_or(-1)
            } else {
                Err(hr)
            }
        }

        unsafe fn unknown_identity(&self) -> usize {
            self.query_interface(&IID_IUNKNOWN)
                .map(|p| p.raw() as usize)
                .unwrap_or(self.0 as usize)
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let vtbl = *(self.0 as *const *const *const c_void);
                    let release: extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(*vtbl.add(2));
                    release(self.0);
                }
            }
        }
    }

    struct OwnedHString(HString);

    impl OwnedHString {
        fn from_str(s: &str) -> Result<Self, HResult> {
            let wide: Vec<u16> = s.encode_utf16().collect();
            let mut hs = ptr::null_mut();
            let hr = unsafe { WindowsCreateString(wide.as_ptr(), wide.len() as u32, &mut hs) };
            if succeeded(hr) {
                Ok(Self(hs))
            } else {
                Err(hr)
            }
        }

        fn as_raw(&self) -> HString {
            self.0
        }
    }

    impl Drop for OwnedHString {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WindowsDeleteString(self.0);
                }
            }
        }
    }

    unsafe fn hstring_to_string_and_delete(hs: HString) -> String {
        if hs.is_null() {
            return String::new();
        }
        let mut len: u32 = 0;
        let ptr = WindowsGetStringRawBuffer(hs, &mut len);
        let out = if !ptr.is_null() && len > 0 {
            let slice = std::slice::from_raw_parts(ptr, len as usize);
            String::from_utf16_lossy(slice)
        } else {
            String::new()
        };
        let _ = WindowsDeleteString(hs);
        out
    }

    struct RoGuard(bool);
    impl RoGuard {
        fn init_mta() -> Result<Self, HResult> {
            let hr = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                Err(hr)
            }
        }
    }
    impl Drop for RoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize() };
            }
        }
    }

    struct CoGuard(bool);
    impl CoGuard {
        fn init_mta() -> Result<Self, HResult> {
            let hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                Err(hr)
            }
        }
    }
    impl Drop for CoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    pub fn foreground_process_name() -> Option<String> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd == 0 {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return None;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(handle);
            if ok == 0 || len == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit(['\\', '/']).next().map(str::to_string)
        }
    }

    struct AsyncInfo(ComPtr);

    impl Drop for AsyncInfo {
        fn drop(&mut self) {
            unsafe {
                let close: extern "system" fn(*mut c_void) -> HResult =
                    std::mem::transmute(*self.0.vtbl().add(10));
                let _ = close(self.0.raw());
            }
        }
    }

    // Keep IAsyncInfo alive until the typed GetResults has finished.
    unsafe fn await_completion(op: &ComPtr, timeout: Duration) -> Result<AsyncInfo, String> {
        let info = op
            .query_interface(&IID_IASYNC_INFO)
            .map_err(|hr| format!("qi_iasyncinfo_0x{:08x}", hr as u32))?;
        let get_status: extern "system" fn(*mut c_void, *mut i32) -> HResult =
            std::mem::transmute(*info.vtbl().add(7));
        let get_error: extern "system" fn(*mut c_void, *mut HResult) -> HResult =
            std::mem::transmute(*info.vtbl().add(8));
        let guard = AsyncInfo(info);
        let info = &guard.0;

        let deadline = Instant::now() + timeout;
        let final_status = loop {
            let mut status: i32 = 0;
            let hr = get_status(info.raw(), &mut status);
            if !succeeded(hr) {
                return Err(format!("async_status_hr_0x{:08x}", hr as u32));
            }
            if status != 0 {
                break status;
            }
            if Instant::now() >= deadline {
                let cancel: extern "system" fn(*mut c_void) -> HResult =
                    std::mem::transmute(*info.vtbl().add(9));
                let _ = cancel(info.raw());
                return Err("async_timeout".into());
            }
            thread::sleep(Duration::from_millis(5));
        };

        if final_status != 1 {
            let mut err_hr: HResult = 0;
            let _ = get_error(info.raw(), &mut err_hr);
            return Err(format!("async_failed_status_{final_status}_0x{:08x}", err_hr as u32));
        }
        Ok(guard)
    }

    unsafe fn await_async_ptr(op: &ComPtr, timeout: Duration) -> Result<Option<ComPtr>, String> {
        let _info = await_completion(op, timeout)?;
        let get_results: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            std::mem::transmute(*op.vtbl().add(8));
        let mut out = ptr::null_mut();
        let hr = get_results(op.raw(), &mut out);
        if !succeeded(hr) {
            return Err(format!("async_get_results_0x{:08x}", hr as u32));
        }
        Ok(ComPtr::new(out))
    }

    /// Waits on a WinRT `IAsyncOperation<bool>` up to `timeout`.
    unsafe fn await_async_bool(op: &ComPtr, timeout: Duration) -> Result<bool, String> {
        let _info = await_completion(op, timeout)?;
        let get_results: extern "system" fn(*mut c_void, *mut u8) -> HResult =
            std::mem::transmute(*op.vtbl().add(8));
        let mut val: u8 = 0;
        let hr = get_results(op.raw(), &mut val);
        if !succeeded(hr) {
            return Err(format!("async_get_results_0x{:08x}", hr as u32));
        }
        Ok(val != 0)
    }

    unsafe fn read_session_playback(session: &ComPtr) -> (PlaybackStatus, bool, bool, bool, bool, bool) {
        let get_playback_info: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            std::mem::transmute(*session.vtbl().add(9));
        let mut info_raw = ptr::null_mut();
        if !succeeded(get_playback_info(session.raw(), &mut info_raw)) {
            return (PlaybackStatus::Unknown, false, false, false, false, false);
        }
        let Some(info) = ComPtr::new(info_raw) else {
            return (PlaybackStatus::Unknown, false, false, false, false, false);
        };

        let get_status: extern "system" fn(*mut c_void, *mut i32) -> HResult =
            std::mem::transmute(*info.vtbl().add(7));
        let mut raw_status: i32 = -1;
        let status = if succeeded(get_status(info.raw(), &mut raw_status)) {
            PlaybackStatus::from_raw(raw_status)
        } else {
            PlaybackStatus::Unknown
        };

        let get_controls: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            std::mem::transmute(*info.vtbl().add(6));
        let mut ctrls_raw = ptr::null_mut();
        let (mut can_play, mut can_pause, mut can_toggle, mut can_next, mut can_prev) =
            (true, true, true, true, true);
        if succeeded(get_controls(info.raw(), &mut ctrls_raw)) {
            if let Some(ctrls) = ComPtr::new(ctrls_raw) {
                let flag = |slot: usize| -> bool {
                    let f: extern "system" fn(*mut c_void, *mut u8) -> HResult =
                        std::mem::transmute(*ctrls.vtbl().add(slot));
                    let mut v: u8 = 0;
                    succeeded(f(ctrls.raw(), &mut v)) && v != 0
                };
                can_play = flag(6);
                can_pause = flag(7);
                can_next = flag(12);
                can_prev = flag(13);
                can_toggle = flag(16);
            }
        }
        (status, can_pause, can_play, can_toggle, can_next, can_prev)
    }

    unsafe fn read_session_title_artist(session: &ComPtr, timeout: Duration) -> (String, String) {
        let try_get_props: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            std::mem::transmute(*session.vtbl().add(7));
        let mut op_raw = ptr::null_mut();
        if !succeeded(try_get_props(session.raw(), &mut op_raw)) {
            return (String::new(), String::new());
        }
        let Some(op) = ComPtr::new(op_raw) else {
            return (String::new(), String::new());
        };
        let Ok(Some(props)) = await_async_ptr(&op, timeout) else {
            return (String::new(), String::new());
        };

        let get_title: extern "system" fn(*mut c_void, *mut HString) -> HResult =
            std::mem::transmute(*props.vtbl().add(6));
        let mut title_hs = ptr::null_mut();
        let title = if succeeded(get_title(props.raw(), &mut title_hs)) {
            hstring_to_string_and_delete(title_hs)
        } else {
            String::new()
        };

        let get_artist: extern "system" fn(*mut c_void, *mut HString) -> HResult =
            std::mem::transmute(*props.vtbl().add(9));
        let mut artist_hs = ptr::null_mut();
        let artist = if succeeded(get_artist(props.raw(), &mut artist_hs)) {
            hstring_to_string_and_delete(artist_hs)
        } else {
            String::new()
        };
        (title, artist)
    }

    unsafe fn invoke_session_slot(session: &ComPtr, slot: usize, timeout: Duration) -> Result<bool, String> {
        let method: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            std::mem::transmute(*session.vtbl().add(slot));
        let mut op_raw = ptr::null_mut();
        let hr = method(session.raw(), &mut op_raw);
        if !succeeded(hr) {
            return Err(format!("session_slot_{slot}_hr_0x{:08x}", hr as u32));
        }
        let Some(op) = ComPtr::new(op_raw) else {
            return Err("null_async_op".into());
        };
        await_async_bool(&op, timeout)
    }

    pub fn execute_media(
        intent: MediaIntent,
        foreground_hint: Option<&str>,
        verify_budget: Duration,
    ) -> ControlOutcome {
        let fg = foreground_process_name().or_else(|| foreground_hint.map(str::to_string));
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let spawned = thread::Builder::new()
            .name("skyvox-gsmtc".into())
            .spawn(move || {
                let res = execute_media_in_mta(intent, fg.as_deref(), verify_budget, started);
                let _ = tx.send(res);
            });
        if spawned.is_err() {
            return ControlOutcome::Fallback {
                reason: "gsmtc_thread_spawn_failed".into(),
            };
        }
        match rx.recv_timeout(Duration::from_millis(1600)) {
            Ok(outcome) => outcome,
            Err(_) => ControlOutcome::Fallback {
                reason: "gsmtc_timeout".into(),
            },
        }
    }

    fn execute_media_in_mta(
        intent: MediaIntent,
        foreground_process: Option<&str>,
        verify_budget: Duration,
        started: Instant,
    ) -> ControlOutcome {
        let _ro = match RoGuard::init_mta() {
            Ok(g) => g,
            Err(hr) => {
                return ControlOutcome::Fallback {
                    reason: format!("ro_init_0x{:08x}", hr as u32),
                };
            }
        };

        unsafe {
            let class_name = match OwnedHString::from_str(
                "Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager",
            ) {
                Ok(s) => s,
                Err(hr) => {
                    return ControlOutcome::Fallback {
                        reason: format!("hstring_0x{:08x}", hr as u32),
                    };
                }
            };
            let mut factory_raw = ptr::null_mut();
            let hr = RoGetActivationFactory(
                class_name.as_raw(),
                &IID_SESSION_MANAGER_STATICS,
                &mut factory_raw,
            );
            let Some(factory) = ComPtr::new(factory_raw).filter(|_| succeeded(hr)) else {
                return ControlOutcome::Fallback {
                    reason: format!("gsmtc_factory_0x{:08x}", hr as u32),
                };
            };

            // RequestAsync (slot 6)
            let request_async: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
                std::mem::transmute(*factory.vtbl().add(6));
            let mut op_raw = ptr::null_mut();
            let hr = request_async(factory.raw(), &mut op_raw);
            let Some(op) = ComPtr::new(op_raw).filter(|_| succeeded(hr)) else {
                return ControlOutcome::Fallback {
                    reason: format!("gsmtc_request_async_0x{:08x}", hr as u32),
                };
            };
            let manager = match await_async_ptr(&op, Duration::from_millis(700)) {
                Ok(Some(m)) => m,
                Ok(None) => {
                    return ControlOutcome::Fallback {
                        reason: "gsmtc_manager_null".into(),
                    };
                }
                Err(why) => return ControlOutcome::Fallback { reason: why },
            };

            // Identify current session (slot 6: GetCurrentSession)
            let get_current: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
                std::mem::transmute(*manager.vtbl().add(6));
            let mut cur_raw = ptr::null_mut();
            let cur_id = if succeeded(get_current(manager.raw(), &mut cur_raw)) {
                ComPtr::new(cur_raw).map(|c| c.unknown_identity())
            } else {
                None
            };

            // Enumerate all active sessions (slot 7: GetSessions)
            let get_sessions: extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
                std::mem::transmute(*manager.vtbl().add(7));
            let mut vec_raw = ptr::null_mut();
            let hr = get_sessions(manager.raw(), &mut vec_raw);
            let Some(vec_view) = ComPtr::new(vec_raw).filter(|_| succeeded(hr)) else {
                return ControlOutcome::Fallback {
                    reason: format!("gsmtc_get_sessions_0x{:08x}", hr as u32),
                };
            };

            let get_size: extern "system" fn(*mut c_void, *mut u32) -> HResult =
                std::mem::transmute(*vec_view.vtbl().add(7));
            let get_at: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult =
                std::mem::transmute(*vec_view.vtbl().add(6));
            let mut count: u32 = 0;
            if !succeeded(get_size(vec_view.raw(), &mut count)) || count == 0 {
                return ControlOutcome::Fallback {
                    reason: "no_sessions".into(),
                };
            }

            let mut handles: Vec<ComPtr> = Vec::with_capacity(count as usize);
            let mut infos: Vec<SessionInfo> = Vec::with_capacity(count as usize);
            for i in 0..count {
                let mut sess_raw = ptr::null_mut();
                if !succeeded(get_at(vec_view.raw(), i, &mut sess_raw)) {
                    continue;
                }
                let Some(sess) = ComPtr::new(sess_raw) else {
                    continue;
                };
                let get_app: extern "system" fn(*mut c_void, *mut HString) -> HResult =
                    std::mem::transmute(*sess.vtbl().add(6));
                let mut app_hs = ptr::null_mut();
                let source_app = if succeeded(get_app(sess.raw(), &mut app_hs)) {
                    hstring_to_string_and_delete(app_hs)
                } else {
                    String::new()
                };
                let (status, can_pause, can_play, can_toggle, can_next, can_prev) =
                    read_session_playback(&sess);
                let is_current = cur_id.is_some_and(|cid| sess.unknown_identity() == cid);
                let idx = handles.len();
                infos.push(SessionInfo {
                    index: idx,
                    source_app,
                    title: String::new(),
                    artist: String::new(),
                    status,
                    is_current,
                    can_pause,
                    can_play,
                    can_toggle,
                    can_next,
                    can_prev,
                });
                handles.push(sess);
            }

            let selected_idx = match select_session(intent, &infos, foreground_process) {
                SessionSelection::Selected(i) => i,
                SessionSelection::NoMatch(reason) => {
                    return ControlOutcome::Fallback {
                        reason: reason.into(),
                    };
                }
            };

            let target = &handles[selected_idx];
            let mut target_info = infos.swap_remove(selected_idx);
            let before_status = target_info.status;

            // Fetch media title only for the chosen session to keep latency minimal.
            let (title_before, artist_before) =
                read_session_title_artist(target, Duration::from_millis(120));
            target_info.artist = artist_before;

            let slot = match intent {
                MediaIntent::Pause => {
                    if target_info.can_pause { 11 } else { 20 }
                }
                MediaIntent::Resume => {
                    if target_info.can_play { 10 } else { 20 }
                }
                MediaIntent::TogglePlayPause => 20,
                MediaIntent::Next => 16,
                MediaIntent::Prev => 17,
            };

            let accepted = match invoke_session_slot(target, slot, Duration::from_millis(500)) {
                Ok(v) => v,
                Err(why) => return ControlOutcome::Fallback { reason: why },
            };
            if !accepted && matches!(intent, MediaIntent::Next | MediaIntent::Prev) {
                return ControlOutcome::Fallback {
                    reason: "skip_rejected".into(),
                };
            }

            // Poll real PlaybackStatus (and title for next/prev) up to verify_budget.
            let poll_deadline = Instant::now() + verify_budget;
            let mut after_status = read_session_playback(target).0;
            let mut title_after = String::new();
            let mut verified = verify_media_transition(
                intent,
                before_status,
                after_status,
                &title_before,
                &title_before,
            );
            while !verified && Instant::now() < poll_deadline {
                thread::sleep(Duration::from_millis(25));
                after_status = read_session_playback(target).0;
                if matches!(intent, MediaIntent::Next | MediaIntent::Prev) {
                    let (t, _) = read_session_title_artist(target, Duration::from_millis(60));
                    if !t.is_empty() {
                        title_after = t;
                    }
                }
                verified = verify_media_transition(
                    intent,
                    before_status,
                    after_status,
                    &title_before,
                    &title_after,
                );
            }

            // For Next/Prev, some players accept TrySkip*Async without immediately pushing new
            // metadata or Changing state; accept if GSMTC returned true and session stays active.
            if !verified
                && matches!(intent, MediaIntent::Next | MediaIntent::Prev)
                && accepted
                && after_status != PlaybackStatus::Closed
            {
                verified = true;
            }

            if !verified {
                return ControlOutcome::Fallback {
                    reason: format!(
                        "playback_status_unchanged({:?}->{:?})",
                        before_status, after_status
                    ),
                };
            }

            target_info.title = if title_after.is_empty() { title_before } else { title_after };
            let label = target_info.display_name();
            let reply = format_media_reply(intent, &label, after_status);
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let detail = format!(
                "gsmtc app={} status={:?}->{:?} ({}ms)",
                target_info.source_app, before_status, after_status, elapsed_ms
            );
            ControlOutcome::Done {
                reply,
                detail,
                elapsed_ms,
            }
        }
    }

    pub fn execute_volume(intent: VolumeIntent) -> ControlOutcome {
        let started = Instant::now();
        let _co = match CoGuard::init_mta() {
            Ok(g) => g,
            Err(hr) => {
                return ControlOutcome::Fallback {
                    reason: format!("co_init_0x{:08x}", hr as u32),
                };
            }
        };

        unsafe {
            let mut enum_raw = ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enum_raw,
            );
            let Some(enumerator) = ComPtr::new(enum_raw).filter(|_| succeeded(hr)) else {
                return ControlOutcome::Fallback {
                    reason: format!("mmdevice_enum_0x{:08x}", hr as u32),
                };
            };

            // IMMDeviceEnumerator::GetDefaultAudioEndpoint (slot 4)
            let get_default: extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> HResult =
                std::mem::transmute(*enumerator.vtbl().add(4));
            let mut dev_raw = ptr::null_mut();
            let hr = get_default(enumerator.raw(), E_RENDER, E_CONSOLE, &mut dev_raw);
            let Some(device) = ComPtr::new(dev_raw).filter(|_| succeeded(hr)) else {
                return ControlOutcome::Fallback {
                    reason: format!("default_audio_endpoint_0x{:08x}", hr as u32),
                };
            };

            // IMMDevice::Activate (slot 3)
            let activate: extern "system" fn(
                *mut c_void,
                *const Guid,
                u32,
                *mut c_void,
                *mut *mut c_void,
            ) -> HResult = std::mem::transmute(*device.vtbl().add(3));
            let mut vol_raw = ptr::null_mut();
            let hr = activate(
                device.raw(),
                &IID_IAUDIO_ENDPOINT_VOLUME,
                CLSCTX_ALL,
                ptr::null_mut(),
                &mut vol_raw,
            );
            let Some(vol) = ComPtr::new(vol_raw).filter(|_| succeeded(hr)) else {
                return ControlOutcome::Fallback {
                    reason: format!("activate_endpoint_volume_0x{:08x}", hr as u32),
                };
            };

            let set_scalar: extern "system" fn(*mut c_void, f32, *const Guid) -> HResult =
                std::mem::transmute(*vol.vtbl().add(7));
            let get_scalar: extern "system" fn(*mut c_void, *mut f32) -> HResult =
                std::mem::transmute(*vol.vtbl().add(9));
            let set_mute: extern "system" fn(*mut c_void, i32, *const Guid) -> HResult =
                std::mem::transmute(*vol.vtbl().add(14));
            let get_mute: extern "system" fn(*mut c_void, *mut i32) -> HResult =
                std::mem::transmute(*vol.vtbl().add(15));

            let mut muted_before: i32 = 0;
            let mut level_before: f32 = 0.0;
            if !succeeded(get_mute(vol.raw(), &mut muted_before))
                || !succeeded(get_scalar(vol.raw(), &mut level_before))
            {
                return ControlOutcome::Fallback {
                    reason: "volume_read_failed".into(),
                };
            }
            let was_muted = muted_before != 0;
            let pct_before = (level_before.clamp(0.0, 1.0) * 100.0).round() as u32;

            match intent {
                VolumeIntent::Mute => {
                    if was_muted {
                        let elapsed_ms = started.elapsed().as_millis() as u64;
                        return ControlOutcome::Done {
                            reply: "当前已是静音状态".into(),
                            detail: format!("core_audio mute=true (already, {elapsed_ms}ms)"),
                            elapsed_ms,
                        };
                    }
                    if !succeeded(set_mute(vol.raw(), 1, ptr::null())) {
                        return ControlOutcome::Fallback {
                            reason: "set_mute_failed".into(),
                        };
                    }
                    let mut muted_after: i32 = 0;
                    if !succeeded(get_mute(vol.raw(), &mut muted_after)) || muted_after == 0 {
                        return ControlOutcome::Fallback {
                            reason: "mute_verify_failed".into(),
                        };
                    }
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    ControlOutcome::Done {
                        reply: "已静音".into(),
                        detail: format!("core_audio mute=false->true ({elapsed_ms}ms)"),
                        elapsed_ms,
                    }
                }
                VolumeIntent::Unmute => {
                    if !was_muted {
                        let elapsed_ms = started.elapsed().as_millis() as u64;
                        return ControlOutcome::Done {
                            reply: format!("当前未静音（音量 {pct_before}%）"),
                            detail: format!("core_audio mute=false (already, vol={pct_before}%, {elapsed_ms}ms)"),
                            elapsed_ms,
                        };
                    }
                    if !succeeded(set_mute(vol.raw(), 0, ptr::null())) {
                        return ControlOutcome::Fallback {
                            reason: "set_unmute_failed".into(),
                        };
                    }
                    let mut muted_after: i32 = 1;
                    if !succeeded(get_mute(vol.raw(), &mut muted_after)) || muted_after != 0 {
                        return ControlOutcome::Fallback {
                            reason: "unmute_verify_failed".into(),
                        };
                    }
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    ControlOutcome::Done {
                        reply: format!("已取消静音（当前音量 {pct_before}%）"),
                        detail: format!("core_audio mute=true->false vol={pct_before}% ({elapsed_ms}ms)"),
                        elapsed_ms,
                    }
                }
                VolumeIntent::ToggleMute => {
                    let target_mute = if was_muted { 0 } else { 1 };
                    if !succeeded(set_mute(vol.raw(), target_mute, ptr::null())) {
                        return ControlOutcome::Fallback {
                            reason: "toggle_mute_failed".into(),
                        };
                    }
                    let mut muted_after: i32 = muted_before;
                    if !succeeded(get_mute(vol.raw(), &mut muted_after)) || muted_after != target_mute {
                        return ControlOutcome::Fallback {
                            reason: "toggle_mute_verify_failed".into(),
                        };
                    }
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    let reply = if muted_after != 0 {
                        "已静音".into()
                    } else {
                        format!("已取消静音（当前音量 {pct_before}%）")
                    };
                    ControlOutcome::Done {
                        reply,
                        detail: format!("core_audio mute={was_muted}->{} ({elapsed_ms}ms)", muted_after != 0),
                        elapsed_ms,
                    }
                }
                VolumeIntent::StepUp | VolumeIntent::StepDown => {
                    let up = matches!(intent, VolumeIntent::StepUp);
                    let delta = if up { 0.10f32 } else { -0.10f32 };
                    if up && was_muted {
                        let _ = set_mute(vol.raw(), 0, ptr::null());
                    }
                    let target = (level_before + delta).clamp(0.0, 1.0);
                    if (target - level_before).abs() < 0.005 && (!up || !was_muted) {
                        let elapsed_ms = started.elapsed().as_millis() as u64;
                        let reply = if up {
                            "音量已是最大（100%）".into()
                        } else {
                            "音量已是最小（0%）".into()
                        };
                        return ControlOutcome::Done {
                            reply,
                            detail: format!("core_audio vol={pct_before}% boundary ({elapsed_ms}ms)"),
                            elapsed_ms,
                        };
                    }
                    if !succeeded(set_scalar(vol.raw(), target, ptr::null())) {
                        return ControlOutcome::Fallback {
                            reason: "set_volume_failed".into(),
                        };
                    }
                    let mut level_after: f32 = level_before;
                    if !succeeded(get_scalar(vol.raw(), &mut level_after)) {
                        return ControlOutcome::Fallback {
                            reason: "volume_verify_read_failed".into(),
                        };
                    }
                    let moved = (level_after - target).abs() <= 0.03
                        || (up && level_after > level_before + 0.01)
                        || (!up && level_after < level_before - 0.01);
                    if !moved {
                        return ControlOutcome::Fallback {
                            reason: "volume_unchanged".into(),
                        };
                    }
                    let pct_after = (level_after.clamp(0.0, 1.0) * 100.0).round() as u32;
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    let reply = if up {
                        format!("已调大音量至 {pct_after}%")
                    } else {
                        format!("已调小音量至 {pct_after}%")
                    };
                    ControlOutcome::Done {
                        reply,
                        detail: format!("core_audio vol={pct_before}%->{pct_after}% ({elapsed_ms}ms)"),
                        elapsed_ms,
                    }
                }
            }
        }
    }
}
