use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBaselineOffsetAttributeName, NSBox, NSBoxType, NSButton, NSButtonType,
    NSColor, NSControlSize, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageSymbolConfiguration, NSLayoutAttribute, NSLayoutConstraint, NSMenu, NSMenuItem,
    NSPopover, NSPopoverBehavior, NSStackView, NSStatusBar, NSStatusItem, NSTextField,
    NSUserInterfaceLayoutOrientation, NSVariableStatusItemLength, NSView, NSViewController,
};
use objc2_foundation::{
    ns_string, NSArray, NSAttributedString, NSBundle, NSDictionary, NSEdgeInsets, NSNumber,
    NSPoint, NSRect, NSSize, NSString,
};

use super::preview::{DiscordPreviewView, StatusDotView, PREVIEW_H_EMPTY};

pub(crate) const POPOVER_W: f64 = 368.0;
const CONTENT_W: f64 = POPOVER_W - 32.0; // 16 pt leading/trailing HIG margins

pub(crate) struct PopoverWidgets {
    pub(crate) root_view: Retained<NSView>,
    pub(crate) status_dot: Retained<StatusDotView>,
    pub(crate) status_label: Retained<NSTextField>,
    pub(crate) more_button: Retained<NSButton>,
    pub(crate) more_menu: Retained<NSMenu>,
    pub(crate) preview_view: Retained<DiscordPreviewView>,
    pub(crate) preview_height_constraint: Retained<NSLayoutConstraint>,
    pub(crate) login_checkbox: Retained<NSButton>,
    pub(crate) preview_checkbox: Retained<NSButton>,
    pub(crate) popover: Retained<NSPopover>,
    pub(crate) status_item: Retained<NSStatusItem>,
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

pub(crate) fn build_popover_ui(
    mtm: MainThreadMarker,
    app: &NSApplication,
    initial_show_preview: bool,
    launch_at_login: bool,
) -> PopoverWidgets {
    let root_view: Retained<NSView> =
        unsafe { msg_send![NSView::alloc(mtm), initWithFrame: NSRect::ZERO] };
    root_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    // 1. Header Bar: "aptied" + accessible status indicator + overflow menu ("…")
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
    let more_menu = build_more_menu(mtm, app);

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
    let login_checkbox =
        build_native_checkbox(mtm, ns_string!("Start at login"), launch_at_login);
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

    PopoverWidgets {
        root_view,
        status_dot,
        status_label,
        more_button,
        more_menu,
        preview_view,
        preview_height_constraint,
        login_checkbox,
        preview_checkbox,
        popover,
        status_item,
    }
}