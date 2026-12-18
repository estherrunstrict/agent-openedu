use std::fmt;

use enclave::AttestationPolicy;
use thiserror::Error;

use crate::http::funnel::TrustedProxies;

pub const DEFAULT_PUBLIC_ORIGIN: &str = "http://127.0.0.1:3000";
pub const DEFAULT_ENCLAVE_ORIGIN: &str = "http://127.0.0.1:4000";
pub const DEFAULT_TRIAL_DEPOSIT_WON: i64 = 20_000;
pub const DEFAULT_FAKE_WEBHOOK_SECRET: &str = "fake-webhook-secret";
pub const DEFAULT_TOSS_API_BASE: &str = "https://api.tosspayments.com";
pub const DEFAULT_RESULT_RETENTION_DAYS: u32 = 7;
pub const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 5 * 60;
pub const DEFAULT_REFUND_BACKOFF_MS: u64 = 100;
pub const DEFAULT_ENCLAVE_DAILY_CAP: u64 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEnv {
    Development,
    Production,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnclaveConfig {
    pub url: String,
    pub attestation: AttestationPolicy,
}

#[derive(Clone, PartialEq, Eq)]
pub enum PaymentSetup {
    Fake { webhook_secret: String },
}

impl fmt::Debug for PaymentSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PaymentSetup::Fake { .. } => f.write_str("PaymentSetup::Fake { .. }"),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TossConfig {
    pub secret_key: String,
    pub client_key: String,
    pub api_base: String,
}

impl fmt::Debug for TossConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TossConfig")
            .field("secret_key", &"[REDACTED]")
            .field("client_key", &self.client_key)
            .field("api_base", &self.api_base)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub database_url: String,
    pub env: AppEnv,
    pub enclave: Option<EnclaveConfig>,
    pub public_origin: String,
    pub public_origin_explicit: bool,
    pub enclave_origin: String,
    pub allow_loopback_push_for_tests: bool,
    pub payment: PaymentSetup,
    pub toss: Option<TossConfig>,
    pub trial_deposit_won: i64,
    pub result_retention_days: u32,
    pub sweep_interval_secs: u64,
    pub refund_backoff_ms: u64,
    pub trusted_proxies: TrustedProxies,
    pub enclave_daily_cap: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"[REDACTED]")
            .field("env", &self.env)
            .field("enclave", &self.enclave)
            .field("public_origin", &self.public_origin)
            .field("public_origin_explicit", &self.public_origin_explicit)
            .field("enclave_origin", &self.enclave_origin)
            .field(
                "allow_loopback_push_for_tests",
                &self.allow_loopback_push_for_tests,
            )
            .field("payment", &self.payment)
            .field("toss", &self.toss)
            .field("trial_deposit_won", &self.trial_deposit_won)
            .field("result_retention_days", &self.result_retention_days)
            .field("sweep_interval_secs", &self.sweep_interval_secs)
            .field("refund_backoff_ms", &self.refund_backoff_ms)
            .field("trusted_proxies", &self.trusted_proxies)
            .field("enclave_daily_cap", &self.enclave_daily_cap)
            .finish()
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0} is not set")]
    Missing(&'static str),
    #[error("{var} has an invalid value")]
    Invalid { var: &'static str },
    #[error("{var}={value} is refused when AGENT_ENV=production")]
    ForbiddenInProduction {
        var: &'static str,
        value: &'static str,
    },
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn parse_env_and_attestation(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<(AppEnv, Option<AttestationPolicy>), ConfigError> {
        let env = match lookup("AGENT_ENV")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .as_deref()
        {
            None | Some("development") => AppEnv::Development,
            Some("production") => AppEnv::Production,
            Some(_) => return Err(ConfigError::Invalid { var: "AGENT_ENV" }),
        };

        let attestation = match lookup("ENCLAVE_ATTESTATION")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .as_deref()
        {
            None => None,
            Some("local") => {
                if env == AppEnv::Production {
                    return Err(ConfigError::ForbiddenInProduction {
                        var: "ENCLAVE_ATTESTATION",
                        value: "local",
                    });
                }
                Some(AttestationPolicy::Local)
            }
            Some("nitro") => Some(AttestationPolicy::Nitro(None)),
            Some(_) => {
                return Err(ConfigError::Invalid {
                    var: "ENCLAVE_ATTESTATION",
                });
            }
        };

        Ok((env, attestation))
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let (env, attestation) = Self::parse_env_and_attestation(&lookup)?;
        let database_url = lookup("DATABASE_URL")
            .filter(|v| !v.trim().is_empty())
            .ok_or(ConfigError::Missing("DATABASE_URL"))?;
        let enclave = lookup("ENCLAVE_URL")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .map(|url| EnclaveConfig {
                url,
                attestation: attestation.unwrap_or(AttestationPolicy::Nitro(None)),
            });

        let allow_loopback_push_for_tests = match lookup("ALLOW_LOOPBACK_PUSH_FOR_TESTS")
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .as_deref()
        {
            None | Some("0") | Some("false") => false,
            Some("1") | Some("true") => {
                if env == AppEnv::Production {
                    return Err(ConfigError::ForbiddenInProduction {
                        var: "ALLOW_LOOPBACK_PUSH_FOR_TESTS",
                        value: "true",
                    });
                }
                true
            }
            Some(_) => {
                return Err(ConfigError::Invalid {
                    var: "ALLOW_LOOPBACK_PUSH_FOR_TESTS",
                });
            }
        };

        let raw_gateway = lookup("PAYMENT_GATEWAY");
        let explicit_gateway = raw_gateway
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if env == AppEnv::Production && explicit_gateway == Some("fake") {
            return Err(ConfigError::ForbiddenInProduction {
                var: "PAYMENT_GATEWAY",
                value: "fake",
            });
        }
        let toss = if explicit_gateway == Some("toss") {
            Some(parse_toss_config(
                env,
                lookup("TOSS_SECRET_KEY").as_deref(),
                lookup("TOSS_CLIENT_KEY").as_deref(),
                lookup("TOSS_API_BASE").as_deref(),
            )?)
        } else {
            None
        };

        let parsed_public_origin = parse_origin(
            env,
            "PUBLIC_ORIGIN",
            lookup("PUBLIC_ORIGIN").as_deref(),
            false,
        )?;
        let parsed_enclave_origin = parse_origin(
            env,
            "ENCLAVE_ORIGIN",
            lookup("ENCLAVE_ORIGIN").as_deref(),
            false,
        )?;

        let trusted_proxies = parse_trusted_proxies(env, lookup("TRUSTED_PROXIES").as_deref())?;

        let (public_origin, public_origin_explicit) = match parsed_public_origin {
            Some(origin) => (origin, true),
            None if env == AppEnv::Production => {
                return Err(ConfigError::Missing("PUBLIC_ORIGIN"));
            }
            None => (DEFAULT_PUBLIC_ORIGIN.to_owned(), false),
        };

        let enclave_origin = match (parsed_enclave_origin, enclave.as_ref(), env) {
            (Some(origin), _, _) => origin,
            (None, _, AppEnv::Production) => {
                return Err(ConfigError::Missing("ENCLAVE_ORIGIN"));
            }
            (None, Some(cfg), AppEnv::Development) => cfg.url.trim_end_matches('/').to_owned(),
            (None, None, AppEnv::Development) => DEFAULT_ENCLAVE_ORIGIN.to_owned(),
        };

        let payment = parse_payment_setup(
            env,
            explicit_gateway,
            lookup("PAYMENT_WEBHOOK_SECRET").as_deref(),
        )?;

        let trial_deposit_won = parse_trial_deposit_won(lookup("TRIAL_DEPOSIT_WON").as_deref())?;
        let result_retention_days =
            parse_retention_days(lookup("RESULT_RETENTION_DAYS").as_deref())?;
        let sweep_interval_secs = parse_positive_u64(
            lookup("SWEEP_INTERVAL_SECS").as_deref(),
            DEFAULT_SWEEP_INTERVAL_SECS,
            "SWEEP_INTERVAL_SECS",
        )?;
        let refund_backoff_ms = parse_u64(
            lookup("REFUND_BACKOFF_MS").as_deref(),
            DEFAULT_REFUND_BACKOFF_MS,
            "REFUND_BACKOFF_MS",
        )?;
        let enclave_daily_cap = parse_u64(
            lookup("ENCLAVE_DAILY_CAP").as_deref(),
            DEFAULT_ENCLAVE_DAILY_CAP,
            "ENCLAVE_DAILY_CAP",
        )?;

        Ok(Self {
            database_url,
            env,
            enclave,
            public_origin,
            public_origin_explicit,
            enclave_origin,
            allow_loopback_push_for_tests,
            payment,
            toss,
            trial_deposit_won,
            result_retention_days,
            sweep_interval_secs,
            refund_backoff_ms,
            trusted_proxies,
            enclave_daily_cap,
        })
    }

    pub fn result_retention(&self) -> time::Duration {
        time::Duration::days(i64::from(self.result_retention_days))
    }

    pub fn sweep_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.sweep_interval_secs)
    }

    pub fn refund_backoff(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.refund_backoff_ms)
    }
}

fn parse_payment_setup(
    env: AppEnv,
    gateway: Option<&str>,
    webhook_secret: Option<&str>,
) -> Result<PaymentSetup, ConfigError> {
    match gateway {
        None | Some("fake") => {
            if env == AppEnv::Production {
                return Err(ConfigError::ForbiddenInProduction {
                    var: "PAYMENT_GATEWAY",
                    value: "fake",
                });
            }
            let secret = webhook_secret
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_FAKE_WEBHOOK_SECRET)
                .to_owned();
            Ok(PaymentSetup::Fake {
                webhook_secret: secret,
            })
        }
        Some("toss") => Ok(PaymentSetup::Fake {
            webhook_secret: DEFAULT_FAKE_WEBHOOK_SECRET.to_owned(),
        }),
        Some(_) => Err(ConfigError::Invalid {
            var: "PAYMENT_GATEWAY",
        }),
    }
}

fn parse_toss_config(
    env: AppEnv,
    secret_key: Option<&str>,
    client_key: Option<&str>,
    api_base: Option<&str>,
) -> Result<TossConfig, ConfigError> {
    let secret = secret_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ConfigError::Missing("TOSS_SECRET_KEY"))?;
    let client = client_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ConfigError::Missing("TOSS_CLIENT_KEY"))?;
    let base = parse_origin(env, "TOSS_API_BASE", api_base, false)?
        .unwrap_or_else(|| DEFAULT_TOSS_API_BASE.to_owned());

    if env == AppEnv::Production {
        if secret.to_ascii_lowercase().starts_with("test_") {
            return Err(ConfigError::ForbiddenInProduction {
                var: "TOSS_SECRET_KEY",
                value: "test_*",
            });
        }
        if client.to_ascii_lowercase().starts_with("test_") {
            return Err(ConfigError::ForbiddenInProduction {
                var: "TOSS_CLIENT_KEY",
                value: "test_*",
            });
        }
    }

    Ok(TossConfig {
        secret_key: secret.to_owned(),
        client_key: client.to_owned(),
        api_base: base,
    })
}

fn parse_origin(
    env: AppEnv,
    var: &'static str,
    raw: Option<&str>,
    required: bool,
) -> Result<Option<String>, ConfigError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        if required {
            return Err(ConfigError::Missing(var));
        }
        return Ok(None);
    };
    let trimmed = raw.trim_end_matches('/');
    if trimmed.bytes().any(|b| {
        b.is_ascii_control()
            || matches!(
                b,
                b' ' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b'\\' | b'@'
            )
    }) {
        return Err(ConfigError::Invalid { var });
    }
    let authority = if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        if env == AppEnv::Production {
            return Err(ConfigError::ForbiddenInProduction {
                var,
                value: "http://",
            });
        }
        rest
    } else {
        return Err(ConfigError::Invalid { var });
    };
    if authority.is_empty() || authority.contains('/') {
        return Err(ConfigError::Invalid { var });
    }
    Ok(Some(trimmed.to_owned()))
}

pub fn parse_trusted_proxies(
    env: AppEnv,
    raw: Option<&str>,
) -> Result<TrustedProxies, ConfigError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        if env == AppEnv::Production {
            return Err(ConfigError::Missing("TRUSTED_PROXIES"));
        }
        return Ok(TrustedProxies::empty());
    };
    TrustedProxies::parse(raw).map_err(|_| ConfigError::Invalid {
        var: "TRUSTED_PROXIES",
    })
}

fn parse_trial_deposit_won(raw: Option<&str>) -> Result<i64, ConfigError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_TRIAL_DEPOSIT_WON);
    };
    let amount: i64 = raw.parse().map_err(|_| ConfigError::Invalid {
        var: "TRIAL_DEPOSIT_WON",
    })?;
    if amount < 0 {
        return Err(ConfigError::Invalid {
            var: "TRIAL_DEPOSIT_WON",
        });
    }
    Ok(amount)
}

fn parse_retention_days(raw: Option<&str>) -> Result<u32, ConfigError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_RESULT_RETENTION_DAYS);
    };
    let days: u32 = raw.parse().map_err(|_| ConfigError::Invalid {
        var: "RESULT_RETENTION_DAYS",
    })?;
    if days == 0 {
        return Err(ConfigError::Invalid {
            var: "RESULT_RETENTION_DAYS",
        });
    }
    Ok(days)
}

fn parse_positive_u64(
    raw: Option<&str>,
    default: u64,
    var: &'static str,
) -> Result<u64, ConfigError> {
    let value = parse_u64(raw, default, var)?;
    if value == 0 {
        return Err(ConfigError::Invalid { var });
    }
    Ok(value)
}

fn parse_u64(raw: Option<&str>, default: u64, var: &'static str) -> Result<u64, ConfigError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    raw.parse().map_err(|_| ConfigError::Invalid { var })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn missing_database_url_names_the_variable() {
        let err = Config::from_lookup(|_| None).unwrap_err();
        assert_eq!(err.to_string(), "DATABASE_URL is not set");
    }

    #[test]
    fn blank_database_url_counts_as_missing() {
        let err = Config::from_lookup(map_lookup(&[("DATABASE_URL", "  ")])).unwrap_err();
        assert_eq!(err, ConfigError::Missing("DATABASE_URL"));
    }

    #[test]
    fn reads_database_url_and_payment_defaults_and_redacts_debug() {
        let config = Config::from_lookup(map_lookup(&[(
            "DATABASE_URL",
            "postgres://user:super-secret-db-pass@localhost/agent_openedu",
        )]))
        .unwrap();
        assert_eq!(
            config.database_url,
            "postgres://user:super-secret-db-pass@localhost/agent_openedu"
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("super-secret-db-pass"));
        assert!(debug.contains("[REDACTED]"));
        assert_eq!(config.env, AppEnv::Development);
        assert_eq!(config.enclave, None);
        assert_eq!(config.trial_deposit_won, DEFAULT_TRIAL_DEPOSIT_WON);
        assert_eq!(config.result_retention_days, DEFAULT_RESULT_RETENTION_DAYS);
        assert_eq!(config.sweep_interval_secs, DEFAULT_SWEEP_INTERVAL_SECS);
        assert_eq!(config.refund_backoff_ms, DEFAULT_REFUND_BACKOFF_MS);
        assert_eq!(config.enclave_daily_cap, DEFAULT_ENCLAVE_DAILY_CAP);
        assert!(config.trusted_proxies.is_empty());
        assert_eq!(
            config.payment,
            PaymentSetup::Fake {
                webhook_secret: DEFAULT_FAKE_WEBHOOK_SECRET.into(),
            }
        );
    }

    #[test]
    fn refuses_local_attestation_in_production() {
        let err = Config::from_lookup(map_lookup(&[
            ("AGENT_ENV", "production"),
            ("ENCLAVE_ATTESTATION", "local"),
            ("DATABASE_URL", "postgres://localhost/agent_openedu"),
        ]))
        .unwrap_err();
        assert_eq!(
            err,
            ConfigError::ForbiddenInProduction {
                var: "ENCLAVE_ATTESTATION",
                value: "local",
            }
        );
        assert!(err.to_string().contains("ENCLAVE_ATTESTATION"));
    }

    #[test]
    fn parses_enclave_config_in_development() {
        let config = Config::from_lookup(map_lookup(&[
            ("DATABASE_URL", "postgres://localhost/agent_openedu"),
            ("ENCLAVE_URL", "http://127.0.0.1:4000"),
            ("ENCLAVE_ATTESTATION", "local"),
        ]))
        .unwrap();
        assert_eq!(
            config.enclave,
            Some(EnclaveConfig {
                url: "http://127.0.0.1:4000".into(),
                attestation: AttestationPolicy::Local,
            })
        );
    }

    #[test]
    fn parses_payment_and_sweep_settings_and_redacts_secret() {
        let cfg = Config::from_lookup(map_lookup(&[
            ("DATABASE_URL", "postgres://localhost/agent_openedu"),
            ("PAYMENT_GATEWAY", "fake"),
            ("PAYMENT_WEBHOOK_SECRET", "top-secret-hmac"),
            ("TRIAL_DEPOSIT_WON", "0"),
            ("RESULT_RETENTION_DAYS", "14"),
            ("SWEEP_INTERVAL_SECS", "60"),
            ("REFUND_BACKOFF_MS", "25"),
            ("ENCLAVE_DAILY_CAP", "250"),
            ("TRUSTED_PROXIES", "127.0.0.1/32, 10.0.0.0/8"),
        ]))
        .unwrap();
        assert_eq!(cfg.trial_deposit_won, 0);
        assert_eq!(cfg.result_retention_days, 14);
        assert_eq!(cfg.sweep_interval_secs, 60);
        assert_eq!(cfg.refund_backoff_ms, 25);
        assert_eq!(cfg.enclave_daily_cap, 250);
        assert!(cfg.trusted_proxies.contains("10.1.2.3".parse().unwrap()));
        assert!(!format!("{cfg:?}").contains("top-secret-hmac"));

        assert_eq!(
            Config::from_lookup(map_lookup(&[
                ("DATABASE_URL", "postgres://localhost/agent_openedu"),
                ("TRIAL_DEPOSIT_WON", "-1"),
            ]))
            .unwrap_err(),
            ConfigError::Invalid {
                var: "TRIAL_DEPOSIT_WON",
            }
        );
        assert_eq!(
            Config::from_lookup(map_lookup(&[
                ("DATABASE_URL", "postgres://localhost/agent_openedu"),
                ("PAYMENT_GATEWAY", "unknown"),
            ]))
            .unwrap_err(),
            ConfigError::Invalid {
                var: "PAYMENT_GATEWAY",
            }
        );
        assert_eq!(
            Config::from_lookup(map_lookup(&[
                ("DATABASE_URL", "postgres://localhost/agent_openedu"),
                ("SWEEP_INTERVAL_SECS", "0"),
            ]))
            .unwrap_err(),
            ConfigError::Invalid {
                var: "SWEEP_INTERVAL_SECS",
            }
        );
    }

    #[test]
    fn production_accepts_hardened_config_and_rejects_every_unsafe_var() {
        let base = [
            ("AGENT_ENV", "production"),
            ("DATABASE_URL", "postgres://user:pw@localhost/agent_openedu"),
            ("PUBLIC_ORIGIN", "https://agent.openedu4u.com"),
            ("ENCLAVE_ORIGIN", "https://auth.agent.openedu4u.com"),
            ("TRUSTED_PROXIES", "172.30.0.0/24"),
            ("ENCLAVE_ATTESTATION", "nitro"),
            ("PAYMENT_GATEWAY", "toss"),
            ("TOSS_SECRET_KEY", "live_sk_secret_value"),
            ("TOSS_CLIENT_KEY", "live_ck_client_value"),
        ];
        let valid = Config::from_lookup(map_lookup(&base)).unwrap();
        assert_eq!(valid.env, AppEnv::Production);
        assert!(!format!("{valid:?}").contains("live_sk_secret_value"));
        assert!(!format!("{valid:?}").contains("user:pw"));

        let cases: &[(&str, Option<&str>, ConfigError)] = &[
            (
                "PAYMENT_GATEWAY",
                Some("fake"),
                ConfigError::ForbiddenInProduction {
                    var: "PAYMENT_GATEWAY",
                    value: "fake",
                },
            ),
            (
                "PAYMENT_GATEWAY",
                None,
                ConfigError::ForbiddenInProduction {
                    var: "PAYMENT_GATEWAY",
                    value: "fake",
                },
            ),
            (
                "TOSS_SECRET_KEY",
                Some("test_sk_123"),
                ConfigError::ForbiddenInProduction {
                    var: "TOSS_SECRET_KEY",
                    value: "test_*",
                },
            ),
            (
                "TOSS_SECRET_KEY",
                Some("TEST_sk_123"),
                ConfigError::ForbiddenInProduction {
                    var: "TOSS_SECRET_KEY",
                    value: "test_*",
                },
            ),
            (
                "TOSS_CLIENT_KEY",
                Some("Test_ck_123"),
                ConfigError::ForbiddenInProduction {
                    var: "TOSS_CLIENT_KEY",
                    value: "test_*",
                },
            ),
            (
                "ENCLAVE_ATTESTATION",
                Some("local"),
                ConfigError::ForbiddenInProduction {
                    var: "ENCLAVE_ATTESTATION",
                    value: "local",
                },
            ),
            ("PUBLIC_ORIGIN", None, ConfigError::Missing("PUBLIC_ORIGIN")),
            (
                "PUBLIC_ORIGIN",
                Some("http://agent.openedu4u.com"),
                ConfigError::ForbiddenInProduction {
                    var: "PUBLIC_ORIGIN",
                    value: "http://",
                },
            ),
            (
                "ENCLAVE_ORIGIN",
                None,
                ConfigError::Missing("ENCLAVE_ORIGIN"),
            ),
            (
                "ENCLAVE_ORIGIN",
                Some("   "),
                ConfigError::Missing("ENCLAVE_ORIGIN"),
            ),
            (
                "ENCLAVE_ORIGIN",
                Some("http://auth.agent.openedu4u.com"),
                ConfigError::ForbiddenInProduction {
                    var: "ENCLAVE_ORIGIN",
                    value: "http://",
                },
            ),
            (
                "TRUSTED_PROXIES",
                None,
                ConfigError::Missing("TRUSTED_PROXIES"),
            ),
            (
                "TRUSTED_PROXIES",
                Some("   "),
                ConfigError::Missing("TRUSTED_PROXIES"),
            ),
            (
                "ALLOW_LOOPBACK_PUSH_FOR_TESTS",
                Some("true"),
                ConfigError::ForbiddenInProduction {
                    var: "ALLOW_LOOPBACK_PUSH_FOR_TESTS",
                    value: "true",
                },
            ),
        ];

        for (key, override_val, expected) in cases {
            let err = Config::from_lookup(|name| {
                if name == *key {
                    return override_val.map(str::to_owned);
                }
                base.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned())
            })
            .unwrap_err();
            assert_eq!(&err, expected, "case {key}={override_val:?}");
            assert!(
                err.to_string().contains(key),
                "error must name {key}: {err}"
            );
        }
    }
}
