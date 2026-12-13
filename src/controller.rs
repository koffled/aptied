use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSButton, NSControlStateValueOn, NSImage, NSLayoutConstraint, NSMenu, NSPopover,
    NSPopoverDelegate, NSStatusItem, NSTextField, NSView,
};
use objc2_foundation::{ns_string, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRectEdge};

use crate::artwork::{cache_key, ArtworkCache, ResolvedArtwork};
use crate::discord_ipc::{DiscordActivity, DiscordAssets, DiscordIpcClient, DiscordTimestamps};
use crate::music::{query_current_track, query_exact_position, TrackInfo};
use crate::popover::PopoverWidgets;
use crate::prefs::{save_show_preview_pref, set_launch_at_login};
use crate::preview_ui::{
    nsimage_from_bytes, DiscordPreviewView, PreviewState, StatusDotView, PREVIEW_H_ACTIVE,
    PREVIEW_H_EMPTY,
};

const SEEK_DRIFT_THRESHOLD_SECS: f64 = 1.2;
const SEEK_RPC_DEBOUNCE: Duration = Duration::from_millis(400);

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
    root_view: Retained<NSView>,
    status_dot: Retained<StatusDotView>,
    status_label: Retained<NSTextField>,
    more_button: Retained<NSButton>,
    more_menu: Retained<NSMenu>,
    preview_view: Retained<DiscordPreviewView>,
    preview_height_constraint: Retained<NSLayoutConstraint>,
    popover: Retained<NSPopover>,
    status_item: Retained<NSStatusItem>,
    show_preview: bool,
    last_popover_close: Option<Instant>,
    art_tx: mpsc::Sender<(String, ResolvedArtwork)>,
    art_rx: mpsc::Receiver<(String, ResolvedArtwork)>,
    pending_artwork_key: Option<String>,
    pending_rpc_sync: Option<Instant>,
    timer: Option<Retained<AnyObject>>,
    timer_mode: TimerMode,
    timer_target: *const AnyObject,
}

impl AppController {
    pub(crate) fn new(widgets: &PopoverWidgets, show_preview: bool) -> Rc<RefCell<Self>> {
        let (art_tx, art_rx) = mpsc::channel();
        let controller = Rc::new(RefCell::new(Self {
            discord: DiscordIpcClient::new(),
            artwork_cache: ArtworkCache::new(),
            current_track: None,
            current_art: ResolvedArtwork::default(),
            cached_album_img: None,
            cached_artist_img: None,
            root_view: widgets.root_view.clone(),
            status_dot: widgets.status_dot.clone(),
            status_label: widgets.status_label.clone(),
            more_button: widgets.more_button.clone(),
            more_menu: widgets.more_menu.clone(),
            preview_view: widgets.preview_view.clone(),
            preview_height_constraint: widgets.preview_height_constraint.clone(),
            popover: widgets.popover.clone(),
            status_item: widgets.status_item.clone(),
            show_preview,
            last_popover_close: None,
            art_tx,
            art_rx,
            pending_artwork_key: None,
            pending_rpc_sync: None,
            timer: None,
            timer_mode: TimerMode::Off,
            timer_target: ptr::null(),
        }));

        controller.borrow().refresh_preview();
        controller
    }

    fn is_playing(&self) -> bool {
        self.current_track.as_ref().is_some_and(|t| t.is_playing)
    }

    fn desired_timer_mode(&self) -> TimerMode {
        if self.popover.isShown()
            || self.pending_artwork_key.is_some()
            || self.pending_rpc_sync.is_some()
        {
            TimerMode::Fast
        } else if self.is_playing() {
            TimerMode::Playing
        } else if !self.discord.is_connected() {
            TimerMode::Slow
        } else {
            TimerMode::Off
        }
    }

