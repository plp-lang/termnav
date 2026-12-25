use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashMap,
    io::{self, IsTerminal, Write},
    time::{Duration, Instant},
};

use as2mca_api::{
    client::Client,
    responses::{Class, Column, ColumnBase, View},
};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableFocusChange, EnableFocusChange, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, HighlightSpacing, Padding, Paragraph, Row, Table,
        TableState,
    },
};

use crate::{
    classes,
    filter_args::FilterArgs,
    load_classes,
    names::{self, Named},
    time_request,
    view_filter::{Condition, ViewFilterDraft},
    view_records::{self, InitialRecords, ReferenceFilter, ViewRecords, visible_columns},
};

use self::exit_confirmation::{ExitConfirmation, KeyAction};
use self::loading::Outcome;

mod backward_references;
mod clipboard;
mod exit_confirmation;
mod export_dialog;
mod filter;
mod filter_command;
mod help;
mod history;
mod info;
mod loading;
mod lob_dialog;
mod palette;
pub(crate) mod pipe;
mod records;
mod results;
mod save_path;
mod sums;

pub(crate) fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

pub(crate) fn check_input() -> io::Result<()> {
    event::poll(Duration::ZERO).map(|_| ())
}

fn wait_event(timeout: Option<Duration>) -> io::Result<Option<Event>> {
    if let Some(timeout) = timeout
        && !event::poll(timeout)?
    {
        return Ok(None);
    }
    event::read().map(Some)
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

#[derive(Clone, Copy)]
pub(crate) struct InitialView<'a> {
    pub(crate) name: &'a str,
    pub(crate) filters: &'a FilterArgs,
    pub(crate) reference: Option<ReferenceFilter<'a>>,
}

impl InitialView<'_> {
    fn is_restricted(self) -> bool {
        self.reference.is_some() || !self.filters.is_empty()
    }
}

enum InitialFilter<'a> {
    Args(&'a FilterArgs),
    Loaded(Box<InitialRecords>),
}

pub(crate) async fn show_classes(
    client: &Client,
    session_id: &str,
    row_options: view_records::RowOptions<'_>,
    mut class_short_name: Option<&str>,
    mut initial_view: Option<InitialView<'_>>,
    connection: &str,
    pipes: &pipe::Pipes,
) -> io::Result<()> {
    let mut output = io::stderr();
    terminal::enable_raw_mode()?;
    let mut focus_reporting = false;
    let mut keyboard_reporting = false;
    let result = async {
        execute!(output, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(&mut output))?;
        if !cfg!(windows) && terminal::supports_keyboard_enhancement().unwrap_or(false) {
            // Plain letter shortcuts need repeat and release events in all menus.
            let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
            keyboard_reporting =
                execute!(io::stderr(), PushKeyboardEnhancementFlags(flags)).is_ok();
            focus_reporting = execute!(io::stderr(), EnableFocusChange).is_ok();
        }
        let session = Session {
            client,
            id: session_id,
            rows_limit: row_options.limit,
            default_hint: row_options.default_hint,
            connection,
            pipe: Some(pipes),
            interactive: true,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut key_repeats = help::KeyRepeats::default();
        let mut read_event = |timeout| {
            wait_event(timeout).map(|input| {
                if cfg!(windows) {
                    input.map(|input| key_repeats.normalize(input))
                } else {
                    input
                }
            })
        };
        let (mut types, mut guides) = (Vec::new(), Vec::new());
        let mut elapsed = None;
        let mut position = ListPosition::default();
        loop {
            let status = match loading::run(
                &mut terminal,
                &session,
                "Загрузка классов",
                &mut read_event,
                load_classes(session.client, session.id),
            )
            .await?
            {
                Outcome::Completed(Ok((fresh_types, fresh_guides, duration))) => {
                    (types, guides) = (fresh_types, fresh_guides);
                    elapsed = Some(duration);
                    None
                }
                Outcome::Completed(Err(error)) => {
                    Some(error.to_string().replace(char::is_control, " "))
                }
                Outcome::Cancelled => {
                    class_short_name = None;
                    initial_view = None;
                    None
                }
            };
            let mut classes = List::classes(&classes::merge(&types, &guides));
            classes.received_rows = types.len() + guides.len();
            classes.elapsed = elapsed;
            classes.pipe = session.pipe;
            classes.restore(position);
            classes.status = status;
            let mut initial_class = None;
            if let Some(query) = class_short_name.take() {
                initial_class = classes.open_initial(query);
                if initial_class.is_none() && initial_view.is_some_and(InitialView::is_restricted) {
                    return Err(io::Error::other(classes.status.take().unwrap_or_else(
                        || format!("Класс {query} не найден или имя неоднозначно"),
                    )));
                }
            }
            loop {
                if let Some(notice) = session.notice.take() {
                    classes.status = Some(notice);
                }
                let (action, startup) = match initial_class.take() {
                    Some(class) => (ListAction::Open(class), initial_view.take()),
                    None => (
                        browse(
                            &mut terminal,
                            &mut classes,
                            ListPage::Classes,
                            session.connection,
                            &mut read_event,
                        )?,
                        None,
                    ),
                };
                match action {
                    ListAction::Open(class) => {
                        if matches!(
                            show_views(
                                &mut terminal,
                                &session,
                                &class.id,
                                Some(&class.name),
                                startup,
                                None,
                                &mut read_event
                            )
                            .await?,
                            Navigation::Quit
                        ) {
                            return Ok(());
                        }
                    }
                    ListAction::Filter(class) => {
                        if matches!(
                            filter_class(
                                &mut terminal,
                                &session,
                                &class.id,
                                &mut classes.status,
                                &mut read_event,
                            )
                            .await?,
                            Navigation::Quit
                        ) {
                            return Ok(());
                        }
                    }
                    ListAction::Refresh => {
                        position = classes.position();
                        break;
                    }
                    ListAction::Back | ListAction::Quit => return Ok(()),
                }
            }
        }
    }
    .await;
    let restore_keyboard = keyboard_reporting
        .then(|| execute!(output, PopKeyboardEnhancementFlags))
        .transpose();
    let restore_focus = focus_reporting
        .then(|| execute!(output, DisableFocusChange))
        .transpose();
    let restore_screen = execute!(output, LeaveAlternateScreen, Show);
    let restore_input = terminal::disable_raw_mode();
    result
        .and(restore_keyboard.map(|_| ()))
        .and(restore_focus.map(|_| ()))
        .and(restore_screen)
        .and(restore_input)
}

enum Navigation {
    Back,
    Quit,
}

struct Session<'a> {
    client: &'a Client,
    id: &'a str,
    rows_limit: i64,
    default_hint: &'a str,
    connection: &'a str,
    pipe: Option<&'a pipe::Pipes>,
    interactive: bool,
    job: Cell<Option<i32>>,
    notice: RefCell<Option<String>>,
}

impl Session<'_> {
    fn records_request(&self) -> view_records::RequestSession<'_> {
        view_records::RequestSession {
            client: self.client,
            id: self.id,
            job: Some(&self.job),
            default_hint: self.default_hint,
        }
    }
}

struct ViewReference<'a> {
    filter: ReferenceFilter<'a>,
    edit_filter: bool,
}

async fn show_views<B: Backend>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    class_id: &str,
    class_name: Option<&str>,
    mut startup: Option<InitialView<'_>>,
    reference: Option<ViewReference<'_>>,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Navigation>
where
    B::Error: Send + Sync + 'static,
{
    let short_name = names::single_line(class_id);
    let full_name = class_name
        .map(names::single_line)
        .filter(|name| !name.trim().is_empty());
    let loading_name = full_name.as_deref().unwrap_or(short_name.as_ref());
    let loading = format!("Загрузка представлений: {loading_name}");
    let page = ListPage::Views {
        class_name: &short_name,
        class_full_name: full_name.as_deref(),
        empty_message: "У класса нет представлений",
    };
    let mut data = Vec::new();
    let mut elapsed = None;
    let mut position = None;
    let edit_filter = reference
        .as_ref()
        .is_some_and(|reference| reference.edit_filter);
    let filter = reference.map(|reference| reference.filter);
    let backward_reference = filter.is_some_and(|filter| filter.referencing.is_some());
    loop {
        let opening = position.is_none() || (filter.is_some() && data.is_empty());
        let status = match loading::run(
            terminal,
            session,
            &loading,
            read_event,
            time_request(session.client.class_views_get(session.id, class_id)),
        )
        .await?
        {
            Outcome::Completed((Ok(fresh), duration)) => {
                data = fresh;
                elapsed = Some(duration);
                None
            }
            Outcome::Completed((Err(error), _)) => Some(
                format!("Не удалось загрузить представления: {error}")
                    .replace(char::is_control, " "),
            ),
            Outcome::Cancelled if position.is_none() => return Ok(Navigation::Back),
            Outcome::Cancelled => None,
        };
        let default_view = data.iter().enumerate().find(|(_, view)| view.is_default);
        let mut views = List::new(data.iter().collect());
        views.elapsed = elapsed;
        views.pipe = session.pipe;
        if let Some(position) = position {
            views.restore(position);
        } else if let Some((index, _)) = default_view {
            views.state.select(Some(index));
        }
        views.status = status;
        let startup_view = startup.take();
        let initial_query = startup_view.map(|view| view.name);
        let mut initial_view = initial_query.and_then(|query| views.open_initial(query));
        let mut initial_filter = None;
        let mut initial_reference = None;
        if let Some(startup_view) = startup_view.filter(|view| view.is_restricted()) {
            if initial_view.is_none() {
                return Err(io::Error::other(views.status.take().unwrap_or_else(|| {
                    format!(
                        "Представление {} не найдено в классе {class_id} или имя неоднозначно",
                        startup_view.name
                    )
                })));
            }
            initial_reference = startup_view.reference;
            if !startup_view.filters.is_empty() {
                initial_filter = Some(InitialFilter::Args(startup_view.filters));
            }
        }
        let direct_view = match data.as_slice() {
            [view] if initial_query.is_none() || initial_view.is_some() => Some(view),
            _ if filter.is_some() && !backward_reference && initial_query.is_none() => {
                default_view.map(|(_, view)| view)
            }
            _ => None,
        };
        if opening && let Some(view) = direct_view {
            let target =
                filter_command::Target::new(class_id, view, &data, initial_reference.or(filter));
            if edit_filter {
                let navigation = filter_before_open(
                    terminal,
                    session,
                    view,
                    target,
                    &mut views.status,
                    read_event,
                )
                .await?;
                if let Some(status) = views.status.take() {
                    session.notice.replace(Some(status));
                }
                return Ok(navigation);
            }
            return show_records(terminal, session, view, target, initial_filter, read_event).await;
        }
        loop {
            if let Some(notice) = session.notice.take() {
                views.status = Some(notice);
            }
            let action = match initial_view.take() {
                Some(view) => ListAction::Open(view),
                None => browse(
                    terminal,
                    &mut views,
                    page,
                    session.connection,
                    &mut *read_event,
                )?,
            };
            match action {
                ListAction::Open(view) if !edit_filter => {
                    if matches!(
                        show_records(
                            terminal,
                            session,
                            view,
                            filter_command::Target::new(
                                class_id,
                                view,
                                &data,
                                initial_reference.take().or(filter),
                            ),
                            initial_filter.take(),
                            read_event,
                        )
                        .await?,
                        Navigation::Quit
                    ) {
                        return Ok(Navigation::Quit);
                    }
                }
                ListAction::Open(view) | ListAction::Filter(view) => {
                    if matches!(
                        filter_before_open(
                            terminal,
                            session,
                            view,
                            filter_command::Target::new(class_id, view, &data, filter),
                            &mut views.status,
                            read_event,
                        )
                        .await?,
                        Navigation::Quit
                    ) {
                        return Ok(Navigation::Quit);
                    }
                }
                ListAction::Refresh => {
                    position = Some(views.position());
                    break;
                }
                ListAction::Back => return Ok(Navigation::Back),
                ListAction::Quit => return Ok(Navigation::Quit),
            }
        }
    }
}

fn filter_columns(columns: &[Column]) -> Vec<(String, ColumnBase)> {
    visible_columns(columns)
        .map(|column| (column.name.clone(), column.base.clone()))
        .collect()
}

fn same_filter_columns(previous: &[Column], current: &[Column]) -> bool {
    visible_columns(previous)
        .map(column_identity)
        .eq(visible_columns(current).map(column_identity))
}

fn column_identity(column: &Column) -> (u32, &str, &str, &str, &ColumnBase) {
    (
        column.position,
        &column.name,
        column.qual.as_deref().unwrap_or_default(),
        &column.alias,
        &column.base,
    )
}

async fn filter_class<B: Backend>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    class_id: &str,
    status: &mut Option<String>,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Navigation>
where
    B::Error: Send + Sync + 'static,
{
    match loading::run(
        terminal,
        session,
        "Загрузка представлений",
        read_event,
        session.client.class_views_get(session.id, class_id),
    )
    .await?
    {
        Outcome::Completed(Ok(views)) => {
            let view = match views.as_slice() {
                [view] => Some(view),
                _ => views.iter().find(|view| view.is_default),
            };
            if let Some(view) = view {
                return filter_before_open(
                    terminal,
                    session,
                    view,
                    filter_command::Target::new(class_id, view, &views, None),
                    status,
                    read_event,
                )
                .await;
            }
        }
        Outcome::Completed(Err(error)) => {
            *status = Some(
                names::single_line(&format!("Не удалось загрузить представления: {error}"))
                    .into_owned(),
            );
        }
        Outcome::Cancelled => {}
    }
    Ok(Navigation::Back)
}

async fn filter_before_open<B: Backend>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    view: &View,
    target: filter_command::Target<'_>,
    status: &mut Option<String>,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Navigation>
where
    B::Error: Send + Sync + 'static,
{
    let [short_name, title] = names::cells(view);
    let (columns, columns_elapsed) = match loading::run(
        terminal,
        session,
        &format!("Загрузка колонок: {title}"),
        read_event,
        view_records::load_columns(session.client, session.id, view),
    )
    .await?
    {
        Outcome::Completed(Ok(loaded)) => loaded,
        Outcome::Completed(Err(error)) => {
            *status = Some(names::single_line(&error.to_string()).into_owned());
            return Ok(Navigation::Back);
        }
        Outcome::Cancelled => return Ok(Navigation::Back),
    };
    let loading = format!("Загрузка записей: {title}");
    let visible = filter_columns(&columns);
    let mut draft = ViewFilterDraft::default();
    let mut error: Option<String> = None;
    loop {
        if let Some(notice) = session.notice.take() {
            error = Some(notice);
        }
        let action = {
            let _paste = filter::BracketedPaste::enable(session.interactive);
            filter::edit(
                terminal,
                filter::Source {
                    target,
                    names: [&short_name, &title],
                    columns: &visible,
                    connection: session.connection,
                    default_hint: view_records::default_hint(view, session.default_hint),
                    error: error.as_deref(),
                    pipe: session.pipe,
                },
                draft,
                0,
                None,
                read_event,
            )?
        };
        let filter::Action::Apply(next, request) = action else {
            return Ok(Navigation::Back);
        };
        match loading::run(
            terminal,
            session,
            &loading,
            read_event,
            view_records::load_rows(
                session.records_request(),
                target.class_id,
                view,
                session.rows_limit,
                target.reference,
                request.as_ref(),
                &columns,
            ),
        )
        .await?
        {
            Outcome::Completed(Ok((rows, rows_elapsed))) => {
                return show_records(
                    terminal,
                    session,
                    view,
                    target,
                    Some(InitialFilter::Loaded(Box::new(InitialRecords {
                        records: ViewRecords::new(columns, rows),
                        elapsed: columns_elapsed + rows_elapsed,
                        draft: next,
                        request,
                    }))),
                    read_event,
                )
                .await;
            }
            Outcome::Completed(Err(load_error)) => {
                draft = next;
                error = Some(names::single_line(&load_error.to_string()).into_owned());
            }
            Outcome::Cancelled => draft = next,
        }
    }
}

async fn show_records<B: Backend>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    view: &View,
    target: filter_command::Target<'_>,
    initial: Option<InitialFilter<'_>>,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Navigation>
where
    B::Error: Send + Sync + 'static,
{
    let class_id = target.class_id;
    let reference = target.reference;
    let referencing = reference.is_some_and(|reference| reference.referencing.is_some());
    let row_limit_status =
        referencing.then(|| format!("Достигнут лимит строк: {}", session.rows_limit));
    let [view_short_name, view_name] = names::cells(view);
    let loading = format!("Загрузка записей: {view_name}");
    let (mut first_records, mut startup_filters) = match initial {
        Some(InitialFilter::Args(filters)) => (None, Some(filters)),
        Some(InitialFilter::Loaded(records)) => (Some(records), None),
        None => (None, None),
    };
    let mut applied = ViewFilterDraft::default();
    let mut rejected_draft: Option<ViewFilterDraft> = None;
    let mut request = None;
    let mut data: Option<ViewRecords> = None;
    let mut elapsed = None;
    let mut position = records::Position::default();
    let mut changed_columns = None;
    let mut displayed_columns_stale = false;
    loop {
        let mut error = None;
        if let Some(loaded) = first_records.take() {
            data = Some(loaded.records);
            elapsed = Some(loaded.elapsed);
            applied = loaded.draft;
            request = loaded.request;
        } else if let Some(filters) = startup_filters {
            match loading::run(
                terminal,
                session,
                &loading,
                read_event,
                view_records::load(
                    session.records_request(),
                    class_id,
                    view,
                    session.rows_limit,
                    reference,
                    filters,
                ),
            )
            .await?
            {
                Outcome::Completed(Ok(loaded)) => {
                    data = Some(loaded.records);
                    elapsed = Some(loaded.elapsed);
                    applied = loaded.draft;
                    request = loaded.request;
                    startup_filters = None;
                }
                Outcome::Completed(Err(error @ view_records::Error::Filter(_))) => {
                    return Err(io::Error::other(error));
                }
                Outcome::Completed(Err(load_error)) => {
                    error = Some(names::single_line(&load_error.to_string()).into_owned());
                }
                Outcome::Cancelled => return Ok(Navigation::Back),
            }
        } else {
            match loading::run(
                terminal,
                session,
                &loading,
                read_event,
                view_records::load_columns(session.client, session.id, view),
            )
            .await?
            {
                Outcome::Completed(Ok((columns, _)))
                    if request
                        .as_ref()
                        .and_then(|request| request.user_filter.as_ref())
                        .is_some_and(|filter| !filter.filters.is_empty())
                        && data.as_ref().is_some_and(|previous| {
                            !same_filter_columns(&previous.columns, &columns)
                        }) =>
                {
                    changed_columns = Some(columns);
                    rejected_draft = None;
                    error = Some("Колонки изменились · задайте фильтр заново".into());
                }
                Outcome::Completed(Ok((columns, columns_elapsed))) => {
                    let same_columns = data
                        .as_ref()
                        .is_some_and(|previous| same_filter_columns(&previous.columns, &columns));
                    displayed_columns_stale = data.is_some() && !same_columns;
                    match loading::run(
                        terminal,
                        session,
                        &loading,
                        read_event,
                        view_records::load_rows(
                            session.records_request(),
                            class_id,
                            view,
                            session.rows_limit,
                            reference,
                            request.as_ref(),
                            &columns,
                        ),
                    )
                    .await?
                    {
                        Outcome::Completed(Ok((rows, rows_elapsed))) => {
                            changed_columns = None;
                            displayed_columns_stale = false;
                            let records = ViewRecords::new(columns, rows);
                            if let Some(previous) = data.as_ref().filter(|_| !same_columns) {
                                rejected_draft = None;
                                applied = filter::reset_column_filters(
                                    &applied,
                                    previous.headers.len(),
                                    records.headers.len(),
                                );
                            }
                            position.records_replaced(same_columns);
                            data = Some(records);
                            elapsed = Some(columns_elapsed + rows_elapsed);
                        }
                        Outcome::Completed(Err(load_error)) => {
                            changed_columns = None;
                            error = Some(names::single_line(&load_error.to_string()).into_owned())
                        }
                        Outcome::Cancelled if data.is_none() => return Ok(Navigation::Back),
                        Outcome::Cancelled => {}
                    }
                }
                Outcome::Completed(Err(load_error)) => {
                    error = Some(names::single_line(&load_error.to_string()).into_owned())
                }
                Outcome::Cancelled if data.is_none() => return Ok(Navigation::Back),
                Outcome::Cancelled => {}
            }
        }
        let mut count_message: Option<String> = None;
        let mut aggregate_error: Option<(&str, String)> = None;
        let mut action_error: Option<String> = None;
        loop {
            if let Some(notice) = session.notice.take() {
                error = Some(notice);
            }
            let result = data.as_ref().ok_or(error.as_deref().unwrap_or_default());
            let action_status = action_error.take();
            let at_row_limit = session.rows_limit > 0
                && data.as_ref().is_some_and(|records| {
                    i64::try_from(records.rows.len()).is_ok_and(|count| count >= session.rows_limit)
                });
            let action = records::browse(
                terminal,
                [&view_short_name, &view_name],
                result,
                records::Messages {
                    status: action_status
                        .as_deref()
                        .or(error.as_deref())
                        .or(row_limit_status.as_deref().filter(|_| at_row_limit)),
                    count: count_message.take().as_deref(),
                    aggregate_error: aggregate_error
                        .take()
                        .as_ref()
                        .map(|(title, error)| (*title, error.as_str())),
                    elapsed,
                    filtered: referencing
                        || request.as_ref().is_some_and(|request| {
                            request.user_filter.is_some()
                                || request.object_id.is_some()
                                || !request.class_ids.is_empty()
                        }),
                    pipe: session.pipe,
                },
                &mut position,
                session.connection,
                &mut *read_event,
            )?;
            match action {
                records::Action::Refresh => {
                    if changed_columns.is_some() {
                        rejected_draft = None;
                    }
                    break;
                }
                records::Action::Back => return Ok(Navigation::Back),
                records::Action::Quit => return Ok(Navigation::Quit),
                records::Action::Filter { row, column } => {
                    let Some(records) = data.as_mut() else {
                        continue;
                    };
                    let columns =
                        filter_columns(changed_columns.as_deref().unwrap_or(&records.columns));
                    let (draft, column, seed) = if let Some(draft) = &rejected_draft {
                        (draft.clone(), column, None)
                    } else if changed_columns.is_some() {
                        (
                            filter::reset_column_filters(
                                &applied,
                                records.headers.len(),
                                columns.len(),
                            ),
                            0,
                            None,
                        )
                    } else {
                        let seed = row.zip(columns.get(column)).and_then(|(row, (_, base))| {
                            Condition::from_cell(base, records.cell(row, column))
                        });
                        (applied.clone(), column, seed)
                    };
                    let action = {
                        let _paste = filter::BracketedPaste::enable(session.interactive);
                        filter::edit(
                            terminal,
                            filter::Source {
                                target,
                                names: [&view_short_name, &view_name],
                                columns: &columns,
                                connection: session.connection,
                                default_hint: view_records::default_hint(
                                    view,
                                    session.default_hint,
                                ),
                                error: None,
                                pipe: session.pipe,
                            },
                            draft,
                            column,
                            seed,
                            read_event,
                        )?
                    };
                    let filter::Action::Apply(draft, next_request) = action else {
                        continue;
                    };
                    match loading::run(
                        terminal,
                        session,
                        &loading,
                        read_event,
                        view_records::load_rows(
                            session.records_request(),
                            class_id,
                            view,
                            session.rows_limit,
                            reference,
                            next_request.as_ref(),
                            changed_columns.as_deref().unwrap_or(&records.columns),
                        ),
                    )
                    .await?
                    {
                        Outcome::Completed(Ok((rows, rows_elapsed))) => {
                            position.records_replaced(changed_columns.is_none());
                            if let Some(columns) = changed_columns.take() {
                                *records = ViewRecords::new(columns, rows);
                                displayed_columns_stale = false;
                            } else {
                                records.set_rows(rows);
                            }
                            applied = draft;
                            rejected_draft = None;
                            request = next_request;
                            position.reset_row();
                            elapsed = Some(rows_elapsed);
                            error = None;
                        }
                        Outcome::Completed(Err(load_error)) => {
                            rejected_draft = Some(draft);
                            error = Some(names::single_line(&load_error.to_string()).into_owned())
                        }
                        Outcome::Cancelled => {}
                    }
                }
                records::Action::Count => {
                    if changed_columns.is_some() {
                        count_message =
                            Some("Колонки изменились · сначала задайте фильтр заново".into());
                        continue;
                    }
                    let Some(records) = data.as_ref() else {
                        continue;
                    };
                    let message = match loading::run(
                        terminal,
                        session,
                        "Подсчёт записей",
                        read_event,
                        view_records::count(
                            session.records_request(),
                            class_id,
                            view,
                            reference,
                            request.as_ref(),
                            &records.columns,
                        ),
                    )
                    .await?
                    {
                        Outcome::Completed(Ok(count)) => format!("Количество записей: {count}"),
                        Outcome::Completed(Err(error)) => {
                            error.to_string().replace(char::is_control, " ")
                        }
                        Outcome::Cancelled => continue,
                    };
                    count_message = Some(message);
                }
                records::Action::SumColumns { row, columns } => {
                    if changed_columns.is_some() {
                        action_error =
                            Some("Колонки изменились · сначала задайте фильтр заново".into());
                        continue;
                    }
                    if displayed_columns_stale {
                        action_error = Some("Колонки изменились · обновите таблицу записей".into());
                        continue;
                    }
                    let Some(records) = data.as_ref() else {
                        continue;
                    };
                    let Some(row) = row.and_then(|index| records.rows.get(index)) else {
                        action_error = Some("Выберите запись для подсчёта суммы".into());
                        continue;
                    };
                    let Some(row_class_id) = row.system_field(view_records::SYSTEM_COLUMNS[1])
                    else {
                        action_error = Some("В записи отсутствует CLASS_ID объекта".into());
                        continue;
                    };
                    let started = Instant::now();
                    match loading::run(
                        terminal,
                        session,
                        sums::TITLE,
                        read_event,
                        view_records::sum_columns(
                            session.records_request(),
                            class_id,
                            view,
                            reference,
                            request.as_ref(),
                            &records.columns,
                            view_records::SumSelection {
                                class_id: row_class_id,
                                columns: &columns,
                            },
                        ),
                    )
                    .await?
                    {
                        Outcome::Completed(Ok(result)) => {
                            if matches!(
                                sums::sums(result)
                                    .show(
                                        terminal,
                                        session,
                                        [&view_short_name, &view_name],
                                        started,
                                        read_event,
                                    )
                                    .await?,
                                Navigation::Quit
                            ) {
                                return Ok(Navigation::Quit);
                            }
                        }
                        Outcome::Completed(Err(error)) => {
                            aggregate_error = Some((sums::TITLE, error.to_string()));
                        }
                        Outcome::Cancelled => {}
                    }
                }
                records::Action::ColumnStatistics { row, column } => {
                    let Some(records) = data.as_ref() else {
                        continue;
                    };
                    if !visible_columns(&records.columns)
                        .nth(column)
                        .is_some_and(|column| column.base == ColumnBase::Number)
                    {
                        aggregate_error = Some((
                            sums::STATISTICS_TITLE,
                            "Статистика доступна только для числовых колонок".into(),
                        ));
                        continue;
                    }
                    let marked = position.marked_rows();
                    let started = Instant::now();
                    let statistics = if marked.is_empty() {
                        if changed_columns.is_some() {
                            action_error =
                                Some("Колонки изменились · сначала задайте фильтр заново".into());
                            continue;
                        }
                        if displayed_columns_stale {
                            action_error =
                                Some("Колонки изменились · обновите таблицу записей".into());
                            continue;
                        }
                        let Some(row) = row.and_then(|index| records.rows.get(index)) else {
                            aggregate_error = Some((
                                sums::STATISTICS_TITLE,
                                "Выберите запись для расчёта статистики".into(),
                            ));
                            continue;
                        };
                        let Some(row_class_id) = row.system_field(view_records::SYSTEM_COLUMNS[1])
                        else {
                            aggregate_error = Some((
                                sums::STATISTICS_TITLE,
                                "В записи отсутствует CLASS_ID объекта".into(),
                            ));
                            continue;
                        };
                        match loading::run_with_job(
                            terminal,
                            session,
                            sums::STATISTICS_TITLE,
                            read_event,
                            view_records::column_statistics(
                                session.records_request(),
                                class_id,
                                view,
                                reference,
                                request.as_ref(),
                                &records.columns,
                                (row_class_id, column),
                            ),
                        )
                        .await?
                        {
                            Outcome::Completed(Ok(statistics)) => statistics,
                            Outcome::Completed(Err(error)) => {
                                aggregate_error = Some((sums::STATISTICS_TITLE, error.to_string()));
                                continue;
                            }
                            Outcome::Cancelled => continue,
                        }
                    } else {
                        view_records::local_column_statistics(marked.iter().filter_map(|&row| {
                            records.rows.get(row)?.cells.get(column).map(String::as_str)
                        }))
                    };
                    if matches!(
                        sums::statistics(statistics)
                            .show(
                                terminal,
                                session,
                                [&view_short_name, &view_name],
                                started,
                                read_event,
                            )
                            .await?,
                        Navigation::Quit
                    ) {
                        return Ok(Navigation::Quit);
                    }
                }
                records::Action::LoadHistory(request) => {
                    let started = Instant::now();
                    match loading::run(
                        terminal,
                        session,
                        "Загрузка истории",
                        read_event,
                        request.load(session.client, session.id),
                    )
                    .await?
                    {
                        Outcome::Completed(Ok(screen)) => {
                            if matches!(
                                screen
                                    .show(
                                        terminal,
                                        session,
                                        [&view_short_name, &view_name],
                                        started,
                                        read_event,
                                    )
                                    .await?,
                                Navigation::Quit
                            ) {
                                return Ok(Navigation::Quit);
                            }
                        }
                        Outcome::Completed(Err(load_error)) => {
                            action_error = Some(
                                names::single_line(&format!(
                                    "Не удалось загрузить историю: {load_error}"
                                ))
                                .into_owned(),
                            );
                        }
                        Outcome::Cancelled => {}
                    }
                }
                records::Action::LoadBackwardReferences(request) => {
                    let started = Instant::now();
                    match loading::run(
                        terminal,
                        session,
                        "Загрузка обратных ссылок",
                        read_event,
                        request.load(session),
                    )
                    .await?
                    {
                        Outcome::Completed(Ok(list)) => {
                            if matches!(
                                list.screen()
                                    .show(
                                        terminal,
                                        session,
                                        [&view_short_name, &view_name],
                                        started,
                                        read_event,
                                    )
                                    .await?,
                                Navigation::Quit
                            ) {
                                return Ok(Navigation::Quit);
                            }
                        }
                        Outcome::Completed(Err(error)) => {
                            action_error = Some(
                                names::single_line(&format!(
                                    "Не удалось загрузить обратные ссылки: {error}"
                                ))
                                .into_owned(),
                            );
                        }
                        Outcome::Cancelled => {}
                    }
                }
                records::Action::LoadExport(limit) => {
                    let Some(records) = data.as_ref() else {
                        continue;
                    };
                    let result = if changed_columns.is_some() {
                        Err("Колонки изменились · сначала задайте фильтр заново".into())
                    } else {
                        match loading::run(
                            terminal,
                            session,
                            "Загрузка записей для экспорта",
                            read_event,
                            async {
                                let (columns, _) =
                                    view_records::load_columns(session.client, session.id, view)
                                        .await
                                        .map_err(export_load_error)?;
                                if !same_filter_columns(&records.columns, &columns) {
                                    return Err("Колонки изменились · обновите таблицу".into());
                                }
                                let (rows, _) = view_records::load_rows(
                                    session.records_request(),
                                    class_id,
                                    view,
                                    limit,
                                    reference,
                                    request.as_ref(),
                                    &columns,
                                )
                                .await
                                .map_err(export_load_error)?;
                                Ok(ViewRecords::new(columns, rows))
                            },
                        )
                        .await?
                        {
                            Outcome::Completed(result) => result,
                            Outcome::Cancelled => Err("Загрузка отменена".into()),
                        }
                    };
                    position.finish_export(records, result);
                }
                records::Action::LoadLob(dialog) => {
                    let label = format!("Загрузка {}", dialog.kind.name());
                    match loading::run(
                        terminal,
                        session,
                        &label,
                        read_event,
                        dialog.load(session.client, session.id),
                    )
                    .await?
                    {
                        Outcome::Completed(result) => position.finish_lob(dialog, result),
                        Outcome::Cancelled => position.pending_lob = Some(dialog),
                    }
                }
                records::Action::OpenReference { class_id, filter } => {
                    if matches!(
                        Box::pin(show_views(
                            terminal,
                            session,
                            class_id,
                            None,
                            None,
                            Some(ViewReference {
                                filter,
                                edit_filter: false,
                            }),
                            read_event,
                        ))
                        .await?,
                        Navigation::Quit
                    ) {
                        return Ok(Navigation::Quit);
                    }
                }
            }
        }
    }
}

