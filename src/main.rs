mod artwork;
mod discord_ipc;
mod music;
mod preview_ui;

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSApplication, NSApplicationActivationPolicy, NSBaselineOffsetAttributeName,
    NSButton, NSButtonType, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular, NSForegroundColorAttributeName,
    NSImage, NSPopover, NSPopoverBehavior, NSPopoverDelegate, NSRunningApplication, NSStatusBar,
    NSStatusItem, NSVariableStatusItemLength, NSViewController,
};
use objc2_foundation::{
    ns_string, NSAttributedString, NSBundle, NSDictionary, NSNotification, NSNumber, NSObject,
    NSObjectProtocol, NSPoint, NSRect, NSRectEdge, NSSize, NSString, NSURLCache, NSUserDefaults,
};

use artwork::{ArtworkCache, ResolvedArtwork};
use discord_ipc::{DiscordActivity, DiscordAssets, DiscordIpcClient, DiscordTimestamps};
use music::{query_current_track, query_exact_position, MusicObserver, TrackInfo};
use preview_ui::{nsimage_from_bytes, DiscordPreviewView, PreviewState};

const LAUNCH_AGENT_LABEL: &str = "com.aptied.app";
const POPOVER_W: f64 = 436.0;
const POPOVER_H_COMPACT: f64 = 108.0;
const POPOVER_H_FULL: f64 = 204.0;
const SEEK_DRIFT_THRESHOLD_SECS: f64 = 1.2;
const SEEK_RPC_DEBOUNCE: Duration = Duration::from_millis(400);

fn load_show_preview_pref() -> bool {
    let defaults = NSUserDefaults::standardUserDefaults();
    !defaults.boolForKey(ns_string!("show_preview_disabled"))
}

fn save_show_preview_pref(enabled: bool) {
    let defaults = NSUserDefaults::standardUserDefaults();
    defaults.setBool_forKey(!enabled, ns_string!("show_preview_disabled"));
}

fn launch_agent_plist_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist"))
}

fn is_launch_at_login_enabled() -> bool {
    launch_agent_plist_path().exists()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn set_launch_at_login(enabled: bool) {
    let plist_path = launch_agent_plist_path();

    if !enabled {
        let _ = Command::new("launchctl")
            .args(["remove", LAUNCH_AGENT_LABEL])
            .output();
        let _ = fs::remove_file(&plist_path);
        return;
    }

    let Some(exe_ns) = NSBundle::mainBundle().executablePath() else {
        return;
    };
    let exe_path = xml_escape(&exe_ns.to_string());

    if let Some(parent) = plist_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let plist_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCH_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_path}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
</dict>
</plist>
"#
    );

    let _ = fs::write(&plist_path, plist_xml);
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TimerMode {
    Off,
    Fast,    // 1.0s: popover open, artwork resolving, or seek RPC debounce pending
    Playing, // 1.5s: popover hidden, track playing (background slider seek detection)
    Slow,    // 5.0s: waiting for Discord IPC while not playing
}

pub(crate) struct AppController {
    discord: DiscordIpcClient,
    artwork_cache: ArtworkCache,
    current_track: Option<TrackInfo>,
    current_art: ResolvedArtwork,
    cached_album_img: Option<Retained<NSImage>>,
    cached_artist_img: Option<Retained<NSImage>>,
    preview_view: Retained<DiscordPreviewView>,
    login_checkbox: Retained<NSButton>,
    preview_checkbox: Retained<NSButton>,
    quit_button: Retained<NSButton>,
    popover: Retained<NSPopover>,
    status_item: Retained<NSStatusItem>,
    show_preview: bool,
    last_popover_close: Option<Instant>,
    art_tx: mpsc::Sender<(String, String, ResolvedArtwork)>,
    art_rx: mpsc::Receiver<(String, String, ResolvedArtwork)>,
    pending_artwork: bool,
    pending_rpc_sync: Option<Instant>,
    timer: Option<Retained<AnyObject>>,
    timer_mode: TimerMode,
    timer_target: *const AnyObject,
}

impl AppController {
    fn is_playing(&self) -> bool {
        self.current_track.as_ref().is_some_and(|t| t.is_playing)
    }

