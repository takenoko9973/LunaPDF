use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub(crate) const DEFAULT_WHEEL_SCROLL_SPEED_PERCENT: u16 = 100;
pub(crate) const MIN_WHEEL_SCROLL_SPEED_PERCENT: u16 = 25;
pub(crate) const MAX_WHEEL_SCROLL_SPEED_PERCENT: u16 = 300;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum DefaultDisplayMode {
    #[default]
    Continuous,
    SinglePage,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum DefaultZoomMode {
    #[default]
    FitWidth,
    FitPage,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppSettings {
    #[serde(default = "default_wheel_scroll_speed_percent")]
    pub(crate) wheel_scroll_speed: u16,
    #[serde(default)]
    pub(crate) default_display_mode: DefaultDisplayMode,
    #[serde(default)]
    pub(crate) default_zoom_mode: DefaultZoomMode,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            wheel_scroll_speed: DEFAULT_WHEEL_SCROLL_SPEED_PERCENT,
            default_display_mode: DefaultDisplayMode::default(),
            default_zoom_mode: DefaultZoomMode::default(),
        }
    }
}

impl AppSettings {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(MIN_WHEEL_SCROLL_SPEED_PERCENT..=MAX_WHEEL_SCROLL_SPEED_PERCENT)
            .contains(&self.wheel_scroll_speed)
        {
            bail!(
                "wheel scroll speed must be between {MIN_WHEEL_SCROLL_SPEED_PERCENT}% and {MAX_WHEEL_SCROLL_SPEED_PERCENT}%"
            );
        }
        Ok(())
    }
}

fn default_wheel_scroll_speed_percent() -> u16 {
    DEFAULT_WHEEL_SCROLL_SPEED_PERCENT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_use_continuous_fit_width_and_normal_wheel_speed() {
        let settings = AppSettings::default();

        assert_eq!(
            settings.default_display_mode,
            DefaultDisplayMode::Continuous
        );
        assert_eq!(settings.default_zoom_mode, DefaultZoomMode::FitWidth);
        assert_eq!(settings.wheel_scroll_speed, 100);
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
