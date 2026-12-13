use std::fs;
use std::path::PathBuf;
use std::process::Command;

use objc2_foundation::{ns_string, NSBundle, NSUserDefaults};

const LAUNCH_AGENT_LABEL: &str = "com.aptied.app";

pub(crate) fn load_show_preview_pref() -> bool {
    let defaults = NSUserDefaults::standardUserDefaults();
    !defaults.boolForKey(ns_string!("show_preview_disabled"))
}

pub(crate) fn save_show_preview_pref(enabled: bool) {
    let defaults = NSUserDefaults::standardUserDefaults();
    defaults.setBool_forKey(!enabled, ns_string!("show_preview_disabled"));
}

fn launch_agent_plist_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist"))
}

pub(crate) fn is_launch_at_login_enabled() -> bool {
    launch_agent_plist_path().exists()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) fn set_launch_at_login(enabled: bool) {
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