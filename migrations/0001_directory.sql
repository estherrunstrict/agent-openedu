CREATE TABLE IF NOT EXISTS agent_principals (
    id uuid PRIMARY KEY,
    role text NOT NULL CHECK (role IN ('seeker', 'tutor')),
    api_key_hash bytea NOT NULL UNIQUE CHECK (octet_length(api_key_hash) = 32),
    agent_card_url text,
    card_mode text NOT NULL DEFAULT 'hosted' CHECK (card_mode IN ('hosted', 'federated_a2a')),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS tutor_cards (
    tutor_id uuid PRIMARY KEY REFERENCES agent_principals (id) ON DELETE CASCADE,
    display_label text NOT NULL,
    card_json jsonb NOT NULL CHECK (
        NOT (card_json ?| ARRAY['min_floor_won', 'phone', 'email', 'kakao_id', 'address'])
    ),
    fee_band_min_won bigint NOT NULL CHECK (fee_band_min_won >= 0 AND fee_band_min_won % 20000 = 0),
    fee_band_max_won bigint NOT NULL CHECK (fee_band_max_won > fee_band_min_won AND fee_band_max_won % 20000 = 0),
    modality text NOT NULL CHECK (modality IN ('online', 'in_person', 'hybrid')),
    district_band text NOT NULL,
    open_edu_affiliated boolean NOT NULL,
    verification_badge text NOT NULL CHECK (verification_badge IN ('self_declared', 'verified')),
    active boolean NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_tutor_cards_active_modality
    ON tutor_cards (active, modality, district_band, fee_band_min_won);