fn export_load_error(error: view_records::Error) -> String {
    names::single_line(&error.to_string()).into_owned()
}

shadow_rs::shadow!(build);

fn render_footer(frame: &mut Frame<'_>, area: Rect, connection: &str, status: Option<&str>) {
    if area.is_empty() {
        return;
    }
    const VERSION: &str = shadow_rs::concatcp!(build::PROJECT_NAME, " ", build::PKG_VERSION);
    const VERSION_WITH_COMMIT: &str =
        shadow_rs::concatcp!(VERSION, " (", build::TUI_SHORT_COMMIT, ")");
    let width = usize::from(area.width);
    let app =
        if build::TUI_SHORT_COMMIT.is_empty() || Span::raw(VERSION_WITH_COMMIT).width() > width {
            VERSION
        } else {
            VERSION_WITH_COMMIT
        };
    let left_label = status.map_or(Cow::Borrowed(app), |status| {
        Cow::Owned(format!("{app} · {status}"))
    });
    if connection.is_empty() {
        frame.render_widget(Paragraph::new(left_label.as_ref()), area);
        return;
    }
    let connection = Span::raw(connection);
    let label_width = connection.width();
    let left_limit = width
        .saturating_sub(label_width + 1)
        .max(Span::raw(app).width());
    let left_width = Span::raw(left_label.as_ref()).width().min(left_limit);
    let gap = usize::from(left_width > 0);
    let connection_width = label_width.min(width.saturating_sub(left_width + gap));
    if connection_width == 0 {
        frame.render_widget(Paragraph::new(left_label.as_ref()), area);
        return;
    }
    let [left, _, right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(gap as u16),
        Constraint::Length(connection_width as u16),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(left_label.as_ref()), left);
    let line = if label_width > connection_width {
        let mut remaining = connection_width - 1;
        let mut clipped = String::new();
        for grapheme in connection.styled_graphemes(Style::default()) {
            let columns = Span::raw(grapheme.symbol).width();
            if columns > remaining {
                break;
            }
            clipped.push_str(grapheme.symbol);
            remaining -= columns;
        }
        clipped.push('…');
        Line::raw(clipped)
    } else {
        Line::from(connection)
    };
    frame.render_widget(line.right_aligned(), right);
}

fn render_list_search(frame: &mut Frame<'_>, search: Rect, query: &str, focused: bool) {
    let borders = match (search.width, search.height) {
        (3.., 3..) => Borders::ALL,
        (3.., _) => Borders::LEFT | Borders::RIGHT,
        _ => Borders::NONE,
    };
    let block = menu_block(borders, menu_border_type(focused));
    let area = block.inner(search);
    frame.render_widget(block, search);
    if area.is_empty() {
        return;
    }

    let available = usize::from(area.width.saturating_sub(2));
    let query = names::single_line(query);
    let span = Span::raw(query.as_ref());
    let graphemes = || span.styled_graphemes(Style::default());
    let mut columns = graphemes()
        .map(|grapheme| Span::raw(grapheme.symbol).width())
        .sum::<usize>();
    let mut start = 0;
    for grapheme in graphemes() {
        if columns <= available {
            break;
        }
        columns -= Span::raw(grapheme.symbol).width();
        start += grapheme.symbol.len();
    }
    let prompt = Line::from(vec![Span::raw("/"), Span::raw(&query[start..])]);
    frame.render_widget(Paragraph::new(prompt), area);
    if focused {
        let cursor = ((1 + columns) as u16).min(area.width - 1);
        frame.set_cursor_position((area.x + cursor, area.y));
    }
}

fn menu_border_type(focused: bool) -> BorderType {
    if focused {
        BorderType::Thick
    } else {
        BorderType::Plain
    }
}

fn menu_borders(area: Rect, body_rows: u16) -> Borders {
    if area.width < 3 {
        return Borders::NONE;
    }
    let sides = Borders::LEFT | Borders::RIGHT;
    match area.height.saturating_sub(body_rows) {
        0 => sides,
        1 => sides | Borders::TOP,
        _ => Borders::ALL,
    }
}

fn menu_block(borders: Borders, border_type: BorderType) -> Block<'static> {
    Block::default()
        .borders(borders)
        .border_style(MENU_CHROME_STYLE)
        .title_style(MENU_CHROME_STYLE)
        .border_type(border_type)
}

fn popup_block() -> Block<'static> {
    menu_block(Borders::ALL, BorderType::Thick)
}

fn data_block(area: Rect, body_rows: u16, border_type: BorderType) -> (Block<'static>, Borders) {
    let borders = menu_borders(area, body_rows);
    let block = menu_block(borders, border_type);
    let inner = block.inner(area);
    let horizontal = u16::from(!borders.is_empty() && inner.width >= 6);
    (block.padding(Padding::symmetric(horizontal, 0)), borders)
}

fn named_title(short_name: &str, full_name: &str, border_type: BorderType) -> String {
    let separator = border_type.to_border_set().vertical_left;
    format!(" {short_name} {separator} {full_name} ")
}

fn view_title(screen: &str, [short_name, full_name]: [&str; 2], border_type: BorderType) -> String {
    let separator = border_type.to_border_set().vertical_left;
    format!(" {screen} {separator} {short_name} {separator} {full_name} ")
}

fn data_title(
    mut block: Block<'static>,
    title: String,
    width: u16,
    rows: usize,
    elapsed: Option<Duration>,
) -> Block<'static> {
    let width = usize::from(width.saturating_sub(2));
    let title_width = Span::raw(&title).width();
    let stats_limit = width.saturating_sub(title_width.min(width / 2) + 1);
    let millis = elapsed.map_or_else(|| "—".into(), |duration| duration.as_millis().to_string());
    let stats = [
        format!(" Строк: {rows} · {millis} мс "),
        format!(" {rows} · {millis} мс "),
        format!(" {rows} стр. "),
    ]
    .into_iter()
    .map(Line::raw)
    .find(|line| line.width() <= stats_limit);
    let mut title = title;
    if let Some(stats) = stats {
        let left_limit = width - stats.width() - 1;
        if title_width > left_limit {
            title = clip_menu_label(&title, left_limit);
        }
        block = block.title(stats.right_aligned());
    }
    block.title(title)
}

#[derive(Clone, Copy)]
enum ListPage<'a> {
    Classes,
    Views {
        class_name: &'a str,
        class_full_name: Option<&'a str>,
        empty_message: &'a str,
    },
}

enum ListAction<'a, T> {
    Open(&'a T),
    Filter(&'a T),
    Refresh,
    Back,
    Quit,
}

struct List<'a, T> {
    all: Vec<&'a T>,
    visible: Vec<&'a T>,
    query: String,
    editing: bool,
    expanded: bool,
    status: Option<String>,
    received_rows: usize,
    elapsed: Option<Duration>,
    state: TableState,
    menu: Option<ClassMenu<'a, T>>,
    pipe: Option<&'a pipe::Pipes>,
}

#[derive(Default)]
struct ListPosition {
    query: String,
    editing: bool,
    expanded: bool,
    selected: Option<String>,
    offset: usize,
    menu_page: usize,
    group: Option<ClassSelection>,
}

enum ClassSelection {
    Ungrouped { had_rows: bool },
    Named(String),
}

const MENU_KEYS: usize = 9;
const ALL_CLASSES_LABEL: &str = "Все справочники";
const ROW_MARKER: &str = "> ";
const COLUMN_SPACING: u16 = 1;
const SELECTION_STYLE: Style = Style::new().fg(Color::White).bg(Color::Indexed(238));
const MENU_CHROME_STYLE: Style = Style::new().fg(Color::DarkGray);
const NAME_SCROLL_DELAY: Duration = Duration::from_millis(600);
const NAME_SCROLL_INTERVAL: Duration = Duration::from_millis(120);

struct ClassGroup<'a, T> {
    caption: String,
    rows: Vec<&'a T>,
}

struct ClassMenu<'a, T> {
    // The ungrouped entry comes before the named groups.
    groups: Vec<ClassGroup<'a, T>>,
    selected: Option<usize>,
    page: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Select(Option<usize>),
    Previous,
    Next,
}

struct MenuEntry {
    action: MenuAction,
    label: String,
}

struct MenuLayout {
    width: u16,
    separator: &'static str,
    pages: Vec<Vec<MenuEntry>>,
}

impl<'a> List<'a, Class> {
    fn classes(all: &[&'a Class]) -> Self {
        let mut groups = vec![ClassGroup {
            caption: "Справочники".into(),
            rows: Vec::new(),
        }];
        let mut indices = HashMap::new();
        for &class in all {
            let index = match class
                .menu_caption
                .as_deref()
                .map(|caption| caption.replace('&', ""))
                .filter(|s| !s.trim().is_empty())
            {
                None => 0,
                Some(caption) => *indices.entry(caption).or_insert_with_key(|caption| {
                    let index = groups.len();
                    groups.push(ClassGroup {
                        caption: caption.clone(),
                        rows: Vec::new(),
                    });
                    index
                }),
            };
            groups[index].rows.push(class);
        }
        let mut list = Self::new(all.to_vec());
        list.menu = Some(ClassMenu {
            groups,
            selected: None,
            page: 0,
        });
        list
    }
}

impl<T> ClassMenu<'_, T> {
    fn select(&mut self, group: Option<usize>) -> bool {
        if group == self.selected {
            return false;
        }
        self.selected = group;
        true
    }

    fn off_page_group(&self, layout: &MenuLayout, page: usize) -> Option<&str> {
        self.selected
            .filter(|_| {
                !layout.pages.get(page).is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry.action == MenuAction::Select(self.selected))
                })
            })
            .map(|index| self.groups[index].caption.as_str())
    }
}

impl MenuLayout {
    fn new<T>(width: u16, menu: &ClassMenu<'_, T>) -> Self {
        // A middle page needs room for back, one item, and forward.
        let separator = tab_separator(width);
        let (back, forward) = match width {
            17.. => (" ←", " →"),
            5..=16 => ("←", "→"),
            _ => ("", ""),
        };
        let mut layout = Self {
            width,
            separator,
            pages: Vec::new(),
        };
        if width < 3 {
            return layout;
        }
        let edge_width =
            Span::raw(separator.trim_start()).width() + Span::raw(separator.trim_end()).width();
        let width = usize::from(width) - edge_width;
        let separator_width = Span::raw(separator).width();
        let forward_width = separator_width + 1 + Span::raw(forward).width();
        let items: Vec<_> = std::iter::once((None, ALL_CLASSES_LABEL))
            .chain(
                menu.groups
                    .iter()
                    .enumerate()
                    .map(|(index, group)| (Some(index), group.caption.as_str())),
            )
            .collect();
        let mut remaining = items.as_slice();
        while !remaining.is_empty() {
            let mut entries = Vec::new();
            let mut occupied = 0;
            if !layout.pages.is_empty() {
                let label = format!("1{back}");
                occupied = Span::raw(&label).width();
                entries.push(MenuEntry {
                    action: MenuAction::Previous,
                    label,
                });
            }
            let first_item = entries.len();

            for &(group, caption) in remaining.iter().take(MENU_KEYS - first_item) {
                let key = entries.len() + 1;
                let label = format!("{key} {}", caption.replace(char::is_control, " "));
                let gap = usize::from(!entries.is_empty()) * separator_width;
                let entry_width = gap + Span::raw(&label).width();
                if entries.len() > first_item && occupied + entry_width > width {
                    break;
                }
                occupied += entry_width;
                entries.push(MenuEntry {
                    action: MenuAction::Select(group),
                    label,
                });
            }

            let has_next = remaining.len() > entries.len() - first_item;
            if has_next {
                // Make room for the forward key by moving trailing items to the next page.
                while entries.len() > first_item + 1
                    && (entries.len() == MENU_KEYS || occupied + forward_width > width)
                {
                    if let Some(entry) = entries.pop() {
                        occupied -= separator_width + Span::raw(&entry.label).width();
                    }
                }
            }
            let item_area = width - if has_next { forward_width } else { 0 };
            if occupied > item_area
                && let Some(entry) = entries.last_mut()
            {
                let last_width = Span::raw(&entry.label).width();
                entry.label = clip_menu_label(&entry.label, item_area - (occupied - last_width));
            }
            remaining = &remaining[entries.len() - first_item..];
            if has_next {
                entries.push(MenuEntry {
                    action: MenuAction::Next,
                    label: format!("{}{forward}", entries.len() + 1),
                });
            }
            layout.pages.push(entries);
        }
        layout
    }

    fn line(&self, page: usize, selected: Option<usize>) -> Line<'_> {
        self.pages.get(page).map_or_else(Line::default, |entries| {
            tab_line(
                self.separator,
                entries.iter().map(|entry| {
                    let style = match entry.action {
                        MenuAction::Select(group) if group == selected => SELECTION_STYLE,
                        _ => Style::default(),
                    };
                    Span::styled(entry.label.as_str(), style)
                }),
            )
        })
    }
}

fn tab_separator(width: u16) -> &'static str {
    match width {
        17.. => " │ ",
        9..=16 => "│",
        _ => "",
    }
}

fn tab_line<'a>(separator: &'static str, labels: impl IntoIterator<Item = Span<'a>>) -> Line<'a> {
    let mut line = Line::default();
    line.push_span(Span::styled(separator.trim_start(), MENU_CHROME_STYLE));
    for (index, label) in labels.into_iter().enumerate() {
        if index > 0 {
            line.push_span(Span::styled(separator, MENU_CHROME_STYLE));
        }
        line.push_span(label);
    }
    line.push_span(Span::styled(separator.trim_end(), MENU_CHROME_STYLE));
    line
}

fn clip_menu_label(label: &str, width: usize) -> String {
    let mut clipped = String::new();
    let mut remaining = width.saturating_sub(1).max(1);
    for grapheme in Span::raw(label).styled_graphemes(Style::default()) {
        let columns = Span::raw(grapheme.symbol).width();
        if columns > remaining {
            break;
        }
        clipped.push_str(grapheme.symbol);
        remaining -= columns;
    }
    if width > 1 {
        clipped.push('…');
    }
    clipped
}

impl<'a, T: Named> List<'a, T> {
    fn new(all: Vec<&'a T>) -> Self {
        let state = TableState::new().with_selected((!all.is_empty()).then_some(0));
        Self {
            visible: all.clone(),
            received_rows: all.len(),
            all,
            query: String::new(),
            editing: false,
            expanded: false,
            status: None,
            elapsed: None,
            state,
            menu: None,
            pipe: None,
        }
    }

    fn active_rows(&self) -> &[&'a T] {
        if let Some(menu) = &self.menu
            && let Some(index) = menu.selected
        {
            return &menu.groups[index].rows;
        }
        &self.all
    }

    fn copy_value<'b>(&'b self, inspector: Option<&'b info::Table>) -> Option<&'b str> {
        if let Some(table) = inspector {
            return table.selected_value();
        }
        Some(self.visible.get(self.state.selected()?)?.names()[0])
    }

    fn refresh(&mut self) {
        self.visible = names::matching(self.active_rows().iter().copied(), &self.query).collect();
        self.state = TableState::new().with_selected((!self.visible.is_empty()).then_some(0));
    }

    fn open_initial(&mut self, query: &str) -> Option<&'a T> {
        let short_name = query.to_lowercase();
        let mut matches = self
            .visible
            .iter()
            .enumerate()
            .filter(|(_, row)| row.names()[0].to_lowercase() == short_name);
        if let Some((index, &row)) = matches.next()
            && matches.next().is_none()
        {
            self.state.select(Some(index));
            return Some(row);
        }

        self.query = query.to_owned();
        self.refresh();
        None
    }

    fn position(&self) -> ListPosition {
        let mut position = ListPosition {
            query: self.query.clone(),
            editing: self.editing,
            expanded: self.expanded,
            selected: self
                .state
                .selected()
                .map(|index| self.visible[index].names()[0].into()),
            offset: self.state.offset(),
            ..ListPosition::default()
        };
        if let Some(menu) = &self.menu {
            position.menu_page = menu.page;
            position.group = menu.selected.map(|index| {
                if index == 0 {
                    ClassSelection::Ungrouped {
                        had_rows: !menu.groups[0].rows.is_empty(),
                    }
                } else {
                    ClassSelection::Named(menu.groups[index].caption.clone())
                }
            });
        }
        position
    }

    fn restore(&mut self, position: ListPosition) {
        self.query = position.query;
        self.editing = position.editing;
        self.expanded = position.expanded;
        if let Some(menu) = &mut self.menu {
            menu.page = position.menu_page;
            menu.selected = match position.group {
                None => None,
                Some(ClassSelection::Ungrouped { had_rows }) => {
                    (!had_rows || !menu.groups[0].rows.is_empty()).then_some(0)
                }
                Some(ClassSelection::Named(caption)) => menu
                    .groups
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(index, group)| (group.caption == caption).then_some(index)),
            };
        }
        self.refresh();
        if let Some(selected) = position.selected
            && let Some(index) = self
                .visible
                .iter()
                .position(|row| row.names()[0] == selected)
        {
            self.state.select(Some(index));
            *self.state.offset_mut() = position.offset.min(index);
        }
    }
}

fn browse<'a, T: Named + crate::inspect::Fields, B: Backend>(
    terminal: &mut Terminal<B>,
    list: &mut List<'a, T>,
    page: ListPage<'_>,
    connection: &str,
    mut read_event: impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<ListAction<'a, T>>
where
    B::Error: Send + Sync + 'static,
{
    let mut popup: Option<help::Guide> = None;
    let mut palette = palette::Palette::default();
    let mut exit = ExitConfirmation::default();
    let mut menu_layout: Option<MenuLayout> = None;
    let mut table = None;
    let mut expanded_table = None;
    let mut copy_status = None;
    let mut table_width = 0;
    let mut scroll_target = None;
    let mut scroll_step = 0;
    let mut scroll_deadline = Instant::now();
    loop {
        if list.expanded && expanded_table.is_none() && !list.visible.is_empty() {
            expanded_table = Some(info::Table::list(&list.visible, &list.state)?);
        }
        let mut next_target = None;
        let draw = terminal.draw(|frame| {
            let area = frame.area();
            let search_focused = list.editing && popup.is_none() && !exit.is_open();
            // Use a compact input when a full box would crowd the list.
            let search_height = match area.height {
                9.. => 3,
                2 if list.status.is_some() && !search_focused => 0,
                2..=8 => 1,
                _ => u16::from(search_focused),
            };
            let footer_height = u16::from(area.height > search_height);
            // On four rows, put errors in the footer so the header and a data row still fit.
            let status_height = u16::from(
                list.status.is_some()
                    && area.height != 4
                    && area.height > search_height + footer_height,
            );
            let mut menu_line = Line::default();
            let mut group_title = None;
            if let Some(menu) = &mut list.menu {
                if menu_layout
                    .as_ref()
                    .is_none_or(|layout| layout.width != area.width)
                {
                    menu_layout = Some(MenuLayout::new(area.width, menu));
                }
                if let Some(layout) = &menu_layout {
                    let page = menu.page.min(layout.pages.len().saturating_sub(1));
                    if popup.is_none() && !exit.is_open() && !layout.pages.is_empty() {
                        menu.page = page;
                    }
                    group_title = menu
                        .off_page_group(layout, page)
                        .map(|caption| format!(" Группа: {} ", names::single_line(caption)));
                    if area.height >= 3 + search_height + status_height + footer_height {
                        menu_line = layout.line(page, menu.selected);
                    }
                }
            }
            let [menu_area, list_area, search, status_area, footer] = Layout::vertical([
                Constraint::Length(u16::from(!menu_line.spans.is_empty())),
                Constraint::Fill(1),
                Constraint::Length(search_height),
                Constraint::Length(status_height),
                Constraint::Length(footer_height),
            ])
            .areas(area);
            if !menu_area.is_empty() {
                frame.render_widget(Paragraph::new(menu_line), menu_area);
            }
            // Keep room for the table header and a row in short terminals.
            let border_type = menu_border_type(!list.editing && popup.is_none() && !exit.is_open());
            let (title, empty_message) = match page {
                ListPage::Classes => (" Список справочников ".into(), "Нет доступных классов"),
                ListPage::Views {
                    class_name,
                    class_full_name,
                    empty_message,
                } => {
                    let title = match class_full_name {
                        Some(full_name) => named_title(class_name, full_name, border_type),
                        None => format!(" {class_name} "),
                    };
                    (title, empty_message)
                }
            };
            let (mut block, borders) = data_block(list_area, 2, border_type);
            if borders.contains(Borders::TOP) {
                block = data_title(
                    block,
                    title,
                    list_area.width,
                    list.received_rows,
                    list.elapsed,
                );
            }
            if borders.contains(Borders::BOTTOM)
                && let Some(group_title) = group_title
            {
                block = block.title_bottom(Line::from(group_title).right_aligned());
            }
            let body = block.inner(list_area);
            frame.render_widget(block, list_area);
            if list.visible.is_empty() {
                let message = if list.active_rows().is_empty() {
                    empty_message
                } else {
                    "Ничего не найдено"
                };
                frame.render_widget(Paragraph::new(message), body);
            } else if let Some(table) = &mut expanded_table {
                next_target = table.render(frame, body, scroll_target, scroll_step);
                if popup.is_none() && !exit.is_open() {
                    *list.state.offset_mut() = table.state().offset();
                }
            } else {
                if table_width != body.width {
                    table = None;
                    table_width = body.width;
                }
                let widths = name_column_widths(body.width);
                let table: &Table<'_> =
                    table.get_or_insert_with(|| name_table(&list.visible, widths));
                let offset = list.state.offset();
                frame.render_stateful_widget(table, body, &mut list.state);
                if let Some(index) = list.state.selected()
                    && let Some(cell) = full_name_cell(body, widths[1], &list.state, index)
                {
                    let [_, full_name] = names::cells(list.visible[index]);
                    let full_name = Span::raw(full_name);
                    if full_name.width() > usize::from(cell.width) {
                        next_target = Some((index, 1, body.width));
                        if scroll_target == next_target && scroll_step > 0 {
                            render_scrolling_cell(
                                frame,
                                cell,
                                &full_name,
                                scroll_step,
                                SELECTION_STYLE,
                            );
                        }
                    }
                }
                if popup.is_some() || exit.is_open() || palette.is_open() {
                    *list.state.offset_mut() = offset;
                }
            }
            render_list_search(frame, search, &list.query, search_focused);
            let mut footer_status = None;
            if let Some(status) = list.status.as_deref() {
                if status_area.is_empty() {
                    footer_status = Some(status);
                } else {
                    frame.render_widget(Paragraph::new(status), status_area);
                }
            }
            render_footer(
                frame,
                footer,
                connection,
                copy_status.as_deref().or(footer_status),
            );
            frame.buffer_mut().set_style(footer, MENU_CHROME_STYLE);
            let mut popup_area = area;
            if !footer.is_empty() {
                popup_area.height = popup_area.height.saturating_sub(footer.height);
            }
            exit.render(
                frame,
                if popup_area.is_empty() {
                    area
                } else {
                    popup_area
                },
            );
            if let Some(popup) = &mut popup {
                popup.render(frame, popup_area);
            }
            palette.render(frame, area);
        });
        draw.map_err(io::Error::other)?;

        if next_target != scroll_target {
            scroll_target = next_target;
            scroll_step = 0;
            scroll_deadline = Instant::now() + NAME_SCROLL_DELAY;
        }
        let timeout = scroll_target
            .filter(|_| popup.is_none() && !exit.is_open() && !palette.is_open())
            .map(|_| scroll_deadline.saturating_duration_since(Instant::now()));
        let Some(input) = read_event(timeout)? else {
            scroll_step += 1;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        };
        let Event::Key(key) = input else {
            if matches!(input, Event::Resize(..)) {
                scroll_target = None;
            }
            if let Event::Paste(text) = input {
                palette.paste(&text);
            }
            continue;
        };
        if key.kind == KeyEventKind::Release
            || (key.kind == KeyEventKind::Repeat && key.code == KeyCode::Esc)
        {
            continue;
        }
        let at_root = matches!(page, ListPage::Classes);
        let section = if exit.is_open() {
            None
        } else if popup.is_some() {
            Some(help::Section::Help)
        } else if list.editing {
            None
        } else {
            Some(match page {
                ListPage::Classes => help::Section::Classes,
                ListPage::Views { .. } => help::Section::Views,
            })
        };
        let Some(palette::Action::Key(key)) =
            palette.route(key, section, list.pipe.is_some(), |commands| {
                use palette::Command;
                if matches!(section, Some(help::Section::Classes | help::Section::Views)) {
                    if list.state.selected().is_some() {
                        let open = if at_root {
                            "Открыть список представлений"
                        } else {
                            "Открыть записи"
                        };
                        commands.extend([
                            Command::key(open, "enter", KeyCode::Enter),
                            Command::letter("Задать фильтр", "f", 'f'),
                        ]);
                    }
                    commands.extend([
                        Command::letter("Обновить список", "r", 'r'),
                        Command::letter("Показать или скрыть свойства", "i", 'i'),
                        Command::letter("Начать поиск в списке", "/", '/'),
                    ]);
                    if at_root {
                        commands.push(Command::letter("Запросить выход из приложения", "q", 'q'));
                    } else {
                        commands.push(Command::key(
                            "Вернуться к справочникам",
                            "esc",
                            KeyCode::Esc,
                        ));
                    }
                    if !list.query.is_empty() && at_root {
                        commands.push(Command::key("Сбросить поиск", "esc", KeyCode::Esc));
                    }
                }
            })
        else {
            continue;
        };
        if (section.is_some()
            && pipe::show_if_requested(list.pipe, key, terminal, connection, &mut read_event)?)
            || help::route(&mut popup, key, section)
        {
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        }
        match exit.handle_key(key, at_root && !list.editing && popup.is_none()) {
            KeyAction::Quit => return Ok(ListAction::Quit),
            KeyAction::Interrupt => return Err(interrupted()),
            KeyAction::Handled => {
                if !exit.is_open() {
                    scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
                }
                continue;
            }
            KeyAction::Pass => {}
        }
        if !list.editing && clipboard::opens(key) {
            copy_status = clipboard::copy(list.copy_value(expanded_table.as_ref()));
            continue;
        }
        copy_status = None;
        if !list.editing && refresh_key(key) {
            return Ok(ListAction::Refresh);
        }
        if !list.editing && filter::opens(key) {
            if let Some(index) = list.state.selected() {
                return Ok(ListAction::Filter(list.visible[index]));
            }
            continue;
        }
        if !list.editing && info::opens(key) {
            list.expanded = !list.expanded;
            expanded_table = None;
            scroll_target = None;
            continue;
        }
        if !list.editing
            && key.modifiers == KeyModifiers::NONE
            && let KeyCode::Char(digit @ '1'..='9') = key.code
            && let Some(menu) = &mut list.menu
            && let Some(entries) = menu_layout
                .as_ref()
                .and_then(|layout| layout.pages.get(menu.page))
            && let Some(entry) = entries.get(digit as usize - '1' as usize)
        {
            match entry.action {
                MenuAction::Previous => menu.page -= 1,
                MenuAction::Next => menu.page += 1,
                MenuAction::Select(group) if menu.select(group) => {
                    list.refresh();
                    table = None;
                    expanded_table = None;
                    scroll_target = None;
                }
                MenuAction::Select(_) => {}
            }
            continue;
        }
        match (key.code, key.modifiers) {
            _ if !list.editing && search_key(key) => {
                list.editing = true;
                continue;
            }
            (KeyCode::Enter, _) if key.kind == KeyEventKind::Press => {
                if let Some(index) = list.state.selected() {
                    list.editing = false;
                    return Ok(ListAction::Open(list.visible[index]));
                }
                continue;
            }
            _ if !at_root && !list.editing && back_key(key) => {
                return Ok(ListAction::Back);
            }
            (KeyCode::Esc, _) => {
                list.editing = false;
                list.query.clear();
            }
            (KeyCode::Backspace, _) if list.editing => {
                list.query.pop();
            }
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if list.editing && !ch.is_control() =>
            {
                list.query.push(ch);
            }
            _ => {
                if let Some(table) = &mut expanded_table {
                    table.move_selection(key.code);
                    list.state.select(table.state().selected());
                } else {
                    move_selection(&mut list.state, key.code, list.visible.len());
                }
                continue;
            }
        }
        list.refresh();
        table = None;
        expanded_table = None;
        scroll_target = None;
    }
}

