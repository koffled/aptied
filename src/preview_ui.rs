use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFont, NSFontAttributeName, NSFontWeightBold, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSGraphicsContext,
    NSImage, NSLayoutConstraint, NSLineBreakMode, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSView, NSWindingRule,
};
use objc2_foundation::{
    ns_string, NSArray, NSAttributedString, NSBundle, NSData, NSDictionary, NSPoint, NSRect,
    NSSize, NSString,
};

use crate::music::TrackInfo;

pub const PREVIEW_H_ACTIVE: f64 = 116.0;
pub const PREVIEW_H_EMPTY: f64 = 84.0;

#[derive(Clone, Default)]
pub struct PreviewState {
    pub track: Option<TrackInfo>,
    pub album_image: Option<Retained<NSImage>>,
    pub artist_image: Option<Retained<NSImage>>,
}

pub struct StatusDotIvars {
    pub connected: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = StatusDotIvars]
    pub struct StatusDotView;

    impl StatusDotView {
        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let color = if self.ivars().connected.get() {
                NSColor::systemGreenColor()
            } else {
                NSColor::systemOrangeColor()
            };
            color.setFill();
            NSBezierPath::bezierPathWithOvalInRect(self.bounds()).fill();
        }
    }
);

impl StatusDotView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(StatusDotIvars {
            connected: Cell::new(false),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        NSLayoutConstraint::activateConstraints(&NSArray::from_slice(&[
            &*view.widthAnchor().constraintEqualToConstant(8.0),
            &*view.heightAnchor().constraintEqualToConstant(8.0),
        ]));
        view
    }

    pub fn set_connected(&self, connected: bool) {
        if self.ivars().connected.get() != connected {
            self.ivars().connected.set(connected);
            self.setNeedsDisplay(true);
        }
    }
}

pub struct CardViewIvars {
    pub state: RefCell<PreviewState>,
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

        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let state = self.ivars().state.borrow();
            let ctx = NSGraphicsContext::currentContext();

            // Adaptive sub-card container (10 pt radius, system surface + separator hairline)
            let card_rect = inset_rect(bounds, 0.5, 0.5);
            let card_path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(card_rect, 10.0, 10.0);

            NSColor::controlBackgroundColor()
                .colorWithAlphaComponent(0.50)
                .setFill();
            card_path.fill();

            NSColor::separatorColor().setStroke();
            card_path.setLineWidth(1.0);
            card_path.stroke();

            let pad = 12.0;
            let cw = bounds.size.width;

            let Some(track) = &state.track else {
                let empty_title_font =
                    unsafe { NSFont::systemFontOfSize_weight(13.0, NSFontWeightSemibold) };
                let empty_body_font =
                    unsafe { NSFont::systemFontOfSize_weight(11.5, NSFontWeightRegular) };

                draw_single_line(
                    "Nothing Playing",
                    pad,
                    13.0,
                    cw - pad * 2.0,
                    &empty_title_font,
                    &NSColor::labelColor(),
                );
                draw_wrapped(
                    "Play a track in Apple Music to update Discord. If Music was already playing at launch, pause and resume once.",
                    pad,
                    33.0,
                    cw - pad * 2.0,
                    40.0,
                    &empty_body_font,
                    &NSColor::secondaryLabelColor(),
                );
                return;
            };

            // Album Artwork (76x76 rounded square with EvenOdd cutout for artist badge)
            let art_size = 76.0;
            let art_rect =
                NSRect::new(NSPoint::new(pad, pad), NSSize::new(art_size, art_size));
            let badge_outer = NSRect::new(
                NSPoint::new(pad + art_size - 22.0, pad + art_size - 22.0),
                NSSize::new(26.0, 26.0),
            );
            let badge_inner = NSRect::new(
                NSPoint::new(pad + art_size - 20.0, pad + art_size - 20.0),
                NSSize::new(22.0, 22.0),
            );

            if let Some(ref c) = ctx {
                c.saveGraphicsState();
            }
            let art_clip =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(art_rect, 8.0, 8.0);
            art_clip.appendBezierPathWithOvalInRect(badge_outer);
            art_clip.setWindingRule(NSWindingRule::EvenOdd);
            art_clip.addClip();

            if let Some(img) = &state.album_image {
                img.drawInRect(art_rect);
            } else {
                NSColor::quaternaryLabelColor().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(art_rect, 8.0, 8.0)
                    .fill();
            }
            if let Some(ref c) = ctx {
                c.restoreGraphicsState();
            }

