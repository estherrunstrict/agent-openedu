use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;

use engine::CheckKind;
use serde::{Deserialize, Serialize};

use crate::secret::Secret;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Kakao,
    Pass,
    Naver,
    Toss,
    GlobalEkyc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationResult {
    pub passed: BTreeSet<CheckKind>,
    pub flagged: BTreeSet<CheckKind>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    Cancelled,
    UnknownPersona,
}

/// Pluggable credential verification boundary.
/// Phase 0 uses `FakeProvider`. Phase 1 uses standard 간편인증 + free NTS Open API (`data.go.kr`)
/// + optional RAM-only PDF check (`credential_pdf.rs`). CODEF is optional and not required.
pub trait CredentialProvider: Send + Sync {
    fn verify_persona<'a>(
        &'a self,
        persona: &'a Secret<String>,
        _method: AuthMethod,
    ) -> BoxFuture<'a, Result<VerificationResult, ProviderError>>;
}

pub struct FakeProvider;

impl CredentialProvider for FakeProvider {
    fn verify_persona<'a>(
        &'a self,
        persona: &'a Secret<String>,
        _method: AuthMethod,
    ) -> BoxFuture<'a, Result<VerificationResult, ProviderError>> {
        let p = persona.expose().as_str().to_string();
        Box::pin(async move {
            let mut passed = BTreeSet::new();
            let mut flagged = BTreeSet::new();
            match p.as_str() {
                "verified-native" | "verified-bilingual" | "openedu-staff" => {
                    passed.insert(CheckKind::IdentityPassKakao);
                    passed.insert(CheckKind::BusinessRegistrationNts);
                }
                "seeker-verified" => {
                    passed.insert(CheckKind::IdentityPassKakao);
                }
                "unregistered-tutor" => {
                    passed.insert(CheckKind::IdentityPassKakao);
                    flagged.insert(CheckKind::BusinessRegistrationNts);
                }
                "expired-visa" => {
                    passed.insert(CheckKind::IdentityPassKakao);
                    flagged.insert(CheckKind::CredentialDocumentPdf);
                }
                "overseas-native" => {
                    passed.insert(CheckKind::PassportGlobalIdentity);
                    passed.insert(CheckKind::CredentialDocumentPdf);
                }
                "foreign-resident-f4" => {
                    passed.insert(CheckKind::PassportGlobalIdentity);
                    passed.insert(CheckKind::VisaWorkEligibility);
                }
                "foreign-resident-e2-restricted" => {
                    passed.insert(CheckKind::PassportGlobalIdentity);
                    flagged.insert(CheckKind::VisaWorkEligibility);
                }
                "cancel" => {
                    return Err(ProviderError::Cancelled);
                }
                _ => {
                    return Err(ProviderError::UnknownPersona);
                }
            }
            Ok(VerificationResult {
                passed,
                flagged,
                cancelled: false,
            })
        })
    }
}
