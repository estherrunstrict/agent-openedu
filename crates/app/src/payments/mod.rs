use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentStatus {
    Pending,
    Paid,
    Refunded,
    Failed,
}

pub trait PaymentGateway: Send + Sync {
    fn provider_name(&self) -> &'static str;
    fn create_deposit(&self, room_id: Uuid, amount_won: i64) -> Result<String, String>;
    fn refund_deposit(&self, order_id: &str) -> Result<PaymentStatus, String>;
}

/// Phase 0 fake refundable trial-deposit gateway (`TRIAL_DEPOSIT_WON=0`).
pub struct FakeGateway;

impl PaymentGateway for FakeGateway {
    fn provider_name(&self) -> &'static str {
        "fake"
    }

    fn create_deposit(&self, room_id: Uuid, amount_won: i64) -> Result<String, String> {
        if amount_won < 0 {
            return Err("negative deposit".to_string());
        }
        Ok(format!("fake-{room_id}"))
    }

    fn refund_deposit(&self, _order_id: &str) -> Result<PaymentStatus, String> {
        Ok(PaymentStatus::Refunded)
    }
}
