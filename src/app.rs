//! The status item and its menu.

use std::cell::{Cell, OnceCell, RefCell};
use std::thread;
use std::time::{Duration, Instant};

use block2::RcBlock;
use chrono::Utc;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::format;
use crate::github::{self, Activity, Commit, Snapshot};

const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
/// Opening the menu refreshes too, unless the data is fresher than this.
const REFRESH_ON_OPEN: Duration = Duration::from_secs(60);
const TITLE_CHARS: usize = 56;
const GRAPH_WEEKS: usize = 26;

thread_local! {
    static DELEGATE: OnceCell<Retained<Delegate>> = const { OnceCell::new() };
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|d| d.set(delegate).ok());
    app.run();
}

struct Ivars {
    status_item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    snapshot: RefCell<Option<Snapshot>>,
    error: RefCell<Option<String>>,
    loading: Cell<bool>,
    last_attempt: Cell<Option<Instant>>,
    latest: RefCell<Option<LatestItem>>,
}

/// The last commit's menu item, with its text as drawn at rest and when highlighted.
struct LatestItem {
    item: Retained<NSMenuItem>,
    normal: Retained<NSAttributedString>,
    highlighted: Retained<NSAttributedString>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _: &NSNotification) {
            self.start();
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _: &NSMenu) {
            self.refresh_if_older_than(REFRESH_ON_OPEN);
            self.rebuild_menu();
        }

        // AppKit keeps custom text colours on the blue highlight, where green and red
        // are unreadable, so swap them out.
        #[unsafe(method(menu:willHighlightItem:))]
        fn will_highlight(&self, _: &NSMenu, item: Option<&NSMenuItem>) {
            if let Some(latest) = &*self.ivars().latest.borrow() {
                let highlighted = item.is_some_and(|i| std::ptr::eq(i, &*latest.item));
                let text = if highlighted { &latest.highlighted } else { &latest.normal };
                latest.item.setAttributedTitle(Some(text));
            }
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _: &NSTimer) {
            self.refresh_if_older_than(REFRESH_EVERY);
            self.update_title();
        }

        #[unsafe(method(refresh:))]
        fn refresh_clicked(&self, _: &AnyObject) {
            self.refresh();
        }

        #[unsafe(method(openUrl:))]
        fn open_url(&self, item: &NSMenuItem) {
            if let Some(url) = payload(item).and_then(|s| NSURL::URLWithString(&s)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(copyText:))]
        fn copy_text(&self, item: &NSMenuItem) {
            if let Some(text) = payload(item) {
                let pasteboard = NSPasteboard::generalPasteboard();
                pasteboard.clearContents();
                pasteboard.setString_forType(&text, unsafe { NSPasteboardTypeString });
            }
        }

        #[unsafe(method(toggleLaunchAtLogin:))]
        fn toggle_launch_at_login(&self, _: &AnyObject) {
            let service = unsafe { SMAppService::mainAppService() };
            let result = if launches_at_login() {
                unsafe { service.unregisterAndReturnError() }
            } else {
                unsafe { service.registerAndReturnError() }
            };
            // macOS may want the user to approve it, or refuse; either way that's the place to look.
            if result.is_err() || unsafe { service.status() } == SMAppServiceStatus::RequiresApproval {
                unsafe { SMAppService::openSystemSettingsLoginItems() };
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let this = Self::alloc(mtm).set_ivars(Ivars {
            status_item,
            menu: NSMenu::new(mtm),
            snapshot: RefCell::new(None),
            error: RefCell::new(None),
            loading: Cell::new(false),
            last_attempt: Cell::new(None),
            latest: RefCell::new(None),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn start(&self) {
        let ivars = self.ivars();
        if let Some(button) = ivars.status_item.button(self.mtm()) {
            button.setImage(Some(&commit_icon()));
            button.setImagePosition(NSCellImagePosition::ImageLeading);
        }
        ivars.menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        ivars.status_item.setMenu(Some(&ivars.menu));

        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                20.0, self, sel!(tick:), None, true,
            )
        };
        // Common modes keep it running while the menu is open.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };

        self.refresh();
    }

    fn refresh_if_older_than(&self, age: Duration) {
        if self.ivars().last_attempt.get().is_none_or(|t| t.elapsed() >= age) {
            self.refresh();
        }
    }

    fn refresh(&self) {
        let ivars = self.ivars();
        if ivars.loading.replace(true) {
            return;
        }
        ivars.last_attempt.set(Some(Instant::now()));
        thread::spawn(|| {
            let result = github::fetch();
            DispatchQueue::main().exec_async(move || {
                DELEGATE.with(|d| d.get().unwrap().finish_refresh(result));
            });
        });
    }

    fn finish_refresh(&self, result: Result<Snapshot, String>) {
        let ivars = self.ivars();
        ivars.loading.set(false);
        match result {
            Ok(snapshot) => {
                ivars.snapshot.replace(Some(snapshot));
                ivars.error.replace(None);
            }
            // Keep showing the previous data next to the error.
            Err(error) => {
                ivars.error.replace(Some(error));
            }
        }
        self.update_title();
        self.rebuild_menu();
    }

    fn update_title(&self) {
        let ivars = self.ivars();
        let Some(button) = ivars.status_item.button(self.mtm()) else { return };
        let snapshot = ivars.snapshot.borrow();
        let latest = snapshot.as_ref().and_then(|s| s.commits.first());
        let (title, tip) = match latest {
            Some(c) => (
                format::short_age(c.date, Utc::now()),
                format!("{}\n{}", c.headline(), c.repo),
            ),
            None if ivars.error.borrow().is_some() => ("!".into(), "Couldn't load commits".into()),
            None => (String::new(), "Last Commit".into()),
        };
        button.setTitle(&NSString::from_str(&title));
        button.setToolTip(Some(&NSString::from_str(&tip)));
    }

    // --- Menu ---

    fn rebuild_menu(&self) {
        let ivars = self.ivars();
        let menu = &ivars.menu;
        menu.removeAllItems();

        if let Some(error) = &*ivars.error.borrow() {
            menu.addItem(&self.item(error, None));
            menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        }

        match &*ivars.snapshot.borrow() {
            Some(snapshot) => self.add_snapshot(snapshot),
            None if ivars.loading.get() => menu.addItem(&self.item("Loading commits…", None)),
            None => {}
        }

        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        if let Some(c) = ivars.snapshot.borrow().as_ref().and_then(|s| s.commits.first()) {
            let copy = self.item("Copy Last Commit SHA", Some(sel!(copyText:)));
            set_payload(&copy, &c.sha);
            copy.setKeyEquivalent(ns_string!("c"));
            menu.addItem(&copy);
        }
        let refresh = self.item("Refresh", Some(sel!(refresh:)));
        refresh.setKeyEquivalent(ns_string!("r"));
        menu.addItem(&refresh);

        let login = self.item("Launch at Login", Some(sel!(toggleLaunchAtLogin:)));
        login.setState(if launches_at_login() {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        menu.addItem(&login);

        let quit = self.item("Quit Last Commit", None);
        unsafe {
            quit.setTarget(None);
            quit.setAction(Some(sel!(terminate:)));
        }
        quit.setKeyEquivalent(ns_string!("q"));
        menu.addItem(&quit);
    }

    fn add_snapshot(&self, snapshot: &Snapshot) {
        let menu = &self.ivars().menu;
        let Some((latest, recent)) = snapshot.commits.split_first() else {
            menu.addItem(&self.item("No commits found", None));
            return;
        };
        self.add_latest(latest);

        self.add_header("Activity");
        menu.addItem(&self.graph_item(&snapshot.activity));
        let a = &snapshot.activity;
        let profile = format!("https://github.com/{}", snapshot.login);
        let stats = self.link(
            &format!("{} today, {} in the last 7 days", a.today(), format::number(a.last_7_days())),
            &profile,
        );
        set_subtitle(
            &stats,
            &format!(
                "{} this year · {}-day streak",
                format::count(a.year_total, "contribution"),
                a.streak()
            ),
        );
        menu.addItem(&stats);

        if !recent.is_empty() {
            self.add_header("Earlier commits");
            for commit in recent {
                menu.addItem(&self.recent_item(commit));
            }
        }
    }

    fn add_latest(&self, c: &Commit) {
        self.add_header("Last commit");
        let item = self.link(c.headline(), &c.url);
        let tip = format!("{}\n\n{}\n{}", c.message.trim(), format::local_time(c.date), c.sha);
        item.setToolTip(Some(&NSString::from_str(&tip)));

        let normal = latest_text(c, false);
        item.setAttributedTitle(Some(&normal));
        self.ivars().menu.addItem(&item);
        let highlighted = latest_text(c, true);
        self.ivars().latest.replace(Some(LatestItem { item, normal, highlighted }));
    }

    fn recent_item(&self, c: &Commit) -> Retained<NSMenuItem> {
        let item = self.link(&format::truncate(c.headline(), TITLE_CHARS), &c.url);
        item.setToolTip(Some(&NSString::from_str(&c.message)));
        let mut subtitle = format!("{} · {}", format::age(c.date, Utc::now()), location(c));
        if let Some(d) = &c.details {
            subtitle += &format!(
                " · +{} −{}",
                format::number(d.additions),
                format::number(d.deletions)
            );
        }
        set_subtitle(&item, &subtitle);
        item
    }

    /// The contribution graph. It's a view because a wide item image would indent
    /// every other title in the menu.
    fn graph_item(&self, activity: &Activity) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let image = graph_image(activity);
        let size = image.size();
        let view = NSImageView::imageViewWithImage(&image, mtm);
        view.setFrame(NSRect::new(NSPoint::new(16.0, 5.0), size));
        let summary = format!("{} this year", format::count(activity.year_total, "contribution"));
        view.setAccessibilityLabel(Some(&NSString::from_str(&summary)));

        let frame = NSRect::new(
            NSPoint::ZERO,
            NSSize::new(size.width + 32.0, size.height + 10.0),
        );
        let container = NSView::initWithFrame(NSView::alloc(mtm), frame);
        container.addSubview(&view);
        let item = NSMenuItem::new(mtm);
        item.setView(Some(&container));
        item
    }

    fn add_header(&self, title: &str) {
        let header =
            NSMenuItem::sectionHeaderWithTitle(&NSString::from_str(title), self.mtm());
        self.ivars().menu.addItem(&header);
    }

    fn link(&self, title: &str, url: &str) -> Retained<NSMenuItem> {
        let item = self.item(title, Some(sel!(openUrl:)));
        set_payload(&item, url);
        item
    }

    /// Items without an action are greyed out by AppKit.
    fn item(&self, title: &str, action: Option<Sel>) -> Retained<NSMenuItem> {
        let item = NSMenuItem::new(self.mtm());
        item.setTitle(&NSString::from_str(title));
        unsafe {
            item.setTarget(Some(self));
            item.setAction(action);
        }
        item
    }
}

fn location(c: &Commit) -> String {
    match &c.branch {
        Some(branch) => format!("{} · {}", c.repo, format::truncate(branch, 30)),
        None => c.repo.clone(),
    }
}

fn set_payload(item: &NSMenuItem, value: &str) {
    unsafe { item.setRepresentedObject(Some(&NSString::from_str(value))) };
}

fn payload(item: &NSMenuItem) -> Option<Retained<NSString>> {
    item.representedObject()?.downcast().ok()
}

fn set_subtitle(item: &NSMenuItem, subtitle: &str) {
    item.setSubtitle(Some(&NSString::from_str(subtitle)));
}

fn launches_at_login() -> bool {
    unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
}

/// Everything about the last commit as one block of text:
///
///     The commit message, wrapped
///     owner/repo · branch · #12
///     4m ago · +12 −3 in 4 files · Checks passed
fn latest_text(c: &Commit, highlighted: bool) -> Retained<NSAttributedString> {
    let color = |normal: Retained<NSColor>| {
        if highlighted { NSColor::selectedMenuItemTextColor() } else { normal }
    };
    let text = NSMutableAttributedString::new();
    let push = |part: &str, font: &NSFont, color: &NSColor| {
        let start = text.length();
        let end = NSRange::new(start, 0);
        text.replaceCharactersInRange_withString(end, &NSString::from_str(part));
        let range = NSRange::new(start, text.length() - start);
        unsafe {
            text.addAttribute_value_range(NSFontAttributeName, font, range);
            text.addAttribute_value_range(NSForegroundColorAttributeName, color, range);
        }
    };

    let title_font = NSFont::boldSystemFontOfSize(NSFont::menuFontOfSize(0.0).pointSize());
    let title = format::wrap(c.headline(), TITLE_CHARS, 3);
    push(&title, &title_font, &color(NSColor::labelColor()));

    let font = NSFont::menuFontOfSize(NSFont::smallSystemFontSize());
    let secondary = color(NSColor::secondaryLabelColor());
    let details = c.details.as_ref();
    push(&format!("\n{}", location(c)), &font, &secondary);
    if let Some(number) = details.and_then(|d| d.pull_request) {
        push(&format!(" · #{number}"), &font, &secondary);
    }
    push(&format!("\n{}", format::age(c.date, Utc::now())), &font, &secondary);

    if let Some(d) = details {
        push(" · ", &font, &secondary);
        let added = format!("+{}", format::number(d.additions));
        push(&added, &font, &color(NSColor::systemGreenColor()));
        let removed = format!(" −{}", format::number(d.deletions));
        push(&removed, &font, &color(NSColor::systemRedColor()));
        if let Some(files) = d.files {
            push(&format!(" in {}", format::count(files, "file")), &font, &secondary);
        }
        match d.checks.as_deref() {
            Some("SUCCESS") => push(" · Checks passed", &font, &secondary),
            Some("FAILURE" | "ERROR") => {
                push(" · ", &font, &secondary);
                push("Checks failed", &font, &color(NSColor::systemRedColor()));
            }
            Some(_) => push(" · Checks running", &font, &secondary),
            None => {}
        }
    }

    let style = NSMutableParagraphStyle::new();
    style.setParagraphSpacing(2.0);
    let all = NSRange::new(0, text.length());
    unsafe { text.addAttribute_value_range(NSParagraphStyleAttributeName, &style, all) };
    Retained::into_super(text)
}

/// Git's commit glyph, a ring on a line. A template image follows the menu bar's colour.
fn commit_icon() -> Retained<NSImage> {
    let draw = RcBlock::new(|_: NSRect| {
        NSColor::blackColor().set();
        let ring = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
            NSPoint::new(5.25, 5.25),
            NSSize::new(7.5, 7.5),
        ));
        ring.setLineWidth(1.6);
        ring.stroke();
        for x in [0.5, 13.0] {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(NSPoint::new(x, 8.2), NSSize::new(4.5, 1.6)),
                0.8,
                0.8,
            )
            .fill();
        }
        Bool::YES
    });
    let image =
        NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(18.0, 18.0), false, &draw);
    image.setTemplate(true);
    image
}

fn graph_image(activity: &Activity) -> Retained<NSImage> {
    const CELL: f64 = 9.0;
    const STEP: f64 = CELL + 2.5;

    let skip = activity.weeks.len().saturating_sub(GRAPH_WEEKS);
    let cells: Vec<(usize, u8, u8)> = activity.weeks[skip..]
        .iter()
        .enumerate()
        .flat_map(|(x, week)| week.iter().map(move |d| (x, d.weekday, d.level)))
        .collect();
    let size = NSSize::new(GRAPH_WEEKS as f64 * STEP - 2.5, 7.0 * STEP - 2.5);

    // A handler, rather than a bitmap, redraws correctly in light and dark mode.
    let draw = RcBlock::new(move |_: NSRect| {
        for &(week, weekday, level) in &cells {
            let color = match level {
                0 => NSColor::labelColor().colorWithAlphaComponent(0.08),
                n => NSColor::systemGreenColor().colorWithAlphaComponent(0.1 + 0.225 * n as f64),
            };
            color.set();
            let origin = NSPoint::new(week as f64 * STEP, weekday as f64 * STEP);
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(origin, NSSize::new(CELL, CELL)),
                2.0,
                2.0,
            )
            .fill();
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(size, true, &draw)
}
