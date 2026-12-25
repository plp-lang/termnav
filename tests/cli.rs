use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn termnav() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_termnav"));
    command
        .env_remove("TERMNAV_URL")
        .env_remove("TERMNAV_USERNAME")
        .env_remove("TERMNAV_PASSWORD")
        .env_remove("TERMNAV_ROWS_LIMIT")
        .env_remove("TERMNAV_HINT")
        .env_remove("TERMNAV_PIPE_INTERVAL")
        .env_remove("APPDATA")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .stdin(Stdio::null());
    command
}

#[test]
fn missing_url_without_a_terminal_reports_how_to_supply_it() {
    let output = termnav().arg("classes").output().unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--url"), "{stderr}");
    assert!(stderr.contains("TERMNAV_URL"), "{stderr}");
    assert!(stderr.contains("url в конфигурации"), "{stderr}");
}

#[test]
fn missing_password_without_a_terminal_reports_how_to_supply_it() {
    let output = termnav()
        .args([
            "--url",
            "https://example.org/platform2mca/",
            "--username",
            "test",
        ])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--password"), "{stderr}");
    assert!(stderr.contains("TERMNAV_PASSWORD"), "{stderr}");
}

#[test]
fn credentials_from_env_reach_client_creation() {
    let output = termnav()
        .env("TERMNAV_USERNAME", "test")
        .env("TERMNAV_PASSWORD", "test")
        .env("TERMNAV_URL", "invalid-url")
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("Не удалось создать клиент 2MCA"),
        "{stderr}"
    );
    assert!(!stderr.contains("TERMNAV_PASSWORD"), "{stderr}");
}

#[test]
fn first_launch_creates_a_default_config_for_cli_and_tui() {
    for mode in ["classes", "tui"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("termnav").join("config.toml");
        let launch = || {
            termnav()
                .env("APPDATA", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .env("TERMNAV_USERNAME", "test")
                .arg(mode)
                .output()
                .unwrap()
        };

        let output = launch();
        let contents = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
        let config: toml::Table = toml::from_str(&contents).unwrap();
        assert_eq!(config["rows_limit"].as_integer(), Some(300));
        assert!(!config.contains_key("url"));
        assert!(!config.contains_key("password"));

        let edited = format!("{contents}\n# User edit\n");
        std::fs::write(&path, &edited).unwrap();
        launch();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }
}

#[test]
fn config_supplies_connection_settings_without_a_profile() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("termnav").join("config.toml");
    std::fs::create_dir(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "username = 'config-user'\nurl = 'invalid-url'\n").unwrap();

    let output = termnav()
        .env("APPDATA", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("TERMNAV_PASSWORD", "test")
        .arg("classes")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Не удалось создать клиент 2MCA"),
        "{stderr}"
    );
}

#[test]
fn profile_overrides_global_config_and_respects_env_and_flags() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.toml");
    std::fs::write(
        &config,
        "pipe_interval = 0\n[profiles.test]\nusername = 'profile-user'\n\
         url = 'invalid-url'\npipe_interval = 2\n",
    )
    .unwrap();

    for (env_interval, flag_interval, expected) in [
        (None, None, "Не удалось создать клиент 2MCA"),
        (Some("0"), None, "--pipe-interval"),
        (Some("0"), Some("3"), "Не удалось создать клиент 2MCA"),
    ] {
        let mut command = termnav();
        command
            .arg("--config-path")
            .arg(&config)
            .args(["classes", "--profile", "test"])
            .env("TERMNAV_PASSWORD", "test");
        if let Some(interval) = env_interval {
            command.env("TERMNAV_PIPE_INTERVAL", interval);
        }
        if let Some(interval) = flag_interval {
            command.args(["--pipe-interval", interval]);
        }
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{stderr}");
    }
}

