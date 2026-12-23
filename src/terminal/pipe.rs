use std::{
    cell::RefCell,
    io,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use as2mca_api::client::Client;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame, Terminal,
    backend::Backend,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use tokio::{task::JoinHandle, time};

use super::{
    SELECTION_STYLE, back_key, clip_menu_label,
    exit_confirmation::{ExitConfirmation, KeyAction},
    help, interrupted, menu_block, menu_border_type, menu_borders, palette, popup_block,
    render_footer, tab_line, tab_separator,
};
use crate::names::single_line;

const TAB_KEYS: [char; 10] = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'];

pub(crate) struct Pipes {
    client: Client,
    session_id: String,
    interval: Duration,
    tabs: RefCell<Tabs>,
}

impl Pipes {
    pub(crate) fn start(client: &Client, session_id: &str, name: &str, interval: Duration) -> Self {
        Self {
            client: client.clone(),
            session_id: session_id.to_owned(),
            interval,
            tabs: RefCell::new(Tabs {
                entries: vec![Tab::start(client, session_id, name, interval)],
                retiring: Vec::new(),
                selected: 0,
            }),
        }
    }

    pub(crate) async fn stop(self) {
        let mut tabs = self.tabs.into_inner();
        for tab in &tabs.entries {
            tab.abort();
        }
        for tab in &mut tabs.entries {
            if let Some(poller) = tab.poller.take() {
                let _ = poller.await;
            }
        }
        for (_, poller) in tabs.retiring {
            let _ = poller.await;
        }
    }

    fn show<B: Backend>(
        &self,
        terminal: &mut Terminal<B>,
        connection: &str,
        read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    ) -> io::Result<()>
    where
        B::Error: Send + Sync + 'static,
    {
        let mut exit = ExitConfirmation::default();
        let mut guide: Option<help::Guide> = None;
        let mut palette = palette::Palette::default();
        let mut tabs = self.tabs.borrow_mut();
        let mut input: Option<NameInput> = None;
        let mut page = 1usize;
        loop {
            if let Some(dialog) = &mut input
                && dialog.opening
            {
                match tabs.add(&dialog.name, self) {
                    Ok(OpenTab::Selected) => input = None,
                    Ok(OpenTab::Stopping) => {}
                    Err(error) => {
                        dialog.opening = false;
                        dialog.error = Some(error);
                    }
                }
            }
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let selected = tabs.selected;
                    let tab = &mut tabs.entries[selected];
                    let contents = tab.log.contents();
                    let status_height = u16::from(contents.error.is_some() && area.height > 1);
                    let [tab_area, log_area, status, footer] = Layout::vertical([
                        Constraint::Length(u16::from(area.height >= 3 + status_height)),
                        Constraint::Fill(1),
                        Constraint::Length(status_height),
                        Constraint::Length(1),
                    ])
                    .areas(area);
                    let block = menu_block(
                        menu_borders(log_area, 1),
                        menu_border_type(input.is_none() && !exit.is_open()),
                    );
                    let body = block.inner(log_area);
                    page = usize::from(body.height).max(1);
                    if tab.rows_from_end != 0 {
                        tab.rows_from_end = tab
                            .rows_from_end
                            .min(contents.text.lines().count().saturating_sub(page));
                    }
                    let mut lines: Vec<_> = contents
                        .text
                        .lines()
                        .rev()
                        .skip(tab.rows_from_end)
                        .take(usize::from(body.height))
                        .map(|line| Line::raw(single_line(line)))
                        .collect();
                    lines.reverse();
                    frame.render_widget(Paragraph::new(lines).scroll((0, tab.column)), body);
                    if let Some(error) = &contents.error {
                        frame.render_widget(Paragraph::new(error.as_str()), status);
                    }
                    render_footer(frame, footer, connection, None);
                    drop(contents);
                    if !tab_area.is_empty() {
                        frame.render_widget(tabs.header(tab_area.width), tab_area);
                    }
                    frame.render_widget(block, log_area);
                    if let Some(input) = &input {
                        input.render(frame, area);
                    }
                    exit.render(frame, area);
                    if let Some(guide) = &mut guide {
                        guide.render(
                            frame,
                            Rect {
                                height: area.height.saturating_sub(footer.height),
                                ..area
                            },
                        );
                    }
                    palette.render(frame, area);
                })
                .map_err(io::Error::other)?;

            let Some(event) = read_event(Some(Duration::from_millis(100)))? else {
                continue;
            };
            let Event::Key(key) = event else {
                if let Event::Paste(text) = event {
                    palette.paste(&text);
                }
                continue;
            };
            let section = if guide.is_some() {
                Some(help::Section::Help)
            } else if exit.is_open() {
                Some(help::Section::Exit)
            } else {
                input.is_none().then_some(help::Section::Pipe)
            };
            let key = match palette.route(key, section, false, |commands| {
                use palette::Command;
                if section == Some(help::Section::Pipe) {
                    commands.extend([
                        Command::letter("Добавить канал", "a", 'a'),
                        Command::without_shortcut(
                            "Очистить журнал текущей вкладки",
                            palette::Action::ClearLog,
                        ),
                        Command::key("Перейти к последнему сообщению", "end", KeyCode::End),
                        Command::key("Прокрутить журнал вниз", "↓", KeyCode::Down),
                        Command::key("Прокрутить журнал вверх", "↑", KeyCode::Up),
                        Command::key("Прокрутить журнал вправо", "→", KeyCode::Right),
                        Command::key("Прокрутить журнал влево", "←", KeyCode::Left),
                        Command::key(
                            "Прокрутить журнал на страницу вниз",
                            "pagedown",
                            KeyCode::PageDown,
                        ),
                        Command::key(
                            "Прокрутить журнал на страницу вверх",
                            "pageup",
                            KeyCode::PageUp,
                        ),
                    ]);
                    if tabs.selected != 0 {
                        commands.push(Command::letter("Закрыть текущую вкладку", "r", 'r'));
                    }
                } else if section == Some(help::Section::Exit) {
                    commands.extend(exit.palette_command());
                }
                commands.push(Command::letter("Закрыть отладочный канал", "d", 'd'));
            }) {
                Some(palette::Action::Key(key)) => key,
                Some(palette::Action::ClearLog) => {
                    let selected = tabs.selected;
                    let tab = &mut tabs.entries[selected];
                    tab.log.contents().text.clear();
                    tab.rows_from_end = 0;
                    tab.column = 0;
                    continue;
                }
                _ => continue,
            };
            if section.is_some() && opens(key) {
                return Ok(());
            }
            if help::route(&mut guide, key, section) {
                continue;
            }
            match exit.handle_key(key, false) {
                KeyAction::Interrupt | KeyAction::Quit => return Err(interrupted()),
                KeyAction::Handled => continue,
                KeyAction::Pass => {}
            }
            if let Some(dialog) = &mut input {
                match (key.code, key.kind) {
                    (KeyCode::Esc, KeyEventKind::Press) => input = None,
                    (KeyCode::Enter, KeyEventKind::Press) => dialog.opening = true,
                    _ => dialog.edit(key),
                }
                continue;
            }
            if back_key(key) {
                return Ok(());
            }
            if letter(key, 'a', 'A', 'ф', 'Ф') {
                input = Some(NameInput::default());
                continue;
            }
            if letter(key, 'r', 'R', 'к', 'К') {
                tabs.remove_selected();
                continue;
            }
            if key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
                && let KeyCode::Char(digit) = key.code
                && let Some(index) = TAB_KEYS[..tabs.entries.len()]
                    .iter()
                    .position(|key| *key == digit)
            {
                tabs.selected = index;
                continue;
            }
            let selected = tabs.selected;
            let tab = &mut tabs.entries[selected];
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Up => tab.rows_from_end = tab.rows_from_end.saturating_add(1),
                KeyCode::Down => tab.rows_from_end = tab.rows_from_end.saturating_sub(1),
                KeyCode::PageUp => tab.rows_from_end = tab.rows_from_end.saturating_add(page),
                KeyCode::PageDown => tab.rows_from_end = tab.rows_from_end.saturating_sub(page),
                KeyCode::End => tab.rows_from_end = 0,
                KeyCode::Left => tab.column = tab.column.saturating_sub(1),
                KeyCode::Right => tab.column = tab.column.saturating_add(1),
                _ => {}
            }
        }
    }
}

