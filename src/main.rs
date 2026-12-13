mod artwork;
mod controller;
mod discord_ipc;
mod music;
mod popover;
mod prefs;
mod preview_ui;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSRunningApplication};
use objc2_foundation::{NSBundle, NSURLCache};

use controller::{wire_handlers, AppController};
use music::MusicObserver;
use popover::build_popover_ui;
use prefs::{is_launch_at_login_enabled, load_show_preview_pref};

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
    let launch_at_login = is_launch_at_login_enabled();

    let widgets = build_popover_ui(mtm, &app, initial_show_preview, launch_at_login);
    let controller = AppController::new(&widgets, initial_show_preview);
    let _handler = wire_handlers(mtm, &controller, &widgets);

    let ctrl_for_obs = controller.clone();
    let _observer = MusicObserver::register(mtm, move |track| {
        ctrl_for_obs.borrow_mut().sync_track(track);
    });

    app.run();
}