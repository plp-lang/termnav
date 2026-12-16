use std::{
    io,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use as2mca_api::client::Client;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Terminal,
    backend::Backend,
    layout::{Constraint, Layout},
    text::Line,
    widgets::Paragraph,
};
use tokio::{task::JoinHandle, time};

use super::{
    back_key,
    exit_confirmation::{ExitConfirmation, KeyAction},
    interrupted,
};
use crate::names::single_line;

#[derive(Clone, Default)]
pub(crate) struct Log(Arc<Mutex<Contents>>);

#[derive(Default)]
struct Contents {
    text: String,
    error: Option<String>,
}

impl Log {
    pub(crate) fn start(
        &self,
        client: Client,
        session_id: String,
        name: String,
        interval: Duration,
    ) -> JoinHandle<()> {
        let log = self.clone();
        tokio::spawn(async move {
            if name.is_empty() {
                log.contents().error = Some("Сессия не вернула имя отладочного канала".into());
                return;
            }

            loop {
                let next_poll = time::Instant::now() + interval;
                match client.pipe_text_get(&session_id, &name).await {
                    Ok(text) => log.append(&text),
                    Err(error) => {
                        let message = format!("Не удалось прочитать канал: {error}");
                        log.contents().error = Some(single_line(&message).into_owned());
                    }
                }
                time::sleep_until(next_poll).await;
            }
        })
    }

    fn contents(&self) -> MutexGuard<'_, Contents> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn append(&self, text: &str) {
        let mut contents = self.contents();
        contents.text.push_str(text);
        contents.error = None;
    }

    fn show<B: Backend>(
        &self,
        terminal: &mut Terminal<B>,
        read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    ) -> io::Result<()>
    where
        B::Error: Send + Sync + 'static,
    {
        let mut exit = ExitConfirmation::default();
        let mut rows_from_end = 0usize;
        let mut column = 0u16;
        let mut page = 1usize;
        loop {
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let [title, body, footer] = Layout::vertical([
                        Constraint::Length(1),
                        Constraint::Fill(1),
                        Constraint::Length(1),
                    ])
                    .areas(area);
                    page = usize::from(body.height).max(1);
                    let (lines, error) = {
                        let contents = self.contents();
                        if rows_from_end != 0 {
                            rows_from_end = rows_from_end
                                .min(contents.text.lines().count().saturating_sub(page));
                        }
                        let mut lines: Vec<_> = contents
                            .text
                            .lines()
                            .rev()
                            .skip(rows_from_end)
                            .take(usize::from(body.height))
                            .map(|line| Line::raw(line.replace(char::is_control, " ")))
                            .collect();
                        lines.reverse();
                        (lines, contents.error.clone())
                    };
                    frame.render_widget(Paragraph::new("Отладочный канал"), title);
                    frame.render_widget(Paragraph::new(lines).scroll((0, column)), body);
                    let hint = "r — очистить · p, q, Esc — назад";
                    frame.render_widget(Paragraph::new(error.as_deref().unwrap_or(hint)), footer);
                    exit.render(frame, area);
                })
                .map_err(io::Error::other)?;

            let Some(Event::Key(key)) = read_event(Some(Duration::from_millis(100)))? else {
                continue;
            };
            match exit.handle_key(key, false) {
                KeyAction::Interrupt | KeyAction::Quit => return Err(interrupted()),
                KeyAction::Handled => continue,
                KeyAction::Pass => {}
            }
            if opens(key) || back_key(key) {
                return Ok(());
            }
            if letter(key, 'r', 'R', 'к', 'К') {
                self.contents().text.clear();
                rows_from_end = 0;
                column = 0;
            }
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Up => rows_from_end = rows_from_end.saturating_add(1),
                KeyCode::Down => rows_from_end = rows_from_end.saturating_sub(1),
                KeyCode::PageUp => rows_from_end = rows_from_end.saturating_add(page),
                KeyCode::PageDown => rows_from_end = rows_from_end.saturating_sub(page),
                KeyCode::End => rows_from_end = 0,
                KeyCode::Left => column = column.saturating_sub(1),
                KeyCode::Right => column = column.saturating_add(1),
                _ => {}
            }
        }
    }
}

pub(super) fn show_if_requested<B: Backend>(
    log: Option<&Log>,
    key: KeyEvent,
    terminal: &mut Terminal<B>,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<bool>
where
    B::Error: Send + Sync + 'static,
{
    if let Some(log) = log
        && opens(key)
    {
        log.show(terminal, read_event)?;
        return Ok(true);
    }
    Ok(false)
}

fn opens(key: KeyEvent) -> bool {
    letter(key, 'p', 'P', 'з', 'З')
}

fn letter(key: KeyEvent, lower: char, upper: char, ru_lower: char, ru_upper: char) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        && matches!(key.code, KeyCode::Char(ch) if [lower, upper, ru_lower, ru_upper].contains(&ch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn pipe_shortcut_opens_without_ctrl_or_repeat() {
        for letter in ['p', 'P', 'з', 'З'] {
            let code = KeyCode::Char(letter);
            assert!(opens(KeyEvent::new(code, KeyModifiers::NONE)));
            assert!(opens(KeyEvent::new(code, KeyModifiers::SHIFT)));
            assert!(!opens(KeyEvent::new(code, KeyModifiers::CONTROL)));
            assert!(!opens(KeyEvent::new_with_kind(
                code,
                KeyModifiers::NONE,
                KeyEventKind::Repeat
            )));
        }
    }

    #[test]
    fn pipe_clear_preserves_text_received_afterward() {
        for (clear, close) in [('r', 'p'), ('R', 'Q'), ('к', 'з'), ('К', 'Й')] {
            let log = Log::default();
            log.append("old");
            let mut terminal = Terminal::new(TestBackend::new(55, 5)).unwrap();
            let mut step = 0;
            log.show(&mut terminal, &mut |_| {
                step += 1;
                let code = match step {
                    1 => KeyCode::Char(clear),
                    2 => {
                        log.append("new");
                        return Ok(None);
                    }
                    3 => KeyCode::Char(close),
                    _ => panic!("the viewer did not close"),
                };
                Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
            })
            .unwrap();
            assert_eq!(terminal.backend().buffer()[(0, 1)].symbol(), "n");
            assert_eq!(terminal.backend().buffer()[(1, 1)].symbol(), "e");
            assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "w");
            assert_eq!(terminal.backend().buffer()[(3, 1)].symbol(), " ");
        }
    }
}
