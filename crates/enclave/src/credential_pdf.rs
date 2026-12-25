//! Zero-storage in-memory tutor credential PDF check.
//!
//! Modeled on Verify.co's `crates/enclave/src/statement.rs`: inspects raw PDF bytes strictly in
//! RAM using `Zeroizing` buffers and checks header + single-revision integrity (`%%EOF` count).
//! Nothing is written to disk or logged.

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const MAX_CREDENTIAL_PDF_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialPdfCheck {
    pub looks_like_pdf: bool,
    pub single_revision_ok: bool,
    pub byte_len: usize,
}

/// Validates a tutor credential PDF (e.g., 개인과외교습자 신고증명서, 사업자등록증명, TESOL/degree)
/// strictly in RAM without storing or logging any content.
pub fn inspect_credential_pdf_bytes(raw: &[u8]) -> Result<CredentialPdfCheck, &'static str> {
    if raw.is_empty() || raw.len() > MAX_CREDENTIAL_PDF_BYTES {
        return Err("pdf size out of allowed bounds");
    }

    let buf = Zeroizing::new(raw.to_vec());
    let looks_like_pdf = buf.starts_with(b"%PDF-1.") || buf.starts_with(b"%PDF-2.");
    if !looks_like_pdf {
        return Ok(CredentialPdfCheck {
            looks_like_pdf: false,
            single_revision_ok: false,
            byte_len: buf.len(),
        });
    }

    let eof_count = buf
        .windows(b"%%EOF".len())
        .filter(|w| *w == b"%%EOF")
        .count();

    Ok(CredentialPdfCheck {
        looks_like_pdf: true,
        single_revision_ok: eof_count == 1,
        byte_len: buf.len(),
    })
}
