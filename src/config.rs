//! The settings of the service. The comments at the fields appear in `--help`.

use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "crumbscan", version, about)]
pub struct Config {
    /// Address of the API
    #[arg(long, env = "CRUMBSCAN_LISTEN", default_value = "127.0.0.1:8080")]
    pub(crate) listen: SocketAddr,
    /// Folder for the results
    #[arg(long, env = "CRUMBSCAN_DATA", default_value = "results")]
    pub(crate) data: PathBuf,
    /// File with the access token of the API, at least 32 characters
    #[arg(long, env = "CRUMBSCAN_TOKEN_FILE")]
    pub(crate) token_file: PathBuf,
    /// Hosts in the own network that may be scanned, including subdomains.
    /// `local` allows everything that ends with `.local`.
    #[arg(long, env = "CRUMBSCAN_LOCAL_HOSTS", value_delimiter = ',')]
    pub(crate) local_hosts: Vec<String>,
    /// How many scans may run at the same time, others wait
    #[arg(long, env = "CRUMBSCAN_MAX_SCANS", default_value_t = 1)]
    pub(crate) max_scans: u16,
    /// Start Chromium without its sandbox. Only if you trust every scanned website!
    #[arg(long, env = "CRUMBSCAN_NO_SANDBOX")]
    pub(crate) no_sandbox: bool,
}

impl Config {
    /// Has the operator allowed this host in the own network?
    pub(crate) fn is_local_host_allowed(&self, host: &str) -> bool {
        self.local_hosts.iter().any(|allowed| {
            let allowed = allowed.trim().trim_start_matches('.');
            !allowed.is_empty()
                && host
                    .strip_suffix(allowed)
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn definition_is_valid() {
        Config::command().debug_assert();
    }

    #[test]
    fn local_hosts_must_be_listed() {
        let args = [
            "crumbscan",
            "--token-file=x",
            "--local-hosts=shop.local,.test,",
        ];
        let config = Config::parse_from(args);
        for (host, expected) in [
            ("shop.local", true),
            ("www.shop.local", true),
            ("a.test", true),
            ("badshop.local", false),
            ("localhost", false),
            ("", false),
        ] {
            assert_eq!(config.is_local_host_allowed(host), expected, "{host}");
        }
    }
}
