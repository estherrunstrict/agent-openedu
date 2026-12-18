use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use enclave::{
    AttestationError, AttestationNonce, AttestationPolicy, CheckKind, CheckStatus, CoarseError,
    CoarsePartyInput, CombineError, CredentialChecks, DEFAULT_MATCH_TTL_SECS, DisclosureChoice,
    Disclosures, EnclaveKeys, KeyRing, MatchPayload, MatchToken, MatchTokenOutcome,
    PartyConstraints, PartyHeader, PartyToken, RoomId, Secret, SeekerConstraints, Side,
    TOKEN_VERSION, TokenError, TutorConstraints, UnixSeconds, VerificationLevel, combine, refresh,
    verify_attestation,
};
use engine::{
    AgeBand, AnxietyBand, DimensionScore, DimensionScores, DistrictBand, GoalTrack,
    LearnerArchetype, LearnerProfile, MAX_HOURLY_WON, Modality, NARROWEST_FEE_BAND, SlotMask,
    TutorArchetype, Won, WtcBand, evaluate_match,
};
use serde_json::Value;

const ALL_CLEAR: CredentialChecks = CredentialChecks {
    identity: CheckStatus::Clear,
    business_registration: CheckStatus::Clear,
    personal_tutor_registration: CheckStatus::Clear,
};

fn now() -> UnixSeconds {
    UnixSeconds(1_797_331_200)
}

fn seeker_constraints(max_budget_won: i64, checks: CredentialChecks) -> SeekerConstraints {
    SeekerConstraints {
        max_budget_won: Won::new(max_budget_won).unwrap(),
        learner_profile: LearnerProfile {
            anxiety_band: AnxietyBand::Moderate,
            wtc_band: WtcBand::Moderate,
            dimensions: DimensionScores {
                logical: DimensionScore::new(4).unwrap(),
                creative: DimensionScore::new(3).unwrap(),
                inquiry: DimensionScore::new(4).unwrap(),
                resilience: DimensionScore::new(4).unwrap(),
                expression: DimensionScore::new(3).unwrap(),
            },
            archetype: LearnerArchetype::CautiousParticipant,
        },
        goal_track: GoalTrack::BusinessConversation,
        slot_mask: SlotMask::from_slots(&[18, 19, 42, 43]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        age_band: AgeBand::AdultExec,
        credential_checks: checks,
    }
}

fn tutor_constraints(min_floor_won: i64, checks: CredentialChecks) -> TutorConstraints {
    TutorConstraints {
        min_floor_won: Won::new(min_floor_won).unwrap(),
        tutor_archetype: TutorArchetype::TypeCMentoring,
        supported_tracks: vec![GoalTrack::BusinessConversation, GoalTrack::Presentation],
        supported_age_bands: vec![AgeBand::AdultExec],
        slot_mask: SlotMask::from_slots(&[18, 19, 42, 66]).unwrap(),
        modality: Modality::Online,
        district_band: DistrictBand::OnlineOnly,
        open_edu_affiliated: false,
        credential_checks: checks,
    }
}

fn mint_token(
    keys: &EnclaveKeys,
    room_id: RoomId,
    level: VerificationLevel,
    constraints: PartyConstraints,
    contact: &str,
    disclosure: DisclosureChoice,
) -> PartyToken {
    let side = constraints.side();
    let coarse = CoarsePartyInput::from_verified(constraints, &level.checks()).unwrap();
    let header = PartyHeader {
        version: TOKEN_VERSION,
        room_id,
        side,
        level,
        issued_at: now(),
        expires_at: UnixSeconds(now().0 + 7 * 86_400),
    };
    PartyToken::seal(
        keys,
        &header,
        &coarse,
        &Secret::new(contact.to_owned()),
        disclosure,
    )
    .unwrap()
}

fn decode_outer_json(raw: &str) -> Value {
    let bytes = URL_SAFE_NO_PAD.decode(raw.as_bytes()).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn encode_outer_json(val: &Value) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(val).unwrap())
}

