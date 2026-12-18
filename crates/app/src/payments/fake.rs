use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;
use zeroize::Zeroize;

use super::gateway::{
    BoxFuture, CancelRequest, Cancellation, ConfirmRequest, Confirmation, GatewayError,
    GatewayPayment, GatewayPaymentStatus, PaymentGateway, WebhookAuthError,
};
use crate::rooms::RoomId;

pub const WEBHOOK_SIGNATURE_HEADER: &str = "x-agent-openedu-signature";
pub const LEGACY_WEBHOOK_SIGNATURE_HEADER: &str = "x-verify-signature";
pub const DEFAULT_FAULT_CODE: &str = "GATEWAY_UNAVAILABLE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultStatus {
    pub enabled: bool,
    pub remaining: Option<i32>,
    pub error_code: String,
}

pub struct FakeGateway {
    pool: PgPool,
    webhook_secret: String,
}

impl FakeGateway {
    pub fn new(pool: PgPool, webhook_secret: impl Into<String>) -> Self {
        Self {
            pool,
            webhook_secret: webhook_secret.into(),
        }
    }

    pub async fn set_cancel_fault(
        pool: &PgPool,
        enabled: bool,
        remaining: Option<i32>,
        error_code: &str,
    ) -> Result<(), sqlx::Error> {
        let code = if error_code.trim().is_empty() {
            DEFAULT_FAULT_CODE
        } else {
            error_code.trim()
        };
        sqlx::query(
            "INSERT INTO fake_gateway_faults (operation, enabled, remaining, error_code, updated_at)
             VALUES ('cancel', $1, $2, $3, now())
             ON CONFLICT (operation) DO UPDATE
             SET enabled = excluded.enabled,
                 remaining = excluded.remaining,
                 error_code = excluded.error_code,
                 updated_at = now()",
        )
        .bind(enabled)
        .bind(remaining)
        .bind(code)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn cancel_fault_status(pool: &PgPool) -> Result<Option<FaultStatus>, sqlx::Error> {
        let row: Option<(bool, Option<i32>, String)> = sqlx::query_as(
            "SELECT enabled, remaining, error_code
             FROM fake_gateway_faults
             WHERE operation = 'cancel'",
        )
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|(enabled, remaining, error_code)| FaultStatus {
            enabled,
            remaining,
            error_code,
        }))
    }

    async fn record(
        &self,
        operation: &str,
        room_id: Uuid,
        payment_key: &str,
        amount_won: i64,
        idempotency_key: Option<&str>,
        outcome: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO fake_gateway_calls
                (operation, room_id, payment_key, amount_won, idempotency_key, outcome)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(operation)
        .bind(room_id)
        .bind(payment_key)
        .bind(amount_won)
        .bind(idempotency_key)
        .bind(outcome)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn take_cancel_fault(&self) -> Result<Option<String>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(bool, Option<i32>, String)> = sqlx::query_as(
            "SELECT enabled, remaining, error_code
             FROM fake_gateway_faults
             WHERE operation = 'cancel'
             FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((enabled, remaining, error_code)) = row else {
            return Ok(None);
        };
        if !enabled {
            return Ok(None);
        }
        match remaining {
            None => Ok(Some(error_code)),
            Some(0) => {
                sqlx::query(
                    "UPDATE fake_gateway_faults
                     SET enabled = false, updated_at = now()
                     WHERE operation = 'cancel'",
                )
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(None)
            }
            Some(n) => {
                let next = n - 1;
                sqlx::query(
                    "UPDATE fake_gateway_faults
                     SET remaining = $1, enabled = ($1 > 0), updated_at = now()
                     WHERE operation = 'cancel'",
                )
                .bind(next)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(Some(error_code))
            }
        }
    }
}

fn unavailable(e: sqlx::Error) -> GatewayError {
    GatewayError::Unavailable {
        code: "FAKE_DB_ERROR".into(),
        message: e.to_string(),
    }
}

