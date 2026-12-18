#![forbid(unsafe_code)]

mod api;
mod dev;
mod local;

use std::io::Write;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use enclave::{CredentialProvider, DEFAULT_MATCH_TTL_SECS, FakeProvider, SessionStore};

use crate::api::{EnclaveState, WebSessions};
use crate::local::KeySource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderKind {
    Fake,
}

struct ServeArgs {
    listen: SocketAddr,
    provider: ProviderKind,
    keys: KeySource,
    report_ttl_secs: i64,
    app_origin: Option<String>,
}

const MAX_REPORT_TTL_SECS: i64 = 365 * 86_400;

const USAGE: &str = "\
Usage:
  tutor-enclave serve --provider <fake> [options]

Options:
  --listen <addr>        Bind address (default: 127.0.0.1:4000)
  --provider <name>      Credential provider (fake)
  --keys <spec>          ephemeral (default in dev) or file:<path>
  --report-ttl <dur>     Match token TTL e.g. 24h, 7d (default: 24h)
  --app-origin <origin>  Allowed app origin for return_url (or APP_ORIGIN env)
  -h, --help             Show this help message
";

enum CliCommand {
    Help,
    Serve(ServeArgs),
}

fn parse_duration_secs(raw: &str) -> Option<i64> {
    let (digits, mult) = if let Some(s) = raw.strip_suffix('s') {
        (s, 1_i64)
    } else if let Some(m) = raw.strip_suffix('m') {
        (m, 60_i64)
    } else if let Some(h) = raw.strip_suffix('h') {
        (h, 3600_i64)
    } else {
        (raw.strip_suffix('d')?, 86_400_i64)
    };
    let n: i64 = digits.parse().ok()?;
    let secs = n.checked_mul(mult)?;
    (1..=MAX_REPORT_TTL_SECS).contains(&secs).then_some(secs)
}