#[test]
fn rows_limit_flag_overrides_invalid_env_on_either_side_of_a_subcommand() {
    for args in [
        ["--rows-limit", "2", "classes"],
        ["classes", "--rows-limit", "2"],
    ] {
        let output = termnav()
            .args(args)
            .env("TERMNAV_ROWS_LIMIT", "invalid")
            .env("TERMNAV_USERNAME", "test")
            .env("TERMNAV_PASSWORD", "test")
            .env("TERMNAV_URL", "invalid-url")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Не удалось создать клиент 2MCA"),
            "{stderr}"
        );
    }
}

#[test]
fn tui_reports_an_unknown_profile_before_checking_the_terminal() {
    let config = tempfile::NamedTempFile::new().unwrap();
    let output = termnav()
        .args(["tui", "--config-path"])
        .arg(config.path())
        .args(["--profile", "unknown-profile"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Профиль") && stderr.contains("unknown-profile"),
        "{stderr}"
    );
}

#[test]
fn invalid_config_is_reported_without_echoing_its_contents() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.toml");
    for contents in [
        "password = 'sensitive-value'",
        "[profiles.test]\nusername = 'user'\nurl = 'invalid-url'\npassword = 'sensitive-value'",
        "password = 'sensitive-value",
        "[profiles.test]\nusername = 'user'",
    ] {
        std::fs::write(&config, contents).unwrap();
        let output = termnav()
            .arg("--config-path")
            .arg(&config)
            .args(["--username", "user"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("конфигураци") && stderr.contains("settings.toml"),
            "{stderr}"
        );
        assert!(!stderr.contains("sensitive-value"), "{stderr}");
    }
}

#[test]
fn an_explicitly_selected_config_must_exist() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.toml");
    let output = termnav()
        .env("APPDATA", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .arg("--config-path")
        .arg(&missing)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("конфигураци") && stderr.contains("missing.toml"),
        "{stderr}"
    );
    assert!(!missing.exists());
    assert!(!dir.path().join("termnav").exists());
}

#[test]
fn classes_command_has_no_class_argument() {
    let output = termnav().args(["classes", "--help"]).output().unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("Usage: ") && line.ends_with(" classes [OPTIONS]")),
        "{stdout}"
    );
}

#[test]
fn tui_accepts_up_to_two_positional_names() {
    for names in [&[][..], &["CLIENTS"][..], &["CLIENTS", "ACTIVE"][..]] {
        let output = termnav().arg("tui").args(names).output().unwrap();

        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("Для TUI нужен интерактивный терминал"),
            "{names:?}: {stderr}"
        );
    }

    let output = termnav()
        .args(["tui", "CLIENTS", "ACTIVE", "extra"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn listing_commands_accept_both_search_flags() {
    for command in [
        &["classes"][..],
        &["class", "ACCOUNT"],
        &["views", "ACCOUNT"],
    ] {
        for flag in ["-s", "--search"] {
            let output = termnav()
                .args(command)
                .args([flag, "Банковский счёт"])
                .env("TERMNAV_USERNAME", "test")
                .env("TERMNAV_PASSWORD", "test")
                .env("TERMNAV_URL", "invalid-url")
                .output()
                .unwrap();

            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(
                stderr.contains("Не удалось создать клиент 2MCA"),
                "{command:?} {flag}: {stderr}"
            );
        }
    }
}

#[test]
fn views_is_advertised_as_an_alias_for_class() {
    let output = termnav().arg("--help").output().unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.lines().any(|line| {
            line.split_whitespace().next() == Some("class") && line.contains("[alias: views]")
        }),
        "{stdout}"
    );
}

#[test]
fn view_listing_requires_a_class_name() {
    for command in ["class", "views"] {
        let output = termnav().arg(command).output().unwrap();

        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("<КЛАСС>"), "{stderr}");
    }
}

#[test]
fn view_records_requires_a_view_name() {
    let output = termnav().args(["view", "ACCOUNT"]).output().unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("<ПРЕДСТАВЛЕНИЕ>"));
}

const PIPE_REQUEST: &str = r#"<PipeTextGet SessionID="sess" PipeName="other""#;
const EMPTY_PIPE: &str = r#"<Response><PipeText Value=""/></Response>"#;

