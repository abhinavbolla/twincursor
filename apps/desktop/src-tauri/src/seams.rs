//! What the call flows (`calls.rs`) need from the outside world, each behind a small trait so
//! tests and `--script` mode can put their own in: the engine, the clipboard, the permissions,
//! and the clock.

use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::engine::{self, EnvHook, Launcher, Plan, Sink, TestHooks};

/// One running call engine (`engine::Call` in the app).
pub trait EngineHandle: Send {
    fn send(&self, command: &ipc::Command) -> Result<(), String>;
    /// Only to the engine process `engine` (counting `Started` outputs from 1), never to one
    /// that replaced it.
    fn send_for(&self, command: &ipc::Command, engine: u64) -> Result<(), String>;
    fn leave(&self);
    fn is_done(&self) -> bool;
    /// Ends it now and waits. Never called from the engine's own thread.
    fn shutdown(self: Box<Self>);
}

impl EngineHandle for engine::Call {
    fn send(&self, command: &ipc::Command) -> Result<(), String> {
        engine::Call::send(self, command)
    }
    fn send_for(&self, command: &ipc::Command, engine: u64) -> Result<(), String> {
        engine::Call::send_for(self, command, engine)
    }
    fn leave(&self) {
        engine::Call::leave(self);
    }
    fn is_done(&self) -> bool {
        engine::Call::is_done(self)
    }
    fn shutdown(self: Box<Self>) {
        engine::Call::shutdown(*self);
    }
}

/// How to start an engine for a call.
pub struct EngineSpec {
    pub plan: Plan,
    /// May hold the secret or a pass: never logged.
    pub env: Vec<(String, String)>,
    /// A fresh environment for a replacement engine (a new pass).
    pub refresh_env: Option<EnvHook>,
}

/// Starts engines.
pub trait Engines: Send + Sync {
    fn start(&self, spec: EngineSpec, sink: Sink) -> Result<Box<dyn EngineHandle>, String>;
}

/// The real `tc-engine`, with the test hooks `--script` gives (none otherwise).
pub struct RealEngines {
    pub hooks: TestHooks,
}

impl Engines for RealEngines {
    fn start(&self, spec: EngineSpec, sink: Sink) -> Result<Box<dyn EngineHandle>, String> {
        let launcher = Launcher {
            exe: engine::engine_path()?,
            env: spec.env,
            app_pid: std::process::id(),
            hooks: self.hooks.clone(),
            refresh_env: spec.refresh_env,
        };
        Ok(Box::new(engine::Call::start(launcher, spec.plan, sink)?))
    }
}

/// The system clipboard, as text.
pub trait Clipboard: Send + Sync {
    /// The clipboard's text, if it holds text. Longer text than `limit` bytes is an error: it
    /// can't be a call link, and isn't kept.
    fn read(&self, limit: usize) -> Result<Option<String>, String>;
    fn write(&self, text: &str) -> Result<(), String>;
}

/// The system clipboard (`platform::clipboard_read` and `clipboard_write`).
pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn read(&self, limit: usize) -> Result<Option<String>, String> {
        crate::platform::clipboard_read(limit)
    }

    fn write(&self, text: &str) -> Result<(), String> {
        crate::platform::clipboard_write(text)
    }
}

/// A clipboard in memory, for `--script` mode and tests: the real one is never touched.
#[derive(Default)]
pub struct MemoryClipboard {
    text: Mutex<Option<String>>,
}

impl MemoryClipboard {
    pub fn text(&self) -> Option<String> {
        self.text.lock().unwrap().clone()
    }
    pub fn set(&self, text: Option<&str>) {
        *self.text.lock().unwrap() = text.map(str::to_owned);
    }
}

impl Clipboard for MemoryClipboard {
    fn read(&self, limit: usize) -> Result<Option<String>, String> {
        match self.text() {
            Some(t) if t.len() > limit => {
                Err("What's on the clipboard is too long to be a call link.".into())
            }
            t => Ok(t),
        }
    }
    fn write(&self, text: &str) -> Result<(), String> {
        self.set(Some(text));
        Ok(())
    }
}

/// A permission the flows ask for when they first need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// To share the screen.
    ScreenRecording,
    /// To give someone control.
    Accessibility,
}

impl Permission {
    pub fn word(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "screen_recording",
            Permission::Accessibility => "accessibility",
        }
    }

    /// The service's name for `tccutil`.
    pub fn tcc_service(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "ScreenCapture",
            Permission::Accessibility => "Accessibility",
        }
    }
}

/// macOS permissions. Where the platform has none to ask for (Windows), all are granted.
pub trait Permits: Send + Sync {
    fn granted(&self, which: Permission) -> Result<bool, String>;
    /// Asks macOS (its prompt, the first time). Returns whether it is granted afterwards.
    fn request(&self, which: Permission) -> Result<bool, String>;
    /// Clears TwinCursor's own entry for `which` in macOS's privacy list (`tccutil reset`, for
    /// this app's identifier only), so that the next request lists this copy afresh. Returns
    /// tccutil's exit code.
    fn reset(&self, which: Permission) -> Result<i32, String>;
}

/// The engine's view of the permissions, in a fresh `tc-engine permissions` each time: macOS
/// applies a new grant only to processes started after it, and the engine is what needs them.
pub struct EnginePermits;

fn engine_says(args: &[&str], which: Permission) -> Result<bool, String> {
    let exe = engine::engine_path()?;
    let status = engine::run_once(&exe, args)?;
    let answer = status[which.word()].as_str().unwrap_or("unreadable");
    // Which engine answered, so a log shows which copy macOS was asked about. A check that
    // answers as the last one did (the re-check while a permission is missing runs every few
    // seconds) isn't written again; a request always is.
    let said = format!(
        "permission: tc-engine {} says {}={answer} ({})",
        args.join(" "),
        which.word(),
        status["executable"].as_str().unwrap_or("?"),
    );
    static LAST_CHECK: Mutex<Option<String>> = Mutex::new(None);
    let mut last = LAST_CHECK.lock().unwrap_or_else(|e| e.into_inner());
    if args.len() > 1 || last.as_deref() != Some(said.as_str()) {
        crate::applog::line(format!("{said}, engine pid {}", status["pid"]));
        if args.len() == 1 {
            *last = Some(said);
        }
    }
    Ok(answer == "granted" || answer == "not_applicable")
}

impl Permits for EnginePermits {
    fn granted(&self, which: Permission) -> Result<bool, String> {
        if !crate::platform::ASKS_PERMISSIONS {
            return Ok(true);
        }
        engine_says(&["permissions"], which)
    }
    fn request(&self, which: Permission) -> Result<bool, String> {
        if !crate::platform::ASKS_PERMISSIONS {
            return Ok(true);
        }
        engine_says(&["permissions", "--request", which.word()], which)
    }
    fn reset(&self, which: Permission) -> Result<i32, String> {
        if !crate::platform::ASKS_PERMISSIONS {
            return Err(NOTHING_TO_RESET.into());
        }
        crate::platform::reset_permission(which.tcc_service())
    }
}

/// What the permission flows remember across launches, so that a relaunch (macOS quits and
/// reopens the app when Screen Recording is turned on) doesn't forget that this build already
/// asked macOS and sent the person to System Settings, and so that a new build can tell that
/// an older copy had a permission macOS now refuses: the "on" switch is most likely that older
/// copy's (builds are ad hoc signed). Nothing secret; never decides anything by itself, it only
/// lets the window offer Reset and ask again sooner (`calls.rs`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermitNotes {
    /// The build `asked` and `sent_to_settings` are about ([`build_stamp`]).
    #[serde(default)]
    pub build: String,
    /// Permissions that build asked macOS for.
    #[serde(default)]
    pub asked: Vec<Permission>,
    /// Permissions that build opened System Settings for.
    #[serde(default)]
    pub sent_to_settings: Vec<Permission>,
    /// The last build macOS said each permission was granted to, kept across builds.
    #[serde(default)]
    pub granted_to: Vec<GrantedTo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantedTo {
    pub permission: Permission,
    pub build: String,
}

/// Where [`PermitNotes`] are kept.
pub trait PermitMemory: Send + Sync {
    /// This build's stamp.
    fn build(&self) -> String;
    /// What was saved, or nothing.
    fn load(&self) -> PermitNotes;
    fn save(&self, notes: &PermitNotes);
}

/// Which build of the app this is: the size and modification time of its executable, which
/// every build writes anew. Two builds macOS would tell apart (a new ad hoc signature) never
/// share one; a copy of the same build may get a new one, which only means it starts fresh.
pub fn build_stamp() -> String {
    let meta = std::env::current_exe().and_then(std::fs::metadata);
    match meta {
        Ok(meta) => {
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .unwrap_or_default();
            format!(
                "{}-{}.{:09}",
                meta.len(),
                modified.as_secs(),
                modified.subsec_nanos()
            )
        }
        Err(_) => String::from("unknown"),
    }
}

/// The notes in a small JSON file in the app's config folder, readable by this user only.
pub struct FileMemory {
    pub path: std::path::PathBuf,
    pub build: String,
}

impl PermitMemory for FileMemory {
    fn build(&self) -> String {
        self.build.clone()
    }

    fn load(&self) -> PermitNotes {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                crate::applog::line(format!(
                    "permission: {} couldn't be read, starting afresh: {e}",
                    self.path.display()
                ));
                PermitNotes::default()
            }),
            Err(_) => PermitNotes::default(),
        }
    }

    fn save(&self, notes: &PermitNotes) {
        if let Err(e) = write_private(
            &self.path,
            &serde_json::to_string_pretty(notes).unwrap_or_default(),
        ) {
            crate::applog::line(format!(
                "permission: {} couldn't be saved: {e}",
                self.path.display()
            ));
        }
    }
}

/// Writes `text` to `path` through a temporary file, readable and writable by this user only.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Notes in memory only, for `--script` mode and tests: nothing is written anywhere.
pub struct MemoryNotes {
    pub build: Mutex<String>,
    pub notes: Mutex<PermitNotes>,
}

impl MemoryNotes {
    pub fn new(build: &str) -> MemoryNotes {
        MemoryNotes {
            build: Mutex::new(build.to_owned()),
            notes: Mutex::new(PermitNotes::default()),
        }
    }
}

impl PermitMemory for MemoryNotes {
    fn build(&self) -> String {
        self.build.lock().unwrap().clone()
    }
    fn load(&self) -> PermitNotes {
        self.notes.lock().unwrap().clone()
    }
    fn save(&self, notes: &PermitNotes) {
        *self.notes.lock().unwrap() = notes.clone();
    }
}

/// What a reset says where there is no permission list to reset.
pub const NOTHING_TO_RESET: &str = "There's no permission to reset here.";

/// Everything granted, for `--script` mode: it shares the synthetic pattern (no Screen Recording
/// needed) and records input instead of injecting it (no Accessibility needed).
pub struct ScriptPermits;

impl Permits for ScriptPermits {
    fn granted(&self, _which: Permission) -> Result<bool, String> {
        Ok(true)
    }
    fn request(&self, _which: Permission) -> Result<bool, String> {
        Ok(true)
    }
    fn reset(&self, _which: Permission) -> Result<i32, String> {
        Ok(0)
    }
}

/// The time, for the arming delay and the 60 s window for giving control on arrival.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock tests move by hand.
#[cfg(test)]
pub struct ManualClock {
    start: Instant,
    offset: Mutex<Duration>,
}

#[cfg(test)]
impl Default for ManualClock {
    fn default() -> ManualClock {
        ManualClock {
            start: Instant::now(),
            offset: Mutex::new(Duration::ZERO),
        }
    }
}

#[cfg(test)]
impl ManualClock {
    pub fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

#[cfg(test)]
impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + *self.offset.lock().unwrap()
    }
}

/// Keeps macOS from napping this app (App Nap throttles the timers of an app whose window is
/// hidden) while it holds a call open: the poll is the host's heartbeat and the guest's knock.
/// Dropping it lets the app nap again. Elsewhere it does nothing.
pub struct Awake {
    _stop: std::sync::mpsc::Sender<()>,
}

impl Awake {
    pub fn hold(reason: &str) -> Arc<Awake> {
        let (stop, wait) = std::sync::mpsc::channel::<()>();
        let reason = reason.to_owned();
        // The activity token isn't Send, so one thread begins and ends it.
        let _ = std::thread::Builder::new()
            .name("awake".into())
            .spawn(move || {
                let token = crate::platform::begin_activity(&reason);
                let _ = wait.recv();
                crate::platform::end_activity(token);
            });
        Arc::new(Awake { _stop: stop })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_clipboard_keeps_what_it_is_given() {
        let clip = MemoryClipboard::default();
        assert_eq!(clip.read(10).unwrap(), None);
        clip.write("hello").unwrap();
        assert_eq!(clip.read(10).unwrap().as_deref(), Some("hello"));
        assert!(clip.read(3).is_err());
    }

    #[test]
    fn the_manual_clock_moves_when_told() {
        let clock = ManualClock::default();
        let a = clock.now();
        clock.advance(Duration::from_millis(1500));
        assert_eq!(clock.now() - a, Duration::from_millis(1500));
    }

    #[test]
    fn permission_notes_round_trip_in_a_private_file() {
        let dir = std::env::temp_dir().join(format!("twincursor-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let memory = FileMemory {
            path: dir.join("permissions.json"),
            build: "b1".into(),
        };
        assert_eq!(memory.load(), PermitNotes::default(), "nothing saved yet");
        let notes = PermitNotes {
            build: "b1".into(),
            asked: vec![Permission::ScreenRecording],
            sent_to_settings: vec![Permission::ScreenRecording],
            granted_to: vec![GrantedTo {
                permission: Permission::Accessibility,
                build: "b0".into(),
            }],
        };
        memory.save(&notes);
        assert_eq!(memory.load(), notes);
        let text = std::fs::read_to_string(&memory.path).unwrap();
        assert!(text.contains("\"screen_recording\""), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&memory.path)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&memory.path, "not json").unwrap();
        assert_eq!(
            memory.load(),
            PermitNotes::default(),
            "a bad file starts afresh"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_build_stamp_names_this_executable() {
        let stamp = build_stamp();
        assert_ne!(stamp, "unknown");
        assert_eq!(stamp, build_stamp());
    }

    #[test]
    fn staying_awake_starts_and_stops() {
        let awake = Awake::hold("test");
        drop(awake);
    }
}
