//! Keybinds: push to talk, toggle mute, toggle deafen.
//!
//! They always work while the window is focused (the UI checks the keys each frame). With
//! "system-wide" on they also work from games and other apps:
//! - **Linux**: the desktop's GlobalShortcuts portal (KDE, GNOME 48+, Hyprland…; works on
//!   Wayland). The desktop shows its own dialog the first time and remembers the keys.
//! - **Windows / macOS**: `global-hotkey`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use eframe::egui;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::media::Media;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keybind {
    /// `egui::Key::name()`.
    pub key: String,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Keybind {
    pub fn from_event(key: egui::Key, m: egui::Modifiers) -> Self {
        Self { key: key.name().to_owned(), ctrl: m.ctrl || m.command, shift: m.shift, alt: m.alt }
    }

    pub fn key(&self) -> Option<egui::Key> {
        egui::Key::from_name(&self.key)
    }

    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str(if cfg!(target_os = "macos") { "⌘ " } else { "Ctrl + " });
        }
        if self.alt {
            s.push_str("Alt + ");
        }
        if self.shift {
            s.push_str("Shift + ");
        }
        s.push_str(&self.key);
        s
    }

    /// Held right now, in this window.
    pub fn held(&self, i: &egui::InputState) -> bool {
        let Some(k) = self.key() else { return false };
        i.key_down(k) && self.mods_ok(&i.modifiers, true)
    }

    /// Pressed this frame, in this window.
    pub fn pressed(&self, i: &egui::InputState) -> bool {
        let Some(k) = self.key() else { return false };
        i.key_pressed(k) && self.mods_ok(&i.modifiers, false)
    }

    /// For push-to-talk extra modifiers are allowed (Shift+` still talks while running in a game).
    fn mods_ok(&self, m: &egui::Modifiers, loose: bool) -> bool {
        let ctrl = m.ctrl || m.command;
        if loose {
            (!self.ctrl || ctrl) && (!self.shift || m.shift) && (!self.alt || m.alt)
        } else {
            self.ctrl == ctrl && self.shift == m.shift && self.alt == m.alt
        }
    }

    /// XDG shortcut trigger, e.g. `CTRL+SHIFT+m`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn xdg_trigger(&self) -> Option<String> {
        let key = xkb_name(self.key()?)?;
        let mut s = String::new();
        if self.ctrl {
            s.push_str("CTRL+");
        }
        if self.alt {
            s.push_str("ALT+");
        }
        if self.shift {
            s.push_str("SHIFT+");
        }
        s.push_str(&key);
        Some(s)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keybinds {
    pub ptt: Option<Keybind>,
    pub mute: Option<Keybind>,
    pub deafen: Option<Keybind>,
    /// Also listen while other apps are focused.
    pub global: bool,
}

impl Default for Keybinds {
    fn default() -> Self {
        Self {
            ptt: None,
            mute: Some(Keybind { key: "M".into(), ctrl: true, shift: true, alt: false }),
            deafen: Some(Keybind { key: "D".into(), ctrl: true, shift: true, alt: false }),
            global: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ptt,
    Mute,
    Deafen,
}

/// Toggles from global shortcuts, for the UI to apply (push-to-talk goes straight to the mic).
pub type Pending = Arc<Mutex<Vec<Action>>>;

fn handle(media: &Media, pending: &Pending, global_ptt: &AtomicBool, action: Action, down: bool) {
    match action {
        Action::Ptt => {
            global_ptt.store(down, Ordering::Relaxed);
            media.ptt_down.store(down, Ordering::Relaxed);
        }
        _ if down => pending.lock().push(action),
        _ => {}
    }
    media.repaint();
}

/// System-wide shortcuts. Dropping it releases them.
pub struct Global {
    pub status: Arc<Mutex<String>>,
    /// The desktop / OS actually took the keys (so the window shouldn't handle them too).
    pub active: Arc<AtomicBool>,
    pub pending: Pending,
    pub ptt_held: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    #[cfg(any(windows, target_os = "macos"))]
    _mgr: Option<global_hotkey::GlobalHotKeyManager>,
}

impl Drop for Global {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        self.ptt_held.store(false, Ordering::Relaxed);
    }
}

fn wanted(b: &Keybinds) -> Vec<(Action, &'static str, &'static str, Keybind)> {
    [
        (Action::Ptt, "push-to-talk", "Push to talk", b.ptt.clone()),
        (Action::Mute, "toggle-mute", "Mute / unmute", b.mute.clone()),
        (Action::Deafen, "toggle-deafen", "Deafen / undeafen", b.deafen.clone()),
    ]
    .into_iter()
    .filter_map(|(a, id, d, k)| Some((a, id, d, k?)))
    .collect()
}

/// Register the system-wide shortcuts. Must be called on the UI thread, inside the tokio runtime.
pub fn start(binds: &Keybinds, media: Arc<Media>) -> Global {
    let status = Arc::new(Mutex::new(String::new()));
    let pending: Pending = Arc::default();
    let ptt_held = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicBool::new(false));
    let list = wanted(binds);

