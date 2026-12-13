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
    NSApplication, NSApplicationActivationPolicy, NSBaselineOffsetAttributeName, NSBox, NSBoxType,
    NSButton, NSButtonType, NSColor, NSControlSize, NSControlStateValueOff,
    NSControlStateValueOn, NSFont, NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular,
    NSFontWeightSemibold, NSImage, NSImageSymbolConfiguration, NSLayoutAttribute,
    NSLayoutConstraint, NSMenu, NSMenuItem, NSPopover, NSPopoverBehavior, NSPopoverDelegate,
    NSRunningApplication, NSStackView, NSStatusBar, NSStatusItem, NSTextField,
    NSUserInterfaceLayoutOrientation, NSVariableStatusItemLength, NSView, NSViewController,
};
use objc2_foundation::{
    ns_string, NSArray, NSAttributedString, NSBundle, NSDictionary, NSEdgeInsets, NSNotification,
    NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRectEdge, NSSize, NSString,
    NSURLCache, NSUserDefaults,
};

use artwork::{ArtworkCache, ResolvedArtwork};
use discord_ipc::{DiscordActivity, DiscordAssets, DiscordIpcClient, DiscordTimestamps};
use music::{query_current_track, query_exact_position, MusicObserver, TrackInfo};
use preview_ui::{
    nsimage_from_bytes, resolve_app_version, DiscordPreviewView, PreviewState, StatusDotView,
    PREVIEW_H_ACTIVE, PREVIEW_H_EMPTY,
};

const LAUNCH_AGENT_LABEL: &str = "com.aptied.app";
const POPOVER_W: f64 = 368.0;
const CONTENT_W: f64 = POPOVER_W - 32.0; // 16 pt leading/trailing HIG margins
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

fn build_native_checkbox(
    mtm: MainThreadMarker,
    title: &NSString,
    checked: bool,
) -> Retained<NSButton> {
    let checkbox: Retained<NSButton> =
        unsafe { msg_send![NSButton::alloc(mtm), initWithFrame: NSRect::ZERO] };
    checkbox.setTranslatesAutoresizingMaskIntoConstraints(false);
    checkbox.setButtonType(NSButtonType::Switch);
    checkbox.setAllowsMixedState(false);
    checkbox.setControlSize(NSControlSize::Regular);
    checkbox.setTitle(title);
    let font = unsafe { NSFont::systemFontOfSize_weight(12.5, NSFontWeightMedium) };
    checkbox.setFont(Some(&font));
    checkbox.setState(if checked {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    checkbox
}

fn build_more_button(mtm: MainThreadMarker) -> Retained<NSButton> {
    let btn: Retained<NSButton> =
        unsafe { msg_send![NSButton::alloc(mtm), initWithFrame: NSRect::ZERO] };
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    btn.setButtonType(NSButtonType::MomentaryChange);
    btn.setBordered(false);
    btn.setToolTip(Some(ns_string!("More options")));

    if let Some(symbol) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        ns_string!("ellipsis.circle"),
        Some(ns_string!("More options")),
    ) {
        let cfg = unsafe {
            NSImageSymbolConfiguration::configurationWithPointSize_weight(14.5, NSFontWeightMedium)
        };
        let configured = symbol.imageWithSymbolConfiguration(&cfg).unwrap_or(symbol);
        configured.setTemplate(true);
        btn.setImage(Some(&configured));
        btn.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    } else {
        btn.setTitle(ns_string!("…"));
    }

    NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
        &*btn.widthAnchor().constraintEqualToConstant(22.0),
        &*btn.heightAnchor().constraintEqualToConstant(22.0),
    ]));

    btn
}

