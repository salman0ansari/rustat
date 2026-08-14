use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub struct SettingsStore {
    path: Option<PathBuf>,
    values: BTreeMap<String, String>,
}

impl SettingsStore {
    pub fn load_default() -> Self {
        Self::load_from(default_settings_path())
    }

    fn load_from(path: Option<PathBuf>) -> Self {
        let values = path
            .as_deref()
            .and_then(|path| fs::read_to_string(path).ok())
            .map(|contents| parse_settings(&contents))
            .unwrap_or_default();
        Self { path, values }
    }

    pub fn get_list(&self, key: &str) -> Vec<&str> {
        self.values
            .get(key)
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn set_list<'a>(&mut self, key: &str, values: impl IntoIterator<Item = &'a str>) {
        self.values.insert(
            key.to_owned(),
            values.into_iter().collect::<Vec<_>>().join(","),
        );
    }

    pub fn get_bool(&self, key: &str) -> bool {
        self.values
            .get(key)
            .is_some_and(|value| matches!(value.as_str(), "true" | "1" | "yes"))
    }

    pub fn set_bool(&mut self, key: &str, value: bool) {
        self.values.insert(key.to_owned(), value.to_string());
    }

    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = temporary_path(path);
        let mut contents = String::from("# Rustat settings — managed by the application.\n");
        for (key, value) in &self.values {
            contents.push_str(key);
            contents.push('=');
            contents.push_str(value);
            contents.push('\n');
        }
        fs::write(&temporary, contents)?;
        fs::rename(temporary, path)
    }
}

fn default_settings_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .map(|directory| directory.join("rustat/settings.conf"))
}

fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("settings.conf"));
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

fn parse_settings(contents: &str) -> BTreeMap<String, String> {
    contents
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            (!key.is_empty()).then(|| (key.to_owned(), value.trim().to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parser_ignores_comments_and_malformed_lines() {
        let values =
            parse_settings("# comment\nprocess.columns=pid,name,cpu\nmalformed\n =ignored\n");
        assert_eq!(values.get("process.columns").unwrap(), "pid,name,cpu");
        assert_eq!(values.len(), 1);
    }

    #[test]
    fn list_values_round_trip_through_disk() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rustat-settings-test-{}-{unique}/settings.conf",
            std::process::id()
        ));
        let mut store = SettingsStore::load_from(Some(path.clone()));
        store.set_list("process.columns", ["pid", "name", "cpu"]);
        store.save().unwrap();

        let loaded = SettingsStore::load_from(Some(path.clone()));
        assert_eq!(
            loaded.get_list("process.columns"),
            vec!["pid", "name", "cpu"]
        );
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn booleans_round_trip_and_default_to_false() {
        let mut store = SettingsStore::default();
        assert!(!store.get_bool("developer.render_diagnostics"));
        store.set_bool("developer.render_diagnostics", true);
        assert!(store.get_bool("developer.render_diagnostics"));
        store.set_bool("developer.render_diagnostics", false);
        assert!(!store.get_bool("developer.render_diagnostics"));
    }
}