fn parse_cli(
    mut raw: impl Iterator<Item = String>,
    env_app_origin: Option<String>,
    env_agent_env: Option<String>,
) -> Result<CliCommand, &'static str> {
    let is_prod = match env_agent_env
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        None | Some("development") => false,
        Some("production") => true,
        Some(_) => return Err("invalid_agent_env"),
    };

    let Some(cmd) = raw.next() else {
        return Err("usage");
    };
    if matches!(cmd.as_str(), "-h" | "--help") {
        return Ok(CliCommand::Help);
    }
    if cmd != "serve" {
        return Err("usage");
    }

    let mut listen: SocketAddr = "127.0.0.1:4000".parse().expect("valid default addr");
    let mut provider: Option<ProviderKind> = None;
    let mut keys = KeySource::Ephemeral;
    let mut report_ttl_secs = DEFAULT_MATCH_TTL_SECS;
    let mut app_origin_raw: Option<String> = env_app_origin.filter(|v| !v.trim().is_empty());

    while let Some(arg) = raw.next() {
        if matches!(arg.as_str(), "-h" | "--help") {
            return Ok(CliCommand::Help);
        }
        let mut next_val = || raw.next().ok_or("missing_flag_value");
        match arg.as_str() {
            "--listen" => {
                let v = next_val()?;
                listen = v.parse().map_err(|_| "invalid_listen")?;
            }
            "--provider" => {
                let v = next_val()?;
                match v.as_str() {
                    "fake" => provider = Some(ProviderKind::Fake),
                    _ => return Err("unsupported_provider"),
                }
            }
            "--keys" => {
                let v = next_val()?;
                if v == "ephemeral" {
                    keys = KeySource::Ephemeral;
                } else if let Some(path) = v.strip_prefix("file:") {
                    if path.is_empty() {
                        return Err("invalid_keys");
                    }
                    keys = KeySource::File(path.to_owned());
                } else {
                    return Err("invalid_keys");
                }
            }
            "--report-ttl" => {
                let v = next_val()?;
                report_ttl_secs = parse_duration_secs(&v).ok_or("invalid_report_ttl")?;
            }
            "--app-origin" => {
                app_origin_raw = Some(next_val()?);
            }
            _ => return Err("unknown_flag"),
        }
    }

    let provider = provider.ok_or("missing_provider")?;
    let app_origin = match app_origin_raw {
        Some(raw) => Some(api::normalize_origin(&raw).ok_or("invalid_app_origin")?),
        None => None,
    };
    if is_prod {
        if matches!(provider, ProviderKind::Fake) {
            return Err("fake_provider_forbidden_in_production");
        }
        if matches!(keys, KeySource::Ephemeral) {
            return Err("ephemeral_keys_forbidden_in_production");
        }
        match app_origin.as_deref() {
            None => return Err("missing_app_origin_in_production"),
            Some(origin) if !origin.starts_with("https://") => {
                return Err("insecure_app_origin_in_production");
            }
            Some(_) => {}
        }
    }
    Ok(CliCommand::Serve(ServeArgs {
        listen,
        provider,
        keys,
        report_ttl_secs,
        app_origin,
    }))
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {
        let _ = std::io::stderr().write_all(b"enclave panic\n");
    }));

    let args = match parse_cli(
        std::env::args().skip(1),
        std::env::var("APP_ORIGIN").ok(),
        std::env::var("AGENT_ENV").ok(),
    ) {
        Ok(CliCommand::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(CliCommand::Serve(args)) => args,
        Err(code) => {
            eprintln!("tutor-enclave: {code}");
            if matches!(code, "usage" | "missing_provider") {
                eprint!("\n{USAGE}");
            }
            return ExitCode::from(2);
        }
    };

    let keys = match local::load_keys(&args.keys) {
        Ok(keys) => Arc::new(keys),
        Err(code) => {
            eprintln!("tutor-enclave: {code}");
            return ExitCode::FAILURE;
        }
    };

    let (provider, dev_fake): (Arc<dyn CredentialProvider>, Option<Arc<FakeProvider>>) =
        match args.provider {
            ProviderKind::Fake => {
                let fake = Arc::new(FakeProvider::new());
                (fake.clone(), Some(fake))
            }
        };

    let sessions = Arc::new(SessionStore::new(provider, SessionStore::DEFAULT_LIMITS));
    let state = Arc::new(EnclaveState {
        keys,
        sessions,
        web_sessions: Arc::new(WebSessions::new()),
        match_ttl_secs: args.report_ttl_secs,
        dev_fake,
        app_origin: args.app_origin,
    });

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            eprintln!("tutor-enclave: runtime_failed");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(local::serve(args.listen, state)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => {
            eprintln!("tutor-enclave: {code}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args_with_env(
        raw: impl Iterator<Item = String>,
        env_app_origin: Option<String>,
    ) -> Result<ServeArgs, &'static str> {
        match parse_cli(raw, env_app_origin, None)? {
            CliCommand::Serve(args) => Ok(args),
            CliCommand::Help => Err("help"),
        }
    }

    #[test]
    fn parses_durations_and_rejects_zero() {
        assert_eq!(parse_duration_secs("5s"), Some(5));
        assert_eq!(parse_duration_secs("10m"), Some(600));
        assert_eq!(parse_duration_secs("24h"), Some(86_400));
        assert_eq!(parse_duration_secs("7d"), Some(604_800));
        assert_eq!(parse_duration_secs("0s"), None);
        assert_eq!(parse_duration_secs("400d"), None);
        assert_eq!(parse_duration_secs("24x"), None);
    }

    #[test]
    fn requires_explicit_provider_flag() {
        assert_eq!(
            parse_args_with_env(
                ["serve", "--keys", "ephemeral"]
                    .into_iter()
                    .map(str::to_owned),
                None,
            )
            .err(),
            Some("missing_provider")
        );
    }

    #[test]
    fn parses_boot_recipe_flags() {
        let args = parse_args_with_env(
            [
                "serve",
                "--listen",
                "127.0.0.1:4123",
                "--provider",
                "fake",
                "--keys",
                "file:/tmp/dev.keys",
                "--report-ttl",
                "5s",
                "--app-origin",
                "http://127.0.0.1:3000/",
            ]
            .into_iter()
            .map(str::to_owned),
            None,
        )
        .unwrap();
        assert_eq!(args.listen.port(), 4123);
        assert_eq!(args.report_ttl_secs, 5);
        assert!(matches!(args.keys, KeySource::File(_)));
        assert_eq!(args.app_origin.as_deref(), Some("http://127.0.0.1:3000"));
    }

    #[test]
    fn production_refuses_fake_provider_and_invalid_agent_env() {
        assert_eq!(
            parse_cli(
                ["serve", "--provider", "fake"]
                    .into_iter()
                    .map(str::to_owned),
                None,
                Some("staging".to_owned()),
            )
            .err(),
            Some("invalid_agent_env")
        );
        assert_eq!(
            parse_cli(
                ["serve", "--provider", "fake"]
                    .into_iter()
                    .map(str::to_owned),
                Some("https://agent.openedu4u.com".to_owned()),
                Some("production".to_owned()),
            )
            .err(),
            Some("fake_provider_forbidden_in_production")
        );
        assert_eq!(
            parse_cli(
                [
                    "serve",
                    "--provider",
                    "fake",
                    "--keys",
                    "file:/tmp/dev.keys",
                ]
                .into_iter()
                .map(str::to_owned),
                Some("https://agent.openedu4u.com".to_owned()),
                Some("production".to_owned()),
            )
            .err(),
            Some("fake_provider_forbidden_in_production")
        );
    }
}
