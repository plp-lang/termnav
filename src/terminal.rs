use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};

use as2mca_api::{client::Client, responses::Class};
use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Terminal,
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    widgets::{Paragraph, Row, Table, TableState},
};

use crate::names::{self, Named};

pub(crate) fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

pub(crate) fn check_input() -> io::Result<()> {
    event::poll(Duration::ZERO).map(|_| ())
}

pub(crate) fn prompt(label: &str, secret: bool) -> io::Result<String> {
    let mut output = io::stderr().lock();
    write!(output, "{label}")?;
    output.flush()?;
    drop(output);

    if secret {
        return rpassword::read_password();
    }

    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Ввод завершён",
        ));
    }
    Ok(input.trim_end_matches(['\r', '\n']).to_owned())
}

pub(crate) async fn show_classes(
    all_classes: &[&Class],
    client: &Client,
    session_id: &str,
) -> io::Result<()> {
    let mut output = io::stderr();
    terminal::enable_raw_mode()?;
    let result = async {
        execute!(output, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(&mut output))?;
        let mut classes = List::new(all_classes.to_vec());
        while let ListAction::Open(class) =
            browse(&mut terminal, &mut classes, ListPage::Classes, event::read)?
        {
            let [class_name, _] = names::cells(class);
            terminal.draw(|frame| {
                frame.render_widget(
                    Paragraph::new(format!("Загрузка представлений: {class_name}")),
                    frame.area(),
                );
            })?;
            let (views, message) = match client.class_views_get(session_id, &class.id).await {
                Ok(views) => (views, "У класса нет представлений".into()),
                Err(error) => (
                    Vec::new(),
                    format!("Не удалось загрузить представления: {error}")
                        .replace(char::is_control, " "),
                ),
            };
            let mut views = List::new(views.iter().collect());
            let page = ListPage::Views {
                class_name: &class_name,
                empty_message: &message,
            };
            if matches!(
                browse(&mut terminal, &mut views, page, event::read)?,
                ListAction::Quit
            ) {
                break;
            }
        }
        Ok(())
    }
    .await;
    let restore_screen = execute!(output, LeaveAlternateScreen, Show);
    let restore_input = terminal::disable_raw_mode();
    result.and(restore_screen).and(restore_input)
}

#[derive(Clone, Copy)]
enum ListPage<'a> {
    Classes,
    Views {
        class_name: &'a str,
        empty_message: &'a str,
    },
}

enum ListAction<'a, T> {
    Open(&'a T),
    Back,
    Quit,
}

struct List<'a, T> {
    all: Vec<&'a T>,
    visible: Vec<&'a T>,
    query: String,
    state: TableState,
}

impl<'a, T: Named> List<'a, T> {
    fn new(all: Vec<&'a T>) -> Self {
        let state = TableState::new().with_selected((!all.is_empty()).then_some(0));
        Self {
            visible: all.clone(),
            all,
            query: String::new(),
            state,
        }
    }

    fn refresh(&mut self) {
        self.visible = names::matching(self.all.iter().copied(), &self.query).collect();
        self.state = TableState::new().with_selected((!self.visible.is_empty()).then_some(0));
    }
}