struct Tabs {
    entries: Vec<Tab>,
    retiring: Vec<(String, JoinHandle<()>)>,
    selected: usize,
}

enum OpenTab {
    Selected,
    Stopping,
}

impl Tabs {
    fn add(&mut self, name: &str, pipes: &Pipes) -> Result<OpenTab, &'static str> {
        if name.trim().is_empty() {
            return Err("Введите имя pipe");
        }
        if let Some(index) = self.entries.iter().position(|tab| tab.name == name) {
            self.selected = index;
            return Ok(OpenTab::Selected);
        }
        if self.entries.len() == TAB_KEYS.len() {
            return Err("Открыто 10 вкладок. Закройте одну через r.");
        }
        self.retiring.retain(|(_, poller)| !poller.is_finished());
        // PipeTextGet drains the pipe. Wait until the old reader has stopped
        // before starting another one for the same name.
        if self.retiring.iter().any(|(retiring, _)| retiring == name) {
            return Ok(OpenTab::Stopping);
        }
        self.selected = self.entries.len();
        self.entries.push(Tab::start(
            &pipes.client,
            &pipes.session_id,
            name,
            pipes.interval,
        ));
        Ok(OpenTab::Selected)
    }

    fn remove_selected(&mut self) {
        if self.selected == 0 {
            return;
        }
        let mut tab = self.entries.remove(self.selected);
        self.selected = self.selected.min(self.entries.len() - 1);
        self.retiring.retain(|(_, poller)| !poller.is_finished());
        if let Some(poller) = tab.poller.take() {
            poller.abort();
            self.retiring.push((std::mem::take(&mut tab.name), poller));
        }
    }

    fn header(&self, width: u16) -> Line<'static> {
        let separator = tab_separator(width);
        let width = usize::from(width);
        let label = |index| {
            let tab: &Tab = &self.entries[index];
            let key = TAB_KEYS[index];
            if tab.name.is_empty() {
                format!("{key} Текущая сессия")
            } else {
                format!("{key} {}", single_line(&tab.name))
            }
        };
        let span = |index, text: String| {
            let span = Span::raw(text);
            if index == self.selected {
                span.style(SELECTION_STYLE)
            } else {
                span
            }
        };
        let labels = tab_line(
            separator,
            (0..self.entries.len()).map(|index| span(index, label(index))),
        );
        if labels.width() <= width {
            return labels;
        }

        let mut numbers = tab_line(
            separator,
            TAB_KEYS[..self.entries.len()]
                .iter()
                .enumerate()
                .map(|(index, key)| span(index, key.to_string())),
        );
        let selected = label(self.selected);
        if !separator.is_empty() && numbers.width() + 4 <= width {
            let available = width - numbers.width() - 3;
            numbers.push_span(" · ");
            numbers.push_span(if Span::raw(&selected).width() <= available {
                selected
            } else {
                clip_menu_label(&selected, available)
            });
            return numbers;
        }

        let edge_width = if separator.is_empty() { 0 } else { 2 };
        let available = width.saturating_sub(edge_width);
        let selected = if Span::raw(&selected).width() <= available {
            selected
        } else {
            clip_menu_label(&selected, available)
        };
        tab_line(separator, [span(self.selected, selected)])
    }
}