    fn desired_timer_mode(&self) -> TimerMode {
        if self.popover.isShown() || self.pending_artwork || self.pending_rpc_sync.is_some() {
            TimerMode::Fast
        } else if self.is_playing() {
            TimerMode::Playing
        } else if !self.discord.is_connected() {
            TimerMode::Slow
        } else {
            TimerMode::Off
        }
    }

    fn update_timer(&mut self) {
        let desired = self.desired_timer_mode();
        if desired == self.timer_mode {
            return;
        }

        if let Some(old_timer) = self.timer.take() {
            unsafe {
                let _: () = msg_send![&*old_timer, invalidate];
            }
        }
        self.timer_mode = desired;

        let interval = match desired {
            TimerMode::Off => return,
            TimerMode::Fast => 1.0f64,
            TimerMode::Playing => 1.5f64,
            TimerMode::Slow => 5.0f64,
        };

        if self.timer_target.is_null() {
            return;
        }

        unsafe {
            let target = &*self.timer_target;
            let new_timer: Option<Retained<AnyObject>> = msg_send![
                objc2::class!(NSTimer),
                scheduledTimerWithTimeInterval: interval,
                target: target,
                selector: objc2::sel!(tick:),
                userInfo: Option::<&NSObject>::None,
                repeats: true
            ];
            self.timer = new_timer;
        }
    }

    fn apply_popover_layout(&self) {
        let pop_h = if self.show_preview {
            POPOVER_H_FULL
        } else {
            POPOVER_H_COMPACT
        };
        let ctrl_y = pop_h - 38.0;

        let size = NSSize::new(POPOVER_W, pop_h);
        self.preview_view.setFrameSize(size);
        self.popover.setContentSize(size);

        self.login_checkbox
            .setFrameOrigin(NSPoint::new(22.0, ctrl_y));
        self.preview_checkbox
            .setFrameOrigin(NSPoint::new(152.0, ctrl_y));
        self.quit_button
            .setFrameOrigin(NSPoint::new(368.0, ctrl_y - 1.0));
    }

    fn sync_track(&mut self, track: Option<TrackInfo>) {
        self.current_track = track.clone();
        self.pending_rpc_sync = None;

        match track {
            None => {
                self.discord.set_activity(None);
                self.refresh_preview();
            }
            Some(ref t) if !t.is_playing => {
                self.discord.set_activity(None);
                self.refresh_preview();
            }
            Some(ref t) => {
                if let Some(cached) = self.artwork_cache.get(&t.artist, &t.album, &t.title) {
                    let needs_bytes = cached.album_url.is_some() && cached.album_bytes.is_none();
                    self.apply_resolved_artwork(cached);
                    self.pending_artwork = needs_bytes;
                    self.push_discord_activity(t);
                    self.refresh_preview();

                    if needs_bytes {
                        self.spawn_artwork_resolve(t);
                    }
                } else {
                    self.apply_resolved_artwork(ResolvedArtwork::default());
                    self.pending_artwork = true;
                    self.push_discord_activity(t);
                    self.refresh_preview();
                    self.spawn_artwork_resolve(t);
                }
            }
        }

        self.update_timer();
    }

    fn poll_playback_drift(&mut self) {
        let Some(track) = self.current_track.as_mut() else {
            return;
        };
        if !track.is_playing {
            return;
        }

        let Some(actual_pos) = query_exact_position() else {
            return;
        };

        // Avoid emitting a redundant RPC packet in the final 1.5s before track rollover
        if track.duration_secs > 0.0 && (track.duration_secs - actual_pos) < 1.5 {
            return;
        }

        let expected_pos = track.expected_position_secs();
        if (actual_pos - expected_pos).abs() > SEEK_DRIFT_THRESHOLD_SECS {
            track.apply_seek(actual_pos);
            self.pending_rpc_sync = Some(Instant::now() + SEEK_RPC_DEBOUNCE);
            self.refresh_preview();
        }
    }

    fn apply_resolved_artwork(&mut self, resolved: ResolvedArtwork) {
        self.cached_album_img = resolved.album_bytes.as_deref().and_then(nsimage_from_bytes);
        self.cached_artist_img = resolved
            .artist_bytes
            .as_deref()
            .and_then(nsimage_from_bytes);
        self.current_art = resolved;
    }

    fn spawn_artwork_resolve(&self, track: &TrackInfo) {
        let tx = self.art_tx.clone();
        let artist = track.artist.clone();
        let album = track.album.clone();
        let title = track.title.clone();
        self.artwork_cache.resolve_async(
            artist.clone(),
            album.clone(),
            title,
            move |resolved| {
                let _ = tx.send((artist, album, resolved));
            },
        );
    }

    fn drain_artwork_results(&mut self) {
        while let Ok((artist, album, resolved)) = self.art_rx.try_recv() {
            self.pending_artwork = false;
            if let Some(t) = self.current_track.clone() {
                if t.artist == artist && t.album == album {
                    self.apply_resolved_artwork(resolved);
                    if t.is_playing {
                        self.push_discord_activity(&t);
                    }
                    self.refresh_preview();
                }
            }
        }
    }

    fn push_discord_activity(&mut self, track: &TrackInfo) {
        let activity = DiscordActivity {
            activity_type: 2,
            details: track.title.clone(),
            state: track.artist.clone(),
            timestamps: Some(DiscordTimestamps {
                start: Some(track.start_ms),
                end: Some(track.end_ms),
            }),
            assets: Some(DiscordAssets {
                large_image: self.current_art.album_url.clone(),
                large_text: if track.album.is_empty() {
                    None
                } else {
                    Some(track.album.clone())
                },
                small_image: self
                    .current_art
                    .artist_url
                    .clone()
                    .or_else(|| Some("apple_music".to_string())),
                small_text: Some(track.artist.clone()),
            }),
        };
        self.discord.set_activity(Some(&activity));
    }

    fn refresh_preview(&self) {
        self.preview_view.update(PreviewState {
            show_preview: self.show_preview,
            track: self.current_track.clone(),
            album_image: self.cached_album_img.clone(),
            artist_image: self.cached_artist_img.clone(),
            discord_connected: self.discord.is_connected(),
        });
    }
}

pub struct MenuHandlerIvars {
    pub(crate) controller: Rc<RefCell<AppController>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuHandlerIvars]
    pub struct MenuHandler;

    unsafe impl NSObjectProtocol for MenuHandler {}

    unsafe impl NSPopoverDelegate for MenuHandler {
        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _notif: &NSNotification) {
            let mut ctrl = self.ivars().controller.borrow_mut();
            ctrl.last_popover_close = Some(Instant::now());
            ctrl.update_timer();
        }
    }

    impl MenuHandler {
        #[unsafe(method(initialSync:))]
        fn initial_sync(&self, _sender: Option<&NSObject>) {
            let mut ctrl = self.ivars().controller.borrow_mut();
            if ctrl.current_track.is_none() {
                if let Some(track) = query_current_track() {
                    ctrl.sync_track(Some(track));
                }
            }
        }

        #[unsafe(method(toggleLaunchAtLogin:))]
        fn toggle_launch_at_login(&self, sender: Option<&NSButton>) {
            if let Some(btn) = sender {
                let enabled = btn.state() == NSControlStateValueOn;
                set_launch_at_login(enabled);
            }
        }

        #[unsafe(method(toggleShowPreview:))]
        fn toggle_show_preview(&self, sender: Option<&NSButton>) {
            let Some(btn) = sender else {
                return;
            };
            let enabled = btn.state() == NSControlStateValueOn;
            save_show_preview_pref(enabled);

            let mut ctrl = self.ivars().controller.borrow_mut();
            ctrl.show_preview = enabled;
            ctrl.apply_popover_layout();

            if enabled && ctrl.current_track.is_none() {
                if let Some(track) = query_current_track() {
                    ctrl.sync_track(Some(track));
                    return;
                }
            }

            ctrl.refresh_preview();
            ctrl.update_timer();
        }

        #[unsafe(method(togglePopover:))]
        fn toggle_popover(&self, _sender: Option<&NSObject>) {
            let mtm = MainThreadMarker::from(self);
            let mut ctrl = self.ivars().controller.borrow_mut();

            if ctrl.popover.isShown() {
                unsafe { ctrl.popover.performClose(None) };
                return;
            }

            // Transient popovers dismiss on mouseDown before the status button's mouseUp fires
            if let Some(closed_at) = ctrl.last_popover_close.take() {
                if closed_at.elapsed() < Duration::from_millis(200) {
                    return;
                }
            }

            if let Some(track) = query_current_track() {
                ctrl.sync_track(Some(track));
            } else {
                if !ctrl.discord.is_connected() {
                    ctrl.discord.ensure_connected();
                }
                ctrl.refresh_preview();
            }

            ctrl.apply_popover_layout();
            if let Some(button) = ctrl.status_item.button(mtm) {
                ctrl.popover.showRelativeToRect_ofView_preferredEdge(
                    button.bounds(),
                    &button,
                    NSRectEdge::MinY,
                );
            }
            ctrl.update_timer();
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _timer: Option<&NSObject>) {
            let mut ctrl = self.ivars().controller.borrow_mut();

            if ctrl.pending_artwork {
                ctrl.drain_artwork_results();
            }

            ctrl.poll_playback_drift();

            if let Some(deadline) = ctrl.pending_rpc_sync {
                if Instant::now() >= deadline {
                    ctrl.pending_rpc_sync = None;
                    if let Some(t) = ctrl.current_track.clone() {
                        if t.is_playing {
                            ctrl.push_discord_activity(&t);
                        }
                    }
                }
            }

            if !ctrl.discord.is_connected() {
                if let Some(t) = ctrl.current_track.clone() {
                    if t.is_playing && ctrl.discord.ensure_connected() {
                        ctrl.push_discord_activity(&t);
                        ctrl.refresh_preview();
                    }
                } else if ctrl.popover.isShown() && ctrl.discord.ensure_connected() {
                    ctrl.refresh_preview();
                }
            }

            if ctrl.popover.isShown() && ctrl.show_preview {
                ctrl.preview_view.setNeedsDisplay(true);
            }

            ctrl.update_timer();
        }
    }
);

