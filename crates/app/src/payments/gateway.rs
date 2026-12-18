use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use uuid::Uuid;

use crate::rooms::RoomId;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaymentId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentStatus {
    Confirmed,
    RefundDue,
    Refunded,
    RefundFailed,
}

impl PaymentStatus {
    pub const ALL: &[Self] = &[
        Self::Confirmed,
        Self::RefundDue,
        Self::Refunded,
        Self::RefundFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "CONFIRMED",
            Self::RefundDue => "REFUND_DUE",
            Self::Refunded => "REFUNDED",
            Self::RefundFailed => "REFUND_FAILED",
        }
    }
}

impl fmt::Display for PaymentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PaymentStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| format!("{s:?} is not a valid payment status"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmRequest {
    pub room_id: RoomId,
    pub payment_key: String,
    pub amount_won: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    pub payment_key: String,
    pub amount_won: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelRequest {
    pub room_id: RoomId,
    pub payment_key: String,
    pub amount_won: i64,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancellation {
    pub amount_won: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayPaymentStatus {
    Done,
    Canceled,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayPayment {
    pub room_id: RoomId,
    pub payment_key: String,
    pub amount_won: i64,
    pub status: GatewayPaymentStatus,
}

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("gateway declined the request ({code}): {message}")]
    Declined { code: String, message: String },
    #[error("gateway unavailable ({code}): {message}")]
    Unavailable { code: String, message: String },
    #[error("payment not found at gateway")]
    NotFound,
    #[error("gateway rejected our credentials")]
    Unauthorized,
}

impl GatewayError {
    pub fn code(&self) -> &str {
        match self {
            Self::Declined { code, .. } | Self::Unavailable { code, .. } => code.as_str(),
            Self::NotFound => "NOT_FOUND",
            Self::Unauthorized => "UNAUTHORIZED",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WebhookAuthError {
    #[error("invalid webhook signature")]
    InvalidSignature,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetConfig {
    pub client_key: String,
}

pub trait PaymentGateway: Send + Sync {
    fn provider_name(&self) -> &'static str;

    fn confirm(&self, request: ConfirmRequest)
    -> BoxFuture<'_, Result<Confirmation, GatewayError>>;

    fn cancel(&self, request: CancelRequest) -> BoxFuture<'_, Result<Cancellation, GatewayError>>;

    fn fetch(&self, payment_key: &str) -> BoxFuture<'_, Result<GatewayPayment, GatewayError>>;

    fn verify_webhook(&self, signature: Option<&str>, body: &[u8]) -> Result<(), WebhookAuthError>;

    fn widget(&self) -> Option<&WidgetConfig> {
        None
    }
}

pub fn refund_idempotency_key(payment_id: PaymentId) -> String {
    format!("refund-{}", payment_id.0)
}
