mod classes;
mod config;
mod export;
mod filter_args;
mod inspect;
mod names;
mod terminal;
mod view_filter;
mod view_records;

use std::{
    future::Future,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

use as2mca_api::{
    client::Client,
    error::Error as ApiError,
    responses::{Class, Session},
};
use clap::{
    ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand, builder::TypedValueParser,
    error::ErrorKind, parser::ValueSource,
};
use thiserror::Error;

use crate::filter_args::FilterArgs;
use crate::view_records::ReferenceFilter;

#[derive(Parser)]
#[command(version, about = "Терминальный клиент сервера приложений 2MCA")]
struct Args {
    #[command(subcommand)]
    mode: Option<Mode>,

    /// Путь к файлу конфигурации TOML
    #[arg(long, global = true, value_name = "ПУТЬ")]
    config_path: Option<PathBuf>,

    /// Имя профиля подключения из файла конфигурации
    #[arg(long, global = true, value_name = "ИМЯ")]
    profile: Option<String>,

    #[arg(long, global = true, env = "TERMNAV_URL")]
    url: Option<String>,

    #[arg(long, global = true, env = "TERMNAV_USERNAME")]
    username: Option<String>,

    #[arg(long, global = true, env = "TERMNAV_PASSWORD", hide_env_values = true)]
    password: Option<String>,

    /// Максимальное число записей представления
    #[arg(long, global = true, env = "TERMNAV_ROWS_LIMIT", default_value = "300")]
    rows_limit: String,

    /// Подсказка оптимизатору для представлений без Hints
    #[arg(
        long,
        global = true,
        env = "TERMNAV_HINT",
        value_name = "ПОДСКАЗКА",
        default_value = ""
    )]
    hint: String,

    /// Интервал опроса канала в TUI и pipe --watch
    #[arg(
        long,
        global = true,
        env = "TERMNAV_PIPE_INTERVAL",
        value_name = "СЕКУНДЫ",
        default_value = "1"
    )]
    pipe_interval: String,
}

#[derive(Subcommand)]
enum Mode {
    /// Вывести текст из отладочного канала
    Pipe {
        /// Имя канала
        #[arg(value_name = "КАНАЛ", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        name: String,
        /// Продолжать читать канал после вычитывания доступного текста
        #[arg(short, long)]
        watch: bool,
    },
    /// Открыть интерактивный интерфейс
    #[command(group(clap::ArgGroup::new("startup_filter")
        .args(["filter", "case_sensitive", "extra_filter", "id", "collection_id"])
        .multiple(true)
        .requires_all(["class_short_name", "view_short_name"])))]
    Tui {
        /// Короткое имя класса или фильтр списка классов
        #[arg(value_name = "КЛАСС")]
        class_short_name: Option<String>,
        /// Короткое имя представления или фильтр списка представлений
        #[arg(value_name = "ПРЕДСТАВЛЕНИЕ")]
        view_short_name: Option<String>,
        #[command(flatten)]
        filters: FilterArgs,
        #[command(flatten)]
        reference: ReferenceArgs,
    },
    /// Вывести список всех классов
    Classes {
        #[command(flatten)]
        list: ListArgs,
    },
    /// Вывести колонки и записи представления
    View {
        /// Короткое имя класса
        #[arg(value_name = "КЛАСС")]
        class_id: String,
        /// Короткое имя представления
        #[arg(value_name = "ПРЕДСТАВЛЕНИЕ")]
        view_short_name: String,
        /// Вывести метаданные колонок, включая скрытые
        #[arg(short, long, conflicts_with_all = ["filter", "case_sensitive", "extra_filter", "id", "collection_id"])]
        inspect: bool,
        /// Формат выгрузки в stdout (без флага: TSV)
        #[arg(short, long, value_enum)]
        output: Option<export::Format>,
        #[command(flatten)]
        filters: FilterArgs,
        #[command(flatten)]
        reference: ReferenceArgs,
    },
    /// Вывести список представлений класса
    #[command(visible_alias = "views")]
    Class {
        /// Короткое имя класса
        #[arg(value_name = "КЛАСС")]
        class_id: String,
        #[command(flatten)]
        list: ListArgs,
    },
}