#[test]
fn pipe_drains_the_named_channel_without_adding_separators() {
    let mut command = termnav();
    command.args(["pipe", "other"]);
    let output = run_with_api(
        command,
        vec![
            (
                PIPE_REQUEST,
                r#"<Response><PipeText Value="При"/></Response>"#,
            ),
            (
                PIPE_REQUEST,
                r#"<Response><PipeText Value="вет&#10;"/></Response>"#,
            ),
            (PIPE_REQUEST, EMPTY_PIPE),
        ],
        true,
    );
    assert_eq!(output.stdout, "Привет\n".as_bytes());
    assert!(output.stderr.is_empty());
}

#[test]
fn pipe_watch_keeps_the_interval_even_after_receiving_text() {
    let mut command = termnav();
    command
        .args(["pipe", "other", "-w", "--pipe-interval", "1"])
        .env("TERMNAV_PIPE_INTERVAL", "invalid");
    let start = Instant::now();
    let output = run_with_api(
        command,
        vec![
            (PIPE_REQUEST, EMPTY_PIPE),
            (
                PIPE_REQUEST,
                r#"<Response><PipeText Value="new"/></Response>"#,
            ),
            (PIPE_REQUEST, "<Response><Done/></Response>"),
        ],
        false,
    );
    assert!(start.elapsed() >= Duration::from_secs(2));
    assert_eq!(output.stdout, b"new");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Не удалось прочитать канал"));
}

#[test]
fn pipe_interval_rejects_zero_from_the_environment() {
    let output = termnav()
        .args(["pipe", "other", "--watch"])
        .env("TERMNAV_PIPE_INTERVAL", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--pipe-interval"));
}

#[test]
fn class_command_searches_both_view_names_for_the_requested_class() {
    let mut command = termnav();
    command.args(["class", "ACCOUNT", "-s", "сЧёТ"]);
    let output = run_with_api(
        command,
        vec![(
            r#"<ClassViewsGet SessionID="sess" ClassID="ACCOUNT""#,
            r#"<Response><Views>
                <View ID="1" ShortName="СЧЁТ_ОБЩ" Name="Обзор" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
                <View ID="2" ShortName="DETAIL" Name="Банковские счёта" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
                <View ID="3" ShortName="OTHER" Name="Настройки" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
                </Views></Response>"#,
        )],
        true,
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Короткое имя\tПолное имя\nСЧЁТ_ОБЩ\tОбзор\nDETAIL\tБанковские счёта\n"
    );
}

const VIEW_LOOKUP: (&str, &str) = (
    r#"<ClassViewsGet SessionID="sess" ClassID="ACCOUNT""#,
    r#"<Response><Views>
    <View ID="42" ShortName="DETAIL" Name="Детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
    </Views></Response>"#,
);

#[test]
fn classes_inspect_exports_matching_class_metadata_as_csv() {
    let mut command = termnav();
    command.args(["classes", "-i", "-o", "csv", "-s", "валют"]);
    let output = run_with_api(
        command,
        vec![
            (
                r#"<TypesGet SessionID="sess""#,
                r#"<Response><Types>
                <Class ID="NUMBER" Name="Число" BaseClassID="" EntityID="" IsKernelType="1" ClassInterface="" Flags="0000000000000000000000000"/>
                </Types></Response>"#,
            ),
            (
                r#"<GuidesGet SessionID="sess""#,
                r#"<Response><Guides>
                <Class ID="CURRENCY" Name="Валюты" BaseClassID="" EntityID="CURRENCY" IsKernelType="0" ClassInterface="" Flags="0000000000000000000000000" GroupID="FINANCE"/>
                </Guides></Response>"#,
            ),
        ],
        true,
    );
    let mut csv = csv::Reader::from_reader(output.stdout.as_slice());
    assert_eq!(csv.headers().unwrap().get(13), Some("GroupID"));
    let rows = csv.records().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| (&row[0], &row[1], &row[13]))
            .collect::<Vec<_>>(),
        [("CURRENCY", "Валюты", "FINANCE")]
    );
}