fn name_column_widths(width: u16) -> [u16; 2] {
    let available = width.saturating_sub(ROW_MARKER.len() as u16 + COLUMN_SPACING);
    let [short_header, full_header] = names::HEADERS.map(|header| Span::raw(header).width() as u16);
    let short = (available / 4).max(short_header.min(available.saturating_sub(full_header)));
    [short, available - short]
}

fn name_table<'a>(rows: &[&'a impl Named], widths: [u16; 2]) -> Table<'a> {
    Table::new(
        rows.iter().map(|class| Row::new(names::cells(*class))),
        widths.map(Constraint::Length),
    )
    .header(Row::new(names::HEADERS).style(Style::new().add_modifier(Modifier::BOLD)))
    .row_highlight_style(SELECTION_STYLE)
    .highlight_symbol(ROW_MARKER)
    .highlight_spacing(HighlightSpacing::Always)
    .column_spacing(COLUMN_SPACING)
}

fn full_name_cell(body: Rect, full: u16, state: &TableState, index: usize) -> Option<Rect> {
    // The table has a one-line header and one line per data row.
    let row = u16::try_from(index.checked_sub(state.offset())?).ok()?;
    if full == 0 || row >= body.height.saturating_sub(1) {
        return None;
    }
    Some(Rect::new(body.right() - full, body.y + 1 + row, full, 1))
}

fn render_scrolling_cell(
    frame: &mut Frame<'_>,
    cell: Rect,
    value: &Span<'_>,
    step: usize,
    style: Style,
) {
    let cycle = Span::raw(format!("{}   ", value.content));
    let graphemes = || cycle.styled_graphemes(Style::default());
    let offset = graphemes()
        .take(step % graphemes().count())
        .map(|grapheme| grapheme.symbol.len())
        .sum();
    let (head, tail) = cycle.content.split_at(offset);
    let line = Line::from(vec![Span::raw(tail), Span::raw(head)]);
    frame.render_widget(Clear, cell);
    frame.render_widget(Paragraph::new(line).style(style), cell);
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Ввод отменён")
}

fn back_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && (key.code == KeyCode::Esc || q_key(key))
}

fn q_key(key: KeyEvent) -> bool {
    // Some terminals report uppercase input from Caps Lock as Shift.
    matches!(
        (key.code, key.modifiers),
        (KeyCode::Char('q' | 'й'), KeyModifiers::NONE)
            | (
                KeyCode::Char('Q' | 'Й'),
                KeyModifiers::NONE | KeyModifiers::SHIFT
            )
    )
}

fn search_key(key: KeyEvent) -> bool {
    matches!(
        (key.code, key.modifiers),
        (
            KeyCode::Char('/' | '.'),
            KeyModifiers::NONE | KeyModifiers::SHIFT
        )
    )
}

fn count_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(key.code, KeyCode::Char('n' | 'N' | 'т' | 'Т'))
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
}

