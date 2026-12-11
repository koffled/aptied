use std::cell::RefCell;
use std::time::{SystemTime, UNIX_EPOCH};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSFontAttributeName, NSFontWeightBold, NSFontWeightRegular,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSView,
};
use objc2_foundation::{
    ns_string, NSAttributedString, NSBundle, NSData, NSDictionary, NSPoint, NSRect, NSSize,
    NSString,
};

use crate::music::TrackInfo;

#[derive(Clone, Default)]
pub struct PreviewState {
    pub show_preview: bool,
    pub track: Option<TrackInfo>,
    pub album_image: Option<Retained<NSImage>>,
    pub artist_image: Option<Retained<NSImage>>,
    pub discord_connected: bool,
}

pub struct CardViewIvars {
    pub state: RefCell<PreviewState>,
    pub app_version: String,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CardViewIvars]
    pub struct DiscordPreviewView;

    impl DiscordPreviewView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let state = self.ivars().state.borrow();
            let app_version = &self.ivars().app_version;
            let ctx = NSGraphicsContext::currentContext();

            // Inset card inside the popover so the native popover border + top triangle frame it
            let pad = 8.0;
            let card = NSRect::new(
                NSPoint::new(pad, pad),
                NSSize::new(bounds.size.width - pad * 2.0, bounds.size.height - pad * 2.0),
            );
            let cx = card.origin.x;
            let cy = card.origin.y;
            let cw = card.size.width;
            let radius = if state.show_preview { 12.0 } else { 10.0 };

            // Discord Dark surface (#2B2D31) + subtle border (#35373C)
            let card_bg = NSColor::colorWithSRGBRed_green_blue_alpha(0.169, 0.176, 0.192, 1.0);
            card_bg.setFill();
            let card_path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(card, radius, radius);
            card_path.fill();

            let border_color = NSColor::colorWithSRGBRed_green_blue_alpha(0.208, 0.216, 0.235, 1.0);
            border_color.setStroke();
            card_path.setLineWidth(1.0);
            card_path.stroke();

            // Discord IPC status dot (#23A55A online / #F23F43 disconnected) — always visible
            let status_color = if state.discord_connected {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.137, 0.647, 0.353, 1.0)
            } else {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.949, 0.247, 0.263, 1.0)
            };
            status_color.setFill();
            let dot_rect = NSRect::new(
                NSPoint::new(cx + cw - 24.0, cy + 18.0),
                NSSize::new(8.0, 8.0),
            );
            NSBezierPath::bezierPathWithOvalInRect(dot_rect).fill();

            // Header: "Listening to Apple Music" (#F2F3F5) — always visible
            let header_font = unsafe { NSFont::systemFontOfSize_weight(13.0, NSFontWeightSemibold) };
            let header_color = NSColor::colorWithSRGBRed_green_blue_alpha(0.949, 0.953, 0.961, 1.0);
            draw_text(
                "Listening to Apple Music",
                cx + 16.0,
                cy + 13.0,
                cw - 48.0,
                &header_font,
                &header_color,
            );

            let subtle = NSColor::colorWithSRGBRed_green_blue_alpha(0.580, 0.608, 0.643, 1.0);
            let note_font = unsafe { NSFont::systemFontOfSize_weight(10.5, NSFontWeightRegular) };
            let version_font =
                unsafe { NSFont::systemFontOfSize_weight(11.5, NSFontWeightRegular) };
            let disclaimer =
                "Note: If Music was already playing on launch, pause/resume once to sync.";

            // Version label aligned to the left of the Quit button (x = 368.0) in both modes
            let ctrl_y = bounds.size.height - 38.0;
            draw_text_right_aligned(app_version, 368.0, ctrl_y + 2.75, &version_font, &subtle);

            if !state.show_preview {
                draw_text(
                    disclaimer,
                    cx + 16.0,
                    cy + 37.0,
                    cw - 32.0,
                    &note_font,
                    &subtle,
                );
                return;
            }

            // Secondary Discord text (#B5BAC1)
            let muted = NSColor::colorWithSRGBRed_green_blue_alpha(0.710, 0.729, 0.757, 1.0);

            let Some(track) = &state.track else {
                let idle_font =
                    unsafe { NSFont::systemFontOfSize_weight(14.0, NSFontWeightRegular) };
                draw_text(
                    "Nothing playing in Apple Music",
                    cx + 16.0,
                    cy + 68.0,
                    cw - 32.0,
                    &idle_font,
                    &muted,
                );
                draw_text(
                    disclaimer,
                    cx + 16.0,
                    cy + 139.0,
                    cw - 32.0,
                    &note_font,
                    &subtle,
                );
                return;
            };

            // Large Album Cover (88x88 rounded square)
            let art_rect =
                NSRect::new(NSPoint::new(cx + 16.0, cy + 40.0), NSSize::new(88.0, 88.0));
            if let Some(ref c) = ctx {
                c.saveGraphicsState();
            }
            let art_clip =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(art_rect, 8.0, 8.0);
            art_clip.addClip();
            if let Some(img) = &state.album_image {
                img.drawInRect(art_rect);
            } else {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.208, 0.216, 0.235, 1.0).setFill();
                art_clip.fill();
            }
            if let Some(ref c) = ctx {
                c.restoreGraphicsState();
            }

            // Circular Artist Badge Overlay (bottom-right of album cover)
            let badge_outer =
                NSRect::new(NSPoint::new(cx + 80.0, cy + 104.0), NSSize::new(30.0, 30.0));
            card_bg.setFill();
            NSBezierPath::bezierPathWithOvalInRect(badge_outer).fill();

            let badge_inner =
                NSRect::new(NSPoint::new(cx + 82.5, cy + 106.5), NSSize::new(25.0, 25.0));
            if let Some(ref c) = ctx {
                c.saveGraphicsState();
            }
            let badge_clip = NSBezierPath::bezierPathWithOvalInRect(badge_inner);
            badge_clip.addClip();
            if let Some(artist_img) = &state.artist_image {
                artist_img.drawInRect(badge_inner);
            } else {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.345, 0.396, 0.949, 1.0).setFill();
                badge_clip.fill();
            }
            if let Some(ref c) = ctx {
                c.restoreGraphicsState();
            }

            // Track Title (Bold #FFFFFF), Artist, Album (#B5BAC1)
            let text_x = cx + 118.0;
            let text_w = (cx + cw) - text_x - 16.0;

            let title_font = unsafe { NSFont::systemFontOfSize_weight(15.0, NSFontWeightBold) };
            let white = NSColor::whiteColor();
            draw_text(&track.title, text_x, cy + 42.0, text_w, &title_font, &white);

            let sub_font = unsafe { NSFont::systemFontOfSize_weight(13.5, NSFontWeightRegular) };
            draw_text(&track.artist, text_x, cy + 63.0, text_w, &sub_font, &muted);
            draw_text(&track.album, text_x, cy + 82.0, text_w, &sub_font, &muted);

            // Elapsed & Total Time + Progress Bar (#4E5058 rail, #F2F3F5 fill)
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;

            let elapsed_secs = if track.is_playing {
                (now_ms.saturating_sub(track.start_ms) as f64 / 1000.0).min(track.duration_secs)
            } else {
                track.position_secs.min(track.duration_secs)
            };

            let elapsed_str = format_mm_ss(elapsed_secs);
            let total_str = format_mm_ss(track.duration_secs);
            let time_font =
                unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(12.0, NSFontWeightRegular) };

            draw_text(&elapsed_str, text_x, cy + 108.0, 44.0, &time_font, &muted);
            draw_text(
                &total_str,
                cx + cw - 54.0,
                cy + 108.0,
                42.0,
                &time_font,
                &muted,
            );

            let bar_x = text_x + 46.0;
            let bar_w = (cx + cw - 58.0) - bar_x;
            let bar_y = cy + 114.0;

            let rail_rect = NSRect::new(NSPoint::new(bar_x, bar_y), NSSize::new(bar_w, 4.0));
            NSColor::colorWithSRGBRed_green_blue_alpha(0.306, 0.314, 0.345, 1.0).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rail_rect, 2.0, 2.0).fill();

            let ratio = if track.duration_secs > 0.0 {
                (elapsed_secs / track.duration_secs).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let fill_rect =
                NSRect::new(NSPoint::new(bar_x, bar_y), NSSize::new(bar_w * ratio, 4.0));
            header_color.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(fill_rect, 2.0, 2.0).fill();

            // Sync disclaimer footnote
            draw_text(
                disclaimer,
                cx + 16.0,
                cy + 139.0,
                cw - 32.0,
                &note_font,
                &subtle,
            );
        }
    }
);

