use std::thread;

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, unbounded};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::ports::{HotkeyEvent, HotkeySource};

/// Push-to-talk hotkey backed by Carbon's `RegisterEventHotKey` (via
/// the `global-hotkey` crate). Unlike rdev's CGEventTap, this preempts
/// most system shortcuts — including `⌃⌘Q` "Lock Screen", which is
/// why rdev wasn't enough.
///
/// Carbon events fire on the main thread's run loop, so something on
/// the main thread (we use `NSApp.run()` from `MenuBar`) must be
/// pumping for Pressed/Released events to arrive.
pub struct GlobalHotkey {
    rx: Receiver<HotkeyEvent>,
    _manager: GlobalHotKeyManager,
}

impl GlobalHotkey {
    pub fn new(modifiers: Modifiers, key: Code) -> Result<Self> {
        let manager = GlobalHotKeyManager::new().context("create global hotkey manager")?;
        let hotkey = HotKey::new(Some(modifiers), key);
        let registered_id = hotkey.id();
        manager
            .register(hotkey)
            .with_context(|| format!("register {modifiers:?}+{key:?}"))?;

        let (tx, rx) = unbounded::<HotkeyEvent>();
        let global_rx = GlobalHotKeyEvent::receiver();
        thread::Builder::new()
            .name("mumble-hotkey-global".into())
            .spawn(move || {
                loop {
                    let Ok(event) = global_rx.recv() else { return };
                    if event.id() != registered_id {
                        continue;
                    }
                    let evt = match event.state() {
                        HotKeyState::Pressed => HotkeyEvent::Pressed,
                        HotKeyState::Released => HotkeyEvent::Released,
                    };
                    if tx.send(evt).is_err() {
                        return;
                    }
                }
            })
            .context("spawn hotkey forwarder")?;

        Ok(Self {
            rx,
            _manager: manager,
        })
    }
}

impl HotkeySource for GlobalHotkey {
    fn events(&self) -> Receiver<HotkeyEvent> {
        self.rx.clone()
    }
}