fn refresh_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(key.code, KeyCode::Char('r' | 'R' | 'к' | 'К'))
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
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
    use crate::{
        classes,
        view_records::{ViewRecord, ViewRecords},
    };
    use ratatui::{backend::TestBackend, style::Color};

    fn record(cells: Vec<String>) -> ViewRecord {
        ViewRecord {
            cells,
            items: Vec::new(),
        }
    }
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
    fn copy_from_a_filtered_grid_preserves_the_focused_cells_full_value() {
        let headers = ["Name", "Value"];
        let rows = [
            ["Other".to_owned(), "Wrong value".to_owned()],
            ["Match".to_owned(), " Первая\nВторая ".to_owned()],
        ];
        let mut grid = records::Grid::new(&headers, &rows, &records::Position::default());
        grid.apply_search(&rows, "match", 0, 0);
        grid.move_selection(KeyCode::Right, 1);
        assert_eq!(grid.selected_value(&rows), Some(" Первая\nВторая "));

        grid.apply_search(&rows, "no matches", 0, 0);
        assert_eq!(grid.selected_value(&rows), None);
    }

    #[test]
    fn copy_from_an_expanded_list_uses_the_focused_cell() {
        let row = class("ACCOUNT", "Счета");
        let mut list = List::new(vec![&row]);
        list.state.select(Some(0));
        assert_eq!(list.copy_value(None), Some("ACCOUNT"));

        let mut table = info::Table::list(&[&row], &list.state).unwrap();
        table.move_selection(KeyCode::Right);
        assert_eq!(list.copy_value(Some(&table)), Some("Счета"));
    }

    const HISTORY_SOURCE: [&str; 3] = [
        r#"<Response><Views><View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/></Views></Response>"#,
        concat!(
            "<Response><Columns>",
            r#"<Column Name="First" Width="12" Align="2" Position="1" Qual="FIRST" Alias="C_FIRST" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Hidden" Width="7" Align="1" Position="2" Qual="SECRET" Alias="C_SECRET" Base="STRING" IsSizeable="1" IsInvisible="2" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Second" Width="12" Align="2" Position="3" Qual="SECOND" Alias="C_SECOND" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
            "</Columns></Response>",
        ),
        concat!(
            "<Response><ViewData>",
            r#"<Row><RowItem ColumnName="ID" Value="17"/><RowItem ColumnName="CLASS_ID" Value="ACCOUNT"/><RowItem ColumnName="C_1" Value="Other"/></Row>"#,
            r#"<Row><RowItem ColumnName="ID" Value="42"/><RowItem ColumnName="CLASS_ID" Value="SUBCLASS"/><RowItem ColumnName="C_1" Value="Pick"/><RowItem ColumnName="C_2" Value="Current value"/></Row>"#,
            "</ViewData></Response>",
        ),
    ];

    #[tokio::test]
    async fn state_history_shortcuts_load_the_selected_object() {
        for (letter, modifiers) in [
            ('s', KeyModifiers::NONE),
            ('S', KeyModifiers::SHIFT),
            ('ы', KeyModifiers::NONE),
            ('Ы', KeyModifiers::SHIFT),
        ] {
            let (_, output, requests) = open_views_recording_requests(
                HISTORY_SOURCE.into_iter().chain([
                    r#"<Response><StatesHistory><StatesHistoryItem Time="01/01/2026 00:00:00" StateName="Previous state" UserName="Operator" UserID="123"/></StatesHistory></Response>"#,
                ]),
                [
                    key_event(KeyCode::Down),
                    Event::Key(event::KeyEvent::new(KeyCode::Char(letter), modifiers)),
                ],
            )
            .await;

            assert_eq!(requests.len(), 4, "Shortcut {letter}: {output}");
            assert!(requests[3].contains("<ObjectStatesHistoryGet"));
            assert!(requests[3].contains(r#"ObjectID="42""#));
            assert!(requests[3].contains(r#"ClassID="SUBCLASS""#));
            assert!(
                output.starts_with("┏ История состояний ┃ DETAIL ┃ Детали "),
                "{output}"
            );
            assert!(output.contains("Previous state"), "{output}");
        }
    }

    #[tokio::test]
    async fn value_history_uses_the_filtered_row_and_visible_column_after_returning() {
        for (letter, modifiers) in [
            ('v', KeyModifiers::NONE),
            ('V', KeyModifiers::SHIFT),
            ('м', KeyModifiers::NONE),
            ('М', KeyModifiers::SHIFT),
        ] {
            let shortcut = Event::Key(event::KeyEvent::new(KeyCode::Char(letter), modifiers));
            let (_, output, requests) = open_views_recording_requests(
                HISTORY_SOURCE.into_iter().chain([
                    "<Response><ValuesHistory/></Response>",
                    r#"<Response><ValuesHistory><ValuesHistoryItem Time="01/01/2026 00:00:00" Value="Previous value" UserName="Operator" UserID="123"/></ValuesHistory></Response>"#,
                ]),
                [
                    key_event(KeyCode::Char('/')),
                    key_event(KeyCode::Char('P')),
                    key_event(KeyCode::Enter),
                    key_event(KeyCode::Right),
                    shortcut.clone(),
                    key_event(KeyCode::Char('q')),
                    shortcut,
                ],
            )
            .await;

            assert_eq!(requests.len(), 5, "Shortcut {letter}: {output}");
            assert!(requests[3].contains("<ObjectValuesHistoryGet"));
            assert!(requests[3].contains(r#"ObjectID="42""#));
            assert!(requests[3].contains(r#"ClassID="SUBCLASS""#));
            assert!(requests[3].contains(r#"Qual="SECOND""#));
            assert_eq!(requests[4], requests[3]);
            assert!(
                output.starts_with("┏ История значений ┃ DETAIL ┃ Детали "),
                "{output}"
            );
            assert!(output.contains(" · Колонка: Second"), "{output}");
            assert!(output.contains("Previous value"), "{output}");
        }
    }

    #[tokio::test]
    async fn history_search_counts_matching_rows_and_shows_opening_time() {
        let (_, output, requests) = open_views_recording_requests(
            HISTORY_SOURCE.into_iter().chain([
                concat!(
                    "<Response><StatesHistory>",
                    r#"<StatesHistoryItem Time="01/01/2026 00:00:00" StateName="Archived" UserName="Operator" UserID="123"/>"#,
                    r#"<StatesHistoryItem Time="02/01/2026 00:00:00" StateName="Approved" UserName="Reviewer" UserID="456"/>"#,
                    "</StatesHistory></Response>",
                ),
            ]),
            [
                KeyCode::Char('s'),
                KeyCode::Char('/'),
                KeyCode::Char('p'),
                KeyCode::Char('p'),
                KeyCode::Enter,
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 4);
        assert!(output.contains("Approved"), "{output}");
        assert!(!output.contains("Archived"), "{output}");
        let (title, _) = output.split_once('┓').unwrap();
        assert!(title.starts_with("┏ История состояний"), "{title}");
        let (_, time) = title.split_once("Строк: 1 · ").unwrap();
        let (millis, _) = time.split_once(" мс").unwrap();
        assert!(millis.parse::<u128>().is_ok(), "{title}");
    }

    #[tokio::test]
    async fn result_table_keeps_a_data_row_visible_in_a_three_line_terminal() {
        let client = Client::new("http://127.0.0.1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 3)).unwrap();
        let screen = results::Screen {
            title: "История состояний",
            section: help::Section::History,
            headers: vec!["Состояние".into()],
            rows: vec![vec!["Approved".into()]],
            empty_message: "История пуста",
            footer_status: None,
            references: None,
        };
        screen
            .show(
                &mut terminal,
                &session,
                ["DETAIL", "Детали"],
                Instant::now(),
                &mut |_| Ok(Some(key_event(KeyCode::Char('q')))),
            )
            .await
            .unwrap();

        let output = terminal_text(&terminal);
        assert!(output.contains("Approved"), "{output}");
    }

    #[tokio::test]
    async fn empty_history_displays_an_explicit_message() {
        let (_, output, _) = open_views_recording_requests(
            HISTORY_SOURCE
                .into_iter()
                .chain(["<Response><StatesHistory/></Response>"]),
            [key_event(KeyCode::Char('s'))],
        )
        .await;

        assert!(output.contains("История пуста"), "{output}");
    }

    #[tokio::test]
    async fn history_with_invalid_object_id_does_not_send_a_request() {
        let rows = HISTORY_SOURCE[2].replace(r#"Value="17""#, r#"Value="?""#);
        let (_, output, requests) = open_views_recording_requests(
            [HISTORY_SOURCE[0], HISTORY_SOURCE[1], rows.as_str()],
            [key_event(KeyCode::Char('s'))],
        )
        .await;

        assert_eq!(requests.len(), 3, "{output}");
        assert!(output.contains("Некорректный ID объекта"), "{output}");
    }

    #[tokio::test]
    async fn successful_history_retry_does_not_leave_a_stale_error() {
        let (_, output, requests) = open_views_recording_requests(
            HISTORY_SOURCE.into_iter().chain([
                "<Response><ValuesHistory/></Response>",
                "<Response><StatesHistory/></Response>",
            ]),
            [
                key_event(KeyCode::Char('s')),
                key_event(KeyCode::Char('s')),
                key_event(KeyCode::Esc),
            ],
        )
        .await;

        assert_eq!(requests.len(), 5, "{output}");
        assert!(output.contains("DETAIL"), "{output}");
        assert!(!output.contains("Не удалось загрузить историю"), "{output}");
    }

    #[tokio::test]
    async fn single_view_opens_records_and_esc_returns_to_classes() {
        let (navigation, output) = open_views_with_keys([
            r#"<Response><Views><View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/></Views></Response>"#,
            "<Response><Columns/></Response>",
            "<Response><ViewData/></Response>",
        ], [KeyCode::Esc])
        .await;

        let heading: String = output.chars().take(240).collect();
        assert!(
            heading.starts_with("┏ Записи ┃ DETAIL ┃ Детали "),
            "{heading:?}"
        );
        assert!(output.contains("Нет колонок"), "{output:?}");
        assert!(heading.contains("Строк: 0 · "), "{heading:?}");
        assert!(!output.contains("Строк: 0 · —"), "{output:?}");
        assert!(matches!(navigation, Ok(Navigation::Back)));
    }

    #[tokio::test]
    async fn opening_views_highlights_the_default_view() {
        let (_, output) = open_views_with_keys([concat!(
            "<Response><Views>",
            r#"<View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>"#,
            r#"<View ID="43" ShortName="MAIN" Name="Основное" IsDefault="1" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>"#,
            "</Views></Response>",
        )], [KeyCode::Esc])
        .await;

        assert!(
            output.starts_with("┏ ACCOUNT ┃ Банковские счета "),
            "{output:?}"
        );
        assert!(output.contains("> MAIN"), "{output:?}");
        let heading: String = output.chars().take(240).collect();
        assert!(heading.contains("Строк: 2 · "), "{heading:?}");
        assert!(!output.contains("Строк: 2 · —"), "{output:?}");
    }

    #[test]
    fn info_expands_class_list_without_changing_which_rows_are_shown() {
        let first = class("FIRST", "Первый");
        let mut second = class("SECOND", "Второй");
        second.group_id = Some("GROUP-ID".into());
        let mut list = List::classes(&[&first, &second]);
        let mut terminal = Terminal::new(TestBackend::new(240, 8)).unwrap();
        let action = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([KeyCode::Char('I'), KeyCode::Down]),
        )
        .unwrap();

        let output = terminal_text(&terminal);
        assert!(output.contains("BaseClassID"), "{output}");
        assert!(output.contains("FIRST"), "{output}");
        assert!(output.contains("SECOND"), "{output}");
        assert!(output.contains("GROUP-ID"), "{output}");
        assert_eq!(list.state.selected(), Some(1));
        assert!(matches!(action, ListAction::Refresh));
    }

    #[tokio::test]
    async fn info_expands_view_list() {
        let (_, output) = open_views_with_keys(
            [concat!(
                "<Response><Views>",
                r#"<View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0" SourceID="12345"/>"#,
                r#"<View ID="43" ShortName="MAIN" Name="Основное" IsDefault="1" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>"#,
                "</Views></Response>",
            )],
            [KeyCode::Char('I')],
        )
        .await;

        assert!(output.contains("SourceID"), "{output}");
        assert!(output.contains("12345"), "{output}");
    }

    #[tokio::test]
    async fn info_pairs_selected_record_values_and_shows_hidden_columns() {
        let (_, output) = open_views_with_keys(
            [
                r#"<Response><Views><View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/></Views></Response>"#,
                concat!(
                    "<Response><Columns>",
                    r#"<Column Name="VisibleSecond" Width="12" Align="2" Position="9" Qual="NAME" Alias="C_NAME" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
                    r#"<Column Name="HiddenSecond" Width="7" Align="1" Position="6" Qual="SECRET2" Alias="C_SECRET2" Base="STRING" IsSizeable="1" IsInvisible="2" AbilityPerformOperation="false"/>"#,
                    r#"<Column Name="Connection" Width="7" Align="1" Position="4" Qual="LINK" Alias="C_LINK" Base="STRING" IsSizeable="1" IsInvisible="1" AbilityPerformOperation="false"/>"#,
                    r#"<Column Name="HiddenFirst" Width="7" Align="1" Position="1" Qual="SECRET1" Alias="C_SECRET1" Base="STRING" IsSizeable="1" IsInvisible="2" AbilityPerformOperation="false"/>"#,
                    r#"<Column Name="VisibleFirst" Width="12" Align="2" Position="3" Qual="TITLE" Alias="C_TITLE" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
                    "</Columns></Response>",
                ),
                concat!(
                    "<Response><ViewData>",
                    r#"<Row><RowItem ColumnName="C_1" Value="Other record"/></Row>"#,
                    "<Row>",
                    r#"<RowItem ColumnName="U_2" Value="U-002"/><RowItem ColumnName="REF2" Value="Ref-002"/><RowItem ColumnName="C_2" Value="Displayed"/>"#,
                    "</Row>",
                    "</ViewData></Response>",
                ),
            ],
            [
                KeyCode::Down,
                KeyCode::Char('I'),
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
            ],
        )
        .await;

        let cells: Vec<_> = output.chars().collect();
        let lines: Vec<String> = cells
            .chunks(240)
            .map(|line| line[1..239].iter().collect())
            .collect();
        let headers = ["Column", "Value", "Reference", "Name"];
        assert!(
            lines
                .iter()
                .any(|line| line.split_whitespace().take(headers.len()).eq(headers)),
            "{output}"
        );
        for prefix in [
            &["C_2", "Displayed", "Ref-002", "VisibleSecond"][..],
            &["U_2", "U-002", "HiddenSecond"][..],
            &["Connection", "7", "1", "4"][..],
        ] {
            assert!(
                lines.iter().any(|line| line
                    .split_whitespace()
                    .take(prefix.len())
                    .eq(prefix.iter().copied())),
                "Missing row starting with {prefix:?}: {output}"
            );
        }
        assert!(!output.contains("Other record"), "{output}");
    }

    #[tokio::test]
    async fn info_shows_column_metadata_when_the_view_has_no_records() {
        let responses = [
            r#"<Response><Views><View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/></Views></Response>"#,
            concat!(
                "<Response><Columns>",
                r#"<Column Name="Visible" Width="12" Align="2" Position="3" Qual="NAME" Alias="C_NAME" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
                r#"<Column Name="Hidden" Width="7" Align="1" Position="1" Qual="SECRET" Alias="C_SECRET" Base="STRING" IsSizeable="1" IsInvisible="2" AbilityPerformOperation="false"/>"#,
                "</Columns></Response>",
            ),
            "<Response><ViewData/></Response>",
        ];
        let (_, output) = open_views_with_keys(responses, [KeyCode::Char('I')]).await;
        let cells: Vec<_> = output.chars().collect();
        let lines: Vec<String> = cells
            .chunks(240)
            .map(|line| line[1..239].iter().collect())
            .collect();
        let header = &lines[1];
        assert!(
            header
                .trim_start()
                .starts_with("Column Value Reference Name"),
            "{header}"
        );
        let name_start = header.find("Name").unwrap();
        for (line, name) in [(&lines[2], "Hidden"), (&lines[3], "Visible")] {
            assert!(line[..name_start].trim().is_empty(), "{line}");
            assert!(line[name_start..].starts_with(name), "{line}");
        }

        let (_, help) =
            open_views_with_keys(responses, [KeyCode::Char('I'), KeyCode::Char('h')]).await;
        assert!(help.contains("Горячие клавиши"), "{help}");
        assert!(help.contains("Закрыть инспектор"), "{help}");
    }

    const REFERENCE_SOURCE: [&str; 3] = [
        r#"<Response><Views><View ID="42" ShortName="SOURCE" Name="Источник" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/></Views></Response>"#,
        concat!(
            "<Response><Columns>",
            r#"<Column Name="Link" Position="9" IsInvisible="0" TargetClassID="TARGET" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Hidden" Position="1" IsInvisible="2" TargetClassID="HIDDEN" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Text" Position="3" IsInvisible="0" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            "</Columns></Response>",
        ),
        concat!(
            "<Response><ViewData>",
            r#"<Row><RowItem ColumnName="REF2" Value="invalid"/></Row>"#,
            r#"<Row><RowItem ColumnName="REF1" Value="999"/><RowItem ColumnName="REF2" Value="00123"/><RowItem ColumnName="C_2" Value="Link text"/></Row>"#,
            "</ViewData></Response>",
        ),
    ];
    const REFERENCE_TARGET_VIEW: &str = r#"<View ID="43" ShortName="LINK" Name="Связанный объект" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>"#;
    const REFERENCE_OTHER_VIEW: &str = r#"<View ID="44" ShortName="OTHER" Name="Другое" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>"#;
    const REFERENCE_TARGET_COLUMNS: &str = r#"<Response><Columns><Column Name="Value" Position="1" IsInvisible="0" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/></Columns></Response>"#;
    const REFERENCE_TARGET_ROWS: &str = r#"<Response><ViewData><Row><RowItem ColumnName="C_1" Value="Object found"/></Row></ViewData></Response>"#;

    fn reference_views_with_default() -> String {
        let default = REFERENCE_TARGET_VIEW.replace(r#"IsDefault="0""#, r#"IsDefault="1""#);
        format!("<Response><Views>{REFERENCE_OTHER_VIEW}{default}</Views></Response>")
    }

    #[tokio::test]
    async fn record_inspector_shows_system_values_from_the_selected_row() {
        let rows = r#"<Response><ViewData><Row><RowItem ColumnName="ID" Value="86753"/><RowItem ColumnName="CLASS_ID" Value="ACTUAL_CLASS"/><RowItem ColumnName="C_1" Value="Visible"/></Row></ViewData></Response>"#;
        let responses = [REFERENCE_SOURCE[0], REFERENCE_TARGET_COLUMNS, rows];
        let (_, output) = open_views_with_keys(responses, [KeyCode::Char('i')]).await;
        assert!(
            output.starts_with("┏ Инспектор колонок ┃ SOURCE ┃ Источник "),
            "{output}"
        );
        assert!(output.contains("ID       86753"), "{output}");
        assert!(output.contains("CLASS_ID ACTUAL_CLASS"), "{output}");
        let (_, output) = open_views_with_keys(responses, []).await;
        assert!(
            !output.contains("86753") && !output.contains("ACTUAL_CLASS"),
            "{output}"
        );
    }

    #[tokio::test]
    async fn system_filters_are_sent_with_column_filters_for_rows_and_count() {
        let views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                r#"<Response><CountCancelable Value="1"/></Response>"#,
            ],
            [
                KeyCode::Char('f'),
                KeyCode::Enter,
                KeyCode::Char('v'),
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::Enter,
                KeyCode::Char('4'),
                KeyCode::Char('2'),
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::Enter,
                KeyCode::Char('A'),
                KeyCode::Enter,
                KeyCode::Char('a'),
                KeyCode::Char('B'),
                KeyCode::Enter,
                KeyCode::Char('f'),
                KeyCode::Char('n'),
            ]
            .map(key_event),
        )
        .await;
        assert_eq!(requests.len(), 4, "{output}");
        for request in &requests[2..] {
            assert!(
                request.contains(r#"<ObjectFilter ObjectID="42"/>"#),
                "{request}"
            );
            assert!(
                request.contains(
                    r#"<ClassFilter><ClassInfo ClassID="A"/><ClassInfo ClassID="B"/></ClassFilter>"#
                ),
                "{request}"
            );
            assert!(
                request.contains(r#"ColumnName="C_1" Operator="LIKE" Value="V%""#),
                "{request}"
            );
        }
    }

    #[tokio::test]
    async fn system_id_filter_validates_input_without_visible_columns() {
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                "<Response><Columns/></Response>",
                "<Response><ViewData/></Response>",
                "<Response><ViewData/></Response>",
            ],
            [
                KeyCode::Char('f'),
                KeyCode::Enter,
                KeyCode::Char('x'),
                KeyCode::Enter,
                KeyCode::Char('f'),
                KeyCode::Enter,
                KeyCode::Backspace,
                KeyCode::Char('7'),
                KeyCode::Enter,
                KeyCode::Char('f'),
            ]
            .map(key_event),
        )
        .await;
        assert_eq!(requests.len(), 4, "{output}");
        assert!(
            requests[3].contains(r#"<ObjectFilter ObjectID="7"/>"#),
            "{requests:?}"
        );
    }

    #[tokio::test]
    async fn startup_filter_applies_to_first_load_count_and_editor() {
        let args = <crate::Args as clap::Parser>::try_parse_from([
            "termnav",
            "tui",
            "ACCOUNT",
            "link",
            "--id",
            "42",
            "--collection-id",
            "items-01",
            "-f",
            "C_1 LIKE Obj%",
            "--case-sensitive",
            "C_1",
            "--extra-filter",
            "C_2 IS NOT NULL",
        ])
        .unwrap();
        let Some(crate::Mode::Tui {
            view_short_name,
            filters,
            reference,
            ..
        }) = args.mode
        else {
            panic!("expected TUI mode");
        };
        let startup = InitialView {
            name: view_short_name.as_deref().unwrap(),
            filters: &filters,
            reference: reference.filter(),
        };
        let views = reference_views_with_default();
        let (_, output, requests) = record_navigation_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                "not XML",
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                r#"<Response><CountCancelable Value="1"/></Response>"#,
                REFERENCE_TARGET_ROWS,
            ],
            [
                refresh_event(),
                key_event(KeyCode::Char('n')),
                key_event(KeyCode::Esc),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Home),
                key_event(KeyCode::Char('e')),
                key_event(KeyCode::Char('\'')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('У')),
            ],
            false,
            Some(startup),
        )
        .await;
        assert_eq!(requests.len(), 7, "{output}");
        assert!(
            requests[5].contains("ViewDataCountGetCancelable"),
            "{requests:?}"
        );
        for index in [2, 4, 5, 6] {
            let request = &requests[index];
            assert!(
                request.contains(r#"<ObjectFilter ObjectID="42"/>"#),
                "{request}"
            );
            assert!(
                request.contains(r#"<CollectionFilter CollectionID="items-01"/>"#),
                "{request}"
            );
            assert!(
                request.contains(r#"<UserFilter ExtraFilter="C_2 IS NOT NULL"><AND><SimpleFilter ColumnName="C_1" Operator="LIKE" Value="Obj%"/></AND></UserFilter>"#),
                "{request}"
            );
        }
        let condition = if cfg!(windows) {
            "'C_1 LIKE e''Obj%'"
        } else {
            "'C_1 LIKE e'\\''Obj%'"
        };
        for mode in ["tui", "view"] {
            let command = format!(
                "termnav {mode} ACCOUNT LINK --id 42 --collection-id items-01 -f {condition} --case-sensitive C_1 --extra-filter='C_2 IS NOT NULL'"
            );
            assert!(output.contains(&command), "{output}");
        }
    }

    #[tokio::test]
    async fn startup_extra_filter_applies_without_column_conditions() {
        let args = <crate::Args as clap::Parser>::try_parse_from([
            "termnav",
            "tui",
            "ACCOUNT",
            "LINK",
            "--extra-filter",
            "C_1 < 5",
        ])
        .unwrap();
        let Some(crate::Mode::Tui { filters, .. }) = args.mode else {
            panic!("expected TUI mode");
        };
        let views = reference_views_with_default();
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#" Qual="""#, "");
        let (_, output, requests) = record_navigation_requests(
            [
                views.as_str(),
                columns.as_str(),
                REFERENCE_TARGET_ROWS,
                r#"<Response><CountCancelable Value="1"/></Response>"#,
            ],
            [key_event(KeyCode::Char('n'))],
            false,
            Some(InitialView {
                name: "LINK",
                filters: &filters,
                reference: None,
            }),
        )
        .await;
        assert_eq!(requests.len(), 4, "{output}");
        assert!(requests[2].contains(r#"Hint="""#));
        assert!(
            output.starts_with("┌ Записи │ LINK │ Связанный объект "),
            "{output}"
        );
        assert!(output.contains(" · Фильтр активен"), "{output}");
        assert!(
            !output
                .chars()
                .take(240)
                .collect::<String>()
                .contains("Фильтр активен"),
            "{output}"
        );
        assert!(!requests[3].contains("Hint="));
        for request in &requests[2..] {
            assert!(
                request.contains(r#"<UserFilter ExtraFilter="C_1 &lt; 5"/>"#),
                "{request}"
            );
        }
    }

    #[tokio::test]
    async fn failed_apply_keeps_sql_text_available_for_correction() {
        let views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                "not XML",
                REFERENCE_TARGET_ROWS,
            ],
            [
                KeyCode::Enter,
                KeyCode::Char('f'),
                KeyCode::Tab,
                KeyCode::Char('1'),
                KeyCode::Esc,
                KeyCode::Char('f'),
                KeyCode::Char('f'),
                KeyCode::Tab,
                KeyCode::End,
                KeyCode::Char('='),
                KeyCode::Char('1'),
                KeyCode::Esc,
                KeyCode::Char('f'),
            ]
            .map(key_event),
        )
        .await;
        assert_eq!(requests.len(), 5, "{output}");
        assert!(
            requests[4].contains(r#"ExtraFilter="1=1""#),
            "{}",
            requests[4]
        );
    }

    #[tokio::test]
    async fn filter_panels_keep_multiline_text_until_applied_or_reset() {
        let views = reference_views_with_default().replace("<View ", r#"<View Hints="VIEW_ROWS" "#);
        let (_, output, requests) = open_views_recording_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                REFERENCE_TARGET_ROWS,
            ],
            [key_event(KeyCode::Char('f')), key_event(KeyCode::Tab)]
                .into_iter()
                .chain([Event::Paste("1\r\n\t=1".into())])
                .chain(
                    [
                        KeyCode::End,
                        KeyCode::Enter,
                        KeyCode::Char(' '),
                        KeyCode::Tab,
                        KeyCode::End,
                        KeyCode::Char('f'),
                        KeyCode::BackTab,
                        KeyCode::BackTab,
                        KeyCode::Char('f'),
                        KeyCode::Char('f'),
                        KeyCode::Char('c'),
                        KeyCode::Char('f'),
                    ]
                    .map(key_event),
                ),
        )
        .await;
        assert_eq!(requests.len(), 4, "{output}");
        assert!(
            requests[2].contains(r#"ExtraFilter="1&#10;&#9;=1&#10; ""#),
            "{}",
            requests[2]
        );
        assert!(requests[2].contains(r#"Hint="VIEW_ROWSf""#));
        assert!(!requests[3].contains("ExtraFilter="));
        assert!(requests[3].contains(r#"Hint="VIEW_ROWS""#));
    }

    #[tokio::test]
    async fn record_filter_uses_the_selected_visible_cell_and_applies_to_count() {
        let rows = REFERENCE_SOURCE[2].replace("Link text", "a_B%");
        let keys = [
            key_event(KeyCode::Down),
            key_event(KeyCode::Tab),
            key_event(KeyCode::Right),
            key_event(KeyCode::Tab),
            key_event(KeyCode::Char('А')),
            key_event(KeyCode::Char('А')),
            key_event(KeyCode::Char('n')),
        ];
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                &rows,
                "<Response><ViewData/></Response>",
                r#"<Response><CountCancelable Value="0"/></Response>"#,
            ],
            keys,
        )
        .await;
        assert_eq!(requests.len(), 5, "{output}");
        assert!(output.contains("Строк: 0 · "), "{output}");
        assert!(!output.contains("Строк: 0 · —"), "{output}");
        for request in &requests[3..] {
            assert!(request.contains(r#"<UserFilter><AND><CaseInsensitiveFilter ColumnName="C_2" Operator="=" Value="A_B%"/></AND></UserFilter>"#), "{request}");
        }
    }

    #[tokio::test]
    async fn view_list_filter_only_fetches_rows_after_apply() {
        let views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ],
            [
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Esc),
                key_event(KeyCode::Char('а')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('x')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('F')),
            ],
        )
        .await;
        assert_eq!(requests.len(), 4, "{output}");
        assert!(
            requests[1..3]
                .iter()
                .all(|request| request.contains("ViewColumnsGet"))
        );
        assert!(requests[3].contains("ViewDataGetCancelable"));
        assert!(output.contains("Строк: 1 · "), "{output}");
        assert!(!output.contains("Строк: 1 · —"), "{output}");
        assert!(
            requests[3].contains(
                r#"<CaseInsensitiveFilter ColumnName="C_1" Operator="LIKE" Value="X%"/>"#
            )
        );
    }

    #[tokio::test]
    async fn filter_grid_selects_an_operator_and_adds_an_alternative_with_enter() {
        let views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ],
            [
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Left),
                key_event(KeyCode::Left),
                key_event(KeyCode::Char(' ')),
                key_event(KeyCode::Right),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Home),
                key_event(KeyCode::Down),
                key_event(KeyCode::Up),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Right),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('h')),
                key_event(KeyCode::Char('H')),
                key_event(KeyCode::Char('р')),
                key_event(KeyCode::Char('Р')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Right),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('y')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('а')),
            ],
        )
        .await;
        assert_eq!(requests.len(), 3, "{output}");
        assert!(
            requests[2].contains(concat!(
                "<UserFilter><AND><OR>",
                "<SimpleFilter ColumnName=\"C_1\" Operator=\"LIKE\" Value=\"hHрР%\"/>",
                "<SimpleFilter ColumnName=\"C_1\" Operator=\"LIKE\" Value=\"y%\"/>",
                "</OR></AND></UserFilter>",
            )),
            "{requests:?}"
        );
    }

    #[tokio::test]
    async fn filter_help_closes_before_q_cancels_the_draft() {
        let views = reference_views_with_default();
        let (navigation, _, requests) = open_views_recording_requests(
            [views.as_str(), REFERENCE_TARGET_COLUMNS],
            [
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('h')),
                key_event(KeyCode::Char('q')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('X')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('q')),
                key_event(KeyCode::Esc),
            ],
        )
        .await;
        assert!(matches!(navigation, Ok(Navigation::Back)));
        assert_eq!(requests.len(), 2, "{requests:?}");
    }

    #[tokio::test]
    async fn rejected_first_filter_can_be_corrected_without_leaving_editor() {
        let views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                "not XML",
                REFERENCE_TARGET_ROWS,
            ],
            [
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('X')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Home),
                key_event(KeyCode::Delete),
                key_event(KeyCode::Char('Y')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
            ],
        )
        .await;
        assert_eq!(requests.len(), 4, "{output}");
        assert!(requests[2].contains(r#"Value="X%""#));
        assert!(requests[3].contains(r#"Value="Y%""#));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn refresh_rejects_a_changed_visible_column_mapping() {
        let changed = REFERENCE_SOURCE[1].replace(r#"IsInvisible="2""#, r#"IsInvisible="0""#);
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                REFERENCE_SOURCE[2],
                changed.as_str(),
                REFERENCE_SOURCE[2],
            ],
            [
                key_event(KeyCode::Down),
                key_event(KeyCode::Tab),
                key_event(KeyCode::Right),
                key_event(KeyCode::Tab),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('f')),
                refresh_event(),
            ],
        )
        .await;
        assert_eq!(requests.len(), 5, "{output}");
        assert!(output.contains("Колонки изменились"), "{output}");
    }

    #[tokio::test]
    async fn system_filter_survives_changed_visible_column_mapping() {
        let changed = REFERENCE_TARGET_COLUMNS.replace(r#"IsInvisible="0""#, r#"IsInvisible="2""#);
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_TARGET_COLUMNS,
                "<Response><ViewData/></Response>",
                "<Response><ViewData/></Response>",
                &changed,
                "<Response><ViewData/></Response>",
                "<Response><ViewData/></Response>",
            ],
            [
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Down),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('7')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
                refresh_event(),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('f')),
            ],
        )
        .await;
        assert_eq!(requests.len(), 7, "{output}");
        for index in [3, 5, 6] {
            assert!(
                requests[index].contains(r#"<ObjectFilter ObjectID="7"/>"#),
                "{requests:?}"
            );
        }
    }

    #[tokio::test]
    async fn class_filter_opens_the_default_view_when_there_are_several() {
        let views = reference_views_with_default();
        let (navigation, output, requests) = record_navigation_requests(
            [views.as_str(), REFERENCE_TARGET_COLUMNS],
            [key_event(KeyCode::Esc)],
            true,
            None,
        )
        .await;
        assert!(matches!(navigation, Ok(Navigation::Back)), "{output}");
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests[1].contains("ViewColumnsGet"));
        assert!(requests[1].contains(r#"ViewID="43""#), "{requests:?}");
        assert!(
            output.starts_with("┏ Фильтр ┃ LINK ┃ Связанный объект "),
            "{output}"
        );
    }

    #[tokio::test]
    async fn class_filter_without_a_default_requires_exactly_one_view() {
        let multiple = reference_views_with_default();
        let multiple = multiple.replace(r#"IsDefault="1""#, r#"IsDefault="0""#);
        for views in ["<Response><Views/></Response>", multiple.as_str()] {
            let (navigation, _, requests) =
                record_navigation_requests([views], [], true, None).await;
            assert!(matches!(navigation, Ok(Navigation::Back)));
            assert_eq!(requests.len(), 1, "{requests:?}");
            assert!(requests[0].contains("ClassViewsGet"));
        }
        let (navigation, output, requests) = record_navigation_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
            ],
            [
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('X')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Esc),
            ],
            true,
            None,
        )
        .await;
        assert!(matches!(navigation, Ok(Navigation::Back)), "{output}");
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(requests[1].contains("ViewColumnsGet"));
        assert!(requests[2].contains(r#"ColumnName="C_1" Operator="LIKE" Value="X%""#));
    }

    #[tokio::test]
    async fn failed_filter_keeps_the_previous_filter_for_count() {
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                "<Response><ViewData/></Response>",
                "not XML",
                r#"<Response><CountCancelable Value="0"/></Response>"#,
            ],
            [
                key_event(KeyCode::Down),
                key_event(KeyCode::Tab),
                key_event(KeyCode::Right),
                key_event(KeyCode::Tab),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('c')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('X')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Char('n')),
            ],
        )
        .await;
        assert_eq!(requests.len(), 6, "{output}");
        assert!(
            requests[4].contains(r#"ColumnName="C_1" Operator="LIKE" Value="X%""#),
            "{requests:?}"
        );
        assert!(
            requests[5].contains(
                r#"<CaseInsensitiveFilter ColumnName="C_2" Operator="=" Value="LINK TEXT"/>"#
            ),
            "{requests:?}"
        );
        assert!(output.contains("Количество записей: 0"), "{output}");
    }

    #[tokio::test]
    async fn refresh_keeps_the_user_and_reference_filters() {
        let target_views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                REFERENCE_TARGET_ROWS,
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ],
            [
                key_event(KeyCode::Down),
                key_event(KeyCode::Tab),
                key_event(KeyCode::Right),
                key_event(KeyCode::Tab),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
                key_event(KeyCode::Left),
                key_event(KeyCode::Left),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('f')),
                refresh_event(),
            ],
        )
        .await;
        assert_eq!(requests.len(), 9, "{output}");
        for request in [&requests[6], &requests[8]] {
            assert!(
                request.contains(r#"<ObjectFilter ObjectID="123""#),
                "{request}"
            );
            assert!(
                request.contains(
                    r#"<SimpleFilter ColumnName="C_1" Operator="=" Value="Object found"/>"#
                ),
                "{request}"
            );
        }
    }

    #[tokio::test]
    async fn view_waits_for_rows_from_a_pending_job() {
        let (_, output, requests) = record_timed_navigation_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                r#"<Response><ViewData Job="17" NextPingTimeout="20"/></Response>"#,
                r#"<Response><ViewData Job="17" NextPingTimeout="100"/></Response>"#,
                REFERENCE_SOURCE[2],
            ],
            [],
            false,
            None,
        )
        .await;

        assert!(output.contains("Link text"), "{output}");
        assert_eq!(requests.len(), 5, "{requests:?}");
        for ((request, delay), millis) in requests[3..].iter().zip([20, 100]) {
            assert!(request.contains(r#"<ViewDataJobPing SessionID="sess" Job="17""#));
            assert!(*delay >= Duration::from_millis(millis), "{delay:?}");
        }
    }

    #[tokio::test]
    async fn record_count_waits_for_a_pending_job() {
        let (_, output, requests) = record_timed_navigation_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                r#"<Response><CountCancelable Job="23" NextPingTimeout="20"/></Response>"#,
                r#"<Response><CountCancelable Job="23" NextPingTimeout="100"/></Response>"#,
                r#"<Response><CountCancelable Value="0"/></Response>"#,
            ],
            [key_event(KeyCode::Char('n'))],
            false,
            None,
        )
        .await;

        assert!(output.contains("Количество записей: 0"), "{output}");
        assert_eq!(requests.len(), 6, "{requests:?}");
        for ((request, delay), millis) in requests[4..].iter().zip([20, 100]) {
            assert!(request.contains(r#"<ViewDataCountJobPing SessionID="sess" Job="23""#));
            assert!(*delay >= Duration::from_millis(millis), "{delay:?}");
        }
    }

    #[tokio::test]
    async fn loading_cancel_deletes_the_active_rows_job() {
        for cancel in ['q', 'Q', 'й', 'Й']
            .map(KeyCode::Char)
            .into_iter()
            .chain([KeyCode::Esc])
        {
            let (navigation, _, requests) = record_navigation_with_loading_input(
                [
                    REFERENCE_SOURCE[0],
                    REFERENCE_SOURCE[1],
                    r#"<Response><ViewData Job="17" NextPingTimeout="0"/></Response>"#,
                    r#"<Response><ViewData Job="18" NextPingTimeout="0"/></Response>"#,
                    r#"<Response><ViewData Job="18" NextPingTimeout="250"/></Response>"#,
                    "<Response><Done/></Response>",
                ],
                [],
                false,
                None,
                Some((
                    r#"ViewDataJobPing SessionID="sess" Job="18""#,
                    vec![key_event(cancel), key_event(KeyCode::Enter)],
                )),
            )
            .await;

            assert!(matches!(navigation, Ok(Navigation::Back)));
            assert!(
                requests[5]
                    .0
                    .contains(r#"<ViewDataJobDelete SessionID="sess" Job="18""#)
            );
        }
    }

    #[tokio::test]
    async fn loading_exit_deletes_the_active_count_job() {
        for key in ['c', 'd'] {
            let quit = Event::Key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL));
            let (navigation, _, requests) = record_navigation_with_loading_input(
                [
                    REFERENCE_SOURCE[0],
                    REFERENCE_SOURCE[1],
                    REFERENCE_SOURCE[2],
                    r#"<Response><CountCancelable Job="23" NextPingTimeout="0"/></Response>"#,
                    r#"<Response><CountCancelable Job="23" NextPingTimeout="250"/></Response>"#,
                    "<Response><Done/></Response>",
                ],
                [key_event(KeyCode::Char('n'))],
                false,
                None,
                Some((
                    "ViewDataCountJobPing",
                    vec![quit, key_event(KeyCode::Char('q'))],
                )),
            )
            .await;

            assert!(matches!(navigation, Err(error) if error.kind() == io::ErrorKind::Interrupted));
            assert!(
                requests[5]
                    .0
                    .contains(r#"<ViewDataJobDelete SessionID="sess" Job="23""#)
            );
        }
    }

    #[tokio::test]
    async fn loading_dismissed_confirmation_keeps_the_count_running() {
        let (_, output, requests) = record_navigation_with_loading_input(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                r#"<Response><CountCancelable Job="23" NextPingTimeout="0"/></Response>"#,
                r#"<Response><CountCancelable Job="23" NextPingTimeout="150"/></Response>"#,
                r#"<Response><CountCancelable Value="7"/></Response>"#,
            ],
            [key_event(KeyCode::Char('n'))],
            false,
            None,
            Some((
                "ViewDataCountJobPing",
                vec![key_event(KeyCode::Esc), key_event(KeyCode::Esc)],
            )),
        )
        .await;

        assert!(output.contains("Количество записей: 7"), "{output}");
        assert!(requests[5].0.contains("ViewDataCountJobPing"));
    }

    #[tokio::test]
    async fn loading_keeps_the_exit_confirmation_after_the_request_finishes() {
        let client = Client::new("http://127.0.0.1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        let quit = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let requested_exit = Cell::new(false);
        let request_completed = Cell::new(false);
        let mut read_event = |_| {
            if !requested_exit.replace(true) {
                Ok(Some(quit.clone()))
            } else if request_completed.get() {
                Ok(Some(key_event(KeyCode::Char('q'))))
            } else {
                Ok(None)
            }
        };
        let request = async {
            while !requested_exit.get() {
                tokio::task::yield_now().await;
            }
            request_completed.set(true);
        };
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            loading::run(
                &mut terminal,
                &session,
                "Загрузка записей",
                &mut read_event,
                request,
            ),
        )
        .await
        .unwrap();

        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted));
    }

    #[tokio::test]
    async fn loading_polls_the_request_while_the_debug_channel_is_open() {
        let client = Client::new("http://127.0.0.1:1/").unwrap();
        let pipes = pipe::Pipes::start(&client, "sess", "test", Duration::from_secs(1));
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: Some(&pipes),
            interactive: false,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        let opened_debug = Cell::new(false);
        let completed = Cell::new(false);
        let request = std::future::poll_fn(|_| {
            if opened_debug.get() {
                completed.set(true);
                std::task::Poll::Ready(42)
            } else {
                std::task::Poll::Pending
            }
        });
        let mut read_event = |timeout| {
            if !opened_debug.replace(true) {
                Ok(Some(key_event(KeyCode::Char('d'))))
            } else if timeout == Some(Duration::ZERO) {
                Ok(None)
            } else {
                assert!(completed.get(), "the debug viewer stalled the request");
                Ok(Some(key_event(KeyCode::Esc)))
            }
        };
        let result = loading::run(
            &mut terminal,
            &session,
            "Загрузка",
            &mut read_event,
            request,
        )
        .await
        .unwrap();
        assert!(matches!(result, loading::Outcome::Completed(42)));
        pipes.stop().await;
    }

    #[tokio::test]
    async fn deleting_a_cancelled_job_handles_palette_keys_on_its_own_screen() {
        let client = Client::new("http://127.0.0.1:1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: Cell::new(Some(23)),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        let mut keys = [
            Some(key_event(KeyCode::Esc)),
            Some(key_event(KeyCode::Enter)),
            Some(key_event(KeyCode::Char('p'))),
            None,
            Some(key_event(KeyCode::Esc)),
        ]
        .into_iter();

        let result = loading::run(
            &mut terminal,
            &session,
            "Загрузка",
            &mut |_| Ok(keys.next().flatten()),
            std::future::pending::<()>(),
        )
        .await
        .unwrap();

        assert!(matches!(result, loading::Outcome::Cancelled));
        assert_eq!(
            keys.len(),
            0,
            "palette keys should not reach the next screen"
        );
    }

    #[tokio::test]
    async fn loading_waits_for_an_open_palette_after_the_request_finishes() {
        let client = Client::new("http://127.0.0.1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        let request_completed = Cell::new(false);
        let request = async {
            request_completed.set(true);
            42
        };
        let mut keys = [
            Some(key_event(KeyCode::Char('p'))),
            None,
            Some(key_event(KeyCode::Esc)),
        ]
        .into_iter();
        let mut read_event = |_| {
            Ok(request_completed
                .get()
                .then(|| keys.next())
                .flatten()
                .flatten())
        };

        let result = loading::run(
            &mut terminal,
            &session,
            "Загрузка",
            &mut read_event,
            request,
        )
        .await
        .unwrap();

        assert!(matches!(result, loading::Outcome::Completed(42)));
        assert_eq!(keys.len(), 0, "the palette should consume Escape");
    }

    #[tokio::test]
    async fn loading_checks_queued_keys_before_leaving_a_finished_request() {
        let client = Client::new("http://127.0.0.1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        let request_completed = Cell::new(false);
        let request = async { request_completed.set(true) };
        let mut keys = [key_event(KeyCode::Char('q')), key_event(KeyCode::Enter)].into_iter();
        let mut read_event = |_| Ok(request_completed.get().then(|| keys.next()).flatten());

        let result = loading::run(
            &mut terminal,
            &session,
            "Загрузка записей",
            &mut read_event,
            request,
        )
        .await
        .unwrap();

        assert!(matches!(result, Outcome::Cancelled));
    }

    #[tokio::test]
    async fn loading_cancel_deletes_the_job_after_a_ping_error() {
        let (navigation, _, requests) = record_navigation_with_loading_input(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                r#"<Response><ViewData Job="17" NextPingTimeout="0"/></Response>"#,
                "<Response><Done/></Response>",
                "<Response><Done/></Response>",
            ],
            [],
            false,
            None,
            Some((
                "ViewDataJobPing",
                vec![key_event(KeyCode::Esc), key_event(KeyCode::Enter)],
            )),
        )
        .await;

        assert!(requests.iter().any(|(request, _)| {
            request.contains(r#"<ViewDataJobDelete SessionID="sess" Job="17""#)
        }));
        assert!(matches!(navigation, Ok(Navigation::Back)));
    }

    #[tokio::test]
    async fn loading_failed_delete_keeps_existing_records_visible() {
        let (_, output, requests) = record_navigation_with_loading_input(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                r#"<Response><CountCancelable Job="23" NextPingTimeout="0"/></Response>"#,
                r#"<Response><CountCancelable Job="23" NextPingTimeout="250"/></Response>"#,
                "<Response><ViewData/></Response>",
            ],
            [key_event(KeyCode::Char('n'))],
            false,
            None,
            Some((
                "ViewDataCountJobPing",
                vec![key_event(KeyCode::Esc), key_event(KeyCode::Enter)],
            )),
        )
        .await;

        assert!(
            requests[5]
                .0
                .contains(r#"<ViewDataJobDelete SessionID="sess" Job="23""#)
        );
        assert!(output.contains("Link text"), "{output}");
        assert!(
            output.contains("Не удалось удалить серверное задание 23"),
            "{output}"
        );
    }

    #[tokio::test]
    async fn column_statistics_use_only_marked_rows_without_a_server_request() {
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#"Base="STRING""#, r#"Base="NUMBER""#);
        let rows = concat!(
            "<Response><ViewData>",
            r#"<Row><RowItem ColumnName="C_1" Value="1,25"/></Row>"#,
            r#"<Row><RowItem ColumnName="C_1" Value="-2.50"/></Row>"#,
            r#"<Row><RowItem ColumnName="C_1" Value=""/></Row>"#,
            r#"<Row><RowItem ColumnName="C_1" Value="1__2"/></Row>"#,
            r#"<Row><RowItem ColumnName="C_1" Value="900"/></Row>"#,
            "</ViewData></Response>",
        );
        let (_, output, requests) = open_views_recording_requests(
            [REFERENCE_SOURCE[0], columns.as_str(), rows],
            [
                KeyCode::Char(' '),
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Char(' '),
                KeyCode::Down,
                KeyCode::Char('Е'),
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 3);
        assert!(
            output.starts_with("┏ Статистика по колонке ┃ SOURCE ┃ Источник "),
            "{output}"
        );
        assert!(
            output.contains("Среднее Минимум Максимум Сумма Количество"),
            "{output}"
        );
        assert!(
            output.lines().any(|line| {
                line.split_whitespace()
                    .collect::<Vec<_>>()
                    .windows(5)
                    .any(|cells| cells == ["-0.63", "-2.50", "1.25", "-1.25", "2"])
            }),
            "{output}"
        );
    }

    #[tokio::test]
    async fn column_statistics_reject_nonnumeric_columns_without_a_server_request() {
        let (_, output, requests) =
            open_views_recording_requests(REFERENCE_SOURCE, [key_event(KeyCode::Char('t'))]).await;

        assert_eq!(requests.len(), 3);
        assert!(
            output.contains("Статистика доступна только для числовых колонок"),
            "{output}"
        );
    }

    #[tokio::test]
    async fn column_statistics_palette_uses_the_focused_column_with_applied_filters() {
        let args = <crate::Args as clap::Parser>::try_parse_from([
            "termnav",
            "tui",
            "ACCOUNT",
            "SOURCE",
            "--id",
            "42",
            "--collection-id",
            "items-01",
            "-f",
            "C_2 >= 2",
        ])
        .unwrap();
        let Some(crate::Mode::Tui {
            filters, reference, ..
        }) = args.mode
        else {
            panic!("expected TUI mode");
        };
        let startup = InitialView {
            name: "SOURCE",
            filters: &filters,
            reference: reference.filter(),
        };
        let columns = REFERENCE_SOURCE[1].replace(
            r#"Qual="" Alias="" Base="STRING""#,
            r#"Qual="" Alias="" Base="NUMBER""#,
        );
        let rows = concat!(
            "<Response><ViewData>",
            r#"<Row><RowItem ColumnName="CLASS_ID" Value="OTHER"/></Row>"#,
            r#"<Row><RowItem ColumnName="CLASS_ID" Value="CHILD"/></Row>"#,
            "</ViewData></Response>",
        );
        let (_, output, requests) = record_navigation_requests(
            [
                REFERENCE_SOURCE[0],
                columns.as_str(),
                rows,
                r#"<Response><StatisticsOnColumnCancelable Job="17" NextPingTimeout="1"/></Response>"#,
                r#"<Response><StatisticsOnColumnCancelable Average="4.125" Minimum="2" Maximum="8" Sum="16.5" Count="4"/></Response>"#,
            ],
            [
                key_event(KeyCode::Down),
                key_event(KeyCode::Right),
                key_event(KeyCode::Char('p')),
                Event::Paste("статистика по колонке".into()),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Enter),
            ],
            false,
            Some(startup),
        )
        .await;

        assert_eq!(requests.len(), 5, "{output}");
        let request = &requests[3];
        assert!(
            request.contains("<ViewDataStatisticsOnColumnGetCancelable "),
            "{request}"
        );
        assert!(
            request.contains(r#"ColumnName="C_2" Precision="2" ClassID="ACCOUNT""#),
            "{request}"
        );
        assert!(
            request.contains(r#"<ClassFilter><ClassInfo ClassID="CHILD"/></ClassFilter>"#),
            "{request}"
        );
        assert!(
            request.contains(r#"<ObjectFilter ObjectID="42"/>"#),
            "{request}"
        );
        assert!(
            request.contains(r#"<CollectionFilter CollectionID="items-01"/>"#),
            "{request}"
        );
        assert!(request.contains("<UserFilter>"), "{request}");
        assert!(
            requests[4].contains(r#"<ViewDataStatisticsOnColumnJobPing SessionID="sess" Job="17""#)
        );
        assert!(output.contains("4.125"), "{output}");
        assert!(output.matches("Среднее").count() >= 2, "{output}");
    }

    #[tokio::test]
    async fn column_statistics_cancel_deletes_a_job_registered_after_confirmation() {
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#"Base="STRING""#, r#"Base="NUMBER""#);
        let rows = r#"<Response><ViewData><Row><RowItem ColumnName="CLASS_ID" Value="ACCOUNT"/></Row></ViewData></Response>"#;
        let (_, _, requests) = record_navigation_with_delayed_loading_response(
            [
                REFERENCE_SOURCE[0],
                columns.as_str(),
                rows,
                r#"<Response><StatisticsOnColumnCancelable Job="17" NextPingTimeout="10000"/></Response>"#,
                "<Response><Done/></Response>",
            ],
            [key_event(KeyCode::Char('t'))],
            false,
            None,
            Some((
                "ViewDataStatisticsOnColumnGetCancelable",
                vec![key_event(KeyCode::Esc), key_event(KeyCode::Enter)],
            )),
            true,
        )
        .await;

        assert_eq!(requests.len(), 5);
        assert!(
            requests[4]
                .0
                .contains(r#"<ViewDataJobDelete SessionID="sess" Job="17""#)
        );
    }

    #[tokio::test]
    async fn column_sums_display_totals_with_two_decimal_places_and_the_record_count() {
        let columns = REFERENCE_SOURCE[1]
            .replace(r#"Base="STRING""#, r#"Base="NUMBER""#)
            .replace(r#"Name="Text""#, r#"Name="Остаток""#)
            .replace(r#"Name="Link""#, r#"Name="Сумма договора""#);
        let rows = r#"<Response><ViewData><Row><RowItem ColumnName="CLASS_ID" Value="ACCOUNT"/></Row></ViewData></Response>"#;
        let totals = r#"<Response><ViewData><Row><RowItem ColumnName="CNT" Value="128143"/><RowItem ColumnName="SU1" Value="27982037796.41"/><RowItem ColumnName="SU0" Value="6363659842.73"/></Row></ViewData></Response>"#;
        let (_, output, requests) = open_views_recording_requests(
            [REFERENCE_SOURCE[0], columns.as_str(), rows, totals],
            [
                KeyCode::Tab,
                KeyCode::Char(' '),
                KeyCode::Right,
                KeyCode::Char('g'),
            ]
            .map(key_event),
        )
        .await;

        assert!(
            requests[3].contains(
                r#"<SumColumns><SumColumn NameInView="C_1" NameInSelect="SU0" Precision="2"/><SumColumn NameInView="C_2" NameInSelect="SU1" Precision="2"/></SumColumns>"#
            ),
            "{requests:?}"
        );
        assert!(output.contains("Сумма договора Число записей"), "{output}");
        assert!(
            output.contains("6363659842.73 27982037796.41 128143"),
            "{output}"
        );
    }

    #[tokio::test]
    async fn column_sums_send_visible_columns_in_mark_order_and_poll_the_job() {
        let columns = concat!(
            "<Response><Columns>",
            r#"<Column Name="Link" Position="9" IsInvisible="0" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Hidden" Position="1" IsInvisible="2" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Amount" Position="3" IsInvisible="0" Width="12" Align="1" Qual="" Alias="" Base="NUMBER" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Group" Position="15" IsInvisible="0" Width="12" Align="1" Qual="" Alias="" Base="STRING" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            r#"<Column Name="Tax" Position="20" IsInvisible="0" Width="12" Align="1" Qual="" Alias="" Base="NUMBER" IsSizeable="1" AbilityPerformOperation="false"/>"#,
            "</Columns></Response>",
        );
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                columns,
                concat!(
                    "<Response><ViewData>",
                    r#"<Row><RowItem ColumnName="CLASS_ID" Value="ACCOUNT"/></Row>"#,
                    r#"<Row><RowItem ColumnName="CLASS_ID" Value="CHILD"/></Row>"#,
                    "</ViewData></Response>",
                ),
                r#"<Response><ViewData Job="17" NextPingTimeout="1"/></Response>"#,
                concat!(
                    "<Response><ViewData>",
                    r#"<Row><RowItem ColumnName="SU1" Value="123.45"/><RowItem ColumnName="G1" Value="Region"/><RowItem ColumnName="G0" Value="City"/><RowItem ColumnName="SU0" Value="9.99"/></Row>"#,
                    r#"<Row><RowItem ColumnName="Число записей" Value="42"/><RowItem ColumnName="G0" Value="Village"/></Row>"#,
                    "</ViewData></Response>",
                ),
            ],
            [
                KeyCode::Down,
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Right,
                KeyCode::Right,
                KeyCode::Char(' '),
                KeyCode::Left,
                KeyCode::Left,
                KeyCode::Left,
                KeyCode::Char(' '),
                KeyCode::Char('П'),
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 5, "{output}");
        let request = &requests[3];
        assert!(
            request.contains("<ViewDataSumColumnsGetCancelable"),
            "{request}"
        );
        assert!(
            request.contains(
                r#"<SumColumns><SumColumn NameInView="C_4" NameInSelect="SU0" Precision="2"/><SumColumn NameInView="C_1" NameInSelect="SU1" Precision="2"/></SumColumns>"#
            ),
            "{request}"
        );
        assert!(request.contains(r#"<GroupColumns><GroupColumn NameInView="C_3" NameInSelect="G0"/><GroupColumn NameInView="C_2" NameInSelect="G1"/></GroupColumns>"#), "{request}");
        assert!(request.contains(r#" GroupBy="C_3, C_2""#), "{request}");
        assert!(
            request.contains(r#"<ClassFilter><ClassInfo ClassID="CHILD"/></ClassFilter>"#),
            "{request}"
        );
        assert!(requests[4].contains(r#"<ViewDataJobPing SessionID="sess" Job="17""#));
        assert!(
            output.starts_with("┏ Подсчёт суммы по колонкам ┃ SOURCE ┃ Источник "),
            "{output}"
        );
        assert!(output.contains("9.99 City    Region 123.45"), "{output}");
        assert!(output.contains("Число записей"), "{output}");
        assert!(output.contains("Village               42"), "{output}");
    }

    #[tokio::test]
    async fn column_sums_palette_uses_focused_column_with_applied_filters_and_local_search() {
        let args = <crate::Args as clap::Parser>::try_parse_from([
            "termnav",
            "tui",
            "ACCOUNT",
            "LINK",
            "--id",
            "42",
            "--collection-id",
            "items-01",
            "-f",
            "C_1 LIKE Obj%",
        ])
        .unwrap();
        let Some(crate::Mode::Tui {
            filters, reference, ..
        }) = args.mode
        else {
            panic!("expected TUI mode");
        };
        let startup = InitialView {
            name: "LINK",
            filters: &filters,
            reference: reference.filter(),
        };
        let views = reference_views_with_default();
        let (_, output, requests) = record_navigation_requests(
            [
                views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                r#"<Response><ViewData><Row><RowItem ColumnName="CLASS_ID" Value="LINKED_ACCOUNT"/><RowItem ColumnName="C_1" Value="Object found"/></Row></ViewData></Response>"#,
                concat!(
                    "<Response><ViewData>",
                    r#"<Row><RowItem ColumnName="G0" Value="First result"/></Row>"#,
                    r#"<Row><RowItem ColumnName="G0" Value="A long description with Other result"/></Row>"#,
                    "</ViewData></Response>",
                ),
            ],
            [
                key_event(KeyCode::Char('p')),
                Event::Paste("суммы".into()),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Char('/')),
                key_event(KeyCode::Char('o')),
                key_event(KeyCode::Char('t')),
                key_event(KeyCode::Enter),
                key_event(KeyCode::Enter),
            ],
            false,
            Some(startup),
        )
        .await;

        assert_eq!(requests.len(), 4, "{output}");
        let request = &requests[3];
        assert!(
            request.contains("<ViewDataSumColumnsGetCancelable"),
            "{request}"
        );
        assert!(
            request.contains(
                r#"<GroupColumns><GroupColumn NameInView="C_1" NameInSelect="G0"/></GroupColumns>"#
            ),
            "{request}"
        );
        assert!(request.contains(r#" GroupBy="C_1""#), "{request}");
        assert!(
            request.contains(r#"<ClassFilter><ClassInfo ClassID="LINKED_ACCOUNT"/></ClassFilter>"#),
            "{request}"
        );
        assert!(!request.contains("<SumColumns"), "{request}");
        assert!(
            request.contains(r#"<ObjectFilter ObjectID="42"/>"#),
            "{request}"
        );
        assert!(
            request.contains(r#"<CollectionFilter CollectionID="items-01"/>"#),
            "{request}"
        );
        assert!(
            request.contains(
                r#"<CaseInsensitiveFilter ColumnName="C_1" Operator="LIKE" Value="OBJ%""#
            ),
            "{request}"
        );
        assert!(
            output.contains("A long description with Other result"),
            "{output}"
        );
        assert!(!output.contains("First result"), "{output}");
        assert!(output.contains("┏ Value "), "{output}");
    }

    #[tokio::test]
    async fn column_sums_are_blocked_when_a_failed_refresh_leaves_stale_columns() {
        let changed_columns = REFERENCE_TARGET_COLUMNS.replace(r#"Name="Value""#, r#"Name="New""#);
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                changed_columns.as_str(),
                "not XML",
                "<Response><ViewData/></Response>",
            ],
            [KeyCode::Char('r'), KeyCode::Char('g')].map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 5, "{requests:?}");
        assert!(
            output.contains("Колонки изменились · обновите таблицу записей"),
            "{output}"
        );
    }

    #[tokio::test]
    async fn column_sums_report_the_job_error_when_cleanup_also_fails() {
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_TARGET_COLUMNS,
                r#"<Response><ViewData><Row><RowItem ColumnName="CLASS_ID" Value="ACCOUNT"/><RowItem ColumnName="C_1" Value="Object found"/></Row></ViewData></Response>"#,
                r#"<Response><ViewData Job="17" NextPingTimeout="1"/></Response>"#,
                r#"<Response><Error Text="SUM_READ_ERROR"><ServerErrorInfo Text=""/></Error></Response>"#,
                r#"<Response><Error Text="JOB_DELETE_ERROR"><ServerErrorInfo Text=""/></Error></Response>"#,
            ],
            [KeyCode::Char('g')].map(key_event),
        )
        .await;

        assert!(requests[5].contains(r#"<ViewDataJobDelete SessionID="sess" Job="17""#));
        assert!(output.contains("SUM_READ_ERROR"), "{output}");
        assert!(output.contains("JOB_DELETE_ERROR"), "{output}");
    }

    #[tokio::test]
    async fn record_count_uses_the_view_filter() {
        let count = KeyCode::Char('n');
        let empty_rows = "<Response><ViewData/></Response>";
        let zero = r#"<Response><CountCancelable Value="0"/></Response>"#;
        for (ch, modifiers) in [
            ('n', KeyModifiers::NONE),
            ('N', KeyModifiers::NONE),
            ('N', KeyModifiers::SHIFT),
            ('n', KeyModifiers::SHIFT),
            ('т', KeyModifiers::NONE),
            ('Т', KeyModifiers::NONE),
            ('Т', KeyModifiers::SHIFT),
            ('т', KeyModifiers::SHIFT),
        ] {
            let (_, output, requests) = open_views_recording_requests(
                [REFERENCE_SOURCE[0], REFERENCE_SOURCE[1], empty_rows, zero],
                [Event::Key(KeyEvent::new(KeyCode::Char(ch), modifiers))],
            )
            .await;

            assert_eq!(
                requests.len(),
                4,
                "{ch} with {modifiers:?} should send a count request"
            );
            assert!(requests[3].contains("ViewDataCountGetCancelable"));
            assert!(requests[3].contains(r#"SessionID="sess""#));
            assert!(requests[3].contains(r#"ClassID="ACCOUNT""#));
            assert!(requests[3].contains(r#"ViewShortName="SOURCE""#));
            assert!(!requests[3].contains("Filter"));
            assert!(!requests[3].contains("RowsLimit"));
            assert!(output.contains("Количество записей: 0"), "{output}");
        }

        let target_views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let collection_columns =
            REFERENCE_SOURCE[1].replacen(r#"Base="STRING""#, r#"Base="COLLECTION""#, 1);
        let collection_rows = REFERENCE_SOURCE[2].replace("00123", "items-123");
        for (columns, rows, filter, other_filter) in [
            (
                REFERENCE_SOURCE[1],
                REFERENCE_SOURCE[2],
                r#"<ObjectFilter ObjectID="123""#,
                "CollectionFilter",
            ),
            (
                collection_columns.as_str(),
                collection_rows.as_str(),
                r#"<CollectionFilter CollectionID="items-123""#,
                "ObjectFilter",
            ),
        ] {
            let (_, output, requests) = open_views_recording_requests(
                [
                    REFERENCE_SOURCE[0],
                    columns,
                    rows,
                    target_views.as_str(),
                    REFERENCE_TARGET_COLUMNS,
                    REFERENCE_TARGET_ROWS,
                    r#"<Response><CountCancelable Value="123"/></Response>"#,
                ],
                [
                    KeyCode::Down,
                    KeyCode::Tab,
                    KeyCode::Right,
                    KeyCode::Tab,
                    KeyCode::Enter,
                    count,
                ]
                .map(key_event),
            )
            .await;

            assert_eq!(requests.len(), 7, "{output}");
            assert!(requests[6].contains("ViewDataCountGetCancelable"));
            for request in [&requests[5], &requests[6]] {
                assert!(request.contains(r#"ClassID="TARGET""#));
                assert!(request.contains(r#"ViewShortName="LINK""#));
                assert!(request.contains(filter));
                assert!(!request.contains(other_filter));
            }
            assert!(!requests[6].contains("RowsLimit"));
            assert!(output.contains("Количество записей: 123"), "{output}");
        }
    }

    #[tokio::test]
    async fn record_count_closes_without_following_or_losing_the_selected_reference() {
        let target_views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let count = KeyCode::Char('n');
        for close in [count, KeyCode::Char('т'), KeyCode::Enter, KeyCode::Esc] {
            let release = |code| {
                Event::Key(KeyEvent::new_with_kind(
                    code,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                ))
            };
            let mut key_repeats = help::KeyRepeats::default();
            let (_, output, requests) = open_views_recording_requests(
                REFERENCE_SOURCE.into_iter().chain([
                    r#"<Response><CountCancelable Value="123"/></Response>"#,
                    target_views.as_str(),
                    REFERENCE_TARGET_COLUMNS,
                    REFERENCE_TARGET_ROWS,
                ]),
                [
                    key_event(KeyCode::Down),
                    key_event(KeyCode::Tab),
                    release(KeyCode::Tab),
                    key_event(KeyCode::Right),
                    key_event(KeyCode::Tab),
                    key_event(count),
                    key_event(count),
                    release(count),
                    key_event(close),
                    release(close),
                    key_event(KeyCode::Enter),
                ]
                .map(|event| key_repeats.normalize(event)),
            )
            .await;

            assert_eq!(requests.len(), 7, "{output}");
            assert!(requests[6].contains(r#"<ObjectFilter ObjectID="123""#));
            assert!(output.contains("Object found"), "{output}");
            assert!(!output.contains("┏ Value"), "{output}");
        }
    }

    #[tokio::test]
    async fn record_count_displays_a_request_error() {
        for response in [
            "<Response><ViewData/></Response>",
            "<Response><CountCancelable/></Response>",
            r#"<Response><CountCancelable Job="23"/></Response>"#,
            r#"<Response><CountCancelable Job="23" NextPingTimeout="-1"/></Response>"#,
        ] {
            let (_, output, requests) = open_views_recording_requests(
                REFERENCE_SOURCE.into_iter().chain([response]),
                [key_event(KeyCode::Char('n'))],
            )
            .await;

            assert_eq!(requests.len(), 4, "{output}");
            assert!(
                output.contains("Не удалось подсчитать записи представления"),
                "{output}"
            );
        }
    }

    #[tokio::test]
    async fn enter_toggles_the_record_value_popup_for_an_unusable_reference() {
        let enter = KeyCode::Enter;
        let events = [
            key_event(KeyCode::Tab),
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Tab,
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            key_event(KeyCode::Right),
            key_event(KeyCode::Tab),
            key_event(enter),
            key_event(enter),
            Event::Key(KeyEvent::new_with_kind(
                enter,
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            key_event(enter),
        ];

        for (event_count, popup_visible) in [(6, true), (8, false)] {
            let mut key_repeats = help::KeyRepeats::default();
            let (_, output, requests) = open_views_recording_requests(
                REFERENCE_SOURCE,
                events
                    .iter()
                    .take(event_count)
                    .cloned()
                    .map(|event| key_repeats.normalize(event)),
            )
            .await;

            assert_eq!(requests.len(), 3, "{output}");
            assert_eq!(output.contains("┏ Link ━"), popup_visible, "{output}");
        }
    }

    const LOB_ROWS: &str = r#"<Response><ViewData><Row><RowItem ColumnName="ID" Value="86753"/><RowItem ColumnName="CLASS_ID" Value="ACTUAL_CLASS"/><RowItem ColumnName="REF1" Value="1234"/><RowItem ColumnName="C_1" Value="Placeholder"/></Row></ViewData></Response>"#;

    fn lob_columns(kind: &str) -> String {
        format!(
            r#"<Response><Columns><Column Name="Attachment" Position="1" IsInvisible="0" TargetClassID="{kind}" Width="12" Align="1" Qual="CONTENT" Alias="C_CONTENT" Base="OLE" IsSizeable="1" AbilityPerformOperation="false"/></Columns></Response>"#
        )
    }

    #[tokio::test]
    async fn lob_actions_are_offered_before_loading() {
        let columns = lob_columns("BLOB");
        let (_, output, requests) = open_views_recording_requests(
            [REFERENCE_SOURCE[0], &columns, LOB_ROWS],
            [KeyCode::Enter, KeyCode::Right, KeyCode::Enter].map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 3);
        assert!(output.contains("CONTENT.blob"), "{output}");
    }

    #[tokio::test]
    async fn lob_preview_loads_the_selected_field_as_text() {
        for (kind, response, expected) in [
            (
                "CLOB",
                r#"<Response><CLOB CLOBContent="CLOB text&#10;second line"/></Response>"#,
                "CLOB text",
            ),
            (
                "BLOB",
                r#"<Response><BLOB BLOBContent="QkxPQiB0ZXh0/w=="/></Response>"#,
                "BLOB text�",
            ),
        ] {
            let columns = lob_columns(kind);
            let (_, output, requests) = open_views_recording_requests(
                [REFERENCE_SOURCE[0], &columns, LOB_ROWS, response],
                [KeyCode::Enter, KeyCode::Enter].map(key_event),
            )
            .await;

            assert!(output.contains("┏ Attachment ━"), "{output}");
            assert!(output.contains(expected), "{output}");
            assert!(requests[3].contains(&format!("<{kind}Load ")));
            assert!(requests[3].contains(r#"ObjectID="86753""#));
            assert!(requests[3].contains(r#"ClassID="ACTUAL_CLASS""#));
            assert!(requests[3].contains(r#"Qualificator="CONTENT""#));
        }
    }

    #[tokio::test]
    async fn lob_download_writes_the_original_content_at_an_edited_path() {
        let temp = tempfile::tempdir().unwrap();
        for (kind, response, expected) in [
            (
                "BLOB",
                r#"<Response><BLOB BLOBContent="AP8NCg=="/></Response>"#,
                &b"\0\xff\r\n"[..],
            ),
            (
                "CLOB",
                r#"<Response><CLOB CLOBContent="Текст&#10;строка"/></Response>"#,
                "Текст\nстрока".as_bytes(),
            ),
        ] {
            let columns = lob_columns(kind);
            let path = temp.path().join(format!("файл@{kind}.dat"));
            let input = [KeyCode::Enter, KeyCode::Right, KeyCode::Enter]
                .map(key_event)
                .into_iter()
                .chain([Event::Key(KeyEvent::new(
                    KeyCode::Char('u'),
                    KeyModifiers::CONTROL,
                ))])
                .chain(path.to_str().unwrap().chars().map(|ch| {
                    if cfg!(windows) && ch == '@' {
                        Event::Key(KeyEvent::new(
                            KeyCode::Char(ch),
                            KeyModifiers::CONTROL | KeyModifiers::ALT,
                        ))
                    } else {
                        key_event(KeyCode::Char(ch))
                    }
                }))
                .chain([key_event(KeyCode::Enter)]);
            let (_, output, _) = open_views_recording_requests(
                [REFERENCE_SOURCE[0], &columns, LOB_ROWS, response],
                input,
            )
            .await;

            assert_eq!(
                std::fs::read(&path).unwrap_or_else(|e| panic!("{e}: {output}")),
                expected
            );
        }
    }

    #[tokio::test]
    async fn collection_reference_opens_a_sole_view_with_the_original_id() {
        let columns = REFERENCE_SOURCE[1].replacen(r#"Base="STRING""#, r#"Base="COLLECTION""#, 1);
        let rows = REFERENCE_SOURCE[2].replace("invalid", "   ");
        let target_views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                columns.as_str(),
                rows.as_str(),
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ],
            [
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Enter,
                KeyCode::Esc,
                KeyCode::Down,
                KeyCode::Enter,
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 6, "{output}");
        assert!(!requests[2].contains("CollectionFilter"));
        assert!(requests[3].contains(r#"ClassID="TARGET""#));
        assert!(requests[5].contains(r#"ClassID="TARGET""#));
        assert!(requests[5].contains(r#"ViewShortName="LINK""#));
        assert!(
            requests[5].contains(r#"<CollectionFilter CollectionID="00123"/>"#),
            "{}",
            requests[5]
        );
        assert!(!requests[5].contains("ObjectFilter"));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn collection_reference_opens_the_default_view_and_preserves_navigation() {
        let columns = REFERENCE_SOURCE[1].replacen(r#"Base="STRING""#, r#"Base="COLLECTION""#, 1);
        let rows = REFERENCE_SOURCE[2].replace("00123", "items-123");
        let target_views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                columns.as_str(),
                rows.as_str(),
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ],
            [
                KeyCode::Down,
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Enter,
            ]
            .map(key_event)
            .into_iter()
            .chain([refresh_event()])
            .chain([KeyCode::Esc, KeyCode::Enter].map(key_event)),
        )
        .await;

        assert_eq!(requests.len(), 11, "{output}");
        for request in [&requests[5], &requests[7], &requests[10]] {
            assert!(request.contains(r#"ClassID="TARGET""#));
            assert!(request.contains(r#"ViewShortName="LINK""#));
            assert!(request.contains(r#"<CollectionFilter CollectionID="items-123"/>"#));
            assert!(!request.contains("ObjectFilter"));
        }
        assert_eq!(requests[8], requests[3]);
        assert!(output.contains("Связанный объект"), "{output}");
    }

    const BACKWARD_SOURCE_ROWS: &str = r#"<Response><ViewData><Row><RowItem ColumnName="ID" Value="77"/><RowItem ColumnName="CLASS_ID" Value="CHILD"/><RowItem ColumnName="C_1" Value="Selected"/></Row></ViewData></Response>"#;
    const BACKWARD_REFERENCES: &str = r#"<Response><BackwardReferences><BackwardReference ClassID="TARGET" ClassName="Счета" Qual="OWNER" QualName="Владелец"/></BackwardReferences></Response>"#;

    #[tokio::test]
    async fn backward_references_show_the_api_response_without_loading_views() {
        let source_rows = REFERENCE_SOURCE[2].replace(
            r#"<Row><RowItem ColumnName="REF1""#,
            r#"<Row><RowItem ColumnName="ID" Value="77"/><RowItem ColumnName="CLASS_ID" Value="CHILD"/><RowItem ColumnName="REF1""#,
        );
        for (letter, modifiers) in [
            ('b', KeyModifiers::NONE),
            ('B', KeyModifiers::SHIFT),
            ('и', KeyModifiers::NONE),
            ('И', KeyModifiers::SHIFT),
        ] {
            let (_, output, requests) =
                open_views_recording_requests(
                    [
                        REFERENCE_SOURCE[0],
                        REFERENCE_SOURCE[1],
                        &source_rows,
                        BACKWARD_REFERENCES,
                        "<Response><Views/></Response>",
                    ],
                    [key_event(KeyCode::Down)].into_iter().chain([Event::Key(
                        event::KeyEvent::new(KeyCode::Char(letter), modifiers),
                    )]),
                )
                .await;

            assert_eq!(requests.len(), 4, "{letter}: {requests:?}");
            assert!(requests[3].contains("ObjectBackwardReferencesGet"));
            assert!(requests[3].contains(r#"ObjectID="77""#));
            assert!(requests[3].contains(r#"ClassID="CHILD""#));
            assert!(
                output.starts_with("┏ Обратные ссылки ┃ SOURCE ┃ Источник "),
                "{output}"
            );
            assert!(output.contains("Счета"), "{output}");
            assert!(output.contains("Владелец"), "{output}");
            for header in [
                "Короткое имя типа",
                "Полное имя типа",
                "Короткое имя реквизита",
                "Полное имя реквизита",
            ] {
                assert!(output.contains(header), "{header}: {output}");
            }
        }
    }

    #[tokio::test]
    async fn backward_references_open_the_only_view_on_enter() {
        let views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#"Qual="""#, r#"Qual="OWNER""#);
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                BACKWARD_SOURCE_ROWS,
                BACKWARD_REFERENCES,
                &views,
                &columns,
                REFERENCE_TARGET_ROWS,
            ],
            [KeyCode::Char('b'), KeyCode::Enter].map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 7, "{requests:?}");
        assert!(requests[4].contains(r#"ClassViewsGet SessionID="sess" ClassID="TARGET""#));
        assert!(requests[6].contains(r#"ReferencingObjectID="77""#));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn backward_references_open_the_matching_reference_after_search() {
        let references = concat!(
            "<Response><BackwardReferences>",
            r#"<BackwardReference ClassID="OTHER" ClassName="Other" Qual="UNRELATED" QualName="Unrelated"/>"#,
            r#"<BackwardReference ClassID="TARGET" ClassName="Счета" Qual="OWNER" QualName="Владелец"/>"#,
            "</BackwardReferences></Response>",
        );
        let views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#"Qual="""#, r#"Qual="OWNER""#);
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                BACKWARD_SOURCE_ROWS,
                references,
                &views,
                &columns,
                REFERENCE_TARGET_ROWS,
            ],
            [
                KeyCode::Char('b'),
                KeyCode::Char('/'),
                KeyCode::Char('w'),
                KeyCode::Enter,
                KeyCode::Enter,
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 7, "{requests:?}");
        assert!(requests[4].contains(r#"ClassID="TARGET""#), "{requests:?}");
        assert!(requests[6].contains(r#"ReferencingObjectID="77""#));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn backward_references_filter_shortcuts_open_the_editor_for_the_only_view() {
        let views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#"Qual="""#, r#"Qual="OWNER""#);
        for (letter, modifiers) in [
            ('f', KeyModifiers::NONE),
            ('F', KeyModifiers::SHIFT),
            ('а', KeyModifiers::NONE),
            ('А', KeyModifiers::SHIFT),
        ] {
            let (_, output, requests) = open_views_recording_requests(
                [
                    REFERENCE_SOURCE[0],
                    REFERENCE_SOURCE[1],
                    BACKWARD_SOURCE_ROWS,
                    BACKWARD_REFERENCES,
                    &views,
                    &columns,
                    REFERENCE_TARGET_ROWS,
                ],
                [
                    key_event(KeyCode::Char('b')),
                    Event::Key(event::KeyEvent::new(KeyCode::Char(letter), modifiers)),
                ],
            )
            .await;

            assert_eq!(requests.len(), 6, "{letter}: {requests:?}");
            assert!(requests[5].contains("ViewColumnsGet"));
            assert!(output.contains("Тип сравнения"), "{letter}: {output}");
        }
    }

    #[tokio::test]
    async fn backward_references_keep_the_reference_when_applying_a_filter_to_the_chosen_view() {
        let views = reference_views_with_default();
        let columns = REFERENCE_TARGET_COLUMNS.replace(r#"Qual="""#, r#"Qual="OWNER""#);
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                BACKWARD_SOURCE_ROWS,
                BACKWARD_REFERENCES,
                &views,
                &columns,
                REFERENCE_TARGET_ROWS,
            ],
            [
                KeyCode::Char('b'),
                KeyCode::Char('f'),
                KeyCode::Up,
                KeyCode::Enter,
                KeyCode::Char('f'),
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 7, "{requests:?}");
        assert!(requests[6].contains(r#"ViewShortName="OTHER""#));
        assert!(requests[6].contains(r#"ReferencingObjectID="77""#));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn backward_references_use_the_chosen_view_for_rows_refresh_and_count() {
        let views = reference_views_with_default();
        let columns = REFERENCE_SOURCE[1].replacen(r#"Qual="""#, r#"Qual="OWNER""#, 1);
        let (_, _, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                BACKWARD_SOURCE_ROWS,
                BACKWARD_REFERENCES,
                &views,
                &columns,
                REFERENCE_TARGET_ROWS,
                r#"<Response><CountCancelable Value="1"/></Response>"#,
                &columns,
                REFERENCE_TARGET_ROWS,
            ],
            [
                KeyCode::Char('b'),
                KeyCode::Enter,
                KeyCode::Up,
                KeyCode::Enter,
                KeyCode::Char('n'),
                KeyCode::Esc,
            ]
            .map(key_event)
            .into_iter()
            .chain([refresh_event()]),
        )
        .await;

        assert_eq!(requests.len(), 10, "{requests:?}");
        for request in [&requests[6], &requests[7], &requests[9]] {
            assert!(request.contains(r#"ViewShortName="OTHER""#), "{request}");
            assert!(
                request.contains(
                    r#"<ReferencingFilter ReferencingObjectID="77"><ReferencingColumn Name="REF2"/>"#
                ),
                "{request}"
            );
        }
        assert!(requests[7].contains("ViewDataCountGetCancelable"));
    }

    #[tokio::test]
    async fn backward_references_do_not_open_unfiltered_rows_when_the_column_is_missing() {
        let views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                BACKWARD_SOURCE_ROWS,
                BACKWARD_REFERENCES,
                &views,
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ],
            [KeyCode::Char('b'), KeyCode::Enter, KeyCode::Enter].map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 6, "{requests:?}");
        assert!(output.contains("OWNER"), "{output}");
    }

    #[tokio::test]
    async fn backward_references_show_an_empty_table_for_an_unreferenced_object() {
        let source_rows = r#"<Response><ViewData><Row><RowItem ColumnName="ID" Value="77"/><RowItem ColumnName="CLASS_ID" Value="CHILD"/><RowItem ColumnName="C_1" Value="Selected"/></Row></ViewData></Response>"#;
        let (_, output, requests) = open_views_recording_requests(
            [
                REFERENCE_SOURCE[0],
                REFERENCE_SOURCE[1],
                source_rows,
                "<Response><BackwardReferences/></Response>",
            ],
            [KeyCode::Char('b'), KeyCode::Enter].map(key_event),
        )
        .await;

        assert!(output.contains("Нет ссылающихся объектов"), "{output}");
        assert_eq!(requests.len(), 4);
    }

    #[tokio::test]
    async fn reference_opens_a_sole_view_with_the_selected_object() {
        let target_views = format!("<Response><Views>{REFERENCE_TARGET_VIEW}</Views></Response>");
        let (_, output, requests) = open_views_recording_requests(
            REFERENCE_SOURCE.into_iter().chain([
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ]),
            [
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Enter,
                KeyCode::Char('q'),
                KeyCode::Down,
                KeyCode::Tab,
                KeyCode::Left,
                KeyCode::Tab,
                KeyCode::Enter,
                KeyCode::Esc,
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Char('I'),
                KeyCode::Enter,
                KeyCode::Esc,
                KeyCode::Enter,
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 6, "{output}");
        assert!(!requests[2].contains("ObjectFilter"));
        assert!(requests[3].contains(r#"ClassID="TARGET""#));
        assert!(requests[5].contains(r#"ClassID="TARGET""#));
        assert!(requests[5].contains(r#"ViewShortName="LINK""#));
        assert!(requests[5].contains(r#"<ObjectFilter ObjectID="123""#));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn reference_opens_the_default_view_after_retrying_the_view_list() {
        let target_views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            REFERENCE_SOURCE.into_iter().chain([
                "<Response><ViewData/></Response>",
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ]),
            [
                KeyCode::Down,
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Enter,
            ]
            .map(key_event)
            .into_iter()
            .chain([refresh_event()]),
        )
        .await;

        assert_eq!(requests.len(), 7, "{output}");
        assert!(requests[6].contains(r#"ViewShortName="LINK""#));
        assert!(requests[6].contains(r#"<ObjectFilter ObjectID="123""#));
        assert!(output.contains("Object found"), "{output}");
    }

    #[tokio::test]
    async fn reference_uses_the_picker_when_no_view_is_default() {
        let target_views = format!(
            "<Response><Views>{REFERENCE_OTHER_VIEW}{REFERENCE_TARGET_VIEW}</Views></Response>"
        );
        let (_, output, requests) = open_views_recording_requests(
            REFERENCE_SOURCE.into_iter().chain([
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
                target_views.as_str(),
            ]),
            [
                KeyCode::Down,
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::Enter,
            ]
            .map(key_event)
            .into_iter()
            .chain([refresh_event()])
            .chain([KeyCode::Esc, KeyCode::Esc, KeyCode::Enter].map(key_event)),
        )
        .await;

        assert_eq!(requests.len(), 9, "{output}");
        for request in [&requests[5], &requests[7]] {
            assert!(request.contains(r#"ClassID="TARGET""#));
            assert!(request.contains(r#"ViewShortName="LINK""#));
            assert!(request.contains(r#"<ObjectFilter ObjectID="123""#));
        }
        assert_eq!(requests[8], requests[3]);
        assert!(output.contains("Связанный объект"), "{output}");
    }

    #[tokio::test]
    async fn reference_opens_the_default_view_on_enter() {
        let target_views = reference_views_with_default();
        let (_, output, requests) = open_views_recording_requests(
            REFERENCE_SOURCE.into_iter().chain([
                target_views.as_str(),
                REFERENCE_TARGET_COLUMNS,
                REFERENCE_TARGET_ROWS,
            ]),
            [
                KeyCode::Down,
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Enter,
            ]
            .map(key_event),
        )
        .await;

        assert_eq!(requests.len(), 6, "{output}");
        assert!(requests[5].contains(r#"ClassID="TARGET""#));
        assert!(requests[5].contains(r#"ViewShortName="LINK""#));
        assert!(requests[5].contains(r#"<ObjectFilter ObjectID="123""#));
        assert!(output.contains("Object found"), "{output}");
    }

    async fn open_views_with_keys<const N: usize, const K: usize>(
        responses: [&'static str; N],
        input: [KeyCode; K],
    ) -> (io::Result<Navigation>, String) {
        let (navigation, output, _) =
            open_views_recording_requests(responses, input.map(key_event)).await;
        (navigation, output)
    }

    async fn open_views_recording_requests<'a>(
        responses: impl IntoIterator<Item = &'a str>,
        input: impl IntoIterator<Item = Event>,
    ) -> (io::Result<Navigation>, String, Vec<String>) {
        record_navigation_requests(responses, input, false, None).await
    }

    async fn record_navigation_requests<'a>(
        responses: impl IntoIterator<Item = &'a str>,
        input: impl IntoIterator<Item = Event>,
        filter_from_class: bool,
        startup: Option<InitialView<'_>>,
    ) -> (io::Result<Navigation>, String, Vec<String>) {
        let (navigation, output, requests) =
            record_timed_navigation_requests(responses, input, filter_from_class, startup).await;
        (
            navigation,
            output,
            requests.into_iter().map(|(request, _)| request).collect(),
        )
    }

    async fn record_timed_navigation_requests<'a>(
        responses: impl IntoIterator<Item = &'a str>,
        input: impl IntoIterator<Item = Event>,
        filter_from_class: bool,
        startup: Option<InitialView<'_>>,
    ) -> (io::Result<Navigation>, String, Vec<(String, Duration)>) {
        record_navigation_with_loading_input(responses, input, filter_from_class, startup, None)
            .await
    }

    async fn record_navigation_with_loading_input<'a>(
        responses: impl IntoIterator<Item = &'a str>,
        input: impl IntoIterator<Item = Event>,
        filter_from_class: bool,
        startup: Option<InitialView<'_>>,
        loading_input: Option<(&str, Vec<Event>)>,
    ) -> (io::Result<Navigation>, String, Vec<(String, Duration)>) {
        record_navigation_with_delayed_loading_response(
            responses,
            input,
            filter_from_class,
            startup,
            loading_input,
            false,
        )
        .await
    }

    async fn record_navigation_with_delayed_loading_response<'a>(
        responses: impl IntoIterator<Item = &'a str>,
        input: impl IntoIterator<Item = Event>,
        filter_from_class: bool,
        startup: Option<InitialView<'_>>,
        loading_input: Option<(&str, Vec<Event>)>,
        delay_response: bool,
    ) -> (io::Result<Navigation>, String, Vec<(String, Duration)>) {
        use std::{
            io::{BufRead, BufReader, Read},
            net::{TcpListener, TcpStream},
            sync::mpsc,
            thread,
            time::Instant,
        };

        let (trigger, mut loading_keys) = match loading_input {
            Some((trigger, keys)) => (Some(trigger.to_owned()), keys.into_iter()),
            None => (None, Vec::new().into_iter()),
        };
        let (loading_ready, ready) = mpsc::channel();
        let (keys_sent, sent) = mpsc::channel();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = Client::new(format!("http://{address}/")).unwrap();
        let responses: Vec<_> = responses.into_iter().map(str::to_owned).collect();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            let mut response_started = Instant::now();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut content_length = 0;
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse().unwrap();
                    }
                }
                let mut request = vec![0; content_length];
                reader.read_exact(&mut request).unwrap();
                let request = String::from_utf8(request).unwrap();
                if trigger.as_ref().is_some_and(|tag| request.contains(tag)) {
                    let _ = loading_ready.send(());
                    if delay_response {
                        sent.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                }
                requests.push((request, response_started.elapsed()));
                response_started = Instant::now();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
            requests
        });
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: Cell::new(None),
            notice: RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(240, 8)).unwrap();
        let mut input = input.into_iter();

        let mut loading_started = false;
        let mut read_event = |timeout| {
            if timeout == Some(Duration::ZERO) {
                loading_started |= ready.try_recv().is_ok();
                let event = loading_started.then(|| loading_keys.next()).flatten();
                if delay_response && event.is_some() && loading_keys.len() == 0 {
                    let _ = keys_sent.send(());
                }
                return Ok(event);
            }
            input
                .next()
                .map(Some)
                .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
        };
        let navigation = if filter_from_class {
            filter_class(
                &mut terminal,
                &session,
                "ACCOUNT",
                &mut None,
                &mut read_event,
            )
            .await
        } else {
            show_views(
                &mut terminal,
                &session,
                "ACCOUNT",
                Some("Банковские счета"),
                startup,
                None,
                &mut read_event,
            )
            .await
        };

        // Unblock accept if navigation ended before sending all expected requests.
        drop(TcpStream::connect(address));
        (navigation, terminal_text(&terminal), server.join().unwrap())
    }

    #[test]
    fn classes_show_connection_at_the_right_edge_of_the_footer() {
        let connection = "operator · https://bank.example/2mca/";
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut list = List::classes(&[]);
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            connection,
            keys_then_refresh([]),
        )
        .unwrap();

        let output = terminal_text(&terminal);
        let footer = output.chars().skip(80 * 7).collect::<String>();
        let heading: String = output.chars().skip(80).take(80).collect();
        assert!(heading.ends_with(" Строк: 0 · — мс ┓"), "{heading:?}");
        let mut label = format!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
        if !build::TUI_SHORT_COMMIT.is_empty() {
            label.push_str(&format!(" ({})", build::TUI_SHORT_COMMIT));
        }
        assert!(footer.starts_with(&label), "{footer:?}");
        assert!(footer.ends_with(connection), "{footer:?}");
    }

    #[test]
    fn classes_keep_side_padding_and_start_content_below_the_title() {
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        let mut list = List::classes(&[]);
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([]),
        )
        .unwrap();

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 2)].symbol(), " ");
        assert_eq!(buffer[(2, 2)].symbol(), "Н", "{}", terminal_text(&terminal));
    }

    #[test]
    fn seven_column_class_list_still_shows_a_name() {
        let mut terminal = Terminal::new(TestBackend::new(7, 8)).unwrap();
        let data = class("TEST", "Unique name");
        let mut list = List::new(vec![&data]);
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([]),
        )
        .unwrap();

        let text = terminal_text(&terminal);
        assert!(text.contains('U'), "{text}");
    }

    #[test]
    fn narrow_records_footer_truncates_connection_without_overwriting_version() {
        let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Err("Ошибка загрузки"),
            records::Messages::default(),
            &mut records::Position::default(),
            "оператор · https://bank.example/2mca/",
            keys([KeyCode::Esc]),
        )
        .unwrap();

        let output = terminal_text(&terminal);
        let footer = output.chars().skip(20 * 3).collect::<String>();
        assert!(
            footer.starts_with(concat!(
                env!("CARGO_PKG_NAME"),
                " ",
                env!("CARGO_PKG_VERSION")
            )),
            "{footer:?}"
        );
        assert!(footer.ends_with('…'), "{footer:?}");
    }

    #[test]
    fn records_title_counts_rows_beyond_the_viewport() {
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        let mut data = ViewRecords {
            headers: vec!["Value".into()],
            rows: vec![],
            columns: vec![],
        };
        for row_count in [0, 1, 42] {
            data.rows.resize_with(row_count, || ViewRecord {
                cells: vec!["Value".into()],
                items: vec![],
            });
            records::browse(
                &mut terminal,
                ["DETAIL", "Детали"],
                Ok(&data),
                records::Messages::default(),
                &mut records::Position::default(),
                "оператор · https://bank.example/2mca/",
                keys([KeyCode::Esc]),
            )
            .unwrap();

            let heading: String = terminal_text(&terminal).chars().take(40).collect();
            assert!(
                heading.ends_with(&format!(" Строк: {row_count} · — мс ┓")),
                "{heading:?}"
            );
            assert!(!heading.contains('↑'), "{heading:?}");
        }
    }

    #[test]
    fn narrow_title_does_not_show_a_partial_row_count() {
        let mut terminal = Terminal::new(TestBackend::new(18, 3)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                let block = data_title(
                    menu_block(Borders::ALL, BorderType::Plain),
                    " X ".into(),
                    area.width,
                    12_345,
                    Some(Duration::from_millis(183)),
                );
                frame.render_widget(block, area);
            })
            .unwrap();
        let heading: String = terminal_text(&terminal).chars().take(18).collect();
        assert_eq!(heading, "┌ X ─ 12345 стр. ┐");
    }

    #[test]
    fn short_list_shows_the_error_above_the_footer() {
        let mut terminal = Terminal::new(TestBackend::new(40, 2)).unwrap();
        let mut list = List::classes(&[]);
        list.status = Some("Ошибка загрузки".into());
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([]),
        )
        .unwrap();
        let output = terminal_text(&terminal);
        assert!(output.starts_with("Ошибка загрузки"), "{output:?}");
    }

    #[test]
    fn four_row_list_keeps_a_cached_entry_visible_after_an_error() {
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        let entry = class("CACHED", "Cached entry");
        let mut list = List::new(vec![&entry]);
        list.status = Some("Ошибка загрузки".into());
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([]),
        )
        .unwrap();

        let output = terminal_text(&terminal);
        assert!(output.contains("Cached entry"), "{output}");
        assert!(output.contains("Ошибка загрузки"), "{output}");
    }

    #[test]
    fn short_records_show_the_error_above_the_footer() {
        let mut terminal = Terminal::new(TestBackend::new(40, 2)).unwrap();
        let data = ViewRecords::new(vec![], vec![]);
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages {
                status: Some("Ошибка фильтра"),
                elapsed: Some(Duration::from_millis(183)),
                ..Default::default()
            },
            &mut records::Position::default(),
            "",
            keys([KeyCode::Esc]),
        )
        .unwrap();
        let output = terminal_text(&terminal);
        assert!(output.starts_with("Ошибка фильтра"), "{output:?}");
        assert!(
            output
                .chars()
                .skip(40)
                .collect::<String>()
                .starts_with("termnav "),
            "{output:?}"
        );
    }

    #[test]
    fn classes_keep_connection_visible_in_a_one_line_terminal() {
        let connection = "operator · https://bank.example/2mca/";
        let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
        browse(
            &mut terminal,
            &mut List::classes(&[]),
            ListPage::Classes,
            connection,
            keys_then_refresh([]),
        )
        .unwrap();

        let output = terminal_text(&terminal);
        assert!(output.ends_with(connection), "{output:?}");
    }

    #[test]
    fn records_footer_remains_visible_in_a_one_line_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Err("Ошибка загрузки"),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            keys([KeyCode::Esc]),
        )
        .unwrap();

        let output = terminal_text(&terminal);
        assert!(output.starts_with("termnav "), "{output:?}");
    }

    #[test]
    fn startup_list_selects_only_a_unique_short_name() {
        let other = class("OTHER", "Прочее");
        let accounts = class("СЧЁТ", "Банковские счета");
        let mut classes = List::classes(&[&other, &accounts]);

        assert_eq!(
            classes.open_initial("сЧёТ").map(|row| row.id.as_str()),
            Some("СЧЁТ")
        );
        assert_eq!(classes.state.selected(), Some(1));
        assert!(classes.query.is_empty());

        let active = view("АКТИВНЫЕ", "Текущие записи");
        let mut views = List::new(vec![&active]);
        assert_eq!(
            views
                .open_initial("активные")
                .map(|row| row.short_name.as_str()),
            Some("АКТИВНЫЕ")
        );

        let duplicate = view("активные", "Архив");
        let mut views = List::new(vec![&active, &duplicate]);
        assert!(views.open_initial("АКТИВНЫЕ").is_none());
        assert_eq!(views.query, "АКТИВНЫЕ");
        assert_eq!(views.visible.len(), 2);

        let detail = view("DETAIL", "Активные записи");
        let mut views = List::new(vec![&detail]);
        assert!(views.open_initial("аКтИв").is_none());
        assert_eq!(views.query, "аКтИв");
        assert_eq!(views.visible.len(), 1);
        assert_eq!(views.visible[0].short_name, "DETAIL");
    }

    #[test]
    fn startup_filter_survives_refresh_after_a_load_error() {
        let mut empty = List::<View>::new(Vec::new());
        assert!(empty.open_initial("active").is_none());

        let active = view("ACTIVE", "Текущие записи");
        let other = view("OTHER", "Прочее");
        let mut refreshed = List::new(vec![&active, &other]);
        refreshed.restore(empty.position());

        assert_eq!(refreshed.query, "active");
        assert_eq!(refreshed.visible.len(), 1);
        assert_eq!(refreshed.visible[0].short_name, "ACTIVE");
    }

    #[test]
    fn refresh_shortcut_accepts_both_layouts_and_ignores_repeat() {
        for (ch, modifiers) in [
            ('r', KeyModifiers::NONE),
            ('к', KeyModifiers::NONE),
            ('R', KeyModifiers::NONE),
            ('К', KeyModifiers::NONE),
            ('R', KeyModifiers::SHIFT),
            ('К', KeyModifiers::SHIFT),
        ] {
            use event::KeyEvent;

            let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
            let mut list = List::classes(&[]);
            let mut input = [
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                KeyEvent::new_with_kind(KeyCode::Char(ch), modifiers, KeyEventKind::Repeat),
                KeyEvent::new(KeyCode::Char(ch), modifiers),
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            ]
            .into_iter();
            let action = browse(&mut terminal, &mut list, ListPage::Classes, "", |_| {
                Ok(input.next().map(Event::Key))
            })
            .unwrap();
            assert!(matches!(action, ListAction::Refresh), "{ch}");
            assert_eq!(input.len(), 1, "{ch}");
        }
    }

    #[test]
    fn refresh_shortcut_retries_from_a_records_error_screen() {
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut input = [refresh_event(), key_event(KeyCode::Esc)].into_iter();
        let action = records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Err("Ошибка загрузки"),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            |_| Ok(input.next()),
        )
        .unwrap();
        assert!(matches!(action, records::Action::Refresh));
        assert_eq!(input.len(), 1);
    }

    #[test]
    fn refresh_shortcut_held_while_closing_help_waits_for_a_new_press() {
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut list = List::<View>::new(Vec::new());
        let mut key_repeats = help::KeyRepeats::default();
        let refresh = key_event(KeyCode::Char('к'));
        let mut input = [
            key_event(KeyCode::Char('h')),
            refresh.clone(),
            key_event(KeyCode::Esc),
            refresh.clone(),
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('к'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            refresh,
            key_event(KeyCode::Char('q')),
        ]
        .into_iter();
        let action = browse(
            &mut terminal,
            &mut list,
            ListPage::Views {
                class_name: "CLIENT",
                class_full_name: None,
                empty_message: "У класса нет представлений",
            },
            "",
            |_| Ok(input.next().map(|event| key_repeats.normalize(event))),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Refresh));
        assert_eq!(input.len(), 1);
    }

    #[test]
    fn class_refresh_restores_selection_after_reordering_and_falls_back_if_group_disappears() {
        let mut rows = [
            class("A", "Клиент"),
            class("B", "Клиент"),
            class("C", "Гость"),
        ];
        rows[0].menu_caption = Some("Клиенты".into());
        rows[1].menu_caption = Some("Клиенты".into());
        rows[2].menu_caption = Some("Гости".into());
        let mut list = List::classes(&rows.each_ref());
        list.menu.as_mut().unwrap().select(Some(1));
        list.query = "клиент".into();
        list.refresh();
        list.state.select(Some(1));

        let mut refreshed = List::classes(&[&rows[2], &rows[1], &rows[0]]);
        refreshed.restore(list.position());
        assert_eq!(refreshed.query, "клиент");
        assert_eq!(refreshed.menu.as_ref().unwrap().selected, Some(2));
        assert_eq!(
            refreshed.visible[refreshed.state.selected().unwrap()].id,
            "B"
        );

        let replacement = class("D", "Клиент");
        let mut refreshed = List::classes(&[&rows[2], &replacement]);
        refreshed.restore(list.position());
        assert_eq!(refreshed.menu.as_ref().unwrap().selected, None);
        assert_eq!(
            refreshed.visible[refreshed.state.selected().unwrap()].id,
            "D"
        );
    }

    #[test]
    fn class_refresh_leaves_ungrouped_filter_when_the_last_ungrouped_class_disappears() {
        let mut grouped = class("GROUPED", "Клиент");
        grouped.menu_caption = Some("Клиенты".into());
        let ungrouped = class("UNGROUPED", "Гость");
        let mut list = List::classes(&[&grouped, &ungrouped]);
        list.menu.as_mut().unwrap().select(Some(0));
        list.refresh();

        let mut refreshed = List::classes(&[&grouped]);
        refreshed.restore(list.position());
        assert_eq!(
            refreshed.visible.first().map(|row| row.id.as_str()),
            Some("GROUPED")
        );
    }

    #[test]
    fn grid_emphasizes_the_focused_cell_more_than_its_row_and_column() {
        let mut terminal = Terminal::new(TestBackend::new(32, 3)).unwrap();
        let headers = ["Name", "Value"];
        let rows = [
            ["A".into(), "abcdefghijklmnopqrstuvwxyz".into()],
            ["B".into(), "short".into()],
        ];
        let mut grid = records::Grid::new(&headers, &rows, &records::Position::default());
        grid.move_selection(KeyCode::Right, rows.len());
        let column_x = 4 + COLUMN_SPACING;
        let mut scroll_target = None;
        for (step, symbol) in [(0, "a"), (1, "b")] {
            terminal
                .draw(|frame| {
                    scroll_target =
                        grid.render(frame, frame.area(), &headers, &rows, scroll_target, step);
                })
                .unwrap();

            let buffer = terminal.backend().buffer();
            let focused = &buffer[(column_x, 1)];
            assert_eq!(focused.symbol(), symbol, "scroll step {step}");
            assert_eq!(
                (focused.fg, focused.bg),
                (Color::White, Color::Indexed(238))
            );
            assert_eq!(
                focused.modifier,
                Modifier::BOLD | Modifier::UNDERLINED,
                "focused cell at scroll step {step}"
            );
            assert_eq!(buffer[(0, 1)].modifier, Modifier::BOLD, "selected row");
            assert_eq!(
                buffer[(column_x, 2)].modifier,
                Modifier::BOLD,
                "selected column"
            );
            assert_eq!(
                buffer[(0, 2)].modifier,
                Modifier::empty(),
                "unselected cell"
            );
        }
    }

    #[test]
    fn records_move_across_cells_in_row_mode() {
        use KeyCode::{Char, Down, Right};
        let data = selection_records(2);
        let (action, position, _) =
            browse_selection(&data, [Right, Down, Char('n')].map(key_event));

        assert!(matches!(action, records::Action::Count));
        assert_eq!((position.row, position.column), (1, 1));
    }

    #[test]
    fn records_caption_stays_visible_in_a_narrow_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&selection_records(1)),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            keys([KeyCode::Esc]),
        )
        .unwrap();
        assert!(terminal_text(&terminal).starts_with("┏ Записи"));
    }

    #[test]
    fn records_show_active_marking_in_a_short_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        let data = selection_records(1);
        let result = records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            finite_keys([KeyCode::Char(' ')]),
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
        let screen = terminal_text(&terminal);
        assert!(
            screen.contains("one") && screen.contains("Выделение включено"),
            "{screen}"
        );
    }

    #[test]
    fn records_extend_row_marks_until_second_space_press() {
        use KeyCode::{Char, Down, Right, Up};
        use KeyEventKind::{Release, Repeat};
        let data = selection_records(4);
        let (_, _, terminal) = browse_selection(
            &data,
            [
                key_event(Char(' ')),
                key_kind(Char(' '), Repeat),
                key_kind(Char(' '), Release),
                key_event(Down),
                key_kind(Down, Repeat),
                key_event(Up),
                key_event(Right),
                key_event(Char(' ')),
                key_event(Down),
                key_event(Down),
                key_event(Char('n')),
            ],
        );

        let buffer = terminal.backend().buffer();
        assert_eq!(
            [2, 3, 4, 5].map(|y| buffer[(2, y)].bg),
            [Color::Cyan, Color::Cyan, Color::Cyan, Color::Reset],
        );
    }

    #[test]
    fn records_extend_header_marks_in_visit_order() {
        use KeyCode::{Char, Left, Right, Tab};
        let data = selection_records(0);
        let (_, _, terminal) = browse_selection(
            &data,
            [
                key_event(Tab),
                key_event(Right),
                key_event(Char(' ')),
                key_kind(Char(' '), KeyEventKind::Release),
                key_event(Right),
                key_event(Right),
                key_event(Left),
                key_event(Left),
                key_event(Char(' ')),
                key_event(Char('n')),
            ],
        );

        let text = terminal_text(&terminal);
        for label in ["[1] Second", "[2] Third", "[3] First"] {
            assert!(text.contains(label), "{text}");
        }
    }

    #[test]
    fn records_two_space_presses_toggle_only_the_current_mark() {
        use KeyCode::{Char, Down};
        let data = selection_records(2);
        let space = Char(' ');
        for (presses, marked) in [(2, true), (4, false)] {
            let (_, _, terminal) = browse_selection(
                &data,
                std::iter::repeat_n(space, presses)
                    .chain([Down, Char('n')])
                    .map(key_event),
            );
            let buffer = terminal.backend().buffer();
            assert_eq!([2, 3].map(|y| is_export_marked(buffer, y)), [marked, false]);
        }
    }

    #[test]
    fn records_remove_visited_row_marks_until_second_space_press() {
        use KeyCode::{Char, Down, Up};
        let data = selection_records(4);
        let space = Char(' ');
        let (_, _, terminal) = browse_selection(
            &data,
            [
                space,
                Down,
                Down,
                Down,
                space,
                Up,
                space,
                Up,
                Up,
                Down,
                space,
                Down,
                Down,
                Char('n'),
            ]
            .map(key_event),
        );

        let buffer = terminal.backend().buffer();
        assert_eq!(
            [2, 3, 4, 5].map(|y| is_export_marked(buffer, y)),
            [false, false, false, true],
        );
    }

    #[test]
    fn records_remove_visited_header_marks_and_renumber_the_rest() {
        use KeyCode::{Char, Left, Right, Tab};
        let data = selection_records(0);
        let space = Char(' ');
        let (_, _, terminal) = browse_selection(
            &data,
            [
                Tab,
                space,
                Right,
                Right,
                space,
                Left,
                space,
                Left,
                space,
                Right,
                Right,
                Char('n'),
            ]
            .map(key_event),
        );

        let text = terminal_text(&terminal);
        assert!(
            text.contains("[1] Third") && !text.contains("[2]"),
            "{text}"
        );
    }

    #[test]
    fn records_stop_extending_marks_after_leaving_grid_input() {
        use KeyCode::{Char, Down, Esc, Tab};
        let data = selection_records(2);
        for interruption in [
            vec![Event::FocusLost],
            vec![key_event(Tab), key_event(Tab)],
            vec![key_event(Char('h')), key_event(Esc)],
            vec![
                key_event(Char('h')),
                key_kind(Char(' '), KeyEventKind::Release),
                key_event(Esc),
            ],
        ] {
            let (_, _, terminal) = browse_selection(
                &data,
                [key_event(Char(' '))]
                    .into_iter()
                    .chain(interruption)
                    .chain([Down, Char('n')].map(key_event)),
            );

            let buffer = terminal.backend().buffer();
            assert_eq!([2, 3].map(|y| is_export_marked(buffer, y)), [true, false]);
        }
    }

    #[test]
    fn records_clear_all_marks_before_going_back() {
        use KeyCode::{Char, Esc, Tab};
        let data = selection_records(1);
        for back in [Char('q'), Esc] {
            let mut events = [
                key_event(Char(' ')),
                key_kind(Char(' '), KeyEventKind::Release),
                key_event(Tab),
                key_event(Char(' ')),
                key_kind(Char(' '), KeyEventKind::Release),
                key_event(back),
                key_kind(back, KeyEventKind::Repeat),
                key_event(back),
            ]
            .into_iter();
            let (action, _, terminal) = browse_selection(&data, &mut events);

            assert!(matches!(action, records::Action::Back));
            assert_eq!(events.len(), 0, "left the table before the second press");
            assert!(!terminal_text(&terminal).contains("[1]"));
            assert_eq!(terminal.backend().buffer()[(0, 2)].bg, Color::Reset);
        }
    }

    #[test]
    fn records_search_stays_visible_without_a_query() {
        use KeyCode::{Char, Esc};
        let data = selection_records(1);

        for keys in [vec![Esc], vec![Char('/'), Char('x'), Esc, Esc]] {
            let (_, _, terminal) = browse_selection(&data, keys.into_iter().map(key_event));

            assert_eq!(terminal.backend().buffer()[(1, 8)].symbol(), "/");
        }
    }

    #[test]
    fn records_search_filters_visible_cells_and_preserves_source_row_identity() {
        use KeyCode::{Backspace, Char, Enter, Esc};

        let mut data = selection_records(2);
        data.rows[0].items = quick_xml::de::from_str::<as2mca_api::responses::Row>(
            r#"<Row><RowItem ColumnName="REF3" Value="ТЕСТ!"/></Row>"#,
        )
        .unwrap()
        .row_item;
        data.rows[1].cells[0] = "Selected record".into();
        data.rows[1].cells[2] = "Длинное значение за границей: Тест".into();

        let query = [Char('.'), Char('т'), Char('Е'), Char('с'), Char('т')];
        let (action, _, terminal) = browse_selection(
            &data,
            query
                .into_iter()
                .chain([Char('!'), Enter, Char('f')])
                .map(key_event),
        );
        assert!(matches!(action, records::Action::Filter { row: None, .. }));
        assert!(terminal_text(&terminal).contains("Ничего не найдено"));

        let (action, _, terminal) = browse_selection(
            &data,
            query
                .into_iter()
                .chain([Char('!'), Backspace, Enter, Char('f')])
                .map(key_event),
        );
        assert!(matches!(
            action,
            records::Action::Filter { row: Some(1), .. }
        ));
        let output = terminal_text(&terminal);
        assert!(output.contains("Selected record"), "{output}");
        assert!(!output.contains("three"), "{output}");

        let (_, _, terminal) = browse_selection(
            &data,
            query
                .into_iter()
                .chain([Enter, Esc, Char('f')])
                .map(key_event),
        );
        assert!(terminal_text(&terminal).contains("three"));
    }

    #[test]
    fn records_search_ignores_unicode_case_variants() {
        use KeyCode::{Char, Enter};
        let mut data = selection_records(2);
        data.rows[1].cells[2] = "ΟΣrК".into();

        let (action, _, _) = browse_selection(
            &data,
            [Char('/'), Char('Σ'), Char('r'), Char('К'), Enter, Char('f')].map(key_event),
        );

        assert!(matches!(
            action,
            records::Action::Filter { row: Some(1), .. }
        ));
    }

    #[test]
    fn records_search_cancel_without_typing_preserves_the_selected_row() {
        use KeyCode::{Char, Down, Esc};
        let data = selection_records(2);
        let (action, _, _) =
            browse_selection(&data, [Down, Char('/'), Esc, Char('f')].map(key_event));

        assert!(matches!(
            action,
            records::Action::Filter { row: Some(1), .. }
        ));
    }

    #[test]
    fn records_search_shows_no_matches_for_empty_tables() {
        use KeyCode::{Char, Enter};
        let mut no_columns = selection_records(0);
        no_columns.headers.clear();
        for data in [selection_records(0), no_columns] {
            let (_, _, terminal) = browse_selection(
                &data,
                [Char('/'), Char('x'), Enter, Char('f')].map(key_event),
            );

            assert!(terminal_text(&terminal).contains("Ничего не найдено"));
        }
    }

    #[test]
    fn records_do_not_mark_missing_rows() {
        use KeyCode::{Char, Down, Esc};
        let data = selection_records(0);
        let (action, _, _) = browse_selection(
            &data,
            [
                key_event(Char(' ')),
                key_event(Down),
                key_kind(Char(' '), KeyEventKind::Release),
                key_event(Esc),
            ],
        );

        assert!(matches!(action, records::Action::Back));
    }

    #[test]
    fn palette_runs_filter_on_the_selected_record() {
        use KeyCode::{Char, Down, Enter, Right};

        let records = selection_records(3);
        let (action, _, _) = browse_selection(
            &records,
            [Down, Right, Char('З')]
                .into_iter()
                .chain("фильтр по колонкам".chars().map(Char))
                .chain([Enter, Char('q')])
                .map(key_event),
        );
        assert!(matches!(
            action,
            records::Action::Filter {
                row: Some(1),
                column: 1
            }
        ));
    }

    fn selection_records(row_count: usize) -> ViewRecords {
        ViewRecords {
            columns: Vec::new(),
            headers: vec!["First".into(), "Second".into(), "Third".into()],
            rows: (0..row_count)
                .map(|_| record(vec!["one".into(), "two".into(), "three".into()]))
                .collect(),
        }
    }

    fn browse_selection(
        data: &ViewRecords,
        events: impl IntoIterator<Item = Event>,
    ) -> (
        records::Action<'_>,
        records::Position,
        Terminal<TestBackend>,
    ) {
        let mut terminal = Terminal::new(TestBackend::new(100, 11)).unwrap();
        let mut position = records::Position::default();
        let mut events = events.into_iter();
        let action = records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(data),
            records::Messages::default(),
            &mut position,
            "",
            |_| {
                events
                    .next()
                    .map(Some)
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            },
        )
        .unwrap();
        (action, position, terminal)
    }

    fn is_export_marked(buffer: &ratatui::buffer::Buffer, y: u16) -> bool {
        let cell = &buffer[(2, y)];
        cell.bg == Color::Cyan || cell.fg == Color::LightCyan
    }

    fn key_kind(code: KeyCode, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind))
    }

    #[test]
    fn records_keep_point_marks_and_number_columns_in_marking_order() {
        let data = ViewRecords {
            columns: Vec::new(),
            headers: vec!["First".into(), "Second".into()],
            rows: (0..3)
                .map(|_| record(vec!["left".into(), "right".into()]))
                .collect(),
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut position = records::Position::default();
        let mut browse = |position: &mut records::Position, buttons: &[KeyCode]| {
            records::browse(
                &mut terminal,
                ["DETAIL", "Детали"],
                Ok(&data),
                records::Messages::default(),
                position,
                "",
                finite_keys(buttons.iter().copied()),
            )
            .unwrap();
            let buffer = terminal.backend().buffer();
            (
                terminal_text(&terminal),
                [2, 3, 4].map(|y| is_export_marked(buffer, y)),
            )
        };
        use KeyCode::{Char, Down, Left, Right, Tab, Up};
        let (text, row_marks) = browse(
            &mut position,
            &[
                Right,
                Char(' '),
                Char(' '),
                Down,
                Down,
                Char(' '),
                Char(' '),
                Tab,
                Up,
                Char(' '),
                Char(' '),
                Left,
                Char(' '),
                Char(' '),
                Tab,
                Char('n'),
            ],
        );
        assert!(
            text.contains("[2] First") && text.contains("[1] Second"),
            "{text}"
        );
        assert_eq!(row_marks, [true, false, true]);

        let (text, row_marks) = browse(
            &mut position,
            &[Char(' '), Tab, Right, Char(' '), Tab, Char('n')],
        );
        assert!(
            text.contains("[1] First") && !text.contains("[1] Second"),
            "{text}"
        );
        assert_eq!(row_marks, [true, false, false]);

        position.records_replaced(true);
        let (text, row_marks) = browse(&mut position, &[Char('n')]);
        assert!(text.contains("[1] First"), "{text}");
        assert_eq!(row_marks, [false; 3]);

        position.records_replaced(false);
        let (text, _) = browse(&mut position, &[Char('n')]);
        assert!(!text.contains("[1] First"), "{text}");
    }

    #[test]
    fn records_refresh_clamps_the_position_to_the_new_table() {
        let mut terminal = Terminal::new(TestBackend::new(15, 5)).unwrap();
        let mut position = records::Position::default();
        let data = ViewRecords {
            columns: Vec::new(),
            headers: vec!["First".into(), "Middle".into(), "Last".into()],
            rows: (0..5)
                .map(|_| record(vec!["a".into(), "b".into(), "c".into()]))
                .collect(),
        };
        let mut input = [
            key_event(KeyCode::Tab),
            key_event(KeyCode::Right),
            key_event(KeyCode::Right),
            key_event(KeyCode::Tab),
            key_event(KeyCode::Down),
            key_event(KeyCode::Down),
            key_event(KeyCode::Down),
            refresh_event(),
        ]
        .into_iter();
        let action = records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages::default(),
            &mut position,
            "",
            |_| Ok(input.next()),
        )
        .unwrap();
        assert!(matches!(action, records::Action::Refresh));

        let refreshed = ViewRecords {
            columns: Vec::new(),
            headers: vec!["Current".into(), "Updated".into()],
            rows: vec![
                record(vec!["a-0".into(), "b-0".into()]),
                record(vec!["a-1".into(), "b-1".into()]),
            ],
        };
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&refreshed),
            records::Messages::default(),
            &mut position,
            "",
            keys([KeyCode::Esc]),
        )
        .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("Updated") && text.contains("b-1"), "{text}");
        let selected_cell = &terminal.backend().buffer()[(2, 2)];
        assert!(selected_cell.modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn class_menu_selects_groups_by_digit() {
        let mut classes = [
            class("FIRST", "Именованный"),
            class("UNCATEGORIZED", "Без группы"),
            class("BLANK", "Пустая группа"),
            class("SECOND", "Именованный"),
        ];
        classes[0].menu_caption = Some("&Кли&енты".into());
        classes[2].menu_caption = Some(" & ".into());
        classes[3].menu_caption = Some("Клиенты".into());
        let mut list = List::classes(&classes.each_ref());
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();

        for (input, expected) in [
            (vec![KeyCode::Enter], "FIRST"),
            (vec![KeyCode::Char('2'), KeyCode::Enter], "UNCATEGORIZED"),
            (vec![KeyCode::Down, KeyCode::Enter], "BLANK"),
            (
                vec![KeyCode::Char('3'), KeyCode::Down, KeyCode::Enter],
                "SECOND",
            ),
            (vec![KeyCode::Char('1'), KeyCode::Enter], "FIRST"),
        ] {
            let mut input = input.into_iter();
            let action = browse(&mut terminal, &mut list, ListPage::Classes, "", |_| {
                Ok(Some(Event::Key(event::KeyEvent::new(
                    input.next().ok_or(io::ErrorKind::UnexpectedEof)?,
                    KeyModifiers::NONE,
                ))))
            })
            .unwrap();
            assert!(
                matches!(action, ListAction::Open(row) if row.id == expected),
                "{expected}"
            );
        }
        let text = terminal_text(&terminal);
        let tabs = "│ 1 Все справочники │ 2 Справочники │ 3 Клиенты │";
        assert!(text.starts_with(tabs), "{text}");
        let buffer = terminal.backend().buffer();
        let border_color = buffer[(0, 1)].fg;
        for (column, symbol) in tabs.chars().enumerate() {
            if symbol == '│' {
                assert_eq!(buffer[(column as u16, 0)].fg, border_color);
            }
        }
        assert!(
            text.contains("┏ Список справочников ") && text.contains('┛'),
            "{text}"
        );
    }

    #[test]
    fn class_menu_moves_the_ninth_item_to_the_next_page_when_it_overflows() {
        let classes: Vec<_> = ('A'..='P')
            .map(|letter| {
                let mut row = class(&letter.to_string(), "Справочник");
                row.menu_caption = Some(letter.to_string());
                row
            })
            .collect();
        let classes: Vec<_> = classes.iter().collect();
        let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
        let mut exact_fit = List::classes(&classes[..7]);
        let action = browse(
            &mut terminal,
            &mut exact_fit,
            ListPage::Classes,
            "",
            keys([KeyCode::Char('9'), KeyCode::Enter]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "G"));

        let mut list = List::classes(&classes);
        for (input, expected) in [
            ([KeyCode::PageDown, KeyCode::PageUp], "8 F │ 9 →"),
            ([KeyCode::Char('9'), KeyCode::PageUp], "1 ← │ 2 G"),
            (
                [KeyCode::Char('9'), KeyCode::PageUp],
                "1 ← │ 2 N │ 3 O │ 4 P",
            ),
            ([KeyCode::Char('1'), KeyCode::PageUp], "1 ← │ 2 G"),
        ] {
            browse(
                &mut terminal,
                &mut list,
                ListPage::Classes,
                "",
                keys_then_refresh(input),
            )
            .unwrap();
            let text = terminal_text(&terminal);
            let menu: String = text.chars().take(100).collect();
            assert!(menu.contains(expected), "{menu}");
        }
        let action = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys([KeyCode::Char('2'), KeyCode::Enter]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "G"));
    }

    #[test]
    fn class_menu_pages_keep_the_search_active() {
        let mut classes: Vec<_> = (1..=11)
            .map(|index| {
                let mut row = class(&format!("DIFFERENT{index}"), "Прочее");
                row.menu_caption = Some(format!("Группа {index}"));
                row
            })
            .collect();
        for id in ["MATCH_OUTSIDE", "MATCH_INSIDE"] {
            let mut row = class(id, "Совпадение 1");
            row.menu_caption = Some(if id == "MATCH_OUTSIDE" {
                "Группа 1".into()
            } else {
                "Группа 11".into()
            });
            classes.push(row);
        }
        let mut list = List::classes(&classes.iter().collect::<Vec<_>>());
        let mut terminal = Terminal::new(TestBackend::new(124, 8)).unwrap();
        let initial = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys([
                KeyCode::Char('/'),
                KeyCode::Char('е'),
                KeyCode::Char(' '),
                KeyCode::Char('1'),
                KeyCode::Enter,
            ]),
        )
        .unwrap();
        assert!(matches!(initial, ListAction::Open(row) if row.id == "MATCH_OUTSIDE"));
        let action = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys([
                KeyCode::Char('9'),
                KeyCode::Char('6'),
                KeyCode::Char('1'),
                KeyCode::Enter,
            ]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "MATCH_INSIDE"));
        let text = terminal_text(&terminal);
        assert!(!text.contains("Поиск:") && text.contains("/е 1"), "{text}");

        list.query = "match".repeat(20);
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([]),
        )
        .unwrap();
        let text = terminal_text(&terminal);
        assert!(
            !text.contains("Страница:") && text.contains("Группа 11"),
            "{text}"
        );
    }

    #[test]
    fn view_menu_shows_the_directory_name_in_its_border() {
        let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
        let mut list = List::<View>::new(Vec::new());
        let page = ListPage::Views {
            class_name: "ACCOUNT",
            class_full_name: Some("Банковские счета"),
            empty_message: "У класса нет представлений",
        };
        browse(&mut terminal, &mut list, page, "", keys_then_refresh([])).unwrap();

        let text = terminal_text(&terminal);
        let title: String = text.chars().take(60).collect();
        assert!(title.starts_with("┏ ACCOUNT ┃ Банковские счета "), "{text}");
        assert!(
            !text.contains("Представления:") && !text.contains("Поиск:"),
            "{text}"
        );

        let result = browse(
            &mut terminal,
            &mut list,
            page,
            "",
            finite_keys([KeyCode::Char('/')]),
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(10, 0)].symbol(), "│");
        assert_eq!(buffer[(10, 0)].fg, buffer[(0, 0)].fg);
    }

    #[test]
    fn menu_search_remains_above_the_footer_after_cancellation() {
        let rows = [class("ACCOUNT", "Счета"), class("CLIENT", "Клиенты")];
        let mut list = List::classes(&rows.each_ref());
        list.elapsed = Some(Duration::from_millis(183));
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        let connection = "operator · bank.example";
        let result = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            connection,
            finite_keys([KeyCode::Char('/'), KeyCode::Char('ч')]),
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));

        let text = terminal_text(&terminal);
        assert!(
            text.contains("Строк: 2 · 183 мс") && text.ends_with(connection),
            "{text}"
        );
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 1)].symbol(), "┌");
        assert_eq!(buffer[(0, 6)].symbol(), "┏");
        assert_eq!(buffer[(0, 6)].fg, Color::DarkGray);
        assert_eq!(buffer[(1, 7)].symbol(), "/");
        assert_eq!(buffer[(2, 7)].symbol(), "ч");
        assert_eq!(buffer[(16, 2)].symbol(), " ");
        assert_eq!(buffer[(16, 3)].symbol(), " ");
        let cursor = terminal.backend_mut().get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (3, 7));
        assert!(!text.contains("CLIENT"), "{text}");

        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            connection,
            keys_then_refresh([KeyCode::Esc]),
        )
        .unwrap();

        let text = terminal_text(&terminal);
        assert!(!text.contains("/ч") && text.contains("CLIENT"), "{text}");
        assert!(text.ends_with(connection), "{text}");
        let buffer = terminal.backend().buffer();
        let corner = &buffer[(0, 1)];
        assert_eq!(corner.symbol(), "┏");
        assert_eq!(corner.fg, Color::DarkGray);
        assert_eq!(buffer[(0, 6)].symbol(), "┌");
        assert_eq!(buffer[(1, 7)].symbol(), "/");
        assert_eq!(buffer[(16, 2)].symbol(), " ");
        assert_eq!(buffer[(16, 3)].symbol(), " ");
        assert_eq!(buffer[(0, 9)].fg, Color::DarkGray);
        assert_eq!(buffer[(59, 9)].fg, Color::DarkGray);
    }

    #[test]
    fn class_menu_in_a_short_terminal_leaves_a_visible_class_row() {
        let classes = [class("VISIBLE", "Справочник")];
        let mut list = List::classes(&classes.each_ref());
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        let action = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys([KeyCode::Enter]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "VISIBLE"));
        assert!(terminal_text(&terminal).contains("VISIBLE"));
    }

    #[test]
    fn class_menu_keeps_a_long_caption_selectable_on_one_line() {
        let mut row = class("ROW", "Справочник");
        row.menu_caption = Some(format!("{} END", "Long caption ".repeat(4)));
        let mut list = List::classes(&[&row]);
        let mut terminal = Terminal::new(TestBackend::new(25, 5)).unwrap();
        let action = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys([
                KeyCode::Char('2'),
                KeyCode::Char('3'),
                KeyCode::Char('2'),
                KeyCode::Enter,
            ]),
        )
        .unwrap();
        let text = terminal_text(&terminal);
        assert!(matches!(action, ListAction::Open(row) if row.id == "ROW"));
        assert!(
            text.contains("1 ← │ 2 Long") && text.contains('…'),
            "{text}"
        );
        let menu: String = text.chars().take(25).collect();
        assert!(menu.trim_end().ends_with('│'), "{menu}");
        assert!(!text.contains("END"), "{text}");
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
    fn name_table_gives_more_room_to_the_full_name() {
        let row = class("SHORT", "Полное описание");
        let mut list = List::new(vec![&row]);
        let mut terminal = Terminal::new(TestBackend::new(80, 5)).unwrap();
        browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            keys_then_refresh([]),
        )
        .unwrap();

        let text = terminal_text(&terminal);
        let header: String = text.chars().skip(80).take(80).collect();
        assert!(header.contains("Короткое имя"), "{header}");
        let label = header.find("Полное имя").unwrap();
        assert!(header[..label].chars().count() <= 24, "{header}");
    }

    #[test]
    fn animation_ticks_scroll_only_the_selected_overflowing_name() {
        let rows = [
            class("FIRST", &format!("е\u{301}界{}", "А".repeat(32))),
            class("SECOND", &format!("НАЧАЛО {}", "Б".repeat(32))),
            class("THIRD", "Помещается"),
        ];
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        let mut list = List::new(rows.iter().collect());
        let mut timeouts = Vec::new();
        let mut input = [None, Some(refresh_event())].into_iter();
        browse(&mut terminal, &mut list, ListPage::Classes, "", |timeout| {
            timeouts.push(timeout);
            Ok(input.next().unwrap())
        })
        .unwrap();

        let text = terminal_text(&terminal);
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(17, 2)].symbol(), "界");
        assert_eq!(buffer[(19, 2)].symbol(), "А");
        assert!(!text.contains("е\u{301}"), "{text}");
        assert!(text.contains("НАЧАЛО Б"), "{text}");
        assert!(timeouts.iter().all(Option::is_some), "{timeouts:?}");

        let mut input = [
            None,
            Some(key_event(KeyCode::Down)),
            Some(key_event(KeyCode::Down)),
            Some(refresh_event()),
        ]
        .into_iter();
        timeouts.clear();
        browse(&mut terminal, &mut list, ListPage::Classes, "", |timeout| {
            timeouts.push(timeout);
            Ok(input.next().unwrap())
        })
        .unwrap();

        let text = terminal_text(&terminal);
        assert!(text.contains("е\u{301}界"), "{text}");
        assert!(text.contains("НАЧАЛО Б"), "{text}");
        assert!(text.contains("Помещается"), "{text}");
        assert_eq!(timeouts.last(), Some(&None));
        assert!(timeouts[2].unwrap() > timeouts[1].unwrap());
    }

    #[test]
    fn scrolling_name_wraps_after_a_gap_in_a_scrolled_table() {
        let rows = [
            class("FIRST", "Короткое описание"),
            class("SECOND", &format!("START{}END", "x".repeat(20))),
        ];
        let mut terminal = Terminal::new(TestBackend::new(40, 4)).unwrap();
        let mut list = List::new(rows.iter().collect());

        let mut input = [Some(key_event(KeyCode::Down))]
            .into_iter()
            .chain(std::iter::repeat_n(None, 26))
            .chain([Some(refresh_event())]);
        browse(&mut terminal, &mut list, ListPage::Classes, "", |_| {
            Ok(input.next().unwrap())
        })
        .unwrap();

        let text = terminal_text(&terminal);
        assert_eq!(list.state.offset(), 1);
        assert!(text.contains("ND   START"), "{text}");
        assert!(!text.contains("FIRST"), "{text}");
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
                let area = frame.area();
                frame.render_stateful_widget(
                    name_table(&rows, name_column_widths(area.width)),
                    area,
                    &mut state,
                );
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
        let mut classes = [
            class("ACCOUNT", "Справочник"),
            class("CLIENT", "Справочник"),
            class("OTHER", "Прочий справочник"),
        ];
        classes[0].menu_caption = Some("Клиенты".into());
        classes[1].menu_caption = Some("Клиенты".into());
        let mut parent = List::classes(&classes.each_ref());
        let mut terminal = Terminal::new(TestBackend::new(100, 5)).unwrap();
        let action = browse(
            &mut terminal,
            &mut parent,
            ListPage::Classes,
            "",
            keys([
                KeyCode::Char('3'),
                KeyCode::Char('/'),
                KeyCode::Char('с'),
                KeyCode::Char('п'),
                KeyCode::Down,
                KeyCode::Enter,
            ]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "CLIENT"));
        assert_eq!(parent.state.offset(), 1);

        let mut child = List::<as2mca_api::responses::View>::new(Vec::new());
        for back in [KeyCode::Esc, KeyCode::Char('q')] {
            let action = browse(
                &mut terminal,
                &mut child,
                ListPage::Views {
                    class_name: "CLIENT",
                    class_full_name: None,
                    empty_message: "У класса нет представлений",
                },
                "",
                finite_keys([back]),
            )
            .unwrap();
            assert!(matches!(action, ListAction::Back), "{back:?}");
            assert!(terminal_text(&terminal).contains("У класса нет представлений"));
        }

        let action = browse(
            &mut terminal,
            &mut parent,
            ListPage::Classes,
            "",
            keys([KeyCode::Enter]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.id == "CLIENT"));
        assert_eq!(parent.query, "сп");
        assert_eq!(parent.visible.len(), 2);
        assert_eq!(parent.state.offset(), 1);
    }

    #[test]
    fn opening_records_preserves_the_view_filter_and_selection() {
        let first = view("DETAIL", "Обзор банка");
        let second = view("OTHER", "Клиенты банка");
        let hidden = view("SETTINGS", "Настройки");
        let mut list = List::new(vec![&first, &second, &hidden]);
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        let page = ListPage::Views {
            class_name: "CLIENT",
            class_full_name: None,
            empty_message: "У класса нет представлений",
        };
        let action = browse(
            &mut terminal,
            &mut list,
            page,
            "",
            keys([
                KeyCode::Char('/'),
                KeyCode::Char('б'),
                KeyCode::Down,
                KeyCode::Enter,
                KeyCode::Esc,
            ]),
        )
        .unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.short_name == "OTHER"));
        assert_eq!(list.state.offset(), 1);

        let data = ViewRecords {
            columns: Vec::new(),
            headers: vec!["ID".into()],
            rows: Vec::new(),
        };
        for (result, message, back) in [
            (Ok(&data), "Нет записей", KeyCode::Esc),
            (Ok(&data), "Нет записей", KeyCode::Char('q')),
            (Err("Ошибка API"), "Ошибка API", KeyCode::Char('й')),
        ] {
            assert!(matches!(
                records::browse(
                    &mut terminal,
                    ["OTHER", "Другие"],
                    result,
                    records::Messages::default(),
                    &mut records::Position::default(),
                    "",
                    finite_keys([back])
                )
                .unwrap(),
                records::Action::Back
            ));
            assert!(terminal_text(&terminal).contains(message));
        }

        let action = browse(&mut terminal, &mut list, page, "", keys([KeyCode::Enter])).unwrap();
        assert!(matches!(action, ListAction::Open(row) if row.short_name == "OTHER"));
        assert_eq!(list.query, "б");
        assert_eq!(list.state.offset(), 1);
    }

    #[test]
    fn records_export_uses_marked_rows_and_column_mark_order() {
        use KeyCode::{Char, Down, Enter, Esc, Left, Right, Tab};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("selection-hHрР.tsv");
        let mut data = selection_records(3);
        data.rows[1].cells = ["four", "five", "six"].map(String::from).to_vec();
        let events = [
            Down,
            Char(' '),
            Char(' '),
            Tab,
            Right,
            Right,
            Char(' '),
            Char(' '),
            Left,
            Left,
            Char(' '),
            Char(' '),
            Char('e'),
            Char('h'),
            Esc,
            Tab,
        ]
        .map(key_event)
        .into_iter()
        .chain([Event::Key(KeyEvent::new(Char('u'), KeyModifiers::CONTROL))])
        .chain(path.to_str().unwrap().chars().map(|ch| key_event(Char(ch))))
        .chain([Enter, Esc, Esc].map(key_event));

        browse_selection(&data, events);

        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "Third\tFirst\nsix\tfour\n"
        );
    }

    #[test]
    fn records_export_dialog_shows_marked_count() {
        use KeyCode::{Char, Down, Enter, Esc};

        let data = selection_records(3);
        let mut terminal = Terminal::new(TestBackend::new(76, 10)).unwrap();
        let mut events = [Down, Char(' '), Char(' '), Char('p'), Esc, Char('p')]
            .into_iter()
            .chain("ЭКСПОРТИРОВАТЬ".chars().map(Char))
            .chain([Enter]);
        let result = records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            |_| {
                events
                    .next()
                    .map(|code| Some(key_event(code)))
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            },
        );
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
        let text = terminal_text(&terminal);
        assert!(text.contains("Выделено строк: 1"), "{text}");
    }

    #[tokio::test]
    async fn records_export_requests_a_new_limit_without_replacing_the_grid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh.tsv");

        let (_, screen, requests) = record_navigation_requests(
            REFERENCE_SOURCE.into_iter().chain([
                REFERENCE_SOURCE[1],
                r#"<Response><ViewData><Row><RowItem ColumnName="C_1" Value="Fresh"/></Row></ViewData></Response>"#,
            ]),
            export_with_new_limit(&path),
            false,
            Some(InitialView {
                name: "SOURCE",
                filters: &crate::filter_args::FilterArgs::default(),
                reference: Some(view_records::ReferenceFilter {
                    object_id: Some(42),
                    ..Default::default()
                }),
            }),
        )
        .await;

        assert_eq!(requests.len(), 5, "{requests:?}");
        assert!(requests[4].contains(r#"RowsLimit="3""#), "{}", requests[4]);
        assert!(requests[4].contains(r#"ObjectID="42""#), "{}", requests[4]);
        let file = std::fs::read_to_string(path).unwrap();
        assert!(file.contains("Fresh"), "{file}");
        assert!(
            screen.contains("Link text") && !screen.contains("Fresh"),
            "{screen}"
        );
    }

    #[tokio::test]
    async fn records_export_cancel_keeps_the_dialog_and_does_not_write_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cancelled.tsv");
        let (_, screen, requests) = record_navigation_with_loading_input(
            REFERENCE_SOURCE.into_iter().chain([
                REFERENCE_SOURCE[1],
                r#"<Response><ViewData Job="17" NextPingTimeout="0"/></Response>"#,
                r#"<Response><ViewData Job="17" NextPingTimeout="250"/></Response>"#,
                "<Response><Done/></Response>",
            ]),
            export_with_new_limit(&path),
            false,
            None,
            Some((
                "ViewDataJobPing",
                vec![key_event(KeyCode::Esc), key_event(KeyCode::Enter)],
            )),
        )
        .await;

        assert_eq!(requests.len(), 7, "{requests:?}");
        assert!(requests[6].0.contains("ViewDataJobDelete"), "{requests:?}");
        assert!(!path.exists());
        assert!(screen.contains("Загрузка отменена"), "{screen}");
    }

    #[tokio::test]
    async fn records_export_refuses_to_use_stale_column_positions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stale.tsv");
        let (_, screen, requests) = open_views_recording_requests(
            REFERENCE_SOURCE
                .into_iter()
                .chain([REFERENCE_TARGET_COLUMNS]),
            export_with_new_limit(&path),
        )
        .await;

        assert_eq!(requests.len(), 4, "{requests:?}");
        assert!(requests[3].contains("ViewColumnsGet"), "{requests:?}");
        assert!(!path.exists());
        assert!(screen.contains("Колонки изменились"), "{screen}");
    }

    fn export_with_new_limit(path: &std::path::Path) -> impl Iterator<Item = Event> + '_ {
        use KeyCode::{Char, Enter, Tab};

        let clear = Event::Key(KeyEvent::new(Char('u'), KeyModifiers::CONTROL));
        [Char('e'), Tab]
            .map(key_event)
            .into_iter()
            .chain([clear.clone()])
            .chain(path.to_str().unwrap().chars().map(|ch| key_event(Char(ch))))
            .chain([
                key_event(Tab),
                clear,
                key_event(Char('3')),
                key_event(Enter),
            ])
    }

    #[test]
    fn records_export_uses_all_rows_and_requires_overwrite_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("мои записи.csv");
        std::fs::write(&path, "previous data").unwrap();
        let data = ViewRecords {
            columns: Vec::new(),
            headers: vec!["Имя".into()],
            rows: (0..12)
                .map(|i| record(vec![format!("строка {i}")]))
                .collect(),
        };
        let mut terminal = Terminal::new(TestBackend::new(76, 10)).unwrap();
        let path_text = path.to_str().unwrap();

        for confirmation in [KeyCode::Esc, KeyCode::Char('y')] {
            let mut events = [
                key_event(KeyCode::Char('e')),
                key_event(KeyCode::Right),
                key_event(KeyCode::Tab),
                Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            ]
            .into_iter()
            .chain(path_text.chars().map(|ch| key_event(KeyCode::Char(ch))))
            .chain([KeyCode::Enter, confirmation, KeyCode::Esc, KeyCode::Esc].map(key_event))
            .enumerate();
            records::browse(
                &mut terminal,
                ["DETAIL", "Детали"],
                Ok(&data),
                records::Messages::default(),
                &mut records::Position::default(),
                "",
                |_| {
                    let (index, event) = events.next().expect("the final Esc exits the table");
                    if index == 5 + path_text.chars().count() {
                        assert_eq!(std::fs::read_to_string(&path).unwrap(), "previous data");
                    }
                    Ok(Some(event))
                },
            )
            .unwrap();
            let saved = std::fs::read_to_string(&path).unwrap();
            if confirmation == KeyCode::Esc {
                assert_eq!(saved, "previous data");
            } else {
                assert_eq!(
                    saved,
                    "Имя\nстрока 0\nстрока 1\nстрока 2\nстрока 3\nстрока 4\nстрока 5\nстрока 6\nстрока 7\nстрока 8\nстрока 9\nстрока 10\nстрока 11\n"
                );
            }
        }
    }

    #[test]
    fn record_arrows_scroll_to_the_selected_row_and_column() {
        let data = ViewRecords {
            columns: Vec::new(),
            headers: ["First", "Middle", "Last"].map(String::from).to_vec(),
            rows: (0..6)
                .map(|i| {
                    record(vec![
                        format!("a-{i}"),
                        format!("middle-{i}"),
                        format!("last-{i}"),
                    ])
                })
                .collect(),
        };
        let mut terminal = Terminal::new(TestBackend::new(15, 5)).unwrap();
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            keys([KeyCode::Esc]),
        )
        .unwrap();
        assert!(!terminal_text(&terminal).contains("Last"));

        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            keys([
                KeyCode::Tab,
                KeyCode::Right,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Up,
                KeyCode::Tab,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Tab,
                KeyCode::Esc,
            ]),
        )
        .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("Last") && text.contains("last-4"), "{text}");
        assert!(!text.contains("a-0"), "{text}");
    }

    #[test]
    fn record_marquee_moves_only_the_focused_cell() {
        let data = ViewRecords {
            columns: Vec::new(),
            headers: vec!["First".into(), "Second".into()],
            rows: vec![record(vec![
                "A123456789012345678901234567890".into(),
                "B123456789012345678901234567890".into(),
            ])],
        };
        let mut terminal = Terminal::new(TestBackend::new(55, 5)).unwrap();
        let mut events = [
            Some(key_event(KeyCode::Tab)),
            Some(key_event(KeyCode::Right)),
            Some(key_event(KeyCode::Tab)),
            None,
            Some(key_event(KeyCode::Esc)),
        ]
        .into_iter();
        records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Ok(&data),
            records::Messages::default(),
            &mut records::Position::default(),
            "",
            |timeout| {
                let event = events.next().unwrap();
                if event.is_none() {
                    assert!(timeout.is_some());
                }
                Ok(event)
            },
        )
        .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("A12345678901234567890123"), "{text}");
        assert!(!text.contains('B'), "{text}");
        assert!(text.contains("123456789012345678901234"), "{text}");
    }

    #[test]
    fn record_value_popup_preserves_line_breaks_and_scrolls_wrapped_text() {
        let data = ViewRecords {
            columns: Vec::new(),
            headers: vec!["Note".into()],
            rows: vec![record(vec!["first\r\n\r\n0123456789abcdef\nlast".into()])],
        };
        for (buttons, expected) in [
            (vec![KeyCode::Enter], ["first", "", "0123456789"]),
            (
                vec![
                    KeyCode::Enter,
                    KeyCode::Down,
                    KeyCode::Char('h'),
                    KeyCode::Home,
                    KeyCode::Esc,
                ],
                ["", "0123456789", "abcdef"],
            ),
            (
                vec![KeyCode::Enter, KeyCode::Down, KeyCode::Down, KeyCode::Down],
                ["0123456789", "abcdef", "last"],
            ),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(12, 6)).unwrap();
            let result = records::browse(
                &mut terminal,
                ["DETAIL", "Детали"],
                Ok(&data),
                records::Messages::default(),
                &mut records::Position::default(),
                "",
                finite_keys(buttons),
            );
            assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
            let buffer = terminal.backend().buffer();
            let lines: Vec<_> = buffer
                .content
                .chunks(12)
                .skip(1)
                .take(3)
                .map(|row| {
                    row[1..11]
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>()
                })
                .collect();
            assert_eq!(
                lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(buffer[(0, 0)].fg, Color::DarkGray);
            assert!(!terminal_text(&terminal).contains("↑/↓"), "{buffer:?}");
            assert!(
                terminal_text(&terminal)
                    .chars()
                    .skip(60)
                    .collect::<String>()
                    .starts_with("termnav ")
            );
        }
    }

    fn view(short_name: &str, name: &str) -> as2mca_api::responses::View {
        as2mca_api::responses::View {
            id: 1,
            name: name.into(),
            short_name: short_name.into(),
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
        }
    }

    #[test]
    fn views_search_shows_no_matches_and_escape_clears_it_before_going_back() {
        let view = view("DETAIL", "Клиенты банка");
        let mut list = List::new(vec![&view]);
        let mut terminal = Terminal::new(TestBackend::new(100, 5)).unwrap();
        let page = ListPage::Views {
            class_name: "CLIENT",
            class_full_name: None,
            empty_message: "У класса нет представлений",
        };
        let action = browse(
            &mut terminal,
            &mut list,
            page,
            "",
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

        let result = browse(
            &mut terminal,
            &mut list,
            page,
            "",
            finite_keys([
                KeyCode::Char('/'),
                KeyCode::Char('x'),
                KeyCode::Enter,
                KeyCode::Char('y'),
            ]),
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
        assert_eq!(list.query, "xy");
        assert!(terminal_text(&terminal).contains("Ничего не найдено"));
    }

    #[test]
    fn quit_shortcut_accepts_both_layouts_and_caps_lock() {
        use event::{KeyEvent, KeyEventState};

        let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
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
            let mut input = [
                Event::Key(key),
                Event::Key(KeyEvent::new_with_kind(
                    key.code,
                    key.modifiers,
                    KeyEventKind::Repeat,
                )),
                Event::Key(key),
            ]
            .into_iter();
            let action = browse(&mut terminal, &mut list, ListPage::Classes, "", |_| {
                input
                    .next()
                    .map(Some)
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            });
            assert!(matches!(action, Ok(ListAction::Quit)), "{key:?}");
            assert_eq!(input.len(), 0, "{key:?}");
            let text = terminal_text(&terminal);
            let buffer = terminal.backend().buffer();
            assert!(
                (0..8).any(|y| (47..53)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    == "Выйти?"),
                "{text}"
            );
            assert!(text.contains("Выйти (q)"), "{text}");
            assert!(text.contains("Отмена (Esc)"), "{text}");
            assert!((0..8).any(|y| {
                let corner = &buffer[(26, y)];
                corner.symbol() == "┏" && corner.fg == Color::DarkGray
            }));
        }
    }

    #[test]
    fn help_shows_shortcuts_for_the_current_screen() {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let views = ListPage::Views {
            class_name: "CLIENT",
            class_full_name: None,
            empty_message: "У класса нет представлений",
        };
        for (page, trigger) in [(ListPage::Classes, 'h'), (views, 'р')] {
            let mut list = List::<Class>::new(Vec::new());
            let result = browse(
                &mut terminal,
                &mut list,
                page,
                "",
                finite_keys([KeyCode::Char(trigger)]),
            );
            assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
            let text = terminal_text(&terminal);
            assert!(text.contains("Горячие клавиши"), "{text}");
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(0, 0)].symbol(), "┏");
            assert_eq!(buffer[(0, 0)].fg, Color::DarkGray);
            let first_row: String = (0..100).map(|x| buffer[(x, 1)].symbol()).collect();
            let expected = match page {
                ListPage::Classes => "Справочники",
                ListPage::Views { .. } => "Представления",
            };
            assert!(first_row.contains(expected), "{text}");
            assert!(text.contains("Открыть записи"), "{text}");
        }

        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        let empty = ViewRecords {
            columns: Vec::new(),
            headers: vec!["ID".into()],
            rows: Vec::new(),
        };
        for data in [Ok(&empty), Err("Ошибка API")] {
            let result = records::browse(
                &mut terminal,
                ["DETAIL", "Детали"],
                data,
                records::Messages::default(),
                &mut records::Position::default(),
                "",
                finite_keys([KeyCode::Char('h')]),
            );
            assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
            let text = terminal_text(&terminal);
            assert!(text.contains("Горячие клавиши"), "{text}");
            assert!(text.contains("Tab") && text.contains("Space"), "{text}");
            assert!(text.contains("Открыть фильтр"), "{text}");
        }
    }

    #[test]
    fn dismissing_help_preserves_filter_and_selection() {
        let rows = [
            view("FIRST", "hр"),
            view("SECOND", "hр"),
            view("HIDDEN", "Прочее"),
        ];
        let mut list = List::new(rows.iter().collect());
        list.query = "hр".into();
        list.refresh();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let mut events = [KeyCode::Down, KeyCode::Char('h'), KeyCode::Up, KeyCode::Esc]
            .into_iter()
            .map(key_event)
            .chain([Event::Key(event::KeyEvent::new_with_kind(
                KeyCode::Esc,
                KeyModifiers::NONE,
                KeyEventKind::Repeat,
            ))])
            .chain([KeyCode::Char('р'), KeyCode::Char('h'), KeyCode::Enter].map(key_event));
        let result = browse(
            &mut terminal,
            &mut list,
            ListPage::Views {
                class_name: "CLIENT",
                class_full_name: None,
                empty_message: "У класса нет представлений",
            },
            "",
            |_| Ok(events.next()),
        )
        .unwrap();
        assert!(matches!(result, ListAction::Open(row) if row.short_name == "SECOND"));
        assert_eq!(list.query, "hр");
        assert_eq!(list.visible.len(), 2);
        assert!(terminal_text(&terminal).contains("Строк: 3 · "));
    }

    #[test]
    fn help_scrolls_to_the_last_shortcut_in_a_short_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(80, 5)).unwrap();
        let mut list = List::<Class>::new(Vec::new());
        let result = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            finite_keys([KeyCode::Char('h'), KeyCode::End]),
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
        let text = terminal_text(&terminal);
        assert!(text.contains("Закрыть справку"), "{text}");
    }

    #[test]
    fn help_ignores_repeated_key_downs_until_release() {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let mut list = List::<Class>::new(Vec::new());
        let mut key_repeats = help::KeyRepeats::default();
        let mut events = [
            key_event(KeyCode::Char('h')),
            key_event(KeyCode::Char('h')),
            Event::Key(event::KeyEvent::new_with_kind(
                KeyCode::Char('h'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            key_event(KeyCode::Char('q')),
            key_event(KeyCode::Char('q')),
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('q'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            key_event(KeyCode::Char('q')),
        ]
        .into_iter();
        let result = browse(
            &mut terminal,
            &mut list,
            ListPage::Views {
                class_name: "CLIENT",
                class_full_name: None,
                empty_message: "У класса нет представлений",
            },
            "",
            |_| {
                events
                    .next()
                    .map(|input| Some(key_repeats.normalize(input)))
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            },
        )
        .unwrap();

        assert!(matches!(result, ListAction::Back));
        assert_eq!(events.len(), 0);
    }

    #[test]
    fn resizing_help_preserves_the_class_menu_page() {
        use std::{cell::Cell, rc::Rc};

        use ratatui::{
            backend::{ClearType, WindowSize},
            buffer,
            layout::{Position, Size},
        };

        struct ResizableBackend {
            display: TestBackend,
            size: Rc<Cell<Size>>,
        }

        impl Backend for ResizableBackend {
            type Error = <TestBackend as Backend>::Error;

            fn draw<'a, I>(&mut self, cells: I) -> Result<(), Self::Error>
            where
                I: Iterator<Item = (u16, u16, &'a buffer::Cell)>,
            {
                self.display.draw(cells)
            }

            fn hide_cursor(&mut self) -> Result<(), Self::Error> {
                self.display.hide_cursor()
            }

            fn show_cursor(&mut self) -> Result<(), Self::Error> {
                self.display.show_cursor()
            }

            fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
                self.display.get_cursor_position()
            }

            fn set_cursor_position<P: Into<Position>>(
                &mut self,
                position: P,
            ) -> Result<(), Self::Error> {
                self.display.set_cursor_position(position)
            }

            fn clear(&mut self) -> Result<(), Self::Error> {
                self.display.clear()
            }

            fn clear_region(&mut self, region: ClearType) -> Result<(), Self::Error> {
                self.display.clear_region(region)
            }

            fn size(&self) -> Result<Size, Self::Error> {
                Ok(self.size.get())
            }

            fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
                self.display.window_size()
            }

            fn flush(&mut self) -> Result<(), Self::Error> {
                self.display.flush()
            }
        }

        let mut row = class("ROW", "Справочник");
        row.menu_caption = Some("Группа ".repeat(5));
        let mut list = List::classes(&[&row]);
        let size = Rc::new(Cell::new(Size::new(25, 5)));
        let mut terminal = Terminal::new(ResizableBackend {
            display: TestBackend::new(80, 20),
            size: Rc::clone(&size),
        })
        .unwrap();
        let mut events = [
            key_event(KeyCode::Char('2')),
            key_event(KeyCode::Char('h')),
            Event::Resize(80, 20),
            Event::Resize(25, 5),
            key_event(KeyCode::Esc),
            refresh_event(),
        ]
        .into_iter();
        browse(&mut terminal, &mut list, ListPage::Classes, "", |_| {
            let input = events.next().ok_or(io::ErrorKind::UnexpectedEof)?;
            if let Event::Resize(width, height) = input {
                size.set(Size::new(width, height));
            }
            Ok(Some(input))
        })
        .unwrap();

        assert_eq!(list.menu.unwrap().page, 1);
    }

    fn finite_keys(
        codes: impl IntoIterator<Item = KeyCode>,
    ) -> impl FnMut(Option<Duration>) -> io::Result<Option<Event>> {
        let mut events = codes.into_iter().map(key_event);
        move |_| {
            events
                .next()
                .map(Some)
                .ok_or(io::ErrorKind::UnexpectedEof.into())
        }
    }

    #[test]
    fn search_shortcut_accepts_both_layouts_and_preserves_typed_characters() {
        let mut terminal = Terminal::new(TestBackend::new(100, 4)).unwrap();
        let classes = [class("TEST", "Йq.rКhHрРpPзЗdDвВ")];
        for trigger in ['/', '.'] {
            let mut list = List::new(classes.iter().collect());
            let action = browse(
                &mut terminal,
                &mut list,
                ListPage::Classes,
                "",
                keys([
                    KeyCode::Char(trigger),
                    KeyCode::Char('Й'),
                    KeyCode::Char('q'),
                    KeyCode::Char('.'),
                    KeyCode::Char('r'),
                    KeyCode::Char('К'),
                    KeyCode::Char('h'),
                    KeyCode::Char('H'),
                    KeyCode::Char('р'),
                    KeyCode::Char('Р'),
                    KeyCode::Char('p'),
                    KeyCode::Char('P'),
                    KeyCode::Char('з'),
                    KeyCode::Char('З'),
                    KeyCode::Char('d'),
                    KeyCode::Char('D'),
                    KeyCode::Char('в'),
                    KeyCode::Char('В'),
                    KeyCode::Enter,
                    KeyCode::Char('q'),
                ]),
            )
            .unwrap();
            assert!(matches!(action, ListAction::Open(_)));
            assert_eq!(
                list.query, "Йq.rКhHрРpPзЗdDвВ",
                "search trigger {trigger:?}"
            );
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
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            ]
            .into_iter();
            let result = browse(&mut terminal, &mut list, ListPage::Classes, "", |_| {
                input
                    .next()
                    .map(Event::Key)
                    .map(Some)
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            });
            assert!(
                matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted),
                "Ctrl+{ch}",
            );
            assert_eq!(input.len(), 0, "Ctrl+{ch}");
        }
    }

    #[test]
    fn exit_confirmation_ignores_other_shortcuts() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        for shortcut in ['h', 'p', 'r'] {
            let mut list = List::<Class>::new(Vec::new());
            let result = browse(
                &mut terminal,
                &mut list,
                ListPage::Classes,
                "",
                finite_keys([
                    KeyCode::Char('q'),
                    KeyCode::Char(shortcut),
                    KeyCode::Char('q'),
                ]),
            );
            assert!(matches!(result, Ok(ListAction::Quit)), "{shortcut}");
        }
    }

    #[test]
    fn exit_confirmation_keeps_both_choices_visible_in_a_narrow_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(16, 5)).unwrap();
        let mut list = List::<Class>::new(Vec::new());
        let result = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            finite_keys([KeyCode::Char('q')]),
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
        let text = terminal_text(&terminal);
        assert!(text.contains("[q]") && text.contains("[Esc]"), "{text}");
        let buffer = terminal.backend().buffer();
        let escape = buffer
            .content
            .iter()
            .find(|cell| cell.symbol() == "E")
            .unwrap();
        assert!(escape.modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn exit_confirmation_activates_the_selected_button_with_enter() {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        let mut list = List::<Class>::new(Vec::new());
        let result = browse(
            &mut terminal,
            &mut list,
            ListPage::Classes,
            "",
            finite_keys([KeyCode::Char('q'), KeyCode::Left, KeyCode::Enter]),
        );
        assert!(matches!(result, Ok(ListAction::Quit)));

        for navigation in [vec![], vec![KeyCode::Left, KeyCode::Right]] {
            let result = browse(
                &mut terminal,
                &mut list,
                ListPage::Classes,
                "",
                finite_keys(
                    [KeyCode::Char('q')]
                        .into_iter()
                        .chain(navigation)
                        .chain([KeyCode::Enter, KeyCode::Char('r')]),
                ),
            );
            assert!(matches!(result, Ok(ListAction::Refresh)));
        }
    }

    #[test]
    fn exit_confirmation_ignores_control_shortcuts_and_escape_cancels() {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        let mut position = records::Position::default();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let mut input = [
            Event::Key(ctrl_c),
            Event::Key(ctrl_c),
            Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            key_event(KeyCode::Left),
            key_event(KeyCode::Esc),
        ]
        .into_iter();
        let result = records::browse(
            &mut terminal,
            ["DETAIL", "Детали"],
            Err("Ошибка API"),
            records::Messages::default(),
            &mut position,
            "",
            |_| {
                input
                    .next()
                    .map(Some)
                    .ok_or(io::ErrorKind::UnexpectedEof.into())
            },
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));
        let text = terminal_text(&terminal);
        assert!(!text.contains("Выйти?"), "{text}");
    }

    fn keys<const N: usize>(
        codes: [KeyCode; N],
    ) -> impl FnMut(Option<Duration>) -> io::Result<Option<Event>> {
        let mut codes = codes.into_iter();
        move |_| Ok(Some(key_event(codes.next().unwrap())))
    }

    fn key_event(code: KeyCode) -> Event {
        Event::Key(event::KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn keys_then_refresh<const N: usize>(
        codes: [KeyCode; N],
    ) -> impl FnMut(Option<Duration>) -> io::Result<Option<Event>> {
        let mut events = codes.into_iter().map(key_event).chain([refresh_event()]);
        move |_| Ok(Some(events.next().unwrap()))
    }

    fn refresh_event() -> Event {
        key_event(KeyCode::Char('r'))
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
