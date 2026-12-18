CREATE TABLE match_rooms (
    id uuid PRIMARY KEY,
    tutor_id uuid,
    status text NOT NULL DEFAULT 'CREATED'
        CHECK (status IN (
            'PENDING_PAYMENT',
            'CREATED',
            'WAITING_FOR_COUNTERPARTY',
            'HELD',
            'NEGOTIATING',
            'AWAITING_HUMAN_CONSENT',
            'CONNECTED',
            'DECLINED',
            'EXPIRED'
        )),
    base_level text NOT NULL
        CHECK (base_level IN ('SELF_DECLARED', 'VERIFIED')),
    checks text[] NOT NULL DEFAULT '{}'
        CHECK (checks <@ ARRAY[
            'identity',
            'business_registration',
            'personal_tutor_registration'
        ]::text[]),
    hold_state text
        CHECK (hold_state IS NULL OR hold_state IN (
            'FLAGGED_SEEKER',
            'FLAGGED_TUTOR',
            'FLAGGED_BOTH',
            'DISCLOSED_SEEKER',
            'DISCLOSED_TUTOR'
        )),
    key_check bytea NOT NULL CHECK (octet_length(key_check) = 28),
    match_report jsonb,
    proposal_count smallint NOT NULL DEFAULT 0
        CHECK (proposal_count BETWEEN 0 AND 5),
    last_proposer text
        CHECK (last_proposer IS NULL OR last_proposer IN ('seeker', 'tutor')),
    accepted_round smallint
        CHECK (accepted_round IS NULL OR accepted_round BETWEEN 1 AND 5),
    created_at timestamptz NOT NULL DEFAULT now(),
    paid_at timestamptz,
    connected_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (base_level = 'VERIFIED' OR cardinality(checks) = 0),
    CHECK ((status = 'HELD') = (hold_state IS NOT NULL)),
    CHECK (hold_state IS NULL OR base_level = 'VERIFIED'),
    CHECK ((proposal_count = 0) = (last_proposer IS NULL)),
    CHECK (accepted_round IS NULL OR accepted_round <= proposal_count),
    CHECK (status NOT IN ('AWAITING_HUMAN_CONSENT', 'CONNECTED') OR accepted_round IS NOT NULL),
    CHECK ((status = 'CONNECTED') = (connected_at IS NOT NULL)),
    CHECK (
        match_report IS NULL
        OR status IN ('NEGOTIATING', 'AWAITING_HUMAN_CONSENT', 'CONNECTED', 'DECLINED', 'EXPIRED')
    )
);

CREATE INDEX match_rooms_expirable
    ON match_rooms (coalesce(paid_at, created_at))
    WHERE status IN (
        'PENDING_PAYMENT',
        'CREATED',
        'WAITING_FOR_COUNTERPARTY',
        'HELD',
        'NEGOTIATING',
        'AWAITING_HUMAN_CONSENT'
    );

CREATE INDEX match_rooms_tutor
    ON match_rooms (tutor_id)
    WHERE tutor_id IS NOT NULL;

CREATE TABLE room_parties (
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    side text NOT NULL CHECK (side IN ('seeker', 'tutor')),
    token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    private_advice jsonb,
    consented_at timestamptz,
    PRIMARY KEY (room_id, side)
);

CREATE TABLE sealed_inputs (
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    side text NOT NULL CHECK (side IN ('seeker', 'tutor')),
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, side)
);

CREATE TABLE proposal_rounds (
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    round smallint NOT NULL CHECK (round BETWEEN 1 AND 5),
    proposed_by text NOT NULL CHECK (proposed_by IN ('seeker', 'tutor')),
    slot_index smallint NOT NULL CHECK (slot_index BETWEEN 0 AND 167),
    duration_minutes smallint NOT NULL CHECK (duration_minutes BETWEEN 15 AND 180),
    modality text NOT NULL CHECK (modality IN ('online', 'in_person', 'hybrid')),
    fee_band_min_won bigint NOT NULL
        CHECK (fee_band_min_won >= 0 AND fee_band_min_won < 1000000 AND fee_band_min_won % 20000 = 0),
    fee_band_max_won bigint NOT NULL
        CHECK (
            fee_band_max_won > fee_band_min_won
            AND fee_band_max_won <= 1000000
            AND fee_band_max_won % 20000 = 0
        ),
    accepted_by text CHECK (accepted_by IS NULL OR accepted_by IN ('seeker', 'tutor')),
    accepted_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, round),
    CHECK ((accepted_by IS NULL) = (accepted_at IS NULL)),
    CHECK (accepted_by IS NULL OR accepted_by <> proposed_by)
);

CREATE UNIQUE INDEX proposal_rounds_one_accepted
    ON proposal_rounds (room_id)
    WHERE accepted_by IS NOT NULL;

CREATE TABLE room_events (
    id bigserial PRIMARY KEY,
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    event text NOT NULL CHECK (event IN (
        'ROOM_CREATED',
        'PAYMENT_CONFIRMED',
        'FIRST_SUBMITTED',
        'SECOND_SUBMITTED',
        'HOLD_REQUIRED',
        'DISCLOSED',
        'REVERIFIED',
        'PROPOSAL_SUBMITTED',
        'PROPOSAL_ACCEPTED',
        'HUMAN_CONSENTED',
        'ROOM_DECLINED',
        'TTL_EXPIRED',
        'REFUNDED'
    )),
    from_status text CHECK (from_status IS NULL OR from_status IN (
        'PENDING_PAYMENT',
        'CREATED',
        'WAITING_FOR_COUNTERPARTY',
        'HELD',
        'NEGOTIATING',
        'AWAITING_HUMAN_CONSENT',
        'CONNECTED',
        'DECLINED',
        'EXPIRED'
    )),
    to_status text NOT NULL CHECK (to_status IN (
        'PENDING_PAYMENT',
        'CREATED',
        'WAITING_FOR_COUNTERPARTY',
        'HELD',
        'NEGOTIATING',
        'AWAITING_HUMAN_CONSENT',
        'CONNECTED',
        'DECLINED',
        'EXPIRED'
    )),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX room_events_room ON room_events (room_id, id);

CREATE UNIQUE INDEX room_events_once ON room_events (room_id, event)
    WHERE event IN (
        'ROOM_CREATED',
        'PAYMENT_CONFIRMED',
        'SECOND_SUBMITTED',
        'PROPOSAL_ACCEPTED',
        'ROOM_DECLINED',
        'TTL_EXPIRED'
    );
