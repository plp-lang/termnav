use std::cell::RefCell;

use arboard::Clipboard;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

thread_local! {
    // On X11 the clipboard contents are served while the handle is alive.
    static CLIPBOARD: RefCell<Option<Clipboard>> = const { RefCell::new(None) };
}

pub(super) fn opens(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        && matches!(key.code, KeyCode::Char('y' | 'Y' | 'н' | 'Н'))
}

pub(super) fn copy(value: Option<&str>) -> Option<String> {
    let value = value?;
    let result = CLIPBOARD.with(|clipboard| {
        let mut clipboard = clipboard.borrow_mut();
        match &mut *clipboard {
            Some(clipboard) => clipboard.set_text(value),
            slot @ None => slot.insert(Clipboard::new()?).set_text(value),
        }
    });
    Some(match result {
        Ok(()) => "Скопировано в буфер обмена".into(),
        Err(error) => format!("Не удалось скопировать в буфер обмена: {error}"),
    })
}