impl PaymentGateway for FakeGateway {
    fn provider_name(&self) -> &'static str {
        "fake"
    }

    fn confirm(
        &self,
        request: ConfirmRequest,
    ) -> BoxFuture<'_, Result<Confirmation, GatewayError>> {
        Box::pin(async move {
            self.record(
                "confirm",
                request.room_id.0,
                &request.payment_key,
                request.amount_won,
                None,
                "ok",
            )
            .await
            .map_err(unavailable)?;
            Ok(Confirmation {
                payment_key: request.payment_key,
                amount_won: request.amount_won,
            })
        })
    }

    fn cancel(&self, request: CancelRequest) -> BoxFuture<'_, Result<Cancellation, GatewayError>> {
        Box::pin(async move {
            let already_canceled: Option<i64> = sqlx::query_scalar(
                "SELECT amount_won FROM fake_gateway_calls
                 WHERE operation = 'cancel'
                   AND outcome = 'ok'
                   AND idempotency_key = $1
                 LIMIT 1",
            )
            .bind(&request.idempotency_key)
            .fetch_optional(&self.pool)
            .await
            .map_err(unavailable)?;
            if let Some(amount_won) = already_canceled {
                return Ok(Cancellation { amount_won });
            }

            if let Some(code) = self.take_cancel_fault().await.map_err(unavailable)? {
                self.record(
                    "cancel",
                    request.room_id.0,
                    &request.payment_key,
                    request.amount_won,
                    Some(&request.idempotency_key),
                    "failed",
                )
                .await
                .map_err(unavailable)?;
                return Err(GatewayError::Unavailable {
                    code,
                    message: "injected cancel failure".into(),
                });
            }

            sqlx::query(
                "INSERT INTO fake_gateway_calls
                    (operation, room_id, payment_key, amount_won, idempotency_key, outcome)
                 VALUES ('cancel', $1, $2, $3, $4, 'ok')
                 ON CONFLICT (idempotency_key)
                     WHERE operation = 'cancel' AND outcome = 'ok' AND idempotency_key IS NOT NULL
                     DO NOTHING",
            )
            .bind(request.room_id.0)
            .bind(&request.payment_key)
            .bind(request.amount_won)
            .bind(&request.idempotency_key)
            .execute(&self.pool)
            .await
            .map_err(unavailable)?;
            Ok(Cancellation {
                amount_won: request.amount_won,
            })
        })
    }

    fn fetch(&self, payment_key: &str) -> BoxFuture<'_, Result<GatewayPayment, GatewayError>> {
        let key = payment_key.to_owned();
        Box::pin(async move {
            let row: Option<(String, Uuid, i64)> = sqlx::query_as(
                "SELECT operation, room_id, amount_won
                 FROM fake_gateway_calls
                 WHERE payment_key = $1 AND outcome = 'ok'
                 ORDER BY id DESC
                 LIMIT 1",
            )
            .bind(&key)
            .fetch_optional(&self.pool)
            .await
            .map_err(unavailable)?;
            let Some((operation, room_id, amount_won)) = row else {
                return Err(GatewayError::NotFound);
            };
            let status = match operation.as_str() {
                "confirm" => GatewayPaymentStatus::Done,
                "cancel" => GatewayPaymentStatus::Canceled,
                _ => GatewayPaymentStatus::Aborted,
            };
            Ok(GatewayPayment {
                room_id: RoomId(room_id),
                payment_key: key,
                amount_won,
                status,
            })
        })
    }

    fn verify_webhook(&self, signature: Option<&str>, body: &[u8]) -> Result<(), WebhookAuthError> {
        let Some(sig) = signature else {
            return Err(WebhookAuthError::InvalidSignature);
        };
        if verify_webhook_signature(&self.webhook_secret, body, sig) {
            Ok(())
        } else {
            Err(WebhookAuthError::InvalidSignature)
        }
    }
}

pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
        hashed.as_mut_slice().zeroize();
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let mut inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize().into();

    key_block.zeroize();
    ipad.zeroize();
    opad.zeroize();
    inner_hash.as_mut_slice().zeroize();
    out
}

pub fn sign_webhook(secret: &str, body: &[u8]) -> String {
    let mut mac = hmac_sha256(secret.as_bytes(), body);
    let mut out = String::with_capacity(64);
    for byte in mac {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    mac.zeroize();
    out
}

pub fn verify_webhook_signature(secret: &str, body: &[u8], provided: &str) -> bool {
    let trimmed = provided.trim();
    let hex_part = trimmed.strip_prefix("sha256=").unwrap_or(trimmed);
    let Some(decoded) = decode_hex_32(hex_part) else {
        return false;
    };
    let mut expected = hmac_sha256(secret.as_bytes(), body);
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(decoded.iter()) {
        diff |= std::hint::black_box(*a ^ *b);
    }
    expected.zeroize();
    std::hint::black_box(diff) == 0
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc_4231_vectors() {
        let key1 = [0x0bu8; 20];
        let mac1 = hmac_sha256(&key1, b"Hi There");
        let hex1: String = mac1.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex1,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );

        let mac2 = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex2: String = mac2.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex2,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        let long_key = [0xaau8; 131];
        let mac6 = hmac_sha256(
            &long_key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        let hex6: String = mac6.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex6,
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn webhook_signature_verifies_and_rejects_tampering() {
        let body = br#"{"event_id":"evt-1","payment_key":"pk-1"}"#;
        let sig = sign_webhook("secret-key", body);
        assert!(verify_webhook_signature("secret-key", body, &sig));
        assert!(verify_webhook_signature(
            "secret-key",
            body,
            &format!("sha256={sig}")
        ));
        assert!(!verify_webhook_signature("wrong-key", body, &sig));
        assert!(!verify_webhook_signature("secret-key", b"{}", &sig));
        assert!(!verify_webhook_signature("secret-key", body, "not-hex"));
    }
}