#[test]
fn tampered_header_fails_signature_before_json_parsing() {
    let ring = KeyRing::single(EnclaveKeys::ephemeral());
    let room_id = RoomId::generate();
    let token = mint_token(
        ring.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(95_000, ALL_CLEAR)),
        "kakao:seeker",
        DisclosureChoice::Hold,
    );

    let mut env = decode_outer_json(token.as_str());
    env["h"] = Value::String(URL_SAFE_NO_PAD.encode(b"{not-valid-json\xff"));
    let corrupted_json = PartyToken::from_wire(encode_outer_json(&env));
    assert_eq!(
        corrupted_json.verify_header(&ring.active().pinned(), now()),
        Err(TokenError::InvalidSignature)
    );
    assert_eq!(
        corrupted_json.open(&ring, now()).unwrap_err(),
        TokenError::InvalidSignature
    );
}

#[test]
fn tampered_ciphertext_and_nonce_fail_signature() {
    let ring = KeyRing::single(EnclaveKeys::ephemeral());
    let token = mint_token(
        ring.active(),
        RoomId::generate(),
        VerificationLevel::all_checks(),
        PartyConstraints::Tutor(tutor_constraints(65_000, ALL_CLEAR)),
        "kakao:tutor",
        DisclosureChoice::Hold,
    );

    let mut env = decode_outer_json(token.as_str());
    let mut c_bytes = URL_SAFE_NO_PAD
        .decode(env["c"].as_str().unwrap().as_bytes())
        .unwrap();
    c_bytes[0] ^= 0x01;
    env["c"] = Value::String(URL_SAFE_NO_PAD.encode(&c_bytes));
    let bad_body = PartyToken::from_wire(encode_outer_json(&env));
    assert_eq!(
        bad_body.open(&ring, now()).unwrap_err(),
        TokenError::InvalidSignature
    );

    let mut env = decode_outer_json(token.as_str());
    let mut n_bytes = URL_SAFE_NO_PAD
        .decode(env["n"].as_str().unwrap().as_bytes())
        .unwrap();
    n_bytes[0] ^= 0x80;
    env["n"] = Value::String(URL_SAFE_NO_PAD.encode(&n_bytes));
    let bad_nonce = PartyToken::from_wire(encode_outer_json(&env));
    assert_eq!(
        bad_nonce.open(&ring, now()).unwrap_err(),
        TokenError::InvalidSignature
    );
}

#[test]
fn spliced_ciphertext_across_rooms_fails_aad_even_with_valid_signature() {
    let key_file = serde_json::json!({
        "signing_key": "11".repeat(32),
        "sealing_key": "22".repeat(32),
    });
    let fixed_keys = EnclaveKeys::from_json_bytes(&serde_json::to_vec(&key_file).unwrap()).unwrap();
    let fixed_ring = KeyRing::single(fixed_keys);
    let room_x = RoomId::generate();
    let room_y = RoomId::generate();

    let tx = mint_token(
        fixed_ring.active(),
        room_x,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(95_000, ALL_CLEAR)),
        "kakao:seeker_x",
        DisclosureChoice::Hold,
    );
    let ty = mint_token(
        fixed_ring.active(),
        room_y,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(75_000, ALL_CLEAR)),
        "kakao:seeker_y",
        DisclosureChoice::Hold,
    );

    let ex = decode_outer_json(tx.as_str());
    let mut ey = decode_outer_json(ty.as_str());
    let h_y = URL_SAFE_NO_PAD
        .decode(ey["h"].as_str().unwrap().as_bytes())
        .unwrap();
    let n_x = URL_SAFE_NO_PAD
        .decode(ex["n"].as_str().unwrap().as_bytes())
        .unwrap();
    let c_x = URL_SAFE_NO_PAD
        .decode(ex["c"].as_str().unwrap().as_bytes())
        .unwrap();

    let mut preimage = Vec::new();
    preimage.extend_from_slice(b"agent-openedu:party-token:v1\0");
    preimage.extend_from_slice(fixed_ring.active().key_id().as_bytes());
    preimage.extend_from_slice(&(h_y.len() as u32).to_be_bytes());
    preimage.extend_from_slice(&h_y);
    preimage.extend_from_slice(&n_x);
    preimage.extend_from_slice(&(c_x.len() as u32).to_be_bytes());
    preimage.extend_from_slice(&c_x);

    use ed25519_dalek::{Signer, SigningKey};
    let sk = SigningKey::from_bytes(&[0x11u8; 32]);
    let sig = sk.sign(&preimage).to_bytes();
    ey["n"] = ex["n"].clone();
    ey["c"] = ex["c"].clone();
    ey["s"] = Value::String(URL_SAFE_NO_PAD.encode(sig));
    let forged = PartyToken::from_wire(encode_outer_json(&ey));
    assert_eq!(
        forged.open(&fixed_ring, now()).unwrap_err(),
        TokenError::DecryptFailed
    );
}