fn build_more_menu(mtm: MainThreadMarker, app: &NSApplication) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);

    let version_str = NSString::from_str(&format!("aptied {}", resolve_app_version()));
    let version_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &version_str,
            None,
            ns_string!(""),
        )
    };
    version_item.setEnabled(false);
    menu.addItem(&version_item);

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let quit_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Quit aptied"),
            Some(objc2::sel!(terminate:)),
            ns_string!("q"),
        )
    };
    unsafe {
        quit_item.setTarget(Some(app));
    }
    menu.addItem(&quit_item);

    menu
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

    let root_view: Retained<NSView> =
        unsafe { msg_send![NSView::alloc(mtm), initWithFrame: NSRect::ZERO] };
    root_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    // 1. Header Bar: "aptied" + accessible status pill + overflow menu ("…")
    let header_row: Retained<NSView> =
        unsafe { msg_send![NSView::alloc(mtm), initWithFrame: NSRect::ZERO] };
    header_row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let title_label = NSTextField::labelWithString(ns_string!("aptied"), mtm);
    title_label.setTranslatesAutoresizingMaskIntoConstraints(false);
    let title_font = unsafe { NSFont::systemFontOfSize_weight(13.0, NSFontWeightSemibold) };
    title_label.setFont(Some(&title_font));
    title_label.setTextColor(Some(&NSColor::labelColor()));

    let status_dot = StatusDotView::new(mtm);
    let status_label = NSTextField::labelWithString(ns_string!("Discord Offline"), mtm);
    status_label.setTranslatesAutoresizingMaskIntoConstraints(false);
    let status_font = unsafe { NSFont::systemFontOfSize_weight(11.5, NSFontWeightMedium) };
    status_label.setFont(Some(&status_font));
    status_label.setTextColor(Some(&NSColor::secondaryLabelColor()));

    let more_button = build_more_button(mtm);
    let more_menu = build_more_menu(mtm, &app);

    header_row.addSubview(&title_label);
    header_row.addSubview(&status_dot);
    header_row.addSubview(&status_label);
    header_row.addSubview(&more_button);

    NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
        &*header_row.widthAnchor().constraintEqualToConstant(CONTENT_W),
        &*header_row.heightAnchor().constraintEqualToConstant(22.0),
        &*title_label
            .leadingAnchor()
            .constraintEqualToAnchor(&header_row.leadingAnchor()),
        &*title_label
            .centerYAnchor()
            .constraintEqualToAnchor(&header_row.centerYAnchor()),
        &*more_button
            .trailingAnchor()
            .constraintEqualToAnchor(&header_row.trailingAnchor()),
        &*more_button
            .centerYAnchor()
            .constraintEqualToAnchor(&header_row.centerYAnchor()),
        &*status_label
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&more_button.leadingAnchor(), -8.0),
        &*status_label
            .centerYAnchor()
            .constraintEqualToAnchor(&header_row.centerYAnchor()),
        &*status_dot
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&status_label.leadingAnchor(), -5.0),
        &*status_dot
            .centerYAnchor()
            .constraintEqualToAnchor(&header_row.centerYAnchor()),
    ]));

    // 2. Adaptive Discord Rich Presence Preview Card
    let preview_view = DiscordPreviewView::new(
        mtm,
        NSRect::new(NSPoint::ZERO, NSSize::new(CONTENT_W, PREVIEW_H_EMPTY)),
    );
    preview_view.setTranslatesAutoresizingMaskIntoConstraints(false);
    preview_view.setHidden(!initial_show_preview);
    let preview_height_constraint = preview_view
        .heightAnchor()
        .constraintEqualToConstant(PREVIEW_H_EMPTY);

    NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
        &*preview_view
            .widthAnchor()
            .constraintEqualToConstant(CONTENT_W),
        &*preview_height_constraint,
    ]));

    // 3. Hairline Separator
    let separator = NSBox::new(mtm);
    separator.setTranslatesAutoresizingMaskIntoConstraints(false);
    separator.setBoxType(NSBoxType::Separator);
    NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
        &*separator.widthAnchor().constraintEqualToConstant(CONTENT_W),
    ]));

    // 4. Settings Footer Stack
    let login_checkbox = build_native_checkbox(
        mtm,
        ns_string!("Start at login"),
        is_launch_at_login_enabled(),
    );
    let preview_checkbox =
        build_native_checkbox(mtm, ns_string!("Show preview"), initial_show_preview);

    let controls_stack = NSStackView::new(mtm);
    controls_stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    controls_stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    controls_stack.setAlignment(NSLayoutAttribute::Leading);
    controls_stack.setSpacing(8.0);
    controls_stack.addArrangedSubview(&login_checkbox);
    controls_stack.addArrangedSubview(&preview_checkbox);
    NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
        &*controls_stack
            .widthAnchor()
            .constraintEqualToConstant(CONTENT_W),
    ]));

    // Main Vertical Stack
    let main_stack = NSStackView::new(mtm);
    main_stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    main_stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    main_stack.setAlignment(NSLayoutAttribute::Leading);
    main_stack.setSpacing(12.0);
    main_stack.setEdgeInsets(NSEdgeInsets {
        top: 14.0,
        left: 16.0,
        bottom: 14.0,
        right: 16.0,
    });
    main_stack.setDetachesHiddenViews(true);

    main_stack.addArrangedSubview(&header_row);
    main_stack.addArrangedSubview(&preview_view);
    main_stack.addArrangedSubview(&separator);
    main_stack.addArrangedSubview(&controls_stack);

    root_view.addSubview(&main_stack);
    NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
        &*root_view.widthAnchor().constraintEqualToConstant(POPOVER_W),
        &*main_stack
            .topAnchor()
            .constraintEqualToAnchor(&root_view.topAnchor()),
        &*main_stack
            .bottomAnchor()
            .constraintEqualToAnchor(&root_view.bottomAnchor()),
        &*main_stack
            .leadingAnchor()
            .constraintEqualToAnchor(&root_view.leadingAnchor()),
        &*main_stack
            .trailingAnchor()
            .constraintEqualToAnchor(&root_view.trailingAnchor()),
    ]));

    let view_controller = NSViewController::new(mtm);
    view_controller.setView(&root_view);

    // Inherit system Light/Dark appearance and native popover translucency
    let popover = NSPopover::new(mtm);
    popover.setBehavior(NSPopoverBehavior::Transient);
    popover.setAnimates(true);
    popover.setContentViewController(Some(&view_controller));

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
        root_view,
        status_dot,
        status_label,
        more_button: more_button.clone(),
        more_menu,
        preview_view,
        preview_height_constraint,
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

        more_button.setTarget(Some(&handler));
        more_button.setAction(Some(objc2::sel!(showMoreMenu:)));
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