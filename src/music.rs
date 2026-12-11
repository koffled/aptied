use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{
    ns_string, NSAppleEventDescriptor, NSAppleScript, NSDictionary,
    NSDistributedNotificationCenter, NSNotification, NSNumber, NSObject, NSObjectProtocol,
    NSString,
};

#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    pub is_playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub position_secs: f64,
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

    let mut info = TrackInfo {
        is_playing: state_str == "Playing",
        title,
        artist,
        album,
        duration_secs: total_ms / 1000.0,
        position_secs,
        start_ms: 0,
        end_ms: 0,
    };
    info.recompute_timestamps();
    Some(info)
}

fn query_exact_position() -> Option<f64> {
    if !is_music_app_running() {
        return None;
    }
    let source = ns_string!(r#"tell application "Music" to return (player position as string)"#);
    let val = run_applescript(source)?;
    val.replace(',', ".").parse::<f64>().ok()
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