#[derive(Default)]
struct NameInput {
    name: String,
    error: Option<&'static str>,
    opening: bool,
}

impl NameInput {
    fn edit(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Backspace, KeyModifiers::NONE) => {
                self.name.pop();
            }
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) if !ch.is_control() => {
                self.name.push(ch);
            }
            _ => return,
        }
        self.error = None;
        self.opening = false;
    }

    fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = area.width.min(54);
        let height = area.height.min(5);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let block = popup_block().title(" Имя pipe ");
        let inner = block.inner(popup);
        frame.render_widget(Clear, popup);
        frame.render_widget(block, popup);
        let [field, status] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        let text = Line::from(vec![Span::raw(&self.name), Span::raw("▏")]);
        let scroll = text.width().saturating_sub(usize::from(field.width));
        frame.render_widget(
            Paragraph::new(text).scroll((0, scroll.try_into().unwrap_or(u16::MAX))),
            field,
        );
        let status_text = if self.opening {
            Some("Ожидание остановки опроса")
        } else {
            self.error
        };
        if let Some(text) = status_text {
            frame.render_widget(Paragraph::new(text), status);
        }
    }
}

struct Tab {
    name: String,
    log: Log,
    poller: Option<JoinHandle<()>>,
    rows_from_end: usize,
    column: u16,
}