impl DiscordPreviewView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(CardViewIvars {
            state: RefCell::new(PreviewState::default()),
            app_version: resolve_app_version(),
        });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    pub fn update(&self, new_state: PreviewState) {
        *self.ivars().state.borrow_mut() = new_state;
        self.setNeedsDisplay(true);
    }
}

fn resolve_app_version() -> String {
    let bundle_ver = NSBundle::mainBundle()
        .objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString"))
        .and_then(|obj| obj.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty() && !s.starts_with("$("));

    let ver = bundle_ver.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    format!("v{ver}")
}

pub fn nsimage_from_bytes(bytes: &[u8]) -> Option<Retained<NSImage>> {
    let data = NSData::with_bytes(bytes);
    NSImage::initWithData(NSImage::alloc(), &data)
}

fn format_mm_ss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{m:02}:{s:02}")
}

fn build_attributed_string(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let vals: [&AnyObject; 2] = [font, color];
    let attrs = NSDictionary::from_slices(&keys, &vals);
    let ns_str = NSString::from_str(text);
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &ns_str,
            Some(&attrs),
        )
    }
}

fn draw_text(text: &str, x: f64, y: f64, width: f64, font: &NSFont, color: &NSColor) {
    let attr_str = build_attributed_string(text, font, color);
    let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(width, 22.0));
    unsafe {
        let _: () = msg_send![&*attr_str, drawInRect: rect];
    }
}

fn draw_text_right_aligned(text: &str, right_x: f64, y: f64, font: &NSFont, color: &NSColor) {
    let attr_str = build_attributed_string(text, font, color);
    let text_size: NSSize = unsafe { msg_send![&*attr_str, size] };
    let width = text_size.width.ceil() + 2.0;
    let rect = NSRect::new(NSPoint::new(right_x - width, y), NSSize::new(width, 22.0));
    unsafe {
        let _: () = msg_send![&*attr_str, drawInRect: rect];
    }
}