fn build_checkbox(
    mtm: MainThreadMarker,
    frame: NSRect,
    title: &NSString,
    checked: bool,
) -> Retained<NSButton> {
    let checkbox: Retained<NSButton> =
        unsafe { msg_send![NSButton::alloc(mtm), initWithFrame: frame] };
    checkbox.setButtonType(NSButtonType::Switch);
    checkbox.setAllowsMixedState(false);

    let font = unsafe { NSFont::systemFontOfSize_weight(11.5, NSFontWeightMedium) };
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(0.710, 0.729, 0.757, 1.0);
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let vals: [&AnyObject; 2] = [&font, &color];
    let attrs = NSDictionary::from_slices(&keys, &vals);
    let attr_title = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            title,
            Some(&attrs),
        )
    };
    checkbox.setAttributedTitle(&attr_title);

    checkbox.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });

    checkbox
}

fn build_quit_button(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSButton> {
    let btn: Retained<NSButton> =
        unsafe { msg_send![NSButton::alloc(mtm), initWithFrame: frame] };
    btn.setButtonType(NSButtonType::MomentaryChange);
    btn.setBordered(false);
    btn.setKeyEquivalent(ns_string!("q"));

    let font = unsafe { NSFont::systemFontOfSize_weight(12.5, NSFontWeightMedium) };
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(0.710, 0.729, 0.757, 1.0);
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let vals: [&AnyObject; 2] = [&font, &color];
    let attrs = NSDictionary::from_slices(&keys, &vals);
    let attr_title = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            ns_string!("Quit"),
            Some(&attrs),
        )
    };
    btn.setAttributedTitle(&attr_title);

    btn
}

