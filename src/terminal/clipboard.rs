use std::{
    cell::RefCell,
    env,
    io::{self, Write},
};

use arboard::Clipboard;
use base64::{Engine, engine::general_purpose::STANDARD};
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
    let over_ssh = env::var_os("SSH_CONNECTION").is_some() || env::var_os("SSH_TTY").is_some();
    Some(match copy_text(value, over_ssh, io::stderr().lock()) {
        Ok(status) => status.into(),
        Err(error) => format!("Не удалось скопировать в буфер обмена: {error}"),
    })
}

fn copy_text(value: &str, over_ssh: bool, mut output: impl Write) -> io::Result<&'static str> {
    if over_ssh {
        // OSC 52 targets the terminal on the SSH client; it does not send an acknowledgement.
        write!(output, "\x1b]52;c;{}\x07", STANDARD.encode(value))?;
        output.flush()?;
        return Ok("Запрос на копирование отправлен терминалу");
    }

    CLIPBOARD
        .with(|clipboard| {
            let mut clipboard = clipboard.borrow_mut();
            match &mut *clipboard {
                Some(clipboard) => clipboard.set_text(value),
                slot @ None => slot.insert(Clipboard::new()?).set_text(value),
            }
        })
        .map_err(io::Error::other)?;
    Ok("Скопировано в буфер обмена")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_copy_sends_multiline_utf8_to_the_terminal_clipboard() {
        let mut output = Vec::new();
        copy_text("Я\nB", true, &mut output).unwrap();
        assert_eq!(output, b"\x1b]52;c;0K8KQg==\x07");
    }
}
