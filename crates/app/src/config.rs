#[derive(Debug, Clone)]
pub struct Config {
    pub env: String,
    pub database_url: String,
    pub public_origin: String,
    pub enclave_url: String,
    pub enclave_attestation: String,
    pub payment_gateway: String,
    pub trial_deposit_won: i64,
    pub result_retention_days: u32,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let env = std::env::var("AGENT_ENV").unwrap_or_else(|_| "development".to_string());
        let database_url =
            std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL must be set".to_string())?;
        let public_origin =
            std::env::var("PUBLIC_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:3000".to_string());
        let enclave_url =
            std::env::var("ENCLAVE_URL").unwrap_or_else(|_| "http://127.0.0.1:4000".to_string());
        let enclave_attestation =
            std::env::var("ENCLAVE_ATTESTATION").unwrap_or_else(|_| "local".to_string());
        let payment_gateway =
            std::env::var("PAYMENT_GATEWAY").unwrap_or_else(|_| "fake".to_string());
        let trial_deposit_won = std::env::var("TRIAL_DEPOSIT_WON")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let result_retention_days = std::env::var("RESULT_RETENTION_DAYS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(30);

        let cfg = Self {
            env,
            database_url,
            public_origin,
            enclave_url,
            enclave_attestation,
            payment_gateway,
            trial_deposit_won,
            result_retention_days,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.env == "production" {
            if self.enclave_attestation == "local" {
                return Err("AGENT_ENV=production forbids ENCLAVE_ATTESTATION=local".to_string());
            }
            if self.payment_gateway == "fake" {
                return Err("AGENT_ENV=production forbids PAYMENT_GATEWAY=fake".to_string());
            }
            if !self.public_origin.starts_with("https://") {
                return Err("AGENT_ENV=production requires HTTPS PUBLIC_ORIGIN".to_string());
            }
            if !self.enclave_url.starts_with("https://") {
                return Err("AGENT_ENV=production requires HTTPS ENCLAVE_URL".to_string());
            }
        }
        Ok(())
    }
}