#[test]
fn views_alias_inspect_exports_view_metadata() {
    let mut command = termnav();
    command.args(["views", "ACCOUNT", "--inspect", "--search", "детали"]);
    let output = run_with_api(command, vec![VIEW_LOOKUP], true);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<_> = stdout.lines().collect();
    assert_eq!(rows.len(), 2, "{stdout}");
    assert!(
        rows[0].starts_with("ID\tName\tShortName\tIsDefault\t"),
        "{stdout}"
    );
    assert!(rows[1].starts_with("42\tДетали\tDETAIL\t"), "{stdout}");
}

#[test]
fn view_inspect_exports_only_column_metadata_in_position_order() {
    let mut command = termnav();
    command.args(["view", "ACCOUNT", "DETAIL", "-i"]);
    let output = run_with_api(
        command,
        vec![
            VIEW_LOOKUP,
            (
                r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
                r#"<Response><Columns>
                <Column Name="Скрытая" Width="12" Align="0" Position="2" Qual="HIDDEN" Alias="U_NOTE" Base="STRING" IsSizeable="1" IsInvisible="1" AbilityPerformOperation="false"/>
                <Column Name="Имя" Width="12" Align="0" Position="1" Qual="NAME" Alias="C_NAME" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                </Columns></Response>"#,
            ),
        ],
        true,
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout
            .lines()
            .map(|row| row.split('\t').next().unwrap())
            .collect::<Vec<_>>(),
        ["Name", "Имя", "Скрытая"]
    );
    assert!(
        !stdout
            .lines()
            .next()
            .unwrap()
            .split('\t')
            .any(|field| { matches!(field, "Record" | "Value" | "Reference") })
    );
}