#[derive(clap::Args)]
struct ListArgs {
    /// Поиск по короткому и полному имени без учёта регистра
    #[arg(short, long, value_name = "ТЕКСТ")]
    search: Option<String>,

    /// Вывести таблицу инспектора
    #[arg(short, long)]
    inspect: bool,

    /// Формат выгрузки таблицы инспектора в stdout (без флага: TSV)
    #[arg(short, long, value_enum, requires = "inspect")]
    output: Option<export::Format>,
}

impl ListArgs {
    fn write<'a, T: names::Named + inspect::Fields + 'a>(
        &self,
        rows: impl Iterator<Item = &'a T>,
    ) -> io::Result<()> {
        let matches = names::matching(rows, self.search.as_deref().unwrap_or_default());
        let stdout = io::stdout().lock();
        if self.inspect {
            inspect::write(self.output.unwrap_or_default(), matches, stdout)
        } else {
            names::write_list(stdout, matches)
        }
    }
}

#[derive(clap::Args)]
struct ReferenceArgs {
    /// Ограничить записи объектом
    #[arg(long, value_name = "ID", allow_negative_numbers = true)]
    id: Option<i64>,

    /// Ограничить записи коллекцией
    #[arg(long, value_name = "ID", value_parser = clap::builder::NonEmptyStringValueParser::new()
        .try_map(|value| if value.trim().is_empty() { Err("Укажите ID коллекции") } else { Ok(value) }))]
    collection_id: Option<String>,
}

impl ReferenceArgs {
    fn filter(&self) -> Option<ReferenceFilter<'_>> {
        (self.id.is_some() || self.collection_id.is_some()).then_some(ReferenceFilter {
            object_id: self.id,
            collection_id: self.collection_id.as_deref(),
            ..Default::default()
        })
    }
}

