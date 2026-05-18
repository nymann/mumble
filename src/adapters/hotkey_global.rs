use std::collections::HashMap;
use std::thread;

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, unbounded};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::ports::{HotkeyEvent, HotkeyIntent, HotkeySource};

/// Push-to-talk hotkey backed by Carbon's `RegisterEventHotKey` (via
/// the `global-hotkey` crate). Unlike rdev's CGEventTap, this preempts
/// most system shortcuts — including `⌃⌘Q` "Lock Screen", which is
/// why rdev wasn't enough.
///
/// Carbon events fire on the main thread's run loop, so something on
/// the main thread (we use `NSApp.run()` from `MenuBar`) must be
/// pumping for Pressed/Released events to arrive.
///
/// Each binding is tagged with a `HotkeyIntent`. Multiple bindings are
/// supported so a single source can dispatch the polish chord (Hyper+J)
/// and the assist chord (Hyper+K) into the same event stream.
pub struct GlobalHotkey {
    rx: Receiver<HotkeyEvent>,
    _manager: GlobalHotKeyManager,
}

impl GlobalHotkey {
    /// Register every `(hotkey, intent)` pair. Emitted events carry the
    /// intent of the chord that fired so the orchestrator can route the
    /// recording (polish vs. assist).
    pub fn new(bindings: Vec<(HotKey, HotkeyIntent)>) -> Result<Self> {
        let manager = GlobalHotKeyManager::new().context("create global hotkey manager")?;
        let id_to_intent = register_all(&manager, &bindings)?;

        let (tx, rx) = unbounded::<HotkeyEvent>();
        let global_rx = GlobalHotKeyEvent::receiver();
        thread::Builder::new()
            .name("mumble-hotkey-global".into())
            .spawn(move || {
                loop {
                    let Ok(event) = global_rx.recv() else { return };
                    let Some(&intent) = id_to_intent.get(&event.id()) else {
                        continue;
                    };
                    let evt = match event.state() {
                        HotKeyState::Pressed => HotkeyEvent::Pressed { intent },
                        HotKeyState::Released => HotkeyEvent::Released { intent },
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

/// Register every binding on `manager` and return the `hotkey_id → intent`
/// table the forwarder uses to tag events. Split out for unit-testing
/// the binding map without touching Carbon.
fn register_all(
    manager: &GlobalHotKeyManager,
    bindings: &[(HotKey, HotkeyIntent)],
) -> Result<HashMap<u32, HotkeyIntent>> {
    let mut id_to_intent = HashMap::with_capacity(bindings.len());
    for (hotkey, intent) in bindings {
        let id = hotkey.id();
        manager
            .register(*hotkey)
            .with_context(|| format!("register hotkey id={id}"))?;
        id_to_intent.insert(id, *intent);
    }
    Ok(id_to_intent)
}

/// Build the `hotkey_id → intent` map without touching Carbon. Used in
/// tests so the binding-to-intent contract is verifiable headlessly.
#[cfg(test)]
fn build_intent_map(bindings: &[(HotKey, HotkeyIntent)]) -> HashMap<u32, HotkeyIntent> {
    bindings.iter().map(|(h, i)| (h.id(), *i)).collect()
}

impl HotkeySource for GlobalHotkey {
    fn events(&self) -> Receiver<HotkeyEvent> {
        self.rx.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::{Code, Modifiers};

    #[test]
    fn intent_map_tags_each_binding() {
        let hyper = Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::ALT | Modifiers::META;
        let polish = HotKey::new(Some(hyper), Code::KeyJ);
        let assist = HotKey::new(Some(hyper), Code::KeyK);
        let bindings = vec![(polish, HotkeyIntent::Polish), (assist, HotkeyIntent::Assist)];
        let map = build_intent_map(&bindings);
        assert_eq!(map.get(&polish.id()), Some(&HotkeyIntent::Polish));
        assert_eq!(map.get(&assist.id()), Some(&HotkeyIntent::Assist));
        assert_eq!(map.len(), 2);
    }
}