#[test]
fn ephemeral_restart_gives_unknown_key_and_file_keys_survive() {
    let room_id = RoomId::generate();
    let ring1 = KeyRing::single(EnclaveKeys::ephemeral());
    let ring2 = KeyRing::single(EnclaveKeys::ephemeral());
    let token = mint_token(
        ring1.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(88_000, ALL_CLEAR)),
        "kakao:s",
        DisclosureChoice::Hold,
    );
    assert_eq!(
        token.open(&ring2, now()).unwrap_err(),
        TokenError::UnknownKey
    );

    let key_json = serde_json::to_vec(&serde_json::json!({
        "signing_key": "aa".repeat(32),
        "sealing_key": "bb".repeat(32),
    }))
    .unwrap();
    let boot1 = KeyRing::single(EnclaveKeys::from_json_bytes(&key_json).unwrap());
    let boot2 = KeyRing::single(EnclaveKeys::from_json_bytes(&key_json).unwrap());
    let persistent = mint_token(
        boot1.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(88_000, ALL_CLEAR)),
        "kakao:s",
        DisclosureChoice::Hold,
    );
    let opened = persistent.open(&boot2, now()).unwrap();
    assert_eq!(opened.header.room_id, room_id);
}

#[test]
fn coarsening_preserves_evaluate_match_across_every_fee_band_edge() {
    let checks: BTreeSet<CheckKind> = CheckKind::ALL.into_iter().collect();
    let tutor_raw = tutor_constraints(65_432, ALL_CLEAR);
    let tutor_coarse =
        CoarsePartyInput::from_verified(PartyConstraints::Tutor(tutor_raw.clone()), &checks)
            .unwrap();
    let PartyConstraints::Tutor(tutor_coarsened) = tutor_coarse.constraints().clone() else {
        panic!("expected tutor");
    };
    assert_eq!(tutor_coarsened.min_floor_won, Won::new(60_000).unwrap());

    for band in 0..=(MAX_HOURLY_WON / NARROWEST_FEE_BAND) {
        let edge = band * NARROWEST_FEE_BAND;
        for delta in [-1_i64, 0, 1] {
            let candidate = (edge + delta).clamp(0, MAX_HOURLY_WON);
            let seeker_raw = seeker_constraints(candidate, ALL_CLEAR);
            let seeker_coarse = CoarsePartyInput::from_verified(
                PartyConstraints::Seeker(seeker_raw.clone()),
                &checks,
            )
            .unwrap();
            let PartyConstraints::Seeker(seeker_coarsened) = seeker_coarse.constraints() else {
                panic!("expected seeker");
            };
            let direct = evaluate_match(&seeker_raw, &tutor_raw).unwrap();
            let from_coarse = evaluate_match(seeker_coarsened, &tutor_coarsened).unwrap();
            assert_eq!(direct, from_coarse, "candidate={candidate}");
        }
    }
}

