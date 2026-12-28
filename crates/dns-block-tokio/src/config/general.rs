//! The `[general]` table of the config file: server-wide options.

use serde::Deserialize;

/// Server-wide options. Every key is optional.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct GeneralConfig {
    /// Address to listen on
    pub bind_address: String,
    /// Port to listen on
    pub bind_port: u16,
    /// Whether to disable logging
    pub quiet: bool,
    /// Whether DNS responses from upstream are cached
    pub caching: bool,
    /// Enables benchmark mode, which skips resolving queries via an upstream server and instead replies after [`GeneralConfig::resolution_delay_ms`]
    pub benchmark: bool,
    /// Milliseconds of simulated resolution delay of DNS queries when `benchmark = true`
    pub resolution_delay_ms: u64,
    /// Folder path to save DNS query recordings to
    pub recording_folder: Option<String>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            bind_address: "0.0.0.0".into(),
            bind_port: 53000,
            quiet: false,
            caching: true,
            benchmark: false,
            resolution_delay_ms: 500,
            recording_folder: None,
        }
    }
}

#[cfg(test)]
mod test {
    use crate::config::{Config, GeneralConfig};

    #[test]
    fn test_general_defaults() {
        let expected = GeneralConfig {
            bind_address: "0.0.0.0".into(),
            bind_port: 53000,
            quiet: false,
            caching: true,
            benchmark: false,
            resolution_delay_ms: 500,
            recording_folder: None,
        };
        assert_eq!(GeneralConfig::default(), expected);
        assert_eq!(Config::default().general, expected);
        assert_eq!(Config::from_toml("").unwrap().general, expected);
        assert_eq!(Config::from_toml("[general]").unwrap().general, expected);
        assert_eq!(
            Config::from_toml("[[view]]\nname='a'\nupstream='1.1.1.1:53'")
                .unwrap()
                .general,
            expected
        );
    }

    #[test]
    fn test_general_full() {
        let config = Config::from_toml(
            r#"
            [general]
            bind_address = "127.0.0.1"
            bind_port = 5353
            quiet = true
            caching = false
            benchmark = true
            resolution_delay_ms = 10
            recording_folder = "/tmp/rec"
            "#,
        )
        .unwrap();
        assert_eq!(
            config.general,
            GeneralConfig {
                bind_address: "127.0.0.1".into(),
                bind_port: 5353,
                quiet: true,
                caching: false,
                benchmark: true,
                resolution_delay_ms: 10,
                recording_folder: Some("/tmp/rec".into()),
            }
        );
    }

    #[test]
    fn test_general_partial_keeps_other_defaults() {
        let config = Config::from_toml("[general]\nbind_port = 5353").unwrap();
        assert_eq!(
            config.general,
            GeneralConfig {
                bind_port: 5353,
                ..GeneralConfig::default()
            }
        );
    }

    #[test]
    fn test_invalid_general() {
        let cases = [
            ("bind_port = 99999", "bind_port"),
            ("bind_port = 'x'", "bind_port"),
            ("bind_port = -1", "bind_port"),
            ("quiet = 'yes'", "quiet"),
            ("caching = 1", "caching"),
            ("no_caching = true", "no_caching"),
            ("bogus = 1", "bogus"),
        ];
        for (line, expected) in cases {
            let err = Config::from_toml(&format!("[general]\n{line}")).unwrap_err();
            assert!(err.starts_with("config:"), "{line} -> {err}");
            assert!(err.contains(expected), "{line} -> {err}");
        }
    }
}