fn browse<'a, T: Named, B: Backend>(
    terminal: &mut Terminal<B>,
    list: &mut List<'a, T>,
    page: ListPage<'_>,
    mut read_event: impl FnMut() -> io::Result<Event>,
) -> io::Result<ListAction<'a, T>>
where
    B::Error: Send + Sync + 'static,
{
    let mut editing = false;
    let mut table = name_table(&list.visible);
    loop {
        terminal.draw(|frame| {
            let [search, body, help] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Fill(1),
                Constraint::Length(1),
            ])
            .areas(frame.area());
            let (heading, empty_message, hint) = match page {
                ListPage::Classes => (
                    format!("Поиск: {}", list.query),
                    "Нет доступных классов",
                    "↑/↓ — выбор · Enter — представления · / — поиск · Esc — сбросить · q — выход",
                ),
                ListPage::Views {
                    class_name,
                    empty_message,
                } => (
                    format!("Представления: {class_name} · Поиск: {}", list.query),
                    empty_message,
                    "↑/↓ — выбор · / — поиск · Esc — назад · q — выход",
                ),
            };
            frame.render_widget(Paragraph::new(heading), search);
            if list.visible.is_empty() {
                let message = if list.all.is_empty() {
                    empty_message
                } else {
                    "Ничего не найдено"
                };
                frame.render_widget(Paragraph::new(message), body);
            } else {
                frame.render_stateful_widget(&table, body, &mut list.state);
            }
            let hint = if editing {
                "Enter — оставить фильтр · Esc — сбросить"
            } else {
                hint
            };
            frame.render_widget(Paragraph::new(hint), help);
        })
        .map_err(io::Error::other)?;

        let Event::Key(key) = read_event()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match (key.code, key.modifiers) {
            // Some terminals report uppercase input from Caps Lock as Shift.
            (KeyCode::Char('q' | 'й'), KeyModifiers::NONE)
            | (KeyCode::Char('Q' | 'Й'), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if !editing =>
            {
                return Ok(ListAction::Quit);
            }
            (
                KeyCode::Char('c' | 'C' | 'с' | 'С' | 'd' | 'D' | 'в' | 'В'),
                KeyModifiers::CONTROL,
            ) => {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Ввод отменён"));
            }
            (KeyCode::Char('/' | '.'), KeyModifiers::NONE | KeyModifiers::SHIFT) if !editing => {
                editing = true;
                continue;
            }
            (KeyCode::Enter, _) if editing => {
                editing = false;
                continue;
            }
            (KeyCode::Enter, _) if matches!(page, ListPage::Classes) => {
                if let Some(index) = list.state.selected() {
                    return Ok(ListAction::Open(list.visible[index]));
                }
                continue;
            }
            (KeyCode::Esc, _) if !editing && matches!(page, ListPage::Views { .. }) => {
                return Ok(ListAction::Back);
            }
            (KeyCode::Esc, _) => {
                editing = false;
                list.query.clear();
            }
            (KeyCode::Backspace, _) if editing => {
                list.query.pop();
            }
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if editing && !ch.is_control() =>
            {
                list.query.push(ch);
            }
            _ => {
                move_selection(&mut list.state, key.code, list.visible.len());
                continue;
            }
        }
        list.refresh();
        table = name_table(&list.visible);
    }
}

fn name_table<'a>(rows: &[&'a impl Named]) -> Table<'a> {
    Table::new(
        rows.iter().map(|class| Row::new(names::cells(*class))),
        [Constraint::Fill(2), Constraint::Fill(3)],
    )
    .header(Row::new(names::HEADERS).style(Style::new().add_modifier(Modifier::BOLD)))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .highlight_symbol("> ")
}