    #[cfg(target_os = "linux")]
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (st, pe, ph, ac) = (status.clone(), pending.clone(), ptt_held.clone(), active.clone());
        *status.lock() = "Asking the desktop for shortcuts…".into();
        tokio::spawn(async move {
            if let Err(e) = portal::run(list, media, pe, ph, st.clone(), ac.clone(), rx).await {
                ac.store(false, Ordering::Relaxed);
                tracing::warn!("global shortcuts: {e:#}");
                *st.lock() = format!("System-wide shortcuts aren't available ({e}). They still work while this window is focused.");
            }
        });
        Global { status, active, pending, ptt_held, stop: Some(tx) }
    }

    #[cfg(any(windows, target_os = "macos"))]
    {
        use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
        let mgr = match GlobalHotKeyManager::new() {
            Ok(m) => m,
            Err(e) => {
                *status.lock() = format!("System-wide shortcuts aren't available ({e}).");
                return Global { status, active, pending, ptt_held, _mgr: None };
            }
        };
        let mut ids = std::collections::HashMap::new();
        let mut failed = Vec::new();
        for (action, _, desc, kb) in &list {
            let Some(code) = kb.key().and_then(code_for) else {
                failed.push(format!("{desc} ({} can't be used system-wide)", kb.label()));
                continue;
            };
            let mut mods = global_hotkey::hotkey::Modifiers::empty();
            if kb.ctrl {
                mods |= if cfg!(target_os = "macos") {
                    global_hotkey::hotkey::Modifiers::SUPER
                } else {
                    global_hotkey::hotkey::Modifiers::CONTROL
                };
            }
            if kb.shift {
                mods |= global_hotkey::hotkey::Modifiers::SHIFT;
            }
            if kb.alt {
                mods |= global_hotkey::hotkey::Modifiers::ALT;
            }
            let hk = HotKey::new(Some(mods).filter(|m| !m.is_empty()), code);
            match mgr.register(hk) {
                Ok(()) => {
                    ids.insert(hk.id(), *action);
                }
                Err(e) => failed.push(format!("{desc}: {e}")),
            }
        }
        let (pe, ph) = (pending.clone(), ptt_held.clone());
        let any = !ids.is_empty();
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if let Some(a) = ids.get(&e.id) {
                handle(&media, &pe, &ph, *a, e.state == HotKeyState::Pressed);
            }
        }));
        active.store(any, Ordering::Relaxed);
        *status.lock() = if failed.is_empty() {
            "System-wide shortcuts are on.".into()
        } else {
            format!("Some shortcuts couldn't be registered: {}", failed.join("; "))
        };
        Global { status, active, pending, ptt_held, _mgr: Some(mgr) }
    }

    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = (list, media);
        *status.lock() = "System-wide shortcuts aren't supported here.".into();
        Global { status, active, pending, ptt_held }
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use super::*;
    use anyhow::Result;
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
    use futures_util::StreamExt;

    pub(super) async fn run(
        list: Vec<(Action, &'static str, &'static str, Keybind)>,
        media: Arc<Media>,
        pending: Pending,
        ptt: Arc<AtomicBool>,
        status: Arc<Mutex<String>>,
        active: Arc<AtomicBool>,
        mut stop: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<()> {
        if list.is_empty() {
            *status.lock() = "No keybinds set.".into();
            return Ok(());
        }
        // Unsandboxed apps have no app id of their own; tell the portal which app we are so the
        // desktop can remember the keys. Older portals don't have this, which is fine.
        if let Ok(id) = "com.kavahn.MatrixClient".try_into() {
            let _ = ashpd::register_host_app(id).await;
        }
        let proxy = GlobalShortcuts::new().await?;
        let session = proxy.create_session(Default::default()).await?;
        let triggers: Vec<Option<String>> = list.iter().map(|(_, _, _, k)| k.xdg_trigger()).collect();
        let shortcuts: Vec<NewShortcut> = list
            .iter()
            .zip(&triggers)
            .map(|((_, id, desc, _), t)| NewShortcut::new(*id, *desc).preferred_trigger(t.as_deref()))
            .collect();
        let bound = proxy.bind_shortcuts(&session, &shortcuts, None, Default::default()).await?.response()?;
        let summary: Vec<String> = bound
            .shortcuts()
            .iter()
            .map(|s| {
                let t = s.trigger_description();
                format!("{}: {}", s.description(), if t.is_empty() { "not set" } else { t })
            })
            .collect();
        *status.lock() = if summary.is_empty() {
            "The desktop didn't bind any shortcuts.".into()
        } else {
            format!("System-wide ({}). Change them in your desktop's shortcut settings.", summary.join(", "))
        };
        active.store(!bound.shortcuts().is_empty(), Ordering::Relaxed);
        media.repaint();
        let action = |id: &str| list.iter().find(|(_, i, _, _)| *i == id).map(|(a, ..)| *a);
        let mut act = proxy.receive_activated().await?;
        let mut deact = proxy.receive_deactivated().await?;
        loop {
            tokio::select! {
                _ = &mut stop => break,
                Some(a) = act.next() => if let Some(x) = action(a.shortcut_id()) { handle(&media, &pending, &ptt, x, true) },
                Some(d) = deact.next() => if let Some(x) = action(d.shortcut_id()) { handle(&media, &pending, &ptt, x, false) },
                else => break,
            }
        }
        active.store(false, Ordering::Relaxed);
        let _ = session.close().await;
        Ok(())
    }
}