#[derive(Debug, Error)]
enum Error {
    #[error("Укажите {0}: интерактивный терминал недоступен")]
    MissingConnectionSetting(&'static str),
    #[error("Для TUI нужен интерактивный терминал")]
    NoTerminal,
    #[error("Ошибка терминала: {0}")]
    Terminal(#[from] io::Error),
    #[error("Не удалось создать клиент 2MCA: {0}")]
    Client(#[source] ApiError),
    #[error("Не удалось пройти Basic-аутентификацию 2MCA: {0}")]
    Authenticate(#[source] ApiError),
    #[error("Не удалось открыть сессию 2MCA: {0}")]
    OpenSession(#[source] ApiError),
    #[error("Не удалось загрузить справочники 2MCA: {0}")]
    LoadGuides(#[source] ApiError),
    #[error("Не удалось загрузить классы 2MCA: {0}")]
    LoadClasses(#[source] ApiError),
    #[error("Не удалось вывести список классов: {0}")]
    WriteClasses(#[source] io::Error),
    #[error("Не удалось загрузить представления класса: {0}")]
    LoadViews(#[source] ApiError),
    #[error("Не удалось вывести список представлений: {0}")]
    WriteViews(#[source] io::Error),
    #[error("Представление {view} не найдено в классе {class}")]
    ViewNotFound { class: String, view: String },
    #[error("Имя представления {view} неоднозначно в классе {class}")]
    AmbiguousView { class: String, view: String },
    #[error(transparent)]
    LoadViewRecords(#[from] view_records::Error),
    #[error("Не удалось вывести записи представления: {0}")]
    WriteViewRecords(#[source] io::Error),
    #[error("Не удалось вывести метаданные колонок представления: {0}")]
    WriteViewColumns(#[source] io::Error),
    #[error("Не удалось прочитать канал {name}: {source}")]
    ReadPipe { name: String, source: ApiError },
    #[error("Не удалось вывести текст канала: {0}")]
    WritePipe(#[source] io::Error),
    #[error("Не удалось обработать Ctrl+C: {0}")]
    WatchInterrupt(#[source] io::Error),
    #[error("Не удалось закрыть сессию 2MCA: {0}")]
    CloseSession(#[source] ApiError),
}

fn main() -> ExitCode {
    let matches = Args::command().get_matches();
    let mut args = Args::from_arg_matches(&matches).unwrap_or_else(|error| {
        error.format(&mut Args::command()).exit();
    });
    let config = match config::Config::load(args.config_path.as_deref(), args.profile.as_deref()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    args.url = args.url.or(config.url);
    args.username = args.username.or(config.username);
    args.hint = configured_default(&matches, "hint", args.hint, config.hint);
    // Validate after resolving global options across subcommands and the config.
    let rows_limit = configured_default(
        &matches,
        "rows_limit",
        args.rows_limit.parse::<i64>(),
        config.rows_limit.map(Ok),
    )
    .unwrap_or_else(|error| {
        Args::command()
            .error(
                ErrorKind::ValueValidation,
                format!("недопустимое значение для --rows-limit <ROWS_LIMIT>: {error}"),
            )
            .exit()
    });
    args.pipe_interval = configured_default(
        &matches,
        "pipe_interval",
        args.pipe_interval,
        config.pipe_interval.map(|seconds| seconds.to_string()),
    );
    drop(matches);
    let interval = match args.pipe_interval.parse::<std::num::NonZeroU32>() {
        Ok(seconds) => Duration::from_secs(u64::from(seconds.get())),
        Err(_) => Args::command()
            .error(
                ErrorKind::ValueValidation,
                "для --pipe-interval <СЕКУНДЫ> укажите целое число от 1 до 4294967295",
            )
            .exit(),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Не удалось запустить Termnav: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run(args, rows_limit, interval));
    // After Ctrl+C and logout, a blocked stdout write must not keep watch alive.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn configured_default<T>(matches: &ArgMatches, id: &str, current: T, configured: Option<T>) -> T {
    if matches.value_source(id) == Some(ValueSource::DefaultValue) {
        configured.unwrap_or(current)
    } else {
        current
    }
}

async fn run(args: Args, rows_limit: i64, pipe_interval: Duration) -> Result<(), Error> {
    if matches!(args.mode, Some(Mode::Tui { .. })) {
        if !terminal::is_interactive() {
            return Err(Error::NoTerminal);
        }
        terminal::check_input()?;
    }

    let url = connection_setting(
        args.url,
        "--url, TERMNAV_URL или url в конфигурации",
        "URL сервера 2MCA: ",
        false,
    )?;
    let username = connection_setting(
        args.username,
        "--username, TERMNAV_USERNAME или username в конфигурации",
        "Логин: ",
        false,
    )?;
    let password = connection_setting(
        args.password,
        "--password или TERMNAV_PASSWORD",
        "Пароль: ",
        true,
    )?;

    let client = Client::new(&url).map_err(Error::Client)?;
    client
        .authbasic(&username, &password)
        .await
        .map_err(Error::Authenticate)?;
    drop(password);
    let session = client
        .session_init(None)
        .await
        .map_err(Error::OpenSession)?;

    let result = run_mode(
        args.mode,
        &client,
        &session,
        view_records::RowOptions {
            limit: rows_limit,
            default_hint: &args.hint,
        },
        &username,
        &url,
        pipe_interval,
    )
    .await;
    let logout = client
        .session_deinit(&session.session_id)
        .await
        .map_err(Error::CloseSession);

    if let Err(error) = result {
        if let Err(logout_error) = logout {
            eprintln!("{logout_error}");
        }
        return Err(error);
    }
    logout
}

async fn run_mode(
    mode: Option<Mode>,
    client: &Client,
    session: &Session,
    row_options: view_records::RowOptions<'_>,
    username: &str,
    url: &str,
    pipe_interval: Duration,
) -> Result<(), Error> {
    let session_id = &session.session_id;
    match mode {
        Some(Mode::Pipe { name, watch }) => {
            let read = write_pipe(client, session_id, &name, watch.then_some(pipe_interval));
            if watch {
                tokio::select! {
                    signal = tokio::signal::ctrl_c() => signal.map_err(Error::WatchInterrupt)?,
                    result = read => result?,
                }
            } else {
                read.await?;
            }
        }
        Some(Mode::Tui {
            class_short_name,
            view_short_name,
            filters,
            reference,
        }) => {
            let pipes = terminal::pipe::Pipes::start(
                client,
                session_id,
                &session.debug_pipe_name,
                pipe_interval,
            );
            let connection = format!("{username} · {url}").replace(char::is_control, " ");
            let result = terminal::show_classes(
                client,
                session_id,
                row_options,
                class_short_name.as_deref(),
                view_short_name
                    .as_deref()
                    .map(|name| terminal::InitialView {
                        name,
                        filters: &filters,
                        reference: reference.filter(),
                    }),
                &connection,
                &pipes,
            )
            .await;
            pipes.stop().await;
            result?;
        }
        Some(Mode::Classes { list }) => {
            let (types, guides, _) = load_classes(client, session_id).await?;
            let rows = classes::merge(&types, &guides);
            list.write(rows.into_iter()).map_err(Error::WriteClasses)?;
        }
        Some(Mode::Class { class_id, list }) => {
            let views = client
                .class_views_get(session_id, &class_id)
                .await
                .map_err(Error::LoadViews)?;
            list.write(views.iter()).map_err(Error::WriteViews)?;
        }
        Some(Mode::View {
            class_id,
            view_short_name,
            inspect,
            output,
            filters,
            reference,
        }) => {
            let views = client
                .class_views_get(session_id, &class_id)
                .await
                .map_err(Error::LoadViews)?;
            let mut matching_views = views
                .iter()
                .filter(|view| view.short_name == view_short_name);
            let Some(view) = matching_views.next() else {
                return Err(Error::ViewNotFound {
                    class: class_id,
                    view: view_short_name,
                });
            };
            if (inspect || !filters.is_empty() || reference.filter().is_some())
                && matching_views.next().is_some()
            {
                return Err(Error::AmbiguousView {
                    class: class_id,
                    view: view_short_name,
                });
            }
            let format = output.unwrap_or_default();
            if inspect {
                let (columns, _) = view_records::load_columns(client, session_id, view).await?;
                return inspect::write(format, &columns, io::stdout().lock())
                    .map_err(Error::WriteViewColumns);
            }
            let records = view_records::load(
                view_records::RequestSession {
                    client,
                    id: session_id,
                    job: None,
                    default_hint: row_options.default_hint,
                },
                &class_id,
                view,
                row_options.limit,
                reference.filter(),
                &filters,
            )
            .await?
            .records;
            format
                .write(&records, io::stdout().lock())
                .map_err(Error::WriteViewRecords)?;
        }
        None => {}
    }
    Ok(())
}

async fn write_pipe(
    client: &Client,
    session_id: &str,
    name: &str,
    watch_interval: Option<Duration>,
) -> Result<(), Error> {
    let mut drained = false;
    loop {
        let next_poll = watch_interval.map(|interval| tokio::time::Instant::now() + interval);
        let text = client
            .pipe_text_get(session_id, name)
            .await
            .map_err(|source| Error::ReadPipe {
                name: name.to_owned(),
                source,
            })?;
        if text.is_empty() {
            if watch_interval.is_none() {
                return Ok(());
            }
            drained = true;
        } else {
            let written = tokio::task::spawn_blocking(move || {
                let mut output = io::stdout().lock();
                output.write_all(text.as_bytes())?;
                output.flush()
            })
            .await
            .map_err(|error| Error::WritePipe(io::Error::other(error)))?;
            match written {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Err(error) => return Err(Error::WritePipe(error)),
            }
        }

        if drained && let Some(next_poll) = next_poll {
            tokio::time::sleep_until(next_poll).await;
        }
    }
}

async fn load_classes(
    client: &Client,
    session_id: &str,
) -> Result<(Vec<Class>, Vec<Class>, Duration), Error> {
    let (types, types_elapsed) = time_request(client.types_get(session_id)).await;
    let types = types.map_err(Error::LoadClasses)?;
    let (guides, guides_elapsed) = time_request(client.guides_get(session_id)).await;
    let guides = guides.map_err(Error::LoadGuides)?;
    Ok((types, guides, types_elapsed + guides_elapsed))
}

async fn time_request<T>(request: impl Future<Output = T>) -> (T, Duration) {
    let started = Instant::now();
    let result = request.await;
    (result, started.elapsed())
}

fn connection_setting(
    value: Option<String>,
    sources: &'static str,
    prompt: &str,
    secret: bool,
) -> Result<String, Error> {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        return Ok(value);
    }
    if !terminal::is_interactive() {
        return Err(Error::MissingConnectionSetting(sources));
    }
    loop {
        let value = terminal::prompt(prompt, secret)?;
        if !value.is_empty() {
            return Ok(value);
        }
    }
}
