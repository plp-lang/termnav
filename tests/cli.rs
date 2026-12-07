use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn termnav() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_termnav"));
    command
        .env_remove("TERMNAV_URL")
        .env_remove("TERMNAV_USERNAME")
        .env_remove("TERMNAV_PASSWORD")
        .stdin(Stdio::null());
    command
}

#[test]
fn missing_password_without_a_terminal_reports_how_to_supply_it() {
    let output = termnav().args(["--username", "test"]).output().unwrap();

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
fn singular_view_command_is_rejected() {
    let output = termnav().args(["view", "ACCOUNT"]).output().unwrap();

    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn class_command_searches_both_view_names_for_the_requested_class() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (finished, completion) = mpsc::channel();
    let server = thread::spawn(move || {
        let responses = [
            ("GET /authbasic ", ""),
            (
                "<SessionInit",
                r#"<Response><Session ID="sess" DebugPipeName="pipe"/></Response>"#,
            ),
            (
                r#"<ClassViewsGet SessionID="sess" ClassID="ACCOUNT""#,
                r#"<Response><Views>
                <View ID="1" ShortName="СЧЁТ_ОБЩ" Name="Обзор" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
                <View ID="2" ShortName="DETAIL" Name="Банковские счёта" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
                <View ID="3" ShortName="OTHER" Name="Настройки" IsDefault="0" Properties="" Distance="0" ObjectRights="0" ToPrinter="0" ToFile="0"/>
                </Views></Response>"#,
            ),
            (
                r#"<Disconnect SessionID="sess""#,
                "<Response><Done/></Response>",
            ),
        ];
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
            assert!(request.contains(expected_request), "{request}");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nSet-Cookie: JSESSIONID=test; Path=/\r\nContent-Length: {}\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        }
        finished.send(()).unwrap();
    });

    let output = termnav()
        .args(["class", "ACCOUNT", "-s", "сЧёТ"])
        .env("TERMNAV_USERNAME", "test")
        .env("TERMNAV_PASSWORD", "test")
        .env("TERMNAV_URL", url)
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    completion
        .recv_timeout(Duration::from_secs(5))
        .expect("the fixture did not receive all requests, including Disconnect");
    server.join().unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Короткое имя\tПолное имя\nСЧЁТ_ОБЩ\tОбзор\nDETAIL\tБанковские счёта\n"
    );
}
