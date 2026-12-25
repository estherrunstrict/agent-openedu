use std::collections::BTreeSet;

use enclave::{
    AuthMethod, CredentialProvider, EnclaveKeys, FakeProvider, PartyToken, Secret,
    inspect_credential_pdf_bytes, verify_attestation, verify_party_token,
};
use engine::{CheckKind, VerificationLevel};

#[test]
fn attestation_and_token_tamper_rejected() {
    let keys = EnclaveKeys::generate_ephemeral();
    let doc = keys.attest_local("nonce-123");
    let vk = verify_attestation(&doc, true, "nonce-123").unwrap();
    assert!(verify_attestation(&doc, false, "nonce-123").is_err());
    assert!(verify_attestation(&doc, true, "wrong-nonce").is_err());

    let mut passed = BTreeSet::new();
    passed.insert(CheckKind::IdentityPassKakao);
    let tok = PartyToken::mint(
        &keys,
        "room-1".to_string(),
        "seeker".to_string(),
        VerificationLevel::SelfDeclared,
        passed,
        BTreeSet::new(),
        1_900_000_000,
    )
    .unwrap();

    assert!(verify_party_token(&vk, &tok, 1_800_000_000).is_ok());

    let mut tampered = tok.clone();
    tampered.payload_b64.push('A');
    assert!(verify_party_token(&vk, &tampered, 1_800_000_000).is_err());
}

#[tokio::test]
async fn fake_provider_flags_unregistered_tutor() {
    let provider = FakeProvider;
    let res = provider
        .verify_persona(
            &Secret::new("unregistered-tutor".to_string()),
            AuthMethod::Kakao,
        )
        .await
        .unwrap();
    assert!(res.passed.contains(&CheckKind::IdentityPassKakao));
    assert!(res.flagged.contains(&CheckKind::BusinessRegistrationNts));
}

#[test]
fn credential_pdf_single_revision_check() {
    let ok = inspect_credential_pdf_bytes(b"%PDF-1.7\ncontent\n%%EOF\n").unwrap();
    assert!(ok.looks_like_pdf);
    assert!(ok.single_revision_ok);

    let edited = inspect_credential_pdf_bytes(b"%PDF-1.7\n%%EOF\nappend\n%%EOF\n").unwrap();
    assert!(edited.looks_like_pdf);
    assert!(!edited.single_revision_ok);

    let non_pdf = inspect_credential_pdf_bytes(b"hello world").unwrap();
    assert!(!non_pdf.looks_like_pdf);
}

#[tokio::test]
async fn fake_provider_handles_foreign_and_overseas_tutors() {
    let provider = FakeProvider;
    let overseas = provider
        .verify_persona(
            &Secret::new("overseas-native".to_string()),
            AuthMethod::GlobalEkyc,
        )
        .await
        .unwrap();
    assert!(overseas.passed.contains(&CheckKind::PassportGlobalIdentity));
    assert!(overseas.flagged.is_empty());

    let restricted = provider
        .verify_persona(
            &Secret::new("foreign-resident-e2-restricted".to_string()),
            AuthMethod::GlobalEkyc,
        )
        .await
        .unwrap();
    assert!(restricted.flagged.contains(&CheckKind::VisaWorkEligibility));
}