#[test]
fn view_inspect_exports_an_xlsx_even_when_there_are_no_columns() {
    let mut command = termnav();
    command.args(["view", "ACCOUNT", "DETAIL", "--inspect", "--output", "xlsx"]);
    let output = run_with_api(
        command,
        vec![
            VIEW_LOOKUP,
            (
                r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
                r#"<Response><Columns/></Response>"#,
            ),
        ],
        true,
    );
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(output.stdout)).unwrap();
    let mut xml = String::new();
    archive
        .by_name("xl/worksheets/sheet1.xml")
        .unwrap()
        .read_to_string(&mut xml)
        .unwrap();
    assert!(xml.contains(r#"<dimension ref="A1:P1"/>"#), "{xml}");
}

#[test]
fn view_inspect_rejects_record_filters_before_connecting() {
    for args in [
        ["--filter", "C_1=1"],
        ["--extra-filter", "C_1 = 1"],
        ["--id", "42"],
        ["--collection-id", "42"],
    ] {
        let output = termnav()
            .args(["view", "ACCOUNT", "DETAIL", "--inspect"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--inspect") && stderr.contains(args[0]),
            "{stderr}"
        );
        assert!(stderr.contains("cannot be used with"), "{stderr}");
    }
}

#[test]
fn view_exports_loaded_records_to_stdout() {
    for (flag, format, expected) in [
        (
            Some("-o"),
            "tsv",
            "Имя\tИмя\nАнна & <А>\tстрока, \"цитата\" ещё\n\t001\n",
        ),
        (
            Some("--output"),
            "csv",
            "Имя,Имя\nАнна & <А>,\"строка, \"\"цитата\"\"\nещё\"\n,001\n",
        ),
        (
            None,
            "tsv",
            "Имя\tИмя\nАнна & <А>\tстрока, \"цитата\" ещё\n\t001\n",
        ),
        (Some("--output"), "xlsx", ""),
    ] {
        let mut command = termnav();
        command
            .args(["view", "ACCOUNT", "DETAIL"])
            .env("TERMNAV_ROWS_LIMIT", "2");
        if let Some(flag) = flag {
            command.args([flag, format]);
        }
        let output = run_with_api(
            command,
            vec![
                VIEW_LOOKUP,
                (
                    r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
                    r#"<Response><Columns>
                    <Column Name="Имя" Width="12" Align="0" Position="1" Qual="NAME" Alias="C_NAME" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                    <Column Name="Имя" Width="12" Align="0" Position="2" Qual="NOTE" Alias="C_NOTE" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                    </Columns></Response>"#,
                ),
                (
                    r#"<ViewDataGetCancelable SessionID="sess" ViewShortName="DETAIL" ClassID="ACCOUNT" Hint="" AllowTimestampMilliseconds="true" RowsLimit="2""#,
                    r#"<Response><ViewData>
                    <Row><RowItem ColumnName="C_1" Value="Анна &amp; &lt;А&gt;"/><RowItem ColumnName="C_2" Value="строка, &quot;цитата&quot;&#10;ещё"/></Row>
                    <Row><RowItem ColumnName="C_2" Value="001"/></Row>
                    </ViewData></Response>"#,
                ),
            ],
            true,
        );
        if format == "xlsx" {
            assert!(output.stdout.starts_with(b"PK\x03\x04"));
            let sheet = b"xl/worksheets/sheet1.xml";
            assert!(output.stdout.windows(sheet.len()).any(|name| name == sheet));
        } else {
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                expected,
                "{format}"
            );
        }
        assert!(output.stderr.is_empty(), "{format}: {:?}", output.stderr);
    }
}

#[test]
fn view_uses_metadata_before_global_hint_defaults() {
    for (hints, flags, env, expected) in [
        (
            Some("METADATA_ROWS"),
            vec!["--hint", "CLI_ROWS"],
            Some("ENV_ROWS"),
            "METADATA_ROWS",
        ),
        (
            Some("  "),
            vec!["--hint", "CLI_ROWS"],
            Some("ENV_ROWS"),
            "CLI_ROWS",
        ),
        (None, vec![], Some("ENV_ROWS"), "ENV_ROWS"),
        (None, vec![], None, ""),
    ] {
        let mut command = termnav();
        command.args(["view", "ACCOUNT", "DETAIL"]).args(flags);
        if let Some(env) = env {
            command.env("TERMNAV_HINT", env);
        }
        let views = if let Some(hints) = hints {
            VIEW_LOOKUP
                .1
                .replace("<View ", &format!("<View Hints=\"{hints}\" "))
        } else {
            VIEW_LOOKUP.1.to_owned()
        };
        let request = format!(
            r#"<ViewDataGetCancelable SessionID="sess" ViewShortName="DETAIL" ClassID="ACCOUNT" Hint="{expected}""#
        );
        run_with_api(
            command,
            vec![
                (VIEW_LOOKUP.0, &views),
                (
                    r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
                    "<Response><Columns/></Response>",
                ),
                (&request, "<Response><ViewData/></Response>"),
            ],
            true,
        );
    }
}

#[test]
fn view_export_rejects_json_and_xml() {
    for format in ["json", "xml"] {
        let output = termnav()
            .args(["view", "ACCOUNT", "DETAIL", "--output", format])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("tsv, csv, xlsx"));
    }
}

