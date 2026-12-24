use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Terminal,
    backend::Backend,
    layout::{Constraint, Layout, Rect},
    widgets::{Borders, Paragraph},
};

use super::{
    NAME_SCROLL_DELAY, NAME_SCROLL_INTERVAL, Navigation, Session, back_key, backward_references,
    clipboard, data_block, data_title,
    exit_confirmation::{ExitConfirmation, KeyAction},
    filter, help, interrupted, menu_border_type, palette, pipe,
    records::{Grid, Position},
    render_footer, render_list_search, search_key, view_title,
};

pub(super) struct Screen<'a> {
    pub(super) title: &'static str,
    pub(super) section: help::Section,
    pub(super) headers: Vec<String>,
    pub(super) rows: Vec<Vec<String>>,
    pub(super) empty_message: &'static str,
    pub(super) footer_status: Option<String>,
    pub(super) references: Option<&'a backward_references::List>,
}

impl Screen<'_> {
    pub(super) async fn show<B: Backend>(
        self,
        terminal: &mut Terminal<B>,
        session: &Session<'_>,
        view_names: [&str; 2],
        started: Instant,
        read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    ) -> io::Result<Navigation>
    where
        B::Error: Send + Sync + 'static,
    {
        let Self {
            title,
            section,
            headers,
            rows,
            empty_message,
            footer_status,
            references,
        } = self;
        let mut status = references.and_then(|_| session.notice.take());
        let mut copy_status = None;
        let mut grid = Grid::new(&headers, &rows, &Position::default());
        let mut query = String::new();
        let mut editing = false;
        let mut popup: Option<help::Popup<'_>> = None;
        let mut guide: Option<help::Guide> = None;
        let mut palette = palette::Palette::default();
        let mut exit = ExitConfirmation::default();
        let mut scroll_target = None;
        let mut scroll_step = 0;
        let mut scroll_deadline = Instant::now();
        let mut elapsed = None;
        loop {
            let modal = popup.is_some() || guide.is_some() || palette.is_open() || exit.is_open();
            let row_count = grid.row_count(rows.len());
            let mut next_target = None;
            terminal
                .draw(|frame| {
                    let height = frame.area().height;
                    let search_height = match height {
                        9.. => 3,
                        5.. => 1,
                        // Keep room for a result row when the search field isn't in use.
                        _ => u16::from(editing),
                    };
                    let [area, search, footer] = Layout::vertical([
                        Constraint::Fill(1),
                        Constraint::Length(search_height),
                        Constraint::Length(u16::from(height > search_height)),
                    ])
                    .areas(frame.area());
                    let border = menu_border_type(!modal && !editing);
                    let (mut block, borders) = data_block(area, 2, border);
                    if borders.contains(Borders::TOP) {
                        block = data_title(
                            block,
                            view_title(title, view_names, border),
                            area.width,
                            row_count,
                            elapsed,
                        );
                    }
                    let body = block.inner(area);
                    frame.render_widget(block, area);
                    next_target =
                        grid.render(frame, body, &headers, &rows, scroll_target, scroll_step);
                    if row_count == 0 {
                        let message = if query.is_empty() {
                            empty_message
                        } else {
                            "Ничего не найдено"
                        };
                        frame.render_widget(
                            Paragraph::new(message),
                            Rect {
                                y: body.y.saturating_add(1),
                                height: body.height.saturating_sub(1),
                                ..body
                            },
                        );
                    }
                    render_list_search(frame, search, &query, editing && !modal);
                    render_footer(
                        frame,
                        footer,
                        session.connection,
                        copy_status
                            .as_deref()
                            .or(status.as_deref())
                            .or(footer_status.as_deref()),
                    );
                    let overlay = Rect {
                        height: height.saturating_sub(footer.height),
                        ..frame.area()
                    };
                    if let Some(window) = &mut popup {
                        window.render(frame, overlay);
                    }
                    exit.render(
                        frame,
                        if overlay.is_empty() {
                            frame.area()
                        } else {
                            overlay
                        },
                    );
                    if let Some(guide) = &mut guide {
                        guide.render(frame, overlay);
                    }
                    palette.render(frame, frame.area());
                })
                .map_err(io::Error::other)?;
            if elapsed.is_none() {
                // The backend has drawn the first frame; show its elapsed time before reading input.
                elapsed = Some(started.elapsed());
                continue;
            }

            if next_target != scroll_target {
                scroll_target = next_target;
                scroll_step = 0;
                scroll_deadline = Instant::now() + NAME_SCROLL_DELAY;
            }
            let timeout = (scroll_target.is_some() && !modal && !editing)
                .then(|| scroll_deadline.saturating_duration_since(Instant::now()));
            let Some(event) = read_event(timeout)? else {
                scroll_step += 1;
                scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
                continue;
            };
            let Event::Key(key) = event else {
                match event {
                    Event::Resize(..) => scroll_target = None,
                    Event::Paste(text) if !palette.paste(&text) && editing && !modal => {
                        query.extend(text.chars().filter(|ch| !ch.is_control()));
                        grid.apply_search(&rows, &query, 0, 0);
                        scroll_target = None;
                    }
                    _ => {}
                }
                continue;
            };
            if key.kind == KeyEventKind::Release
                || (key.kind == KeyEventKind::Repeat && key.code == KeyCode::Esc)
            {
                continue;
            }
            let section = if exit.is_open() {
                None
            } else if guide.is_some() {
                Some(help::Section::Help)
            } else if let Some(window) = &popup {
                Some(window.section())
            } else {
                (!editing).then_some(section)
            };
            let Some(palette::Action::Key(key)) =
                palette.route(key, section, session.pipe.is_some(), |commands| {
                    if section == Some(help::Section::BackwardReferences)
                        && let Some(list) = references
                    {
                        list.commands(commands, grid.selected_source_row());
                    }
                })
            else {
                continue;
            };
            if (section.is_some()
                && pipe::show_if_requested(
                    session.pipe,
                    key,
                    terminal,
                    session.connection,
                    read_event,
                )?)
                || help::route(&mut guide, key, section)
            {
                continue;
            }
            match exit.handle_key(key, false) {
                KeyAction::Quit => return Ok(Navigation::Quit),
                KeyAction::Interrupt => return Err(interrupted()),
                KeyAction::Handled => continue,
                KeyAction::Pass => {}
            }
            if let Some(window) = &mut popup {
                if window.handle_key(key) {
                    popup = None;
                    scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
                }
                continue;
            }
            if !editing && clipboard::opens(key) {
                copy_status = clipboard::copy(grid.selected_value(&rows));
                continue;
            }
            copy_status = None;
            let enter = key.code == KeyCode::Enter
                && key.modifiers == KeyModifiers::NONE
                && key.kind == KeyEventKind::Press;
            let edit_filter = filter::opens(key);
            if let Some(list) = references
                && !editing
                && (enter || edit_filter)
            {
                if let Some(row) = grid.selected_source_row() {
                    if let Some(target) = list.target(row) {
                        if matches!(
                            target
                                .show(terminal, session, edit_filter, read_event)
                                .await?,
                            Navigation::Quit
                        ) {
                            return Ok(Navigation::Quit);
                        }
                        status = session.notice.take();
                    } else {
                        status = Some("В обратной ссылке отсутствует ClassID или Qual".into());
                    }
                    scroll_target = None;
                }
                continue;
            }
            let query_changed = match (key.code, key.modifiers) {
                (KeyCode::Esc, _) if editing || !query.is_empty() => {
                    editing = false;
                    let changed = !query.is_empty();
                    query.clear();
                    changed
                }
                (KeyCode::Enter, _) if editing => {
                    if key.kind == KeyEventKind::Press {
                        editing = false;
                    }
                    continue;
                }
                (KeyCode::Backspace, _) if editing => query.pop().is_some(),
                (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT)
                    if editing && !ch.is_control() =>
                {
                    query.push(ch);
                    true
                }
                (
                    KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right,
                    KeyModifiers::NONE,
                ) => {
                    status = None;
                    grid.move_selection(key.code, row_count);
                    false
                }
                _ if editing => continue,
                _ if search_key(key) => {
                    editing = true;
                    false
                }
                _ if back_key(key) => return Ok(Navigation::Back),
                _ if enter => {
                    if let Some(row) = grid.selected_source_row() {
                        popup = Some(help::Popup::value(
                            headers[grid.column].as_str(),
                            rows[row][grid.column].as_str(),
                        ));
                    }
                    false
                }
                _ => false,
            };
            if query_changed {
                grid.apply_search(&rows, &query, 0, 0);
                scroll_target = None;
            }
        }
    }
}
