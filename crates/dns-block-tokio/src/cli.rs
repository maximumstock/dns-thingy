use clap::Parser;

#[derive(Parser, Debug, Clone)]
#[command(author, version, about, long_about = None)]
pub(crate) struct ServerArgs {
    /// Path to the TOML config file with the general options and the split-horizon views.
    /// Without this flag, `config.toml` in the working directory is read if it exists.
    /// If it does not exist, the defaults apply: one view that forwards everything to `1.1.1.1:53`.
    #[arg(long)]
    pub config: Option<String>,
}

impl ServerArgs {
    pub fn from_env() -> Self {
        Self::parse()
    }
}

#[cfg(test)]
mod test {
    use clap::{CommandFactory, Parser};

    use crate::cli::ServerArgs;

    fn parse(args: &[&str]) -> Result<ServerArgs, clap::Error> {
        ServerArgs::try_parse_from(std::iter::once("dns-block-tokio").chain(args.iter().copied()))
    }

    #[test]
    fn test_cli_definition() {
        ServerArgs::command().debug_assert();
    }

    #[test]
    fn test_config_flag() {
        assert_eq!(parse(&[]).unwrap().config, None);
        assert_eq!(
            parse(&["--config", "config.toml"])
                .unwrap()
                .config
                .as_deref(),
            Some("config.toml")
        );
    }
}