#[test]
fn view_records_align_visible_columns_and_send_configured_limit() {
    for (flag, env, expected_limit, data, expected_stdout) in [
        (
            Some("17"),
            Some("19"),
            "17",
            r#"<ViewData>
            <Row><RowItem ColumnName="ID" Value="42"/><RowItem ColumnName="CLASS_ID" Value="ACCOUNT"/><RowItem ColumnName="C_1" Value="Анна"/><RowItem ColumnName="U_1" Value="Скрыто"/><RowItem ColumnName="C_3" Value="Готово"/><RowItem ColumnName="REF3" Value="50"/></Row>
            <Row><RowItem ColumnName="C_3" Value="Открыто"/><RowItem ColumnName="C_2" Value="001-00"/><RowItem ColumnName="REF2" Value="51"/></Row>
            <Row><RowItem ColumnName="C_1" Value="Борис"/><RowItem ColumnName="C_2" Value=""/><RowItem ColumnName="C_3" Value="Готово"/></Row>
            </ViewData>"#,
            "Имя\tКод подразделения\tСтатус\nАнна\t\tГотово\n\t001-00\tОткрыто\nБорис\t\tГотово\n",
        ),
        (
            None,
            Some("19"),
            "19",
            "<ViewData/>",
            "Имя\tКод подразделения\tСтатус\n",
        ),
        (
            None,
            None,
            "300",
            "<ViewData/>",
            "Имя\tКод подразделения\tСтатус\n",
        ),
    ] {
        let mut command = termnav();
        command.args(["view", "ACCOUNT", "DETAIL"]);
        if let Some(limit) = flag {
            command.args(["--rows-limit", limit]);
        }
        if let Some(limit) = env {
            command.env("TERMNAV_ROWS_LIMIT", limit);
        }
        let request = format!(
            r#"<ViewDataGetCancelable SessionID="sess" ViewShortName="DETAIL" ClassID="ACCOUNT" Hint="" AllowTimestampMilliseconds="true" RowsLimit="{expected_limit}""#
        );
        let data = format!("<Response>{data}</Response>");
        let output = run_with_api(
            command,
            vec![
                VIEW_LOOKUP,
                (
                    r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
                    r#"<Response><Columns>
                    <Column Name="ID" Width="12" Align="0" Position="2" Qual="ID" Alias="C_ID" Base="NUMBER" IsSizeable="1" IsInvisible="2" AbilityPerformOperation="false"/>
                    <Column Name="Имя" Width="32" Align="0" Position="1" Qual="NAME" Alias="C_NAME" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                    <Column Name="Статус" Width="12" Align="0" Position="4" Qual="STATUS" Alias="C_STATUS" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                    <Column Name="Код подразделения" Width="12" Align="0" Position="3" Qual="DEPART.CODE" Alias="C_CODE" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                    </Columns></Response>"#,
                ),
                (&request, &data),
            ],
            true,
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected_stdout);
    }
}

#[test]
fn view_filters_the_first_request_using_visible_columns() {
    let mut command = termnav();
    command.args([
        "view",
        "ACCOUNT",
        "DETAIL",
        "--id",
        "42",
        "--collection-id",
        "items-01",
        "-f",
        "C_1 LIKE Иван%",
        "--filter",
        "C_1 LIKE   Петр%",
        "-f",
        "C_2=true",
        "-f",
        "C_3 IS NOT NULL",
        "--case-sensitive",
        "C_1",
    ]);
    let output = run_with_api(
        command,
        vec![
            VIEW_LOOKUP,
            (
                r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
                r#"<Response><Columns>
                <Column Name="Note" Width="32" Align="0" Position="4" Qual="NOTE" Alias="MEMO" Base="MEMO" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                <Column Name="ID" Width="12" Align="0" Position="2" Qual="ID" Alias="ID" Base="NUMBER" IsSizeable="1" IsInvisible="2" AbilityPerformOperation="false"/>
                <Column Name="Active" Width="12" Align="0" Position="3" Qual="ACTIVE" Alias="ACTIVE" Base="BOOLEAN" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                <Column Name="Name" Width="32" Align="0" Position="1" Qual="NAME" Alias="NAME" Base="STRING" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
                </Columns></Response>"#,
            ),
            (
                concat!(
                    r#"<CollectionFilter CollectionID="items-01"/><ObjectFilter ObjectID="42"/>"#,
                    r#"<UserFilter><AND><OR><SimpleFilter ColumnName="C_1" Operator="LIKE" Value="Иван%"/>"#,
                    r#"<SimpleFilter ColumnName="C_1" Operator="LIKE" Value="  Петр%"/></OR>"#,
                    r#"<SimpleFilter ColumnName="C_2" Operator="=" Value="1"/>"#,
                    r#"<CaseInsensitiveFilter ColumnName="C_3" Operator="IS NOT NULL"/></AND></UserFilter>"#,
                ),
                r#"<Response><ViewData><Row><RowItem ColumnName="C_1" Value="Иван"/></Row></ViewData></Response>"#,
            ),
        ],
        true,
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Name\tActive\tNote\nИван\t\t\n"
    );
}