#[test]
fn combine_enforces_symmetry_holds_flagged_and_refresh_rejects_held() {
    let ring = KeyRing::single(EnclaveKeys::ephemeral());
    let room_id = RoomId::generate();
    let seeker_tok = mint_token(
        ring.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(95_000, ALL_CLEAR)),
        "kakao:seeker_clear",
        DisclosureChoice::Hold,
    );
    let flagged_tutor_checks = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::Found,
        personal_tutor_registration: CheckStatus::Found,
    };
    let tutor_tok_hold = mint_token(
        ring.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Tutor(tutor_constraints(65_000, flagged_tutor_checks)),
        "kakao:tutor_flagged",
        DisclosureChoice::Hold,
    );

    let other_room_tok = mint_token(
        ring.active(),
        RoomId::generate(),
        VerificationLevel::all_checks(),
        PartyConstraints::Tutor(tutor_constraints(65_000, ALL_CLEAR)),
        "kakao:tutor_other",
        DisclosureChoice::Hold,
    );
    assert_eq!(
        combine(
            &ring,
            &seeker_tok,
            &other_room_tok,
            Disclosures::NONE,
            DEFAULT_MATCH_TTL_SECS,
            now(),
        )
        .unwrap_err(),
        CombineError::RoomMismatch
    );
    assert_eq!(
        combine(
            &ring,
            &seeker_tok,
            &seeker_tok,
            Disclosures::NONE,
            DEFAULT_MATCH_TTL_SECS,
            now(),
        )
        .unwrap_err(),
        CombineError::SameSide
    );

    let subset_level = VerificationLevel::with_checks([CheckKind::Identity]);
    let tutor_subset = mint_token(
        ring.active(),
        room_id,
        subset_level,
        PartyConstraints::Tutor(tutor_constraints(65_000, ALL_CLEAR)),
        "kakao:tutor_sub",
        DisclosureChoice::Hold,
    );
    assert_eq!(
        combine(
            &ring,
            &seeker_tok,
            &tutor_subset,
            Disclosures::NONE,
            DEFAULT_MATCH_TTL_SECS,
            now(),
        )
        .unwrap_err(),
        CombineError::LevelMismatch
    );

    let held_out = combine(
        &ring,
        &seeker_tok,
        &tutor_tok_hold,
        Disclosures::NONE,
        DEFAULT_MATCH_TTL_SECS,
        now(),
    )
    .unwrap();
    assert!(held_out.held);
    assert!(held_out.match_token.is_none());
    let hold_token = held_out.hold_token.as_ref().expect("hold_token present");
    assert_eq!(held_out.flagged, vec![Side::Tutor]);
    assert!(held_out.seeker_private.failed_checks.is_empty());
    assert_eq!(
        held_out.tutor_private.failed_checks,
        vec![
            CheckKind::BusinessRegistration,
            CheckKind::PersonalTutorRegistration
        ]
    );
    let hold_env = decode_outer_json(hold_token.as_str());
    let hold_p = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(hold_env["p"].as_str().unwrap().as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert!(!hold_p.contains("contact_release"));
    assert!(!hold_p.contains("kakao:"));
    assert!(!hold_p.contains("fit_tier"));

    assert_eq!(
        refresh(
            &ring,
            hold_token,
            DEFAULT_MATCH_TTL_SECS,
            UnixSeconds(now().0 + 10),
        )
        .unwrap_err(),
        CombineError::HeldNotRefreshable
    );

    assert_eq!(
        combine(
            &ring,
            &seeker_tok,
            &tutor_tok_hold,
            Disclosures {
                seeker: true,
                tutor: false,
            },
            DEFAULT_MATCH_TTL_SECS,
            now(),
        )
        .unwrap_err(),
        CombineError::NotFlagged
    );

    let open_out = combine(
        &ring,
        &seeker_tok,
        &tutor_tok_hold,
        Disclosures {
            seeker: false,
            tutor: true,
        },
        60,
        now(),
    )
    .unwrap();
    assert!(!open_out.held);
    assert!(open_out.hold_token.is_none());
    let match_token = open_out.match_token.as_ref().expect("match_token present");
    let pinned = ring.active().pinned();
    let payload = match_token.verify(&pinned, now()).unwrap();
    match payload.outcome {
        MatchTokenOutcome::Connected {
            ref report,
            ref contact_release,
            ref disclosed_checks,
        } => {
            assert_eq!(contact_release.seeker_contact, "kakao:seeker_clear");
            assert_eq!(contact_release.tutor_contact, "kakao:tutor_flagged");
            assert_eq!(
                disclosed_checks,
                &[
                    CheckKind::BusinessRegistration,
                    CheckKind::PersonalTutorRegistration
                ]
            );
            assert!(!report.verification_summary.all_clear);
        }
        MatchTokenOutcome::Held => panic!("expected connected outcome"),
    }

    let later = UnixSeconds(now().0 + 120);
    assert_eq!(match_token.verify(&pinned, later), Err(TokenError::Expired));
    let refreshed = refresh(&ring, match_token, 60, later).unwrap();
    let refreshed_payload = refreshed.verify(&pinned, later).unwrap();
    assert_eq!(refreshed_payload.room_id, room_id);
    assert_eq!(refreshed_payload.expires_at, UnixSeconds(later.0 + 60));
}

