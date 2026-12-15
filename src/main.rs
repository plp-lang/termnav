mod classes;
mod export;
mod names;
mod terminal;
mod view_filter;
mod view_records;

use std::{io, process::ExitCode};

use as2mca_api::{client::Client, error::Error as ApiError, responses::Class};
use clap::{Parser, Subcommand};
use thiserror::Error;

#[derive(Parser)]
#[command(version, about = "Терминальный клиент сервера приложений 2MCA")]
struct Args {
    #[command(subcommand)]
    mode: Option<Mode>,

    #[arg(
        long,
        global = true,
        env = "TERMNAV_URL",
        default_value = "http://localhost:3000/platform2mca/"
    )]
    url: String,

    #[arg(long, global = true, env = "TERMNAV_USERNAME")]
    username: Option<String>,

    #[arg(long, global = true, env = "TERMNAV_PASSWORD", hide_env_values = true)]
    password: Option<String>,

    /// Максимальное число записей представления
    #[arg(long, global = true, env = "TERMNAV_ROWS_LIMIT", default_value_t = 300)]
    rows_limit: i64,
}

#[derive(Subcommand)]
enum Mode {
    /// Открыть интерактивный интерфейс
    Tui {
        /// Короткое имя класса или фильтр списка классов
        #[arg(value_name = "КЛАСС")]
        class_short_name: Option<String>,
        /// Короткое имя представления или фильтр списка представлений
        #[arg(value_name = "ПРЕДСТАВЛЕНИЕ")]
        view_short_name: Option<String>,
    },
    /// Вывести список всех классов
    Classes {
        /// Поиск по короткому и полному имени без учёта регистра
        #[arg(short, long, value_name = "ТЕКСТ")]
        search: Option<String>,
    },
    /// Вывести колонки и записи представления
    View {
        /// Короткое имя класса
        #[arg(value_name = "КЛАСС")]
        class_id: String,
        /// Короткое имя представления
        #[arg(value_name = "ПРЕДСТАВЛЕНИЕ")]
        view_short_name: String,
        /// Формат выгрузки записей в stdout (без флага: TSV)
        #[arg(short, long, value_enum)]
        output: Option<export::Format>,
    },
    /// Вывести список представлений класса
    #[command(visible_alias = "views")]
    Class {
        /// Короткое имя класса
        #[arg(value_name = "КЛАСС")]
        class_id: String,
        /// Поиск по короткому и полному имени представления без учёта регистра
        #[arg(short, long, value_name = "ТЕКСТ")]
        search: Option<String>,
    },
}

#[derive(Debug, Error)]
enum Error {
    #[error("Укажите {0}: интерактивный терминал недоступен")]
    MissingCredential(&'static str),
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
    #[error(transparent)]
    LoadViewRecords(#[from] view_records::Error),
    #[error("Не удалось вывести записи представления: {0}")]
    WriteViewRecords(#[source] io::Error),
    #[error("Не удалось закрыть сессию 2MCA: {0}")]
    CloseSession(#[source] ApiError),
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<(), Error> {
    if matches!(args.mode, Some(Mode::Tui { .. })) {
        if !terminal::is_interactive() {
            return Err(Error::NoTerminal);
        }
        terminal::check_input()?;
    }

    let username = credential(
        args.username,
        "--username или TERMNAV_USERNAME",
        "Логин: ",
        false,
    )?;
    let password = credential(
        args.password,
        "--password или TERMNAV_PASSWORD",
        "Пароль: ",
        true,
    )?;

    let client = Client::new(&args.url).map_err(Error::Client)?;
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
        &session.session_id,
        args.rows_limit,
        &username,
        &args.url,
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
    session_id: &str,
    rows_limit: i64,
    username: &str,
    url: &str,
) -> Result<(), Error> {
    match mode {
        Some(Mode::Tui {
            class_short_name,
            view_short_name,
        }) => {
            terminal::show_classes(
                client,
                session_id,
                rows_limit,
                class_short_name.as_deref(),
                view_short_name.as_deref(),
                username,
                url,
            )
            .await?;
        }
        Some(Mode::Classes { search }) => {
            let (types, guides) = load_classes(client, session_id).await?;
            let rows = classes::merge(&types, &guides);
            let matches = names::matching(rows.into_iter(), search.as_deref().unwrap_or_default());
            names::write_list(io::stdout().lock(), matches).map_err(Error::WriteClasses)?;
        }
        Some(Mode::Class { class_id, search }) => {
            let views = client
                .class_views_get(session_id, &class_id)
                .await
                .map_err(Error::LoadViews)?;
            let matches = names::matching(views.iter(), search.as_deref().unwrap_or_default());
            names::write_list(io::stdout().lock(), matches).map_err(Error::WriteViews)?;
        }
        Some(Mode::View {
            class_id,
            view_short_name,
            output,
        }) => {
            let views = client
                .class_views_get(session_id, &class_id)
                .await
                .map_err(Error::LoadViews)?;
            let Some(view) = views.iter().find(|view| view.short_name == view_short_name) else {
                return Err(Error::ViewNotFound {
                    class: class_id,
                    view: view_short_name,
                });
            };
            let records =
                view_records::load(client, session_id, &class_id, view, rows_limit, None).await?;
            let stdout = io::stdout().lock();
            match output {
                Some(format) => format.write(&records, stdout),
                None => records.write_tsv(stdout),
            }
            .map_err(Error::WriteViewRecords)?;
        }
        None => {}
    }
    Ok(())
}

async fn load_classes(
    client: &Client,
    session_id: &str,
) -> Result<(Vec<Class>, Vec<Class>), Error> {
    let types = client
        .types_get(session_id)
        .await
        .map_err(Error::LoadClasses)?;
    let guides = client
        .guides_get(session_id)
        .await
        .map_err(Error::LoadGuides)?;
    Ok((types, guides))
}

fn credential(
    value: Option<String>,
    sources: &'static str,
    prompt: &str,
    secret: bool,
) -> Result<String, Error> {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        return Ok(value);
    }
    if !terminal::is_interactive() {
        return Err(Error::MissingCredential(sources));
    }
    loop {
        let value = terminal::prompt(prompt, secret)?;
        if !value.is_empty() {
            return Ok(value);
        }
    }
}
