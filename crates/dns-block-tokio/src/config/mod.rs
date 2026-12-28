//! Config file loading. This module is the glue that the rest of the application uses:
//! `general` and `view` define and validate the options of their own TOML table.

mod general;
mod view;

use serde::Deserialize;

pub(crate) use general::GeneralConfig;
pub(crate) use view::ViewConfig;

/// Config file that is read when `--config` is not given
const DEFAULT_CONFIG_PATH: &str = "config.toml";

/// The TOML config file: a `[general]` table and a list of `[[view]]` tables.
/// `Config::from_toml` and `Config::load` return only configs that passed all validation.
/// If the config defines no views, it contains the default view.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub view: Vec<ViewConfig>,
}

impl Default for Config {
    /// A config with the default general options and only the default view
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            view: vec![ViewConfig::default_view()],
        }
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let mut config: Config = toml::from_str(text).map_err(|e| format!("config: {e}"))?;
        if config.view.is_empty() {
            config.view.push(ViewConfig::default_view());
        }
        view::validate(&config.view)?;
        Ok(config)
    }

    /// Reads the config from `explicit_path`, which must exist.
    /// Without a path, it reads `DEFAULT_CONFIG_PATH` and uses the defaults if that file does not exist.
    pub fn load(explicit_path: Option<&str>) -> Result<Self, String> {
        match explicit_path {
            Some(path) => Self::load_path(path, true),
            None => Self::load_path(DEFAULT_CONFIG_PATH, false),
        }
    }

    fn load_path(path: &str, required: bool) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => Ok(Self::default()),
            Err(e) => Err(format!("config: {path}: {e}")),
        }
    }
}

#[cfg(test)]
mod test {
    use super::{Config, GeneralConfig};

    const TWO_VIEWS: &str = r#"
        [[view]]
        name = "lan"
        match = ["192.168.1.0/24", "fd00::/8"]
        upstream = "192.168.1.1:53"

        [[view]]
        name = "fallback"
        upstream = "[2606:4700:4700::1111]:53"
    "#;

    #[test]
    fn test_empty_config_gets_defaults() {
        for text in ["", "# only a comment\n", "[general]"] {
            let config = Config::from_toml(text).unwrap();
            assert_eq!(config, Config::default(), "{text:?}");
            assert_eq!(config.general, GeneralConfig::default());
            assert_eq!(config.view.len(), 1);
        }
    }

    #[test]
    fn test_default_view_is_not_added_to_existing_views() {
        let config = Config::from_toml(TWO_VIEWS).unwrap();
        let names: Vec<_> = config.view.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["lan", "fallback"]);
    }

    #[test]
    fn test_general_options_survive_the_default_view() {
        let config = Config::from_toml("[general]\nbind_port = 5353").unwrap();
        assert_eq!(config.general.bind_port, 5353);
        assert_eq!(config.view.len(), 1, "the default view is still added");
    }

    #[test]
    fn test_unknown_top_level_key_is_rejected() {
        let err = Config::from_toml("bogus = 1").unwrap_err();
        assert!(err.starts_with("config:") && err.contains("bogus"), "{err}");
    }

    #[test]
    fn test_load_path() {
        let dir = std::env::temp_dir().join(format!("dns-thingy-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_string()
        };

        let valid = file("valid.toml", TWO_VIEWS);
        assert_eq!(Config::load_path(&valid, true).unwrap().view.len(), 2);
        assert_eq!(Config::load_path(&valid, false).unwrap().view.len(), 2);

        // A file that exists but is invalid is an error, even if the file is optional
        let invalid = file("invalid.toml", "[general]\nbind_port = 99999");
        for required in [true, false] {
            let err = Config::load_path(&invalid, required).unwrap_err();
            assert!(err.contains("bind_port"), "{err}");
        }

        let missing = dir.join("missing.toml").to_str().unwrap().to_string();
        let err = Config::load_path(&missing, true).unwrap_err();
        assert!(err.contains(&missing), "{err}");
        assert_eq!(
            Config::load_path(&missing, false).unwrap(),
            Config::default()
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
