use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll, Waker},
    time::Duration,
};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Terminal,
    backend::Backend,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

use super::{
    Session, back_key,
    exit_confirmation::{ExitConfirmation, KeyAction, render_confirmation},
    help, interrupted, palette, pipe, render_footer,
};

pub(super) enum Outcome<T> {
    Completed(T),
    Cancelled,
}

const ANIMATION_STEP: Duration = Duration::from_millis(80);
const BAR_WIDTH: usize = 12;
const SEGMENT_WIDTH: usize = 3;

struct LoadingAnimation {
    ticker: Interval,
    frame: usize,
}

impl LoadingAnimation {
    fn new() -> Self {
        let mut ticker = interval_at(Instant::now() + ANIMATION_STEP, ANIMATION_STEP);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self { ticker, frame: 0 }
    }

    async fn advance(&mut self) {
        self.ticker.tick().await;
        self.frame = self.frame.wrapping_add(1);
    }
}

pub(super) async fn run<B: Backend, T>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    message: &str,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    request: impl Future<Output = T>,
) -> io::Result<Outcome<T>>
where
    B::Error: Send + Sync + 'static,
{
    run_request(terminal, session, message, read_event, request, false).await
}

pub(super) async fn run_with_job<B: Backend, T>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    message: &str,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    request: impl Future<Output = T>,
) -> io::Result<Outcome<T>>
where
    B::Error: Send + Sync + 'static,
{
    run_request(terminal, session, message, read_event, request, true).await
}

async fn run_request<B: Backend, T>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    message: &str,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    request: impl Future<Output = T>,
    wait_for_job_on_cancel: bool,
) -> io::Result<Outcome<T>>
where
    B::Error: Send + Sync + 'static,
{
    let mut exit = ExitConfirmation::default();
    let mut guide = None;
    let mut palette = palette::Palette::default();
    let mut cancel = false;
    let mut animation = LoadingAnimation::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(16));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let outcome = async {
        let mut request = std::pin::pin!(request);
        let mut completed = None;
        draw(
            terminal,
            session.connection,
            message,
            animation.frame,
            cancel,
            &exit,
            None,
        )?;
        loop {
            if completed.is_none() || cancel || exit.is_open() || guide.is_some() || palette.is_open() {
                tokio::select! {
                    result = &mut request, if completed.is_none() => completed = Some(result),
                    _ = ticker.tick() => {}
                    _ = animation.advance(), if completed.is_none() && guide.is_none() && !palette.is_open() => {
                        draw(terminal, session.connection, message, animation.frame, cancel, &exit, None)?;
                    }
                }
            }
            // Keep queued shortcuts on this screen even if the response just arrived.
            let Some(event) = read_event(Some(Duration::ZERO))? else {
                if !exit.is_open()
                    && guide.is_none()
                    && !palette.is_open()
                    && !cancel
                    && let Some(result) = completed.take()
                {
                    break Ok(Outcome::Completed(result));
                }
                continue;
            };
            let section = if guide.is_some() {
                help::Section::Help
            } else if exit.is_open() {
                help::Section::Exit
            } else if cancel {
                help::Section::Cancel
            } else {
                help::Section::Loading
            };
            match event {
                Event::Key(key) => {
                    let action = palette.route(key, Some(section), session.pipe.is_some(), |commands| {
                        if section == help::Section::Exit {
                            commands.extend(exit.palette_command());
                        }
                    });
                    if let Some(palette::Action::Key(key)) = action
                        && !show_pipe(terminal, session, key, read_event, request.as_mut(), &mut completed)?
                        && !help::route(&mut guide, key, Some(section))
                    {
                        match exit.handle_key(key, false) {
                            KeyAction::Interrupt => break Err(interrupted()),
                            KeyAction::Handled => cancel = false,
                            KeyAction::Pass if key.kind == KeyEventKind::Press => {
                                if cancel {
                                    match key.code {
                                        KeyCode::Enter => {
                                            if wait_for_job_on_cancel
                                                && completed.is_none()
                                                && session.job.get().is_none()
                                            {
                                                // Keep the first request alive until its job can be deleted.
                                                let registration = std::future::poll_fn(|cx| {
                                                    if request.as_mut().poll(cx).is_ready()
                                                        || session.job.get().is_some()
                                                    {
                                                        Poll::Ready(())
                                                    } else {
                                                        Poll::Pending
                                                    }
                                                });
                                                let mut registration = std::pin::pin!(registration);
                                                loop {
                                                    tokio::select! {
                                                        _ = &mut registration => break,
                                                        _ = animation.advance() => {
                                                            draw(terminal, session.connection, "Отмена запроса…", animation.frame, false, &exit, None)?;
                                                        }
                                                    }
                                                }
                                            }
                                            break Ok(Outcome::Cancelled);
                                        }
                                        KeyCode::Esc => cancel = false,
                                        _ => continue,
                                    }
                                } else if back_key(key) {
                                    cancel = true;
                                } else {
                                    continue;
                                }
                            }
                            _ => continue,
                        }
                    }
                }
                Event::Paste(text) if palette.paste(&text) => {}
                Event::Resize(..) => {}
                _ => continue,
            }
            draw(
                terminal,
                session.connection,
                message,
                animation.frame,
                cancel,
                &exit,
                Some((&mut guide, &mut palette)),
            )?;
        }
    }
    .await;

    if matches!(outcome, Ok(Outcome::Completed(_))) {
        session.job.set(None);
        return outcome;
    }
    if let Some(job) = session.job.take() {
        let (deletion, display) = delete_job(terminal, session, job, read_event).await;
        if let Err(error) = deletion {
            let message = format!("Не удалось удалить серверное задание {job}: {error}");
            if matches!(outcome, Ok(Outcome::Cancelled)) {
                session.notice.replace(Some(message));
            } else {
                return Err(io::Error::other(message));
            }
        }
        display?;
    }
    outcome
}