#[test]
fn connected_match_token_omits_exact_unbanded_fees() {
    let ring = KeyRing::single(EnclaveKeys::ephemeral());
    let room_id = RoomId::generate();
    let seeker_tok = mint_token(
        ring.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(93_456, ALL_CLEAR)),
        "kakao:seeker_clear",
        DisclosureChoice::Hold,
    );
    let tutor_tok = mint_token(
        ring.active(),
        room_id,
        VerificationLevel::all_checks(),
        PartyConstraints::Tutor(tutor_constraints(67_891, ALL_CLEAR)),
        "kakao:tutor_clear",
        DisclosureChoice::Hold,
    );
    let out = combine(
        &ring,
        &seeker_tok,
        &tutor_tok,
        Disclosures::NONE,
        DEFAULT_MATCH_TTL_SECS,
        now(),
    )
    .unwrap();
    let tok = out.match_token.as_ref().unwrap();
    let env = decode_outer_json(tok.as_str());
    let payload_str = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(env["p"].as_str().unwrap().as_bytes())
            .unwrap(),
    )
    .unwrap();
    for forbidden in ["93456", "67891", "max_budget", "min_floor", "failed_checks"] {
        assert!(
            !payload_str.contains(forbidden),
            "{forbidden} leaked into {payload_str}"
        );
    }
    let decoded: MatchPayload = serde_json::from_str(&payload_str).unwrap();
    assert_eq!(decoded.room_id, room_id);
}

#[test]
fn missing_required_check_fails_coarse_input() {
    let missing = CredentialChecks {
        identity: CheckStatus::Clear,
        business_registration: CheckStatus::NotChecked,
        personal_tutor_registration: CheckStatus::Clear,
    };
    let all: BTreeSet<CheckKind> = CheckKind::ALL.into_iter().collect();
    assert_eq!(
        CoarsePartyInput::from_verified(
            PartyConstraints::Tutor(tutor_constraints(60_000, missing)),
            &all
        )
        .unwrap_err(),
        CoarseError::MissingRequiredCheck(CheckKind::BusinessRegistration)
    );
}

#[test]
fn local_attestation_verifies_nonce_signature_and_policy() {
    let keys = EnclaveKeys::ephemeral();
    let nonce = AttestationNonce::generate();
    let doc = keys.attest_local(&nonce, now());

    let pinned = verify_attestation(&doc, &AttestationPolicy::Local, &nonce).unwrap();
    assert_eq!(pinned.key_id(), keys.key_id());

    let other_nonce = AttestationNonce::generate();
    assert_eq!(
        verify_attestation(&doc, &AttestationPolicy::Local, &other_nonce),
        Err(AttestationError::NonceMismatch)
    );
    assert_eq!(
        verify_attestation(&doc, &AttestationPolicy::Nitro(None), &nonce),
        Err(AttestationError::PolicyMismatch)
    );

    let mut tampered = serde_json::to_value(&doc).unwrap();
    tampered["issued_at"] = Value::from(now().0 + 1);
    let bad_doc = serde_json::from_value(tampered).unwrap();
    assert_eq!(
        verify_attestation(&bad_doc, &AttestationPolicy::Local, &nonce),
        Err(AttestationError::InvalidSignature)
    );
}

#[test]
fn match_token_rejects_party_token_and_vice_versa() {
    let keys = EnclaveKeys::ephemeral();
    let tok = mint_token(
        &keys,
        RoomId::generate(),
        VerificationLevel::all_checks(),
        PartyConstraints::Seeker(seeker_constraints(80_000, ALL_CLEAR)),
        "kakao:s",
        DisclosureChoice::Hold,
    );
    let wrong = MatchToken::from_wire(tok.as_str().to_owned());
    assert_eq!(
        wrong.verify(&keys.pinned(), now()).unwrap_err().code(),
        "invalid_token"
    );

    let mut env = decode_outer_json(tok.as_str());
    env["k"] = Value::String("v1:match".into());
    let bad_kind = PartyToken::from_wire(encode_outer_json(&env));
    assert_eq!(
        bad_kind.verify_header(&keys.pinned(), now()),
        Err(TokenError::WrongKind)
    );
}
