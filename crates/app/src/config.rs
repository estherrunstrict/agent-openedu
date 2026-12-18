use enclave::AttestationPolicy;
use thiserror::Error;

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

pub const DEFAULT_PUBLIC_ORIGIN: &str = "http://127.0.0.1:3000";
pub const DEFAULT_ENCLAVE_ORIGIN: &str = "http://127.0.0.1:4000";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub database_url: String,
    pub env: AppEnv,
    pub enclave: Option<EnclaveConfig>,
    pub public_origin: String,
    pub enclave_origin: String,
    pub allow_loopback_push_for_tests: bool,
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
        let public_origin = lookup("PUBLIC_ORIGIN")
            .map(|v| v.trim().trim_end_matches('/').to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_PUBLIC_ORIGIN.to_owned());
        let enclave_origin = lookup("ENCLAVE_ORIGIN")
            .map(|v| v.trim().trim_end_matches('/').to_owned())
            .filter(|v| !v.is_empty())
            .or_else(|| {
                enclave
                    .as_ref()
                    .map(|cfg| cfg.url.trim_end_matches('/').to_owned())
            })
            .unwrap_or_else(|| DEFAULT_ENCLAVE_ORIGIN.to_owned());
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
        Ok(Self {
            database_url,
            env,
            enclave,
            public_origin,
            enclave_origin,
            allow_loopback_push_for_tests,
        })
    }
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
    fn reads_database_url() {
        let config = Config::from_lookup(map_lookup(&[(
            "DATABASE_URL",
            "postgres://localhost/agent_openedu",
        )]))
        .unwrap();
        assert_eq!(config.database_url, "postgres://localhost/agent_openedu");
        assert_eq!(config.env, AppEnv::Development);
        assert_eq!(config.enclave, None);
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
}
