use std::fs::File;
use std::io::{BufReader, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use tempfile::NamedTempFile;

use crate::domain::settings::AppSettings;
use crate::persistence::session_store::SessionStore;

const SETTINGS_FILE_NAME: &str = "settings.json";

pub(crate) struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn from_session_store(session_store: &SessionStore) -> Self {
        Self::new(session_store.sibling_path(SETTINGS_FILE_NAME))
    }

    pub(crate) fn load(&self) -> Result<AppSettings> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AppSettings::default());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open settings file {}", self.path.display()));
            }
        };
        let settings: AppSettings = serde_json::from_reader(BufReader::new(file))
            .with_context(|| format!("parse settings file {}", self.path.display()))?;
        settings
            .validate()
            .with_context(|| format!("validate settings file {}", self.path.display()))?;
        Ok(settings)
    }

    pub(crate) fn save(&self, settings: &AppSettings) -> Result<()> {
        settings
            .validate()
            .context("validate settings before save")?;
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| anyhow!("settings path has no parent directory"))?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create settings directory {}", parent.display()))?;

        let serialized = serde_json::to_vec_pretty(settings).context("serialize settings")?;
        let mut temporary = NamedTempFile::new_in(parent)
            .with_context(|| format!("create temporary settings in {}", parent.display()))?;
        temporary
            .write_all(&serialized)
            .context("write temporary settings")?;
        temporary.flush().context("flush temporary settings")?;
        temporary
            .as_file()
            .sync_all()
            .context("sync temporary settings")?;
        temporary
            .persist(&self.path)
            .map_err(|error| error.error)
            .with_context(|| format!("replace settings file {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::settings::{DefaultDisplayMode, DefaultZoomMode};

    #[test]
    fn wheel_settings_store_defaults_round_trips_and_stays_separate_from_session() {
        use crate::domain::settings::DEFAULT_WHEEL_SCROLL_SPEED_PERCENT;

        let directory = tempfile::tempdir().unwrap();
        let settings_path = directory.path().join("settings.json");
        let store = SettingsStore::new(settings_path.clone());

        assert_eq!(store.load().unwrap(), AppSettings::default());
        assert_eq!(
            AppSettings::default().wheel_scroll_speed,
            DEFAULT_WHEEL_SCROLL_SPEED_PERCENT
        );

        let settings = AppSettings {
            wheel_scroll_speed: 175,
            ..AppSettings::default()
        };
        store.save(&settings).unwrap();
        assert_eq!(store.load().unwrap(), settings);

        let session_path = directory.path().join("session.json");
        SessionStore::new(session_path.clone())
            .save(&crate::domain::session::SessionState::default())
            .unwrap();
        let session_json = std::fs::read_to_string(session_path).unwrap();
        assert!(!session_json.contains("wheel_scroll_speed"));
        assert!(settings_path.is_file());
    }

    #[test]
    fn invalid_wheel_settings_are_rejected_without_affecting_the_default() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let store = SettingsStore::new(path.clone());

        std::fs::write(&path, "not json").unwrap();
        assert!(store.load().is_err());

        std::fs::write(&path, r#"{"wheel_scroll_speed": 24}"#).unwrap();
        assert!(store.load().is_err());
        std::fs::write(&path, r#"{"wheel_scroll_speed": 301}"#).unwrap();
        assert!(store.load().is_err());
        assert_eq!(AppSettings::default().wheel_scroll_speed, 100);
    }

    #[test]
    fn settings_round_trip_all_fields() {
        let settings = AppSettings {
            wheel_scroll_speed: 150,
            default_display_mode: DefaultDisplayMode::SinglePage,
            default_zoom_mode: DefaultZoomMode::FitPage,
        };

        let json = serde_json::to_string(&settings).unwrap();
        let restored: AppSettings = serde_json::from_str(&json).unwrap();

        assert_eq!(restored, settings);
    }

    #[test]
    fn legacy_settings_use_default_view_modes() {
        let settings: AppSettings = serde_json::from_str(r#"{"wheel_scroll_speed": 150}"#).unwrap();

        assert_eq!(settings.wheel_scroll_speed, 150);
        assert_eq!(
            settings.default_display_mode,
            DefaultDisplayMode::Continuous
        );
        assert_eq!(settings.default_zoom_mode, DefaultZoomMode::FitWidth);
    }

    #[test]
    fn settings_reject_fixed_default_zoom_and_unknown_fields() {
        assert!(serde_json::from_str::<AppSettings>(r#"{"default_zoom_mode": "Fixed"}"#).is_err());
        assert!(serde_json::from_str::<AppSettings>(r#"{"unknown_field": true}"#).is_err());
    }
}
