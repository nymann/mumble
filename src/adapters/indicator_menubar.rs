use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType, DeclaredClass, declare_class, msg_send_id, mutability, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff, NSControlStateValueOn,
    NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSString, NSTimer};

use crate::adapters::indicator_audio::{SOUNDS, SoundConfig, play_index};
use crate::adapters::post_mode::{Mode, SharedMode};
use crate::config::{Config, index_to_name};
use crate::ports::RecordingIndicator;

/// Thread-safe handle the orchestrator holds. Flips an `AtomicBool`
/// that the main-thread NSTimer callback polls.
pub struct MenuBarIndicator {
    state: Arc<AtomicBool>,
}

impl MenuBarIndicator {
    pub fn new(state: Arc<AtomicBool>) -> Self {
        Self { state }
    }
}

impl RecordingIndicator for MenuBarIndicator {
    fn start(&self) {
        self.state.store(true, Ordering::Release);
    }
    fn stop(&self) {
        self.state.store(false, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Custom Objective-C class that receives the menu items' target/action
// callbacks AND the recurring NSTimer tick. Owns the status item and the
// shared state so the timer callback can update the menu-bar icon.
//
// Tag encoding for sound items: low bit selects kind (0 = start, 1 = stop),
// remaining bits hold the index into `SOUNDS`.
// ---------------------------------------------------------------------------

pub struct MenuIvars {
    config: Arc<SoundConfig>,
    start_submenu: Retained<NSMenu>,
    stop_submenu: Retained<NSMenu>,
    status_item: Retained<NSStatusItem>,
    recording_state: Arc<AtomicBool>,
    idle_title: Retained<NSString>,
    recording_title: Retained<NSString>,
    last_recording: Cell<bool>,
    mode: SharedMode,
    mode_item: Retained<NSMenuItem>,
}

declare_class!(
    pub struct MumbleMenuTarget;

    unsafe impl ClassType for MumbleMenuTarget {
        type Super = NSObject;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "MumbleMenuTarget";
    }

    impl DeclaredClass for MumbleMenuTarget {
        type Ivars = MenuIvars;
    }

    unsafe impl NSObjectProtocol for MumbleMenuTarget {}

    unsafe impl MumbleMenuTarget {
        #[method(soundClicked:)]
        fn sound_clicked(&self, sender: &NSMenuItem) {
            let tag = unsafe { sender.tag() } as usize;
            let kind = tag & 1;
            let idx = tag >> 1;

            let (submenu, atomic) = if kind == 0 {
                (
                    &self.ivars().start_submenu,
                    &self.ivars().config.start_index,
                )
            } else {
                (
                    &self.ivars().stop_submenu,
                    &self.ivars().config.stop_index,
                )
            };
            atomic.store(idx, Ordering::Release);

            let items = unsafe { submenu.itemArray() };
            let count = items.count();
            for i in 0..count {
                let item = unsafe { items.objectAtIndex(i) };
                let state = if i == idx {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                };
                unsafe { item.setState(state) };
            }

            play_index(idx);

            // Persist both names so the choice survives restarts. Best
            // effort — failures inside `Config::save` are logged.
            let cfg = &self.ivars().config;
            let start = index_to_name(cfg.start_index.load(Ordering::Acquire))
                .unwrap_or("Tink")
                .to_string();
            let stop = index_to_name(cfg.stop_index.load(Ordering::Acquire))
                .unwrap_or("Pop")
                .to_string();
            std::thread::spawn(move || Config::save(&start, &stop));
        }

        #[method(modeToggleClicked:)]
        fn mode_toggle_clicked(&self, _sender: &NSMenuItem) {
            let ivars = self.ivars();
            let current = Mode::from_u8(ivars.mode.load(Ordering::Acquire));
            let next = match current {
                Mode::Direct => Mode::Rewrite,
                Mode::Rewrite => Mode::Direct,
            };
            ivars.mode.store(next as u8, Ordering::Release);
            let state = if next == Mode::Rewrite {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            };
            unsafe { ivars.mode_item.setState(state) };
        }

        #[method(quitClicked:)]
        fn quit_clicked(&self, _sender: &NSMenuItem) {
            std::process::exit(0);
        }

        #[method(tick:)]
        fn tick(&self, _timer: &NSTimer) {
            let ivars = self.ivars();
            let recording = ivars.recording_state.load(Ordering::Acquire);
            if recording == ivars.last_recording.get() {
                return;
            }
            ivars.last_recording.set(recording);
            let title = if recording {
                &ivars.recording_title
            } else {
                &ivars.idle_title
            };
            // SAFETY: this method is only invoked by NSTimer on the main thread.
            let mtm = unsafe { MainThreadMarker::new_unchecked() };
            if let Some(button) = unsafe { ivars.status_item.button(mtm) } {
                unsafe { button.setTitle(title) };
            }
        }
    }
);

impl MumbleMenuTarget {
    fn new(mtm: MainThreadMarker, ivars: MenuIvars) -> Retained<Self> {
        let this = mtm.alloc();
        let this = this.set_ivars(ivars);
        unsafe { msg_send_id![super(this), init] }
    }
}

fn populate_sound_submenu(
    submenu: &NSMenu,
    kind: usize, // 0 = start, 1 = stop
    selected_idx: usize,
    target: &AnyObject,
    mtm: MainThreadMarker,
) {
    for (i, (name, _)) in SOUNDS.iter().enumerate() {
        let item = NSMenuItem::new(mtm);
        unsafe { item.setTitle(&NSString::from_str(name)) };
        unsafe { item.setTag(((i << 1) | kind) as isize) };
        unsafe { item.setTarget(Some(target)) };
        unsafe { item.setAction(Some(sel!(soundClicked:))) };
        if i == selected_idx {
            unsafe { item.setState(NSControlStateValueOn) };
        }
        submenu.addItem(&item);
    }
}

// ---------------------------------------------------------------------------
// MenuBar: main-thread owner. `install` sets up the NSStatusItem, the menu,
// and an NSTimer that drives `tick:`. `run` blocks in `NSApp.run()`, which
// pumps both Cocoa events (menu clicks, timer fires) and Carbon events
// (the global-hotkey hotkey press/release).
// ---------------------------------------------------------------------------

pub struct MenuBar {
    app: Retained<NSApplication>,
    _target: Retained<MumbleMenuTarget>, // keep alive: menu/timer only weakly reference it
    _timer: Retained<NSTimer>,
}

impl MenuBar {
    pub fn install(
        state: Arc<AtomicBool>,
        config: Arc<SoundConfig>,
        mode: SharedMode,
        mtm: MainThreadMarker,
    ) -> Result<Self> {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        let bar = unsafe { NSStatusBar::systemStatusBar() };
        // -1.0 == NSVariableStatusItemLength: width adapts to the title.
        let item = unsafe { bar.statusItemWithLength(-1.0) };

        let idle_title = NSString::from_str("🎤");
        let recording_title = NSString::from_str("🔴");
        if let Some(button) = unsafe { item.button(mtm) } {
            unsafe { button.setTitle(&idle_title) };
        }

        let start_submenu = NSMenu::new(mtm);
        let stop_submenu = NSMenu::new(mtm);

        // Built up-front so it can be stored in ivars; wired into the
        // menu and given target/action below.
        let mode_item = NSMenuItem::new(mtm);
        unsafe { mode_item.setTitle(&NSString::from_str("Rewrite mode")) };
        let mode_state = if Mode::from_u8(mode.load(Ordering::Acquire)) == Mode::Rewrite {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        };
        unsafe { mode_item.setState(mode_state) };

        let target = MumbleMenuTarget::new(
            mtm,
            MenuIvars {
                config: config.clone(),
                start_submenu: start_submenu.clone(),
                stop_submenu: stop_submenu.clone(),
                status_item: item.clone(),
                recording_state: state,
                idle_title,
                recording_title,
                last_recording: Cell::new(false),
                mode,
                mode_item: mode_item.clone(),
            },
        );
        let target_obj: &AnyObject = &target;

        unsafe { mode_item.setTarget(Some(target_obj)) };
        unsafe { mode_item.setAction(Some(sel!(modeToggleClicked:))) };

        let start_idx = config.start_index.load(Ordering::Acquire);
        let stop_idx = config.stop_index.load(Ordering::Acquire);
        populate_sound_submenu(&start_submenu, 0, start_idx, target_obj, mtm);
        populate_sound_submenu(&stop_submenu, 1, stop_idx, target_obj, mtm);

        let menu = NSMenu::new(mtm);
        let start_label = NSMenuItem::new(mtm);
        unsafe { start_label.setTitle(&NSString::from_str("Start sound")) };
        start_label.setSubmenu(Some(&start_submenu));
        menu.addItem(&start_label);

        let stop_label = NSMenuItem::new(mtm);
        unsafe { stop_label.setTitle(&NSString::from_str("Stop sound")) };
        stop_label.setSubmenu(Some(&stop_submenu));
        menu.addItem(&stop_label);

        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&mode_item);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let quit = NSMenuItem::new(mtm);
        unsafe { quit.setTitle(&NSString::from_str("Quit mumble")) };
        unsafe { quit.setTarget(Some(target_obj)) };
        unsafe { quit.setAction(Some(sel!(quitClicked:))) };
        menu.addItem(&quit);

        unsafe { item.setMenu(Some(&menu)) };

        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.05,
                target_obj,
                sel!(tick:),
                None,
                true,
            )
        };

        Ok(Self {
            app,
            _target: target,
            _timer: timer,
        })
    }

    /// Run NSApp's event loop forever — dispatches Cocoa events (menu
    /// clicks, NSTimer fires) and Carbon events (global-hotkey press
    /// and release).
    pub fn run(self) -> ! {
        unsafe { self.app.run() };
        unreachable!("NSApp.run() never returns")
    }
}