#[test]
fn tui_filters_require_a_view_name() {
    let output = termnav()
        .args(["tui", "ACCOUNT", "-f", "C_1=Анна"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("<ПРЕДСТАВЛЕНИЕ>"), "{stderr}");
}

#[test]
fn view_rejects_invalid_filters_before_requesting_rows() {
    let columns = (
        r#"<ViewColumnsGet SessionID="sess" ViewID="42""#,
        r#"<Response><Columns>
        <Column Name="Active" Width="12" Align="0" Position="1" Qual="ACTIVE" Alias="ACTIVE" Base="BOOLEAN" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>
        </Columns></Response>"#,
    );
    for (flags, error) in [
        (
            ["-f", "C_2=false", "-f", "C_1=true"],
            "нет видимой колонки C_2",
        ),
        (
            ["-f", "C_1=true", "-f", "C_1 IS NULL"],
            "используйте один оператор",
        ),
        (
            ["-f", "C_1=false", "--case-sensitive", "C_1"],
            "только для STRING и MEMO",
        ),
        (["-f", "C_1>=1", "-f", "C_1>=2"], "Оператор недоступен"),
    ] {
        let mut command = termnav();
        command.args(["view", "ACCOUNT", "DETAIL"]).args(flags);
        let output = run_with_api(command, vec![VIEW_LOOKUP, columns], false);
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(error), "{stderr}");
    }
}

#[test]
fn view_with_filters_rejects_an_ambiguous_target() {
    let mut command = termnav();
    command.args(["view", "ACCOUNT", "DETAIL", "-f", "C_1=1"]);
    let views = VIEW_LOOKUP.1.replace(
        "</Views>",
        r#"<View ID="43" ShortName="DETAIL" Name="Другие детали" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/></Views>"#,
    );
    let output = run_with_api(command, vec![(VIEW_LOOKUP.0, &views)], false);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("неоднозначно"), "{stderr}");
}

#[test]
fn view_records_report_unknown_short_name_without_requesting_records() {
    let mut command = termnav();
    command.args(["view", "ACCOUNT", "UNKNOWN"]);
    let output = run_with_api(command, vec![VIEW_LOOKUP], false);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("UNKNOWN") && stderr.contains("ACCOUNT"),
        "{stderr}"
    );
    assert!(output.stdout.is_empty());
}

fn run_with_api(mut command: Command, requests: Vec<(&str, &str)>, success: bool) -> Output {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (finished, completion) = mpsc::channel();
    let responses: Vec<_> = requests
        .into_iter()
        .map(|(request, response)| (request.to_owned(), response.to_owned()))
        .collect();
    let server = thread::spawn(move || {
        let responses = [
            ("GET /authbasic ", ""),
            (
                "<SessionInit",
                r#"<Response><Session ID="sess" DebugPipeName="pipe"/></Response>"#,
            ),
        ]
        .into_iter()
        .map(|(request, response)| (request.to_owned(), response.to_owned()))
        .chain(responses)
        .chain(
            [(
                r#"<Disconnect SessionID="sess""#,
                "<Response><Done/></Response>",
            )]
            .map(|(request, response)| (request.to_owned(), response.to_owned())),
        );
        for (expected_request, response) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0;
            loop {
                let mut header = String::new();
                assert_ne!(reader.read_line(&mut header).unwrap(), 0);
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).unwrap();
            let request = request_line + &String::from_utf8(body).unwrap();
            assert!(request.contains(&expected_request), "{request}");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nSet-Cookie: JSESSIONID=test; Path=/\r\nContent-Length: {}\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        }
        finished.send(()).unwrap();
    });

    let output = command
        .env("TERMNAV_USERNAME", "test")
        .env("TERMNAV_PASSWORD", "test")
        .env("TERMNAV_URL", url)
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .unwrap();

    assert_eq!(
        output.status.success(),
        success,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    completion
        .recv_timeout(Duration::from_secs(5))
        .expect("the fixture did not receive all requests, including Disconnect");
    server.join().unwrap();
    output
}