fn show_pipe<B: Backend, T>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    key: KeyEvent,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    mut request: Pin<&mut impl Future<Output = T>>,
    completed: &mut Option<T>,
) -> io::Result<bool>
where
    B::Error: Send + Sync + 'static,
{
    pipe::show_if_requested(
        session.pipe,
        key,
        terminal,
        session.connection,
        &mut |timeout| {
            // The viewer reads input on a timer; let the pending request make progress on each tick.
            if completed.is_none()
                && let Poll::Ready(result) = request
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
            {
                *completed = Some(result);
            }
            read_event(timeout)
        },
    )
}

async fn delete_job<B: Backend>(
    terminal: &mut Terminal<B>,
    session: &Session<'_>,
    job: i32,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> (Result<(), as2mca_api::error::Error>, io::Result<()>)
where
    B::Error: Send + Sync + 'static,
{
    const MESSAGE: &str = "Отмена серверного задания…";
    let exit = ExitConfirmation::default();
    let mut guide = None;
    let mut palette = palette::Palette::default();
    let mut animation = LoadingAnimation::new();
    let mut display = draw(
        terminal,
        session.connection,
        MESSAGE,
        animation.frame,
        false,
        &exit,
        None,
    );
    let mut ticker = tokio::time::interval(Duration::from_millis(16));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut delete = std::pin::pin!(session.client.view_data_job_delete(session.id, job));
    let mut deleted = None;
    loop {
        if deleted.is_none() || (display.is_ok() && (palette.is_open() || guide.is_some())) {
            tokio::select! {
                result = &mut delete, if deleted.is_none() => deleted = Some(result),
                _ = ticker.tick() => {}
                _ = animation.advance(), if display.is_ok() && guide.is_none() && !palette.is_open() => {
                    display = draw(terminal, session.connection, MESSAGE, animation.frame, false, &exit, None);
                }
            }
        }
        if display.is_err() {
            if let Some(result) = deleted {
                return (result, display);
            }
            continue;
        }
        let section = if guide.is_some() {
            help::Section::Help
        } else {
            help::Section::Cancelling
        };
        let event = read_event(Some(Duration::ZERO)).and_then(|event| match event {
            Some(Event::Key(key)) => {
                if let Some(palette::Action::Key(key)) =
                    palette.route(key, Some(section), session.pipe.is_some(), |_| {})
                    && !show_pipe(
                        terminal,
                        session,
                        key,
                        read_event,
                        delete.as_mut(),
                        &mut deleted,
                    )?
                    && !help::route(&mut guide, key, Some(section))
                {
                    return Ok(false);
                }
                Ok(true)
            }
            Some(Event::Resize(..)) => Ok(true),
            Some(Event::Paste(text)) => Ok(palette.paste(&text)),
            _ => Ok(false),
        });
        match event {
            Ok(true) => {
                display = draw(
                    terminal,
                    session.connection,
                    MESSAGE,
                    animation.frame,
                    false,
                    &exit,
                    Some((&mut guide, &mut palette)),
                );
            }
            Ok(false) if guide.is_none() && !palette.is_open() => {
                if let Some(result) = deleted {
                    return (result, display);
                }
            }
            Err(error) => display = Err(error),
            _ => {}
        }
    }
}

fn draw<B: Backend>(
    terminal: &mut Terminal<B>,
    connection: &str,
    message: &str,
    animation_frame: usize,
    cancel: bool,
    exit: &ExitConfirmation,
    overlays: Option<(&mut Option<help::Guide>, &mut palette::Palette)>,
) -> io::Result<()>
where
    B::Error: Send + Sync + 'static,
{
    terminal
        .draw(|frame| {
            let area = frame.area();
            let [body, footer] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
            render_loading(frame, body, message, animation_frame);
            render_footer(frame, footer, connection, None);
            if cancel {
                render_confirmation(
                    frame,
                    area,
                    " Отмена запроса ",
                    Line::raw("Отменить запрос?"),
                );
            }
            exit.render(frame, area);
            if let Some((guide, palette)) = overlays {
                if let Some(guide) = guide {
                    guide.render(frame, body);
                }
                palette.render(frame, area);
            }
        })
        .map(|_| ())
        .map_err(io::Error::other)
}

fn render_loading(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    message: &str,
    animation_frame: usize,
) {
    let label = Paragraph::new(message).centered();
    let bar_width = usize::from(area.width).min(BAR_WIDTH);
    if area.height < 2 || bar_width <= SEGMENT_WIDTH {
        let [line] = Layout::vertical([Constraint::Length(1)])
            .flex(Flex::Center)
            .areas(area);
        frame.render_widget(label, line);
        return;
    }

    let [bar_area, label_area] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)])
        .flex(Flex::Center)
        .areas(area);
    let travel = bar_width - SEGMENT_WIDTH;
    let step = animation_frame % (2 * travel);
    let offset = travel - step.abs_diff(travel);
    let track_style = Style::new().add_modifier(Modifier::DIM);
    let bar = Line::from_iter([
        Span::styled("─".repeat(offset), track_style),
        Span::raw("━".repeat(SEGMENT_WIDTH)),
        Span::styled("─".repeat(travel - offset), track_style),
    ])
    .centered();

    frame.render_widget(bar, bar_area);
    frame.render_widget(label, label_area);
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;

    use super::*;

    #[test]
    fn loading_bar_draws_a_segment_above_the_centered_message() {
        let mut terminal = Terminal::new(TestBackend::new(31, 15)).unwrap();
        draw(
            &mut terminal,
            "",
            "Загрузка",
            0,
            false,
            &ExitConfirmation::default(),
            None,
        )
        .unwrap();
        let buffer = terminal.backend().buffer();

        let bar: String = (9..21).map(|x| buffer[(x, 6)].symbol()).collect();
        let message: String = (11..19).map(|x| buffer[(x, 7)].symbol()).collect();
        assert_eq!(bar, "━━━─────────");
        assert_eq!(message, "Загрузка");
    }

    #[test]
    fn loading_shows_only_the_message_with_one_body_row() {
        let mut terminal = Terminal::new(TestBackend::new(31, 2)).unwrap();
        draw(
            &mut terminal,
            "",
            "Загрузка",
            0,
            false,
            &ExitConfirmation::default(),
            None,
        )
        .unwrap();
        let buffer = terminal.backend().buffer();

        let row: String = (0..31).map(|x| buffer[(x, 0)].symbol()).collect();
        assert_eq!(row.trim(), "Загрузка");
    }

    #[tokio::test]
    async fn help_defers_completed_response() {
        use crossterm::event::{KeyEvent, KeyModifiers};
        let client = as2mca_api::client::Client::new("http://127.0.0.1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: std::cell::Cell::new(None),
            notice: std::cell::RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        let mut reads = 0;
        let outcome = run(
            &mut terminal,
            &session,
            "Загрузка",
            &mut |_| {
                reads += 1;
                let code = match reads {
                    1 => KeyCode::Char('h'),
                    2 => return Ok(None),
                    3 => KeyCode::Esc,
                    4 => return Ok(None),
                    _ => panic!("request did not finish after closing help"),
                };
                Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
            },
            async { 42 },
        )
        .await
        .unwrap();
        assert_eq!(reads, 4);
        assert!(matches!(outcome, Outcome::Completed(42)));
    }

    #[tokio::test]
    async fn loading_bar_advances_while_waiting_for_a_response() {
        let client = as2mca_api::client::Client::new("http://127.0.0.1/").unwrap();
        let session = Session {
            client: &client,
            id: "sess",
            rows_limit: 10,
            default_hint: "",
            connection: "",
            pipe: None,
            interactive: false,
            job: std::cell::Cell::new(None),
            notice: std::cell::RefCell::new(None),
        };
        let mut terminal = Terminal::new(TestBackend::new(31, 15)).unwrap();
        let mut read_event = |_| Ok(None);

        run(
            &mut terminal,
            &session,
            "Загрузка",
            &mut read_event,
            tokio::time::sleep(Duration::from_millis(210)),
        )
        .await
        .unwrap();

        let buffer = terminal.backend().buffer();
        assert!((12..21).any(|x| buffer[(x, 6)].symbol() == "━"));
    }
}
