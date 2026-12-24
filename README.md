# Termnav

Терминальный клиент сервера приложений 2MCA.

## Конфигурация

Termnav автоматически читает `%APPDATA%\termnav\config.toml` в Windows и
`$XDG_CONFIG_HOME/termnav/config.toml` в Unix (`~/.config/termnav/config.toml`,
если `XDG_CONFIG_HOME` не задан). При первом обычном запуске CLI или TUI
Termnav создаёт отсутствующий файл со стандартными настройками и
закомментированным примером профиля. Существующий файл не перезаписывается.
Через `--config-path <путь>` можно выбрать другой, уже существующий файл.

```toml
url = "http://localhost:3000/platform2mca/"
username = "operator"
rows_limit = 300
hint = ""
pipe_interval = 1

[profiles.test]
url = "https://test.example.org/platform2mca/"
username = "test-operator"
rows_limit = 100
```

Все настройки верхнего уровня необязательны. Для каждого профиля нужно
указать `url` и `username`; `rows_limit`, `hint` и `pipe_interval` можно
унаследовать из общих настроек. `pipe_interval` задаётся в целых секундах.

```console
termnav --profile test classes
termnav tui --profile test
termnav --config-path ./settings.toml --profile test tui
```

Приоритет настроек: **флаг → переменная окружения → выбранный профиль →
общие настройки TOML → встроенное значение**. Например, если задан
`TERMNAV_URL`, он переопределит URL выбранного профиля.

Пароль передаётся через `--password`, `TERMNAV_PASSWORD` или вводится в
интерактивном терминале. Ключ `password` в TOML недопустим.
