use std::ptr;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2::{class, define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{
    ns_string, NSAppleEventDescriptor, NSAppleScript, NSDictionary,
    NSDistributedNotificationCenter, NSNotification, NSNumber, NSObject, NSObjectProtocol,
    NSString,
};

#[link(name = "ScriptingBridge", kind = "framework")]
extern "C" {}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    pub is_playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub position_secs: f64,
    pub anchor_pos_secs: f64,
    pub anchor_instant: Instant,
    pub start_ms: u64,
    pub end_ms: u64,
}

impl TrackInfo {
    pub fn recompute_timestamps(&mut self) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let pos_ms = (self.position_secs.max(0.0) * 1000.0) as u64;
        let dur_ms = (self.duration_secs.max(0.0) * 1000.0) as u64;
        self.start_ms = now_ms.saturating_sub(pos_ms);
        self.end_ms = self.start_ms.saturating_add(dur_ms);
    }

    pub fn expected_position_secs(&self) -> f64 {
        let raw = if self.is_playing {
            self.anchor_pos_secs + self.anchor_instant.elapsed().as_secs_f64()
        } else {
            self.position_secs
        };
        if self.duration_secs > 0.0 {
            raw.clamp(0.0, self.duration_secs)
        } else {
            raw.max(0.0)
        }
    }

    pub fn apply_seek(&mut self, new_pos_secs: f64) {
        let clamped = if self.duration_secs > 0.0 {
            new_pos_secs.clamp(0.0, self.duration_secs)
        } else {
            new_pos_secs.max(0.0)
        };
        self.position_secs = clamped;
        self.anchor_pos_secs = clamped;
        self.anchor_instant = Instant::now();
        self.recompute_timestamps();
    }
}

pub fn is_music_app_running() -> bool {
    let bundle_id = ns_string!("com.apple.Music");
    !NSRunningApplication::runningApplicationsWithBundleIdentifier(bundle_id).is_empty()
}

fn run_applescript(source: &NSString) -> Option<String> {
    let script = NSAppleScript::initWithSource(NSAppleScript::alloc(), source)?;
    let mut err_ptr: *mut NSDictionary<NSString, AnyObject> = ptr::null_mut();
    let desc_ptr: *mut NSAppleEventDescriptor =
        unsafe { msg_send![&*script, executeAndReturnError: &mut err_ptr] };

    if !err_ptr.is_null() || desc_ptr.is_null() {
        return None;
    }

    unsafe { &*desc_ptr }.stringValue().map(|s| s.to_string())
}

pub fn query_current_track() -> Option<TrackInfo> {
    if !is_music_app_running() {
        return None;
    }

    let source = ns_string!(
        r#"
        tell application "Music"
            set st to ""
            try
                set st to (player state as string)
            end try
            if st is not "playing" and st is not "paused" then
                return "STOPPED"
            end if

            set tName to ""
            set tArtist to ""
            set tAlbum to ""
            set tDur to "0"
            set tPos to "0"

            try
                set tName to (name of current track as string)
            end try
            try
                set tArtist to (artist of current track as string)
            end try
            try
                set tAlbum to (album of current track as string)
            end try
            try
                set tDur to (duration of current track as string)
            end try
            try
                set tPos to (player position as string)
            end try

            return st & "|||" & tName & "|||" & tArtist & "|||" & tAlbum & "|||" & tDur & "|||" & tPos
        end tell
        "#
    );

    let raw = run_applescript(source)?;
    if raw == "STOPPED" {
        return None;
    }

    let parts: Vec<&str> = raw.split("|||").collect();
    if parts.len() < 6 {
        return None;
    }

    let duration_secs = parts[4].replace(',', ".").parse::<f64>().unwrap_or(0.0);
    let position_secs = parts[5].replace(',', ".").parse::<f64>().unwrap_or(0.0);

    let mut info = TrackInfo {
        is_playing: parts[0].trim() == "playing",
        title: parts[1].trim().to_string(),
        artist: parts[2].trim().to_string(),
        album: parts[3].trim().to_string(),
        duration_secs,
        position_secs,
        anchor_pos_secs: position_secs,
        anchor_instant: Instant::now(),
        start_ms: 0,
        end_ms: 0,
    };
    info.recompute_timestamps();
    Some(info)
}

pub fn parse_notification(notif: &NSNotification) -> Option<TrackInfo> {
    let user_info = notif.userInfo()?;

    let state_obj = user_info.objectForKey(ns_string!("Player State"))?;
    let state_str = state_obj.downcast::<NSString>().ok()?.to_string();

    if state_str == "Stopped" {
        return None;
    }

    let title = user_info
        .objectForKey(ns_string!("Name"))
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();

    let artist = user_info
        .objectForKey(ns_string!("Artist"))
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();

    let album = user_info
        .objectForKey(ns_string!("Album"))
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();

    let total_ms = user_info
        .objectForKey(ns_string!("Total Time"))
        .and_then(|o| o.downcast::<NSNumber>().ok())
        .map(|n| n.doubleValue())
        .unwrap_or(0.0);

    let position_secs = query_exact_position().unwrap_or(0.0);
    let is_playing = matches!(
        state_str.as_str(),
        "Playing" | "Fast Forwarding" | "Rewinding"
    );

    let mut info = TrackInfo {
        is_playing,
        title,
        artist,
        album,
        duration_secs: total_ms / 1000.0,
        position_secs,
        anchor_pos_secs: position_secs,
        anchor_instant: Instant::now(),
        start_ms: 0,
        end_ms: 0,
    };
    info.recompute_timestamps();
    Some(info)
}

/// Queries Music.app's `playerPosition` via ScriptingBridge (~0.3 ms, zero AppleScript compilation).
pub fn query_exact_position() -> Option<f64> {
    if !is_music_app_running() {
        return None;
    }

    autoreleasepool(|_| unsafe {
        let bundle_id = ns_string!("com.apple.Music");
        let app: *mut AnyObject = msg_send![
            class!(SBApplication),
            applicationWithBundleIdentifier: bundle_id
        ];
        if app.is_null() {
            return None;
        }

        let pos: f64 = msg_send![app, playerPosition];
        if pos.is_finite() && pos >= 0.0 {
            Some(pos)
        } else {
            None
        }
    })
}

pub struct ObserverIvars {
    pub callback: Box<dyn Fn(Option<TrackInfo>)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ObserverIvars]
    pub struct MusicObserver;

    unsafe impl NSObjectProtocol for MusicObserver {}

    impl MusicObserver {
        #[unsafe(method(onPlayerInfo:))]
        fn on_player_info(&self, notif: &NSNotification) {
            let track = parse_notification(notif);
            (self.ivars().callback)(track);
        }
    }
);

impl MusicObserver {
    pub fn register(
        mtm: objc2::MainThreadMarker,
        callback: impl Fn(Option<TrackInfo>) + 'static,
    ) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(ObserverIvars {
            callback: Box::new(callback),
        });
        let observer: Retained<Self> = unsafe { msg_send![super(this), init] };

        let center = NSDistributedNotificationCenter::defaultCenter();
        unsafe {
            center.addObserver_selector_name_object(
                &observer,
                objc2::sel!(onPlayerInfo:),
                Some(ns_string!("com.apple.Music.playerInfo")),
                None,
            );
        }
        observer
    }
}