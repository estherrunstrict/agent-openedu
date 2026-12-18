use std::fmt;

use thiserror::Error;

pub const DEFAULT_TRIAL_DEPOSIT_WON: i64 = 20_000;
pub const DEFAULT_FAKE_WEBHOOK_SECRET: &str = "fake-webhook-secret";
pub const DEFAULT_RESULT_RETENTION_DAYS: u32 = 7;
pub const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 5 * 60;
pub const DEFAULT_REFUND_BACKOFF_MS: u64 = 100;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub database_url: String,
    pub payment: PaymentSetup,
    pub trial_deposit_won: i64,
    pub result_retention_days: u32,
    pub sweep_interval_secs: u64,
    pub refund_backoff_ms: u64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0} is not set")]
    Missing(&'static str),
    #[error("{var} has an invalid value")]
    Invalid { var: &'static str },
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let database_url = lookup("DATABASE_URL")
            .filter(|v| !v.trim().is_empty())
            .ok_or(ConfigError::Missing("DATABASE_URL"))?;
        let payment = parse_payment_setup(
            lookup("PAYMENT_GATEWAY").as_deref(),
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
        Ok(Self {
            database_url,
            payment,
            trial_deposit_won,
            result_retention_days,
            sweep_interval_secs,
            refund_backoff_ms,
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
    gateway: Option<&str>,
    webhook_secret: Option<&str>,
) -> Result<PaymentSetup, ConfigError> {
    match gateway.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("fake") => {
            let secret = webhook_secret
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_FAKE_WEBHOOK_SECRET)
                .to_owned();
            Ok(PaymentSetup::Fake {
                webhook_secret: secret,
            })
        }
        Some(_) => Err(ConfigError::Invalid {
            var: "PAYMENT_GATEWAY",
        }),
    }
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
    fn reads_database_url_and_payment_defaults() {
        let config = Config::from_lookup(map_lookup(&[(
            "DATABASE_URL",
            "postgres://localhost/agent_openedu",
        )]))
        .unwrap();
        assert_eq!(config.database_url, "postgres://localhost/agent_openedu");
        assert_eq!(config.trial_deposit_won, DEFAULT_TRIAL_DEPOSIT_WON);
        assert_eq!(config.result_retention_days, DEFAULT_RESULT_RETENTION_DAYS);
        assert_eq!(config.sweep_interval_secs, DEFAULT_SWEEP_INTERVAL_SECS);
        assert_eq!(config.refund_backoff_ms, DEFAULT_REFUND_BACKOFF_MS);
        assert_eq!(
            config.payment,
            PaymentSetup::Fake {
                webhook_secret: DEFAULT_FAKE_WEBHOOK_SECRET.into(),
            }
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
        ]))
        .unwrap();
        assert_eq!(cfg.trial_deposit_won, 0);
        assert_eq!(cfg.result_retention_days, 14);
        assert_eq!(cfg.sweep_interval_secs, 60);
        assert_eq!(cfg.refund_backoff_ms, 25);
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
}
