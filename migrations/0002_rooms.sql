CREATE TABLE IF NOT EXISTS match_rooms (
    id uuid PRIMARY KEY,
    tutor_id uuid REFERENCES agent_principals (id) ON DELETE SET NULL,
    status text NOT NULL CHECK (status IN (
        'created',
        'waiting_for_counterparty',
        'negotiating',
        'awaiting_human_consent',
        'pending_payment',
        'held',
        'connected',
        'declined',
        'expired'
    )),
    verification_level jsonb NOT NULL,
    key_check bytea NOT NULL CHECK (octet_length(key_check) = 28),
    proposal_round integer NOT NULL DEFAULT 0 CHECK (proposal_round >= 0 AND proposal_round <= 5),
    match_report_json jsonb,
    hold_state text CHECK (hold_state IS NULL OR hold_state IN (
        'flagged_seeker',
        'flagged_tutor',
        'flagged_both',
        'disclosed_seeker',
        'disclosed_tutor'
    )),
    seeker_consented boolean NOT NULL DEFAULT false,
    tutor_consented boolean NOT NULL DEFAULT false,
    agreed_slot_json jsonb,
    agreed_fee_won bigint CHECK (agreed_fee_won IS NULL OR (agreed_fee_won >= 0 AND agreed_fee_won <= 1000000)),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL DEFAULT (now() + interval '7 days'),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS room_parties (
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    side text NOT NULL CHECK (side IN ('seeker', 'tutor')),
    token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    submitted boolean NOT NULL DEFAULT false,
    consented boolean NOT NULL DEFAULT false,
    PRIMARY KEY (room_id, side)
);

CREATE TABLE IF NOT EXISTS sealed_inputs (
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    side text NOT NULL CHECK (side IN ('seeker', 'tutor')),
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, side)
);

CREATE TABLE IF NOT EXISTS proposal_rounds (
    id uuid PRIMARY KEY,
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    round_num integer NOT NULL CHECK (round_num >= 1 AND round_num <= 5),
    proposer text NOT NULL CHECK (proposer IN ('seeker', 'tutor')),
    slot_label text NOT NULL,
    duration_minutes integer NOT NULL CHECK (duration_minutes >= 30 AND duration_minutes <= 180),
    modality text NOT NULL CHECK (modality IN ('online', 'in_person', 'hybrid')),
    proposed_fee_won bigint NOT NULL CHECK (proposed_fee_won >= 0 AND proposed_fee_won <= 1000000),
    status text NOT NULL CHECK (status IN ('proposed', 'accepted', 'rejected')),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (room_id, round_num)
);

CREATE TABLE IF NOT EXISTS room_events (
    id bigserial PRIMARY KEY,
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    event_kind text NOT NULL,
    actor_side text CHECK (actor_side IS NULL OR actor_side IN ('seeker', 'tutor', 'system')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_room_events_room_id ON room_events (room_id, id);
CREATE INDEX IF NOT EXISTS idx_match_rooms_expiry ON match_rooms (status, expires_at);
