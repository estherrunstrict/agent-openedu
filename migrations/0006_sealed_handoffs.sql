CREATE TABLE room_sealed_party_handoffs (
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    side text NOT NULL CHECK (side IN ('seeker', 'tutor')),
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, side)
);

CREATE TABLE room_sealed_match_handoffs (
    room_id uuid PRIMARY KEY REFERENCES match_rooms (id) ON DELETE CASCADE,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) >= 16),
    updated_at timestamptz NOT NULL DEFAULT now()
);