            // Subtle hairline border around artwork for Light/Dark edge contrast
            let art_border = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                inset_rect(art_rect, 0.25, 0.25),
                8.0,
                8.0,
            );
            NSColor::separatorColor().setStroke();
            art_border.setLineWidth(0.5);
            art_border.stroke();

            // Circular Artist Avatar Overlay
            if let Some(ref c) = ctx {
                c.saveGraphicsState();
            }
            let badge_clip = NSBezierPath::bezierPathWithOvalInRect(badge_inner);
            badge_clip.addClip();
            if let Some(artist_img) = &state.artist_image {
                artist_img.drawInRect(badge_inner);
            } else {
                NSColor::tertiaryLabelColor().setFill();
                badge_clip.fill();
            }
            if let Some(ref c) = ctx {
                c.restoreGraphicsState();
            }

            // Track Metadata (secondaryLabelColor ensures high contrast in both Light & Dark Mode)
            let text_x = pad + art_size + 12.0;
            let text_w = cw - text_x - pad;

            let caption_font =
                unsafe { NSFont::systemFontOfSize_weight(10.0, NSFontWeightSemibold) };
            let title_font = unsafe { NSFont::systemFontOfSize_weight(14.0, NSFontWeightBold) };
            let artist_font =
                unsafe { NSFont::systemFontOfSize_weight(12.5, NSFontWeightMedium) };
            let album_font =
                unsafe { NSFont::systemFontOfSize_weight(11.5, NSFontWeightRegular) };

            draw_single_line(
                "LISTENING TO APPLE MUSIC",
                text_x,
                11.0,
                text_w,
                &caption_font,
                &NSColor::secondaryLabelColor(),
            );
            draw_single_line(
                &track.title,
                text_x,
                25.0,
                text_w,
                &title_font,
                &NSColor::labelColor(),
            );
            draw_single_line(
                &track.artist,
                text_x,
                44.0,
                text_w,
                &artist_font,
                &NSColor::secondaryLabelColor(),
            );
            draw_single_line(
                &track.album,
                text_x,
                61.0,
                text_w,
                &album_font,
                &NSColor::secondaryLabelColor(),
            );

            // Elapsed & Total Monospaced Timestamps + Adaptive Progress Bar
            let elapsed_secs = track.expected_position_secs();
            let elapsed_str = format_mm_ss(elapsed_secs);
            let total_str = format_mm_ss(track.duration_secs);
            let time_font = unsafe {
                NSFont::monospacedDigitSystemFontOfSize_weight(11.0, NSFontWeightRegular)
            };

            let row_y = 87.0;
            let time_w = 38.0;
            draw_single_line(
                &elapsed_str,
                text_x,
                row_y,
                time_w,
                &time_font,
                &NSColor::secondaryLabelColor(),
            );
            draw_single_line(
                &total_str,
                cw - pad - time_w,
                row_y,
                time_w,
                &time_font,
                &NSColor::secondaryLabelColor(),
            );

            let bar_x = text_x + time_w + 4.0;
            let bar_w = (cw - pad - time_w - 6.0) - bar_x;
            let bar_y = row_y + 5.5;

            let rail_rect = NSRect::new(NSPoint::new(bar_x, bar_y), NSSize::new(bar_w, 4.0));
            NSColor::quaternaryLabelColor().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rail_rect, 2.0, 2.0).fill();

            let ratio = if track.duration_secs > 0.0 {
                (elapsed_secs / track.duration_secs).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let fill_rect =
                NSRect::new(NSPoint::new(bar_x, bar_y), NSSize::new(bar_w * ratio, 4.0));
            let fill_color = if track.is_playing {
                NSColor::labelColor()
            } else {
                NSColor::tertiaryLabelColor()
            };
            fill_color.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(fill_rect, 2.0, 2.0).fill();
        }
    }
);

impl DiscordPreviewView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(CardViewIvars {
            state: RefCell::new(PreviewState::default()),
        });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    pub fn update(&self, new_state: PreviewState) {
        *self.ivars().state.borrow_mut() = new_state;
        self.setNeedsDisplay(true);
    }
}

pub fn resolve_app_version() -> String {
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

fn inset_rect(rect: NSRect, dx: f64, dy: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.origin.x + dx, rect.origin.y + dy),
        NSSize::new(
            (rect.size.width - dx * 2.0).max(0.0),
            (rect.size.height - dy * 2.0).max(0.0),
        ),
    )
}

fn format_mm_ss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{m:02}:{s:02}")
}

fn build_attributed_string(
    text: &str,
    font: &NSFont,
    color: &NSColor,
    line_break: NSLineBreakMode,
) -> Retained<NSAttributedString> {
    let style = NSMutableParagraphStyle::new();
    style.setLineBreakMode(line_break);

    let keys = unsafe {
        [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ]
    };
    let vals: [&AnyObject; 3] = [font, color, &style];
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

fn draw_single_line(text: &str, x: f64, y: f64, width: f64, font: &NSFont, color: &NSColor) {
    let attr_str = build_attributed_string(text, font, color, NSLineBreakMode::ByTruncatingTail);
    let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(width.max(0.0), 20.0));
    unsafe {
        let _: () = msg_send![&*attr_str, drawInRect: rect];
    }
}

fn draw_wrapped(
    text: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    font: &NSFont,
    color: &NSColor,
) {
    let attr_str = build_attributed_string(text, font, color, NSLineBreakMode::ByWordWrapping);
    let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(width.max(0.0), height));
    unsafe {
        let _: () = msg_send![&*attr_str, drawInRect: rect];
    }
}