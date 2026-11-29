//! What the log says about a call beyond the engine's own lines: every click that reaches the
//! app from its windows, how control ended, the voice being muted, and the numbers every
//! [`STATS_EVERY`] (size, fps, bitrate, round trip and codec), so a log from someone else's
//! computer says what the person did and how the call went.
//!
//! Never a token, a pass, a call link, a clipboard's text or a device's name: an action is one
//! of [`Action`]'s fixed words, and what follows comes from the engine's numbers and states.
//! [`CallLog`] is pure (it returns lines, given the time) so the tests read what it would write;
//! [`action`] and [`output`] feed the one the app uses to [`crate::applog`].

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::engine::Output;

/// How often a call's numbers are written.
pub const STATS_EVERY: Duration = Duration::from_secs(10);
/// How soon after Take back the engine's revoke counts as Take back's.
const TAKE_BACK_WINDOW: Duration = Duration::from_secs(3);

/// Something the person did in a window that only the window sees, reported so the log has it
/// (`note_action`). Everything else is logged where its command arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    CopyLink,
    CopyNumbers,
}

/// A click that reached the app from one of its windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Share,
    StopSharing,
    Leave,
    CancelWaiting,
    PasteLink,
    JoinTypedLink,
    LetIn,
    LetInWithControl,
    TurnAway,
    GiveControl,
    GiveOwedControl,
    TakeBack,
    Allow,
    Deny,
    AskForControl,
    GiveBack,
    Mute,
    Unmute,
    ChooseMic,
    ChooseSpeaker,
    TrustFromWindow,
    OpenSettings(&'static str),
    ResetAndAskAgain(&'static str),
    CopyLink,
    CopyNumbers,
    Ring,
    AcceptRing,
    DeclineRing,
    AskToHost,
    SignIn,
    CancelSignIn,
    SignOut,
    Quit,
}

impl Action {
    pub fn words(self) -> String {
        match self {
            Action::Share => "Share my screen".into(),
            Action::StopSharing => "Stop sharing".into(),
            Action::Leave => "Leave".into(),
            Action::CancelWaiting => "Cancel (stop waiting to be let in)".into(),
            Action::PasteLink => "Paste link".into(),
            Action::JoinTypedLink => "Join with a typed link".into(),
            Action::LetIn => "Let in".into(),
            Action::LetInWithControl => "Let in with control".into(),
            Action::TurnAway => "Turn away".into(),
            Action::GiveControl => "Give control".into(),
            Action::GiveOwedControl => "Give control (offered once Accessibility was on)".into(),
            Action::TakeBack => "Take back".into(),
            Action::Allow => "Allow (control request)".into(),
            Action::Deny => "Deny (control request)".into(),
            Action::AskForControl => "Control (ask for control)".into(),
            Action::GiveBack => "Give back or Never mind".into(),
            Action::Mute => "Mute".into(),
            Action::Unmute => "Unmute".into(),
            Action::ChooseMic => "Choose a microphone".into(),
            Action::ChooseSpeaker => "Choose speakers".into(),
            Action::TrustFromWindow => "trust sent from the window (refused)".into(),
            Action::OpenSettings(which) => format!("Open Settings ({which})"),
            Action::ResetAndAskAgain(which) => format!("Reset and ask again ({which})"),
            Action::CopyLink => "Copy link".into(),
            Action::CopyNumbers => "Copy numbers".into(),
            Action::Ring => "Call (ring a contact)".into(),
            Action::AcceptRing => "Join (a ringing call)".into(),
            Action::DeclineRing => "Decline (a ringing call)".into(),
            Action::AskToHost => "Ask to be invited".into(),
            Action::SignIn => "Sign in with GitHub".into(),
            Action::CancelSignIn => "Cancel sign-in".into(),
            Action::SignOut => "Sign out".into(),
            Action::Quit => "Quit TwinCursor".into(),
        }
    }

    /// The action an engine command from the window stands for.
    pub fn of_command(command: &ipc::Command) -> Action {
        match command {
            ipc::Command::Mute => Action::Mute,
            ipc::Command::Unmute => Action::Unmute,
            ipc::Command::Leave => Action::Leave,
            ipc::Command::AllowControl { .. } => Action::Allow,
            ipc::Command::DenyControl { .. } => Action::Deny,
            ipc::Command::RevokeControl => Action::TakeBack,
            ipc::Command::TrustControl { .. } | ipc::Command::TrustOnArrival { .. } => {
                Action::TrustFromWindow
            }
            ipc::Command::RequestControl => Action::AskForControl,
            ipc::Command::ReleaseControl => Action::GiveBack,
            ipc::Command::SetMic { .. } => Action::ChooseMic,
            ipc::Command::SetSpeaker { .. } => Action::ChooseSpeaker,
        }
    }
}

impl From<WindowAction> for Action {
    fn from(a: WindowAction) -> Action {
        match a {
            WindowAction::CopyLink => Action::CopyLink,
            WindowAction::CopyNumbers => Action::CopyNumbers,
        }
    }
}

/// The numbers of one stats window.
#[derive(Debug, Default)]
struct Window {
    since: Option<Instant>,
    samples: u32,
    fps: f64,
    kbps: f64,
    rtt: f64,
    rtts: u32,
    size: Option<(u64, u64)>,
    codec: Option<String>,
}

/// One call's log state. See the module.
#[derive(Debug, Default)]
pub struct CallLog {
    stats: Window,
    /// Who controls the sharer's Mac now, by name.
    controller: Option<String>,
    /// The last Take back from the window.
    take_back: Option<Instant>,
    /// The engine said `revoked` since control was last taken.
    revoked: Option<Instant>,
    /// The last Stop or Leave from the window.
    ending: bool,
    muted: Option<bool>,
    /// Guests in the call, by identity, for telling "gave back" from "left".
    guests: Vec<String>,
    controller_identity: Option<String>,
}

impl CallLog {
    /// A click from a window: its line.
    pub fn action(&mut self, action: Action, now: Instant) -> String {
        match action {
            Action::TakeBack => self.take_back = Some(now),
            Action::StopSharing | Action::Leave | Action::Quit | Action::SignOut => {
                self.ending = true
            }
            _ => {}
        }
        format!("action: {}", action.words())
    }

    /// An engine output: the lines it adds, if any.
    pub fn output(&mut self, output: &Output, now: Instant) -> Vec<String> {
        let mut lines = Vec::new();
        match output {
            Output::Started { .. } => {
                // A new engine process: a new call or a restart. Numbers start over.
                self.flush(now, &mut lines);
                self.stats = Window::default();
                self.controller = None;
                self.controller_identity = None;
                self.revoked = None;
                self.muted = None;
                self.guests.clear();
            }
            Output::Restarting { .. } => {
                if let Some(name) = self.controller.take() {
                    lines.push(format!(
                        "control: {name} no longer controls: the engine restarted, control was reset"
                    ));
                }
            }
            Output::Exited { .. } => {
                self.flush(now, &mut lines);
                if let Some(name) = self.controller.take() {
                    lines.push(format!(
                        "control: {name} no longer controls: the call ended"
                    ));
                }
                self.ending = false;
            }
            Output::Log { .. } => {}
            Output::Event { event } => self.event(event, now, &mut lines),
        }
        lines
    }

    fn event(&mut self, event: &Value, now: Instant, lines: &mut Vec<String>) {
        match event["event"].as_str().unwrap_or("") {
            "stats" => self.stats(event, now, lines),
            "revoked" => self.revoked = Some(now),
            "participants" => {
                self.guests = event["participants"]
                    .as_array()
                    .map(|all| {
                        all.iter()
                            .filter(|p| p["role"] == "guest")
                            .filter_map(|p| p["identity"].as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
            }
            "voice" => {
                let muted = event["muted"].as_bool();
                if muted.is_some() && self.muted.is_some() && muted != self.muted {
                    lines.push(format!(
                        "voice: {}",
                        if muted == Some(true) {
                            "muted"
                        } else {
                            "unmuted"
                        }
                    ));
                }
                self.muted = muted.or(self.muted);
            }
            "control" => self.control(event, now, lines),
            "ended" => {
                self.flush(now, lines);
                if let Some(name) = self.controller.take() {
                    let why = if self.ending {
                        "Stop or Leave ended the call"
                    } else {
                        "the call ended"
                    };
                    lines.push(format!("control: {name} no longer controls: {why}"));
                }
            }
            _ => {}
        }
    }

    fn control(&mut self, event: &Value, now: Instant, lines: &mut Vec<String>) {
        let state = event["state"].as_str().unwrap_or("");
        let by_name = event["by"]["name"].as_str().map(str::to_owned);
        let by_identity = event["by"]["identity"].as_str().map(str::to_owned);
        if state == "controlling" {
            if self.controller.is_none() {
                let name = by_name.clone().unwrap_or_else(|| "Someone".into());
                lines.push(format!("control: {name} took control"));
            }
            self.controller = by_name.or_else(|| Some("Someone".into()));
            self.controller_identity = by_identity;
            self.revoked = None;
            return;
        }
        let Some(name) = self.controller.take() else {
            return;
        };
        let identity = self.controller_identity.take();
        let why = match (self.revoked.take(), self.take_back) {
            (Some(_), Some(at)) if now.saturating_duration_since(at) <= TAKE_BACK_WINDOW => {
                "taken back with Take back".to_owned()
            }
            (Some(_), _) => {
                // The engine's `revoked` event has no field saying what revoked it.
                "taken back by the sharer, not with Take back in the bar, so most likely the ⌃⌥⌘R hotkey (the engine doesn't say which)".to_owned()
            }
            (None, _) if self.ending => "Stop or Leave ended the call".to_owned(),
            (None, _)
                if identity
                    .as_ref()
                    .is_some_and(|id| !self.guests.iter().any(|g| g == id)) =>
            {
                "they left the call".to_owned()
            }
            (None, _) => "they gave it back".to_owned(),
        };
        lines.push(format!("control: {name} no longer controls: {why}"));
    }

    fn stats(&mut self, event: &Value, now: Instant, lines: &mut Vec<String>) {
        let w = &mut self.stats;
        let since = *w.since.get_or_insert(now);
        w.samples += 1;
        w.fps += event["fps"].as_f64().unwrap_or(0.0);
        w.kbps += event["kbps"].as_f64().unwrap_or(0.0);
        if let Some(rtt) = event["rtt_ms"].as_f64() {
            w.rtt += rtt;
            w.rtts += 1;
        }
        if let (Some(width), Some(height)) = (event["width"].as_u64(), event["height"].as_u64()) {
            w.size = Some((width, height));
        }
        if let Some(codec) = event["codec"].as_str() {
            w.codec = Some(codec.to_owned());
        }
        if now.saturating_duration_since(since) >= STATS_EVERY {
            self.flush(now, lines);
        }
    }

    /// Writes the numbers gathered so far, if any, and starts a new window.
    fn flush(&mut self, now: Instant, lines: &mut Vec<String>) {
        let w = std::mem::take(&mut self.stats);
        let Some(since) = w.since else { return };
        if w.samples == 0 {
            return;
        }
        let n = f64::from(w.samples);
        let size = w.size.map_or_else(
            || "?".to_owned(),
            |(width, height)| format!("{width}x{height}"),
        );
        let rtt = if w.rtts == 0 {
            "rtt ?".to_owned()
        } else {
            format!("rtt {:.0} ms", w.rtt / f64::from(w.rtts))
        };
        lines.push(format!(
            "stats: {size} {} {:.1} fps {:.0} kbps {rtt} (mean of {} over {:.0} s)",
            w.codec.as_deref().unwrap_or("?"),
            w.fps / n,
            w.kbps / n,
            w.samples,
            now.saturating_duration_since(since).as_secs_f64(),
        ));
    }
}

static LOG: Mutex<Option<CallLog>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut CallLog) -> T) -> T {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    f(log.get_or_insert_with(CallLog::default))
}

/// Logs a click from a window.
pub fn action(action: Action) {
    let line = with(|log| log.action(action, Instant::now()));
    crate::applog::line(line);
}

/// Logs a click from a window and, if it was refused, why (one of the app's own sentences).
pub fn acted<T>(what: Action, result: Result<T, String>) -> Result<T, String> {
    if let Err(e) = &result {
        crate::applog::line(format!("action: {} refused: {e}", what.words()));
    }
    result
}

/// Logs what an engine output adds.
pub fn output(output: &Output) {
    for line in with(|log| log.output(output, Instant::now())) {
        crate::applog::line(line);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::engine::{Codec, Role};

    fn ev(event: Value) -> Output {
        Output::Event { event }
    }

    fn started() -> Output {
        Output::Started {
            role: Role::Share,
            codec: Codec::H265,
            pid: 7,
            args: Vec::new(),
        }
    }

    fn stats(fps: f64, kbps: f64, rtt: f64) -> Output {
        ev(
            json!({ "event": "stats", "width": 3840, "height": 2160, "fps": fps, "kbps": kbps,
                   "rtt_ms": rtt, "codec": "h265", "shown_pct": null }),
        )
    }

    fn sam(state: &str) -> Output {
        ev(json!({ "event": "control", "state": state,
                   "by": if state == "none" { Value::Null } else { json!({ "identity": "guest-s", "name": "Sam" }) },
                   "trusted": [] }))
    }

    fn sam_in() -> Output {
        ev(json!({ "event": "participants", "participants": [
            { "identity": "guest-s", "name": "Sam", "role": "guest", "decoders": [] } ] }))
    }

    #[test]
    fn one_stats_line_every_ten_seconds_not_one_per_event() {
        let t0 = Instant::now();
        let mut log = CallLog::default();
        let mut lines = log.output(&started(), t0);
        for i in 0..=21u64 {
            lines.extend(log.output(&stats(60.0, 9000.0, 4.0), t0 + Duration::from_secs(i)));
        }
        let line = "stats: 3840x2160 h265 60.0 fps 9000 kbps rtt 4 ms (mean of 11 over 10 s)";
        assert_eq!(lines, [line, line]);
        // The rest goes out when the engine exits.
        let rest = log.output(&stats(30.0, 2000.0, 80.0), t0 + Duration::from_secs(22));
        assert!(rest.is_empty());
        assert_eq!(
            log.output(
                &Output::Exited { code: Some(0) },
                t0 + Duration::from_secs(23)
            ),
            ["stats: 3840x2160 h265 30.0 fps 2000 kbps rtt 80 ms (mean of 1 over 1 s)"]
        );
    }

    #[test]
    fn take_back_and_the_hotkey_are_told_apart() {
        let t0 = Instant::now();
        let mut log = CallLog::default();
        log.output(&started(), t0);
        log.output(&sam_in(), t0);
        assert_eq!(
            log.output(&sam("controlling"), t0),
            ["control: Sam took control"]
        );
        assert_eq!(log.action(Action::TakeBack, t0), "action: Take back");
        log.output(&ev(json!({ "event": "revoked" })), t0);
        assert_eq!(
            log.output(&sam("none"), t0 + Duration::from_millis(40)),
            ["control: Sam no longer controls: taken back with Take back"]
        );

        // Later, revoked with no Take back from the bar: the hotkey.
        let t1 = t0 + Duration::from_secs(60);
        log.output(&sam("controlling"), t1);
        log.output(&ev(json!({ "event": "revoked" })), t1);
        let lines = log.output(&sam("none"), t1);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].starts_with(
                "control: Sam no longer controls: taken back by the sharer, not with Take back"
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn giving_back_leaving_and_stopping_are_said() {
        let t0 = Instant::now();
        let mut log = CallLog::default();
        log.output(&started(), t0);
        log.output(&sam_in(), t0);
        log.output(&sam("controlling"), t0);
        assert_eq!(
            log.output(&sam("none"), t0),
            ["control: Sam no longer controls: they gave it back"]
        );
        log.output(&sam("controlling"), t0);
        log.output(
            &ev(json!({ "event": "participants", "participants": [] })),
            t0,
        );
        assert_eq!(
            log.output(&sam("none"), t0),
            ["control: Sam no longer controls: they left the call"]
        );
        log.output(&sam_in(), t0);
        log.output(&sam("controlling"), t0);
        assert_eq!(log.action(Action::StopSharing, t0), "action: Stop sharing");
        assert_eq!(
            log.output(&ev(json!({ "event": "ended", "reason": "left" })), t0),
            ["control: Sam no longer controls: Stop or Leave ended the call"]
        );
    }

    #[test]
    fn mute_changes_are_logged_once_each() {
        let t0 = Instant::now();
        let mut log = CallLog::default();
        let voice = |muted: bool| {
            ev(json!({ "event": "voice", "sending": true, "muted": muted,
                       "mic": "Someone's AirPods", "speaker": null }))
        };
        assert!(log.output(&voice(false), t0).is_empty());
        assert_eq!(log.output(&voice(true), t0), ["voice: muted"]);
        assert!(log.output(&voice(true), t0).is_empty());
        assert_eq!(log.output(&voice(false), t0), ["voice: unmuted"]);
    }

    #[test]
    fn actions_are_fixed_words_without_links_or_names() {
        let t0 = Instant::now();
        let mut log = CallLog::default();
        let secret_link = "twincursor://call/0123456789abcdef0123456789abcdef";
        let all = [
            Action::Share,
            Action::PasteLink,
            Action::JoinTypedLink,
            Action::of_command(&ipc::Command::SetMic {
                device: Some("Someone's AirPods".into()),
            }),
            Action::of_command(&ipc::Command::TrustControl {
                identity: "guest-secret-id".into(),
            }),
            Action::OpenSettings("accessibility"),
            Action::ResetAndAskAgain("screen_recording"),
            WindowAction::CopyLink.into(),
        ];
        for a in all {
            let line = log.action(a, t0);
            assert!(line.starts_with("action: "), "{line}");
            for leak in [
                secret_link,
                "AirPods",
                "guest-secret-id",
                "0123456789abcdef",
            ] {
                assert!(!line.contains(leak), "{line}");
            }
        }
        assert_eq!(
            log.action(Action::ResetAndAskAgain("screen_recording"), t0),
            "action: Reset and ask again (screen_recording)"
        );
    }
}