fn main() {
    let mtm = MainThreadMarker::new().expect("Must run on main thread");
    if let Some(bundle_id) = NSBundle::mainBundle().bundleIdentifier() {
        if NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_id).len() > 1 {
            return;
        }
    }

    // Disable Foundation's HTTP response cache (artwork_cache.json handles persistence)
    let url_cache = NSURLCache::sharedURLCache();
    url_cache.setMemoryCapacity(0);
    url_cache.setDiskCapacity(0);
    url_cache.removeAllCachedResponses();

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let initial_show_preview = load_show_preview_pref();
    let initial_pop_h = if initial_show_preview {
        POPOVER_H_FULL
    } else {
        POPOVER_H_COMPACT
    };
    let initial_ctrl_y = initial_pop_h - 38.0;

    let view_frame = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(POPOVER_W, initial_pop_h),
    );
    let preview_view = DiscordPreviewView::new(mtm, view_frame);

    let login_frame = NSRect::new(NSPoint::new(22.0, initial_ctrl_y), NSSize::new(124.0, 20.0));
    let login_checkbox = build_checkbox(
        mtm,
        login_frame,
        ns_string!("Start at login"),
        is_launch_at_login_enabled(),
    );
    preview_view.addSubview(&login_checkbox);

    let preview_frame = NSRect::new(
        NSPoint::new(152.0, initial_ctrl_y),
        NSSize::new(120.0, 20.0),
    );
    let preview_checkbox = build_checkbox(
        mtm,
        preview_frame,
        ns_string!("Show preview"),
        initial_show_preview,
    );
    preview_view.addSubview(&preview_checkbox);

    let quit_frame = NSRect::new(
        NSPoint::new(368.0, initial_ctrl_y - 1.0),
        NSSize::new(48.0, 22.0),
    );
    let quit_button = build_quit_button(mtm, quit_frame);
    preview_view.addSubview(&quit_button);

    let view_controller = NSViewController::new(mtm);
    view_controller.setView(&preview_view);

    let popover = NSPopover::new(mtm);
    popover.setBehavior(NSPopoverBehavior::Transient);
    popover.setAnimates(true);
    popover.setContentSize(NSSize::new(POPOVER_W, initial_pop_h));
    popover.setContentViewController(Some(&view_controller));
    if let Some(dark) = NSAppearance::appearanceNamed(ns_string!("NSAppearanceNameDarkAqua")) {
        popover.setAppearance(Some(&dark));
    }

    let status_bar = NSStatusBar::systemStatusBar();
    let status_item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = status_item.button(mtm) {
        let icon_font = unsafe { NSFont::systemFontOfSize_weight(17.5, NSFontWeightRegular) };
        let baseline = NSNumber::new_f64(-1.5);
        let keys = unsafe { [NSFontAttributeName, NSBaselineOffsetAttributeName] };
        let vals: [&AnyObject; 2] = [&icon_font, &baseline];
        let attrs = NSDictionary::from_slices(&keys, &vals);
        let icon_title = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                ns_string!("⋈"),
                Some(&attrs),
            )
        };
        button.setAttributedTitle(&icon_title);
    }

    let (art_tx, art_rx) = mpsc::channel();
    let controller = Rc::new(RefCell::new(AppController {
        discord: DiscordIpcClient::new(),
        artwork_cache: ArtworkCache::new(),
        current_track: None,
        current_art: ResolvedArtwork::default(),
        cached_album_img: None,
        cached_artist_img: None,
        preview_view,
        login_checkbox: login_checkbox.clone(),
        preview_checkbox: preview_checkbox.clone(),
        quit_button: quit_button.clone(),
        popover: popover.clone(),
        status_item: status_item.clone(),
        show_preview: initial_show_preview,
        last_popover_close: None,
        art_tx,
        art_rx,
        pending_artwork: false,
        pending_rpc_sync: None,
        timer: None,
        timer_mode: TimerMode::Off,
        timer_target: ptr::null(),
    }));

    controller.borrow().refresh_preview();

    let handler_alloc = mtm.alloc().set_ivars(MenuHandlerIvars {
        controller: controller.clone(),
    });
    let handler: Retained<MenuHandler> = unsafe { msg_send![super(handler_alloc), init] };

    popover.setDelegate(Some(ProtocolObject::from_ref(&*handler)));

    if let Some(button) = status_item.button(mtm) {
        unsafe {
            button.setTarget(Some(&handler));
            button.setAction(Some(objc2::sel!(togglePopover:)));
        }
    }

    unsafe {
        login_checkbox.setTarget(Some(&handler));
        login_checkbox.setAction(Some(objc2::sel!(toggleLaunchAtLogin:)));

        preview_checkbox.setTarget(Some(&handler));
        preview_checkbox.setAction(Some(objc2::sel!(toggleShowPreview:)));

        quit_button.setTarget(Some(&app));
        quit_button.setAction(Some(objc2::sel!(terminate:)));
    }

    {
        let mut ctrl = controller.borrow_mut();
        ctrl.timer_target = &*handler as *const MenuHandler as *const AnyObject;
        ctrl.update_timer();
    }

    let ctrl_for_obs = controller.clone();
    let _observer = MusicObserver::register(mtm, move |track| {
        ctrl_for_obs.borrow_mut().sync_track(track);
    });

    unsafe {
        let _: () = msg_send![
            &*handler,
            performSelector: objc2::sel!(initialSync:),
            withObject: Option::<&NSObject>::None,
            afterDelay: 0.15f64
        ];
    }

    app.run();
}