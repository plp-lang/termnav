use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use tempfile::NamedTempFile;
use thiserror::Error;

const DEFAULT_CONFIG: &str = r#"# Конфигурация Termnav
# url = "https://example.org/platform2mca/"
# username = "operator"
rows_limit = 300
hint = ""
pipe_interval = 1

# Пример профиля для запуска с --profile test:
# [profiles.test]
# url = "https://test.example.org/platform2mca/"
# username = "test-operator"
"#;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) url: Option<String>,
    pub(crate) username: Option<String>,
    pub(crate) rows_limit: Option<i64>,
    pub(crate) hint: Option<String>,
    pub(crate) pipe_interval: Option<i64>,
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    url: String,
    username: String,
    rows_limit: Option<i64>,
    hint: Option<String>,
    pipe_interval: Option<i64>,
}

#[derive(Debug, Error)]
pub(crate) enum Error {
    #[error("Не удалось прочитать файл конфигурации {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("Не удалось создать файл конфигурации {path}: {source}")]
    Create { path: PathBuf, source: io::Error },
    #[error("Некорректный TOML или недопустимые настройки в файле конфигурации {path}{location}")]
    Parse { path: PathBuf, location: String },
    #[error("Профиль {0:?} не найден в конфигурации")]
    UnknownProfile(String),
}

impl Config {
    pub(crate) fn load(path: Option<&Path>, profile: Option<&str>) -> Result<Self, Error> {
        let mut config = if let Some(path) = path {
            Self::read(path.to_path_buf(), None)?
        } else if let Some(dir) = default_directory() {
            Self::read(dir.join("config.toml"), Some(&dir))?
        } else {
            Self::default()
        };
        if let Some(name) = profile {
            let profile = config
                .profiles
                .remove(name)
                .ok_or_else(|| Error::UnknownProfile(name.to_owned()))?;
            config.url = Some(profile.url);
            config.username = Some(profile.username);
            config.rows_limit = profile.rows_limit.or(config.rows_limit);
            config.hint = profile.hint.or(config.hint);
            config.pipe_interval = profile.pipe_interval.or(config.pipe_interval);
        }
        Ok(config)
    }

    fn read(path: PathBuf, create_in: Option<&Path>) -> Result<Self, Error> {
        let text = match (fs::read_to_string(&path), create_in) {
            (Err(error), Some(dir)) if error.kind() == io::ErrorKind::NotFound => {
                create_default_config(dir, &path).map_err(|source| Error::Create {
                    path: path.clone(),
                    source,
                })?;
                fs::read_to_string(&path)
            }
            (result, _) => result,
        }
        .map_err(|source| Error::Read {
            path: path.clone(),
            source,
        })?;
        toml::from_str(&text).map_err(|error| {
            // TOML diagnostics can quote the input, including a rejected password.
            let location = error
                .span()
                .and_then(|span| text.get(..span.start))
                .map(|prefix| {
                    let line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
                    let last_line = prefix.rsplit('\n').next().unwrap_or_default();
                    let column = last_line.chars().count() + 1;
                    format!(" (строка {line}, столбец {column})")
                })
                .unwrap_or_default();
            Error::Parse { path, location }
        })
    }
}

fn create_default_config(dir: &Path, path: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(DEFAULT_CONFIG.as_bytes())?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        // Another instance may have created the file after our first read.
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

fn default_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = absolute_env_path("APPDATA");
    #[cfg(not(windows))]
    let base = absolute_env_path("XDG_CONFIG_HOME")
        .or_else(|| absolute_env_path("HOME").map(|home| home.join(".config")));
    base.map(|base| base.join("termnav"))
}

fn absolute_env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}