impl Tab {
    fn start(client: &Client, session_id: &str, name: &str, interval: Duration) -> Self {
        let log = Log::default();
        let poller = if name.is_empty() {
            log.contents().error = Some("Сессия не вернула имя отладочного канала".into());
            None
        } else {
            Some(log.start(
                client.clone(),
                session_id.to_owned(),
                name.to_owned(),
                interval,
            ))
        };
        Self {
            name: name.to_owned(),
            log,
            poller,
            rows_from_end: 0,
            column: 0,
        }
    }

    fn abort(&self) {
        if let Some(poller) = &self.poller {
            poller.abort();
        }
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.abort();
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Contents>>);

#[derive(Default)]
struct Contents {
    text: String,
    error: Option<String>,
}

impl Log {
    fn start(
        &self,
        client: Client,
        session_id: String,
        name: String,
        interval: Duration,
    ) -> JoinHandle<()> {
        let log = self.clone();
        tokio::spawn(async move {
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
}

pub(super) fn show_if_requested<B: Backend>(
    pipes: Option<&Pipes>,
    key: KeyEvent,
    terminal: &mut Terminal<B>,
    connection: &str,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<bool>
where
    B::Error: Send + Sync + 'static,
{
    if let Some(pipes) = pipes
        && opens(key)
    {
        pipes.show(terminal, connection, read_event)?;
        return Ok(true);
    }
    Ok(false)
}

fn opens(key: KeyEvent) -> bool {
    letter(key, 'd', 'D', 'в', 'В')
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

    fn pipes() -> Pipes {
        let client = Client::new("http://127.0.0.1:1/").unwrap();
        Pipes::start(&client, "test", "session", Duration::from_secs(1))
    }

    fn show_with_keys(pipes: &Pipes, terminal: &mut Terminal<TestBackend>, keys: &[KeyCode]) {
        let mut keys = keys.iter().copied();
        pipes
            .show(terminal, "", &mut |_| {
                let code = keys.next().expect("the viewer did not close");
                Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
            })
            .unwrap();
    }

    #[test]
    fn pipe_shortcut_opens_without_ctrl_or_repeat() {
        for letter in ['d', 'D', 'в', 'В'] {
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

    #[tokio::test]
    async fn pipe_name_input_keeps_shortcuts_as_text() {
        let pipes = pipes();
        let mut terminal = Terminal::new(TestBackend::new(80, 9)).unwrap();
        show_with_keys(
            &pipes,
            &mut terminal,
            &[
                KeyCode::Char('Ф'),
                KeyCode::Char('h'),
                KeyCode::Char('Р'),
                KeyCode::Char('p'),
                KeyCode::Char('d'),
                KeyCode::Char('2'),
                KeyCode::Enter,
                KeyCode::Char('q'),
            ],
        );

        let header: String = (0..80)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(header.starts_with("│ 1 session │ 2 hРpd2 │"), "{header}");
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 1)].symbol(), "┏");
        assert_eq!(buffer[(14, 0)].bg, ratatui::style::Color::Indexed(238));
    }

    #[tokio::test]
    async fn pipe_footer_shows_the_connection_on_the_right() {
        let pipes = pipes();
        let width = 130;
        let mut terminal = Terminal::new(TestBackend::new(width, 8)).unwrap();
        let opened = show_if_requested(
            Some(&pipes),
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
            &mut terminal,
            "tester · https://example.test",
            &mut |_| {
                Ok(Some(Event::Key(KeyEvent::new(
                    KeyCode::Char('q'),
                    KeyModifiers::NONE,
                ))))
            },
        )
        .unwrap();
        assert!(opened);

        let footer: String = (0..width)
            .map(|x| terminal.backend().buffer()[(x, 7)].symbol())
            .collect();
        assert!(
            footer.ends_with("tester · https://example.test"),
            "{footer}"
        );
        assert!(!footer.contains("добавить"), "{footer}");
    }

    #[tokio::test]
    async fn deleting_a_tab_aborts_only_its_poller() {
        let pipes = pipes();
        let (session, removed, remaining) = {
            let mut tabs = pipes.tabs.borrow_mut();
            tabs.add("removed", &pipes).unwrap();
            tabs.add("remaining", &pipes).unwrap();
            tabs.selected = 0;
            let handle = |index: usize| tabs.entries[index].poller.as_ref().unwrap().abort_handle();
            (handle(0), handle(1), handle(2))
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 9)).unwrap();
        show_with_keys(
            &pipes,
            &mut terminal,
            &[
                KeyCode::Char('r'), // The session tab is protected.
                KeyCode::Char('2'),
                KeyCode::Char('К'),
                KeyCode::Char('q'),
            ],
        );
        {
            let tabs = pipes.tabs.borrow();
            assert_eq!(
                (
                    tabs.entries.len(),
                    tabs.entries[tabs.selected].name.as_str()
                ),
                (2, "remaining"),
            );
        }
        time::timeout(Duration::from_secs(1), async {
            while !removed.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the removed tab's poller was not stopped");
        assert!(!session.is_finished());
        assert!(!remaining.is_finished());
        pipes.stop().await;
    }

    #[tokio::test]
    async fn reopened_tab_waits_for_the_previous_poller_to_end() {
        let pipes = pipes();
        let retired = {
            let mut tabs = pipes.tabs.borrow_mut();
            tabs.add("reopen", &pipes).unwrap();
            let retired = tabs.entries[1].poller.as_ref().unwrap().abort_handle();
            tabs.remove_selected();
            tabs.add("reopen", &pipes).unwrap();
            assert_eq!(
                tabs.entries.len(),
                1,
                "started before cancellation finished"
            );
            retired
        };
        time::timeout(Duration::from_secs(1), async {
            while !retired.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut tabs = pipes.tabs.borrow_mut();
        tabs.add("reopen", &pipes).unwrap();
        assert_eq!(tabs.entries[tabs.selected].name, "reopen");
    }

    #[tokio::test]
    async fn tenth_tab_is_selectable_after_reopening_in_a_narrow_terminal() {
        let pipes = pipes();
        {
            let mut tabs = pipes.tabs.borrow_mut();
            for index in 2..=10 {
                tabs.add(&format!("pipe-{index}"), &pipes).unwrap();
            }
            tabs.entries[9].log.append("tenth");
            tabs.add("session", &pipes).unwrap();
            assert_eq!(tabs.selected, 0);
        }
        let mut terminal = Terminal::new(TestBackend::new(15, 6)).unwrap();
        show_with_keys(&pipes, &mut terminal, &[KeyCode::Char('q')]);
        show_with_keys(
            &pipes,
            &mut terminal,
            &[KeyCode::Char('0'), KeyCode::Char('q')],
        );
        let buffer = terminal.backend().buffer();
        let header: String = (0..15).map(|x| buffer[(x, 0)].symbol()).collect();
        let body: String = (1..6).map(|x| buffer[(x, 2)].symbol()).collect();
        assert_eq!((header.trim_end(), body.as_str()), ("│0 pipe-10│", "tenth"));
    }

    #[tokio::test]
    async fn pipe_clear_preserves_text_received_afterward() {
        for (open, close) in [('p', 'd'), ('P', 'Q'), ('з', 'в'), ('З', 'Й')] {
            let pipes = pipes();
            let log = pipes.tabs.borrow().entries[0].log.clone();
            log.append("old");
            let mut terminal = Terminal::new(TestBackend::new(55, 5)).unwrap();
            let mut keys = [KeyCode::Char(open)]
                .into_iter()
                .chain("очистить журнал".chars().map(KeyCode::Char))
                .chain([KeyCode::Enter]);
            let mut appended = false;
            let mut close = Some(close);
            pipes
                .show(&mut terminal, "", &mut |_| {
                    let code = if let Some(code) = keys.next() {
                        code
                    } else if !appended {
                        log.append("new");
                        appended = true;
                        return Ok(None);
                    } else {
                        KeyCode::Char(close.take().expect("the viewer did not close"))
                    };
                    Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let line: String = (1..5).map(|x| buffer[(x, 2)].symbol()).collect();
            assert_eq!(line, "new ");
        }
    }
}