/// xkb keysym name for the portal.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn xkb_name(k: egui::Key) -> Option<String> {
    use egui::Key::*;
    let name = k.name();
    Some(match k {
        A | B | C | D | E | F | G | H | I | J | K | L | M | N | O | P | Q | R | S | T | U | V | W | X | Y | Z => name.to_lowercase(),
        Num0 | Num1 | Num2 | Num3 | Num4 | Num5 | Num6 | Num7 | Num8 | Num9 => name.to_owned(),
        F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11 | F12 | F13 | F14 | F15 | F16 | F17 | F18 | F19 | F20 | F21
        | F22 | F23 | F24 => name.to_owned(),
        Backtick => "grave".into(),
        Minus => "minus".into(),
        Equals => "equal".into(),
        OpenBracket => "bracketleft".into(),
        CloseBracket => "bracketright".into(),
        Backslash => "backslash".into(),
        Semicolon => "semicolon".into(),
        Quote => "apostrophe".into(),
        Comma => "comma".into(),
        Period => "period".into(),
        Slash => "slash".into(),
        Space => "space".into(),
        Tab => "Tab".into(),
        Insert => "Insert".into(),
        Delete => "Delete".into(),
        Home => "Home".into(),
        End => "End".into(),
        PageUp => "Prior".into(),
        PageDown => "Next".into(),
        ArrowUp => "Up".into(),
        ArrowDown => "Down".into(),
        ArrowLeft => "Left".into(),
        ArrowRight => "Right".into(),
        _ => return None,
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn code_for(k: egui::Key) -> Option<global_hotkey::hotkey::Code> {
    use egui::Key::*;
    use global_hotkey::hotkey::Code as C;
    Some(match k {
        A => C::KeyA,
        B => C::KeyB,
        C => C::KeyC,
        D => C::KeyD,
        E => C::KeyE,
        F => C::KeyF,
        G => C::KeyG,
        H => C::KeyH,
        I => C::KeyI,
        J => C::KeyJ,
        K => C::KeyK,
        L => C::KeyL,
        M => C::KeyM,
        N => C::KeyN,
        O => C::KeyO,
        P => C::KeyP,
        Q => C::KeyQ,
        R => C::KeyR,
        S => C::KeyS,
        T => C::KeyT,
        U => C::KeyU,
        V => C::KeyV,
        W => C::KeyW,
        X => C::KeyX,
        Y => C::KeyY,
        Z => C::KeyZ,
        Num0 => C::Digit0,
        Num1 => C::Digit1,
        Num2 => C::Digit2,
        Num3 => C::Digit3,
        Num4 => C::Digit4,
        Num5 => C::Digit5,
        Num6 => C::Digit6,
        Num7 => C::Digit7,
        Num8 => C::Digit8,
        Num9 => C::Digit9,
        F1 => C::F1,
        F2 => C::F2,
        F3 => C::F3,
        F4 => C::F4,
        F5 => C::F5,
        F6 => C::F6,
        F7 => C::F7,
        F8 => C::F8,
        F9 => C::F9,
        F10 => C::F10,
        F11 => C::F11,
        F12 => C::F12,
        F13 => C::F13,
        F14 => C::F14,
        F15 => C::F15,
        F16 => C::F16,
        F17 => C::F17,
        F18 => C::F18,
        F19 => C::F19,
        F20 => C::F20,
        F21 => C::F21,
        F22 => C::F22,
        F23 => C::F23,
        F24 => C::F24,
        Backtick => C::Backquote,
        Minus => C::Minus,
        Equals => C::Equal,
        OpenBracket => C::BracketLeft,
        CloseBracket => C::BracketRight,
        Backslash => C::Backslash,
        Semicolon => C::Semicolon,
        Quote => C::Quote,
        Comma => C::Comma,
        Period => C::Period,
        Slash => C::Slash,
        Space => C::Space,
        Tab => C::Tab,
        Insert => C::Insert,
        Delete => C::Delete,
        Home => C::Home,
        End => C::End,
        PageUp => C::PageUp,
        PageDown => C::PageDown,
        ArrowUp => C::ArrowUp,
        ArrowDown => C::ArrowDown,
        ArrowLeft => C::ArrowLeft,
        ArrowRight => C::ArrowRight,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_and_labels() {
        let k = Keybind { key: "M".into(), ctrl: true, shift: true, alt: false };
        assert_eq!(k.xdg_trigger().as_deref(), Some("CTRL+SHIFT+m"));
        let k = Keybind { key: egui::Key::Backtick.name().into(), ctrl: false, shift: false, alt: false };
        assert_eq!(k.key(), Some(egui::Key::Backtick));
        assert_eq!(k.xdg_trigger().as_deref(), Some("grave"));
        let k = Keybind { key: "F13".into(), ctrl: false, shift: false, alt: true };
        assert_eq!(k.xdg_trigger().as_deref(), Some("ALT+F13"));
    }
}