fn move_selection(state: &mut TableState, key: KeyCode, row_count: usize) {
    let Some(selected) = state.selected() else {
        return;
    };
    match key {
        KeyCode::Up => state.select(Some(selected.saturating_sub(1))),
        KeyCode::Down if selected + 1 < row_count => state.select(Some(selected + 1)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classes;
    use ratatui::backend::TestBackend;

    fn class(id: &str, name: &str) -> Class {
        Class {
            id: id.into(),
            name: name.into(),
            base_class_id: "BASE".into(),
            entity_id: "ENTITY".into(),
            class_interface: "INTERFACE".into(),
            is_kernel_type: false,
            flags: as2mca_api::responses::Flags::new([0; 25]),
            menu_caption: None,
            is_accessible: None,
            pad_length: None,
            data_size: None,
            data_precision: None,
            properties: None,
            group_id: None,
        }
    }

    #[test]
    fn search_matches_either_name_in_the_combined_list() {
        let types = [class("ACCOUNT", "Счета")];
        let guides = [
            class("CLIENT", "Банковские счета"),
            class("ACCOUNT", "Счета из справочников"),
        ];
        let combined = classes::merge(&types, &guides);
        let matching_ids = |query: &str| {
            names::matching(combined.iter().copied(), query)
                .map(|class| class.id.as_str())
                .collect::<Vec<_>>()
        };

        assert_eq!(matching_ids(""), ["ACCOUNT", "CLIENT"]);
        assert_eq!(matching_ids("cCoUn"), ["ACCOUNT"]);
        assert_eq!(matching_ids("СЧЕТА"), ["ACCOUNT", "CLIENT"]);
        assert!(matching_ids("из справочников").is_empty());
        assert!(matching_ids("INTERFACE").is_empty());
    }

    #[test]
    fn arrows_keep_the_selected_class_visible() {
        let classes = ["FIRST", "SECOND", "THIRD"].map(|id| class(id, "Справочник"));
        let rows = classes.each_ref();
        let mut terminal = Terminal::new(TestBackend::new(80, 2)).unwrap();
        let mut state = TableState::new().with_selected(Some(0));

        for _ in 0..3 {
            move_selection(&mut state, KeyCode::Down, rows.len());
        }
        terminal
            .draw(|frame| {
                frame.render_stateful_widget(name_table(&rows), frame.area(), &mut state);
            })
            .unwrap();

        assert_eq!(state.selected(), Some(2));
        let content = &terminal.backend().buffer().content;
        let header: String = content[..80].iter().map(|cell| cell.symbol()).collect();
        assert!(header.contains("Короткое имя"), "{header}");
        assert!(header.contains("Полное имя"), "{header}");
        assert!(!header.contains("Интерфейс"), "{header}");

        let visible_row: String = content[80..].iter().map(|cell| cell.symbol()).collect();
        assert!(visible_row.contains("THIRD"), "{visible_row}");
        assert!(visible_row.contains("Справочник"), "{visible_row}");
        assert!(!visible_row.contains("INTERFACE"), "{visible_row}");
        assert!(!visible_row.contains("BASE"), "{visible_row}");
        assert!(!visible_row.contains("ENTITY"), "{visible_row}");

        move_selection(&mut state, KeyCode::Up, rows.len());
        assert_eq!(state.selected(), Some(1));
    }

    #[test]
    fn browsing_views_preserves_the_class_filter_and_selection() {
        let classes = [
            class("ACCOUNT", "Справочник"),
            class("CLIENT", "Справочник"),
            class("OTHER", "Прочее"),
        ];
        let mut parent = List::new(classes.iter().collect());
        let mut terminal = Terminal::new(TestBackend::new(100, 4)).unwrap();
        let action = browse(
            &mut terminal,
            &mut parent,
            ListPage::Classes,
            keys([
                KeyCode::Char('/'),
                KeyCode::Char('с'),
                KeyCode::Char('п'),
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::Enter,
            ]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "CLIENT"));
        assert_eq!(parent.state.offset(), 1);

        let mut child = List::<as2mca_api::responses::View>::new(Vec::new());
        let action = browse(
            &mut terminal,
            &mut child,
            ListPage::Views {
                class_name: "CLIENT",
                empty_message: "У класса нет представлений",
            },
            keys([KeyCode::Esc]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Back));
        assert!(terminal_text(&terminal).contains("У класса нет представлений"));

        let action = browse(
            &mut terminal,
            &mut parent,
            ListPage::Classes,
            keys([KeyCode::Enter]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "CLIENT"));
        assert!(terminal_text(&terminal).contains("Поиск: сп"));
        assert_eq!(parent.state.offset(), 1);
    }

    #[test]
    fn views_search_shows_no_matches_and_escape_clears_it_before_going_back() {
        let view = as2mca_api::responses::View {
            id: 1,
            name: "Клиенты банка".into(),
            short_name: "DETAIL".into(),
            is_default: false,
            properties: String::new(),
            distance: 0,
            object_rights: 0,
            to_printer: false,
            to_file: false,
            order_by: None,
            hints: None,
            cell_style_script: None,
            source_id: None,
            extension_id: None,
            filter_method_short_name: None,
            filter_method_properties: None,
        };
        let mut list = List::new(vec![&view]);
        let mut terminal = Terminal::new(TestBackend::new(100, 5)).unwrap();
        let page = ListPage::Views {
            class_name: "CLIENT",
            empty_message: "У класса нет представлений",
        };
        let action = browse(
            &mut terminal,
            &mut list,
            page,
            keys([
                KeyCode::Char('/'),
                KeyCode::Char('x'),
                KeyCode::Esc,
                KeyCode::Esc,
            ]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Back));
        let text = terminal_text(&terminal);
        assert!(
            text.contains("DETAIL") && text.contains("Клиенты банка"),
            "{text}"
        );

        browse(
            &mut terminal,
            &mut list,
            page,
            keys([
                KeyCode::Char('/'),
                KeyCode::Char('x'),
                KeyCode::Enter,
                KeyCode::Esc,
            ]),
        )
        .unwrap();
        assert!(terminal_text(&terminal).contains("Ничего не найдено"));
    }

    #[test]
    fn quit_shortcut_accepts_both_layouts_and_caps_lock() {
        use event::{KeyEvent, KeyEventState};

        let mut terminal = Terminal::new(TestBackend::new(100, 4)).unwrap();
        let mut list = List::<Class>::new(Vec::new());
        for (ch, modifiers, state) in [
            ('q', KeyModifiers::NONE, KeyEventState::NONE),
            ('й', KeyModifiers::NONE, KeyEventState::NONE),
            ('Q', KeyModifiers::NONE, KeyEventState::NONE),
            ('Й', KeyModifiers::NONE, KeyEventState::CAPS_LOCK),
            ('Q', KeyModifiers::SHIFT, KeyEventState::NONE),
            ('Й', KeyModifiers::SHIFT, KeyEventState::NONE),
        ] {
            let key = KeyEvent::new_with_kind_and_state(
                KeyCode::Char(ch),
                modifiers,
                KeyEventKind::Press,
                state,
            );
            let mut input = [Event::Key(key)].into_iter();
            let action = browse(&mut terminal, &mut list, ListPage::Classes, || {
                input.next().ok_or(io::ErrorKind::UnexpectedEof.into())
            });
            assert!(matches!(action, Ok(ListAction::Quit)), "{key:?}");
        }
    }

    #[test]
    fn search_shortcut_accepts_both_layouts_and_preserves_typed_characters() {
        let mut terminal = Terminal::new(TestBackend::new(100, 4)).unwrap();
        let classes = [class("TEST", "Йq.")];
        for trigger in ['/', '.'] {
            let mut list = List::new(classes.iter().collect());
            let action = browse(
                &mut terminal,
                &mut list,
                ListPage::Classes,
                keys([
                    KeyCode::Char(trigger),
                    KeyCode::Char('Й'),
                    KeyCode::Char('q'),
                    KeyCode::Char('.'),
                    KeyCode::Enter,
                    KeyCode::Enter,
                ]),
            )
            .unwrap();
            assert!(matches!(action, ListAction::Open(_)));
            assert_eq!(list.query, "Йq.", "search trigger {trigger:?}");
        }
    }

    #[test]
    fn interrupt_shortcuts_accept_both_layouts_and_caps_lock_during_search() {
        use event::KeyEvent;

        let mut terminal = Terminal::new(TestBackend::new(100, 4)).unwrap();
        for ch in ['c', 'C', 'с', 'С', 'd', 'D', 'в', 'В'] {
            let mut list = List::<Class>::new(Vec::new());
            let mut input = [
                KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL),
            ]
            .into_iter();
            let result = browse(&mut terminal, &mut list, ListPage::Classes, || {
                input
                    .next()
                    .map(Event::Key)
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            });
            assert!(
                matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted),
                "Ctrl+{ch}",
            );
        }
    }

    fn keys<const N: usize>(codes: [KeyCode; N]) -> impl FnMut() -> io::Result<Event> {
        let mut codes = codes.into_iter();
        move || {
            Ok(Event::Key(event::KeyEvent::new(
                codes.next().unwrap(),
                KeyModifiers::NONE,
            )))
        }
    }

    fn terminal_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }
}