    pub(crate) fn update_timer(&mut self) {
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

    fn update_popover_size(&self) {
        let target_h = if self.current_track.is_some() {
            PREVIEW_H_ACTIVE
        } else {
            PREVIEW_H_EMPTY
        };
        self.preview_height_constraint.setConstant(target_h);
        self.preview_view.setHidden(!self.show_preview);

        self.root_view.layoutSubtreeIfNeeded();
        let fitting = self.root_view.fittingSize();
        if fitting.width > 0.0 && fitting.height > 0.0 {
            self.popover.setContentSize(fitting);
        }
    }

    pub(crate) fn sync_track(&mut self, track: Option<TrackInfo>) {
        self.current_track = track.clone();
        self.pending_rpc_sync = None;

        match track {
            None => {
                self.pending_artwork_key = None;
                self.discord.set_activity(None);
                self.refresh_preview();
            }
            Some(ref t) if !t.is_playing => {
                self.pending_artwork_key = None;
                self.discord.set_activity(None);
                self.refresh_preview();
            }
            Some(ref t) => {
                let key = cache_key(&t.artist, &t.album, &t.title);
                let needs_fetch = self.artwork_cache.needs_fetch(&t.artist, &t.album, &t.title);

                if let Some(cached) = self.artwork_cache.get(&t.artist, &t.album, &t.title) {
                    self.apply_resolved_artwork(cached);
                } else {
                    self.apply_resolved_artwork(ResolvedArtwork::default());
                }

                if needs_fetch {
                    self.pending_artwork_key = Some(key);
                    self.push_discord_activity(t);
                    self.refresh_preview();
                    self.spawn_artwork_resolve(t);
                } else {
                    self.pending_artwork_key = None;
                    self.push_discord_activity(t);
                    self.refresh_preview();
                }
            }
        }

        self.update_timer();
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
        let key = cache_key(&artist, &album, &title);
        self.artwork_cache
            .resolve_async(artist, album, title, move |resolved| {
                let _ = tx.send((key, resolved));
            });
    }

    fn drain_artwork_results(&mut self) {
        while let Ok((key, resolved)) = self.art_rx.try_recv() {
            if self.pending_artwork_key.as_deref() == Some(key.as_str()) {
                self.pending_artwork_key = None;
            }
            if let Some(t) = self.current_track.clone() {
                if cache_key(&t.artist, &t.album, &t.title) == key {
                    self.apply_resolved_artwork(resolved);
                    if t.is_playing {
                        self.push_discord_activity(&t);
                    }
                    self.refresh_preview();
                }
            }
        }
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
        let connected = self.discord.is_connected();
        self.status_dot.set_connected(connected);
        self.status_label.setStringValue(if connected {
            ns_string!("Connected")
        } else {
            ns_string!("Discord Offline")
        });

        self.preview_view.update(PreviewState {
            track: self.current_track.clone(),
            album_image: self.cached_album_img.clone(),
            artist_image: self.cached_artist_img.clone(),
        });
        self.update_popover_size();
    }
}

pub(crate) struct MenuHandlerIvars {
    pub(crate) controller: Rc<RefCell<AppController>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuHandlerIvars]
    pub(crate) struct MenuHandler;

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

            if enabled && ctrl.current_track.is_none() {
                if let Some(track) = query_current_track() {
                    ctrl.sync_track(Some(track));
                    return;
                }
            }

            ctrl.refresh_preview();
            ctrl.update_timer();
        }

        #[unsafe(method(showMoreMenu:))]
        fn show_more_menu(&self, _sender: Option<&NSObject>) {
            let ctrl = self.ivars().controller.borrow();
            let menu = ctrl.more_menu.clone();
            let button = ctrl.more_button.clone();
            drop(ctrl);

            let _: bool = menu.popUpMenuPositioningItem_atLocation_inView(
                None,
                NSPoint::new(0.0, -4.0),
                Some(&button),
            );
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

            ctrl.update_popover_size();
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

            ctrl.drain_artwork_results();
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

pub(crate) fn wire_handlers(
    mtm: MainThreadMarker,
    controller: &Rc<RefCell<AppController>>,
    widgets: &PopoverWidgets,
) -> Retained<MenuHandler> {
    let handler_alloc = mtm.alloc().set_ivars(MenuHandlerIvars {
        controller: controller.clone(),
    });
    let handler: Retained<MenuHandler> = unsafe { msg_send![super(handler_alloc), init] };

    widgets
        .popover
        .setDelegate(Some(ProtocolObject::from_ref(&*handler)));

    if let Some(button) = widgets.status_item.button(mtm) {
        unsafe {
            button.setTarget(Some(&handler));
            button.setAction(Some(objc2::sel!(togglePopover:)));
        }
    }

    unsafe {
        widgets.login_checkbox.setTarget(Some(&handler));
        widgets
            .login_checkbox
            .setAction(Some(objc2::sel!(toggleLaunchAtLogin:)));

        widgets.preview_checkbox.setTarget(Some(&handler));
        widgets
            .preview_checkbox
            .setAction(Some(objc2::sel!(toggleShowPreview:)));

        widgets.more_button.setTarget(Some(&handler));
        widgets
            .more_button
            .setAction(Some(objc2::sel!(showMoreMenu:)));
    }

    {
        let mut ctrl = controller.borrow_mut();
        ctrl.timer_target = &*handler as *const MenuHandler as *const AnyObject;
        ctrl.update_timer();
    }

    unsafe {
        let _: () = msg_send![
            &*handler,
            performSelector: objc2::sel!(initialSync:),
            withObject: Option::<&NSObject>::None,
            afterDelay: 0.15f64
        ];
    }

    handler
}