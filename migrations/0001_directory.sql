CREATE TABLE agent_principals (
    id uuid PRIMARY KEY,
    role text NOT NULL CHECK (role IN ('seeker', 'tutor')),
    api_key_hash bytea NOT NULL UNIQUE CHECK (octet_length(api_key_hash) = 32),
    agent_card_url text CHECK (
        agent_card_url IS NULL
        OR agent_card_url ~ '^https?://'
    ),
    card_mode text NOT NULL DEFAULT 'hosted' CHECK (card_mode IN ('hosted', 'federated_a2a')),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'revoked')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE tutor_cards (
    tutor_id uuid PRIMARY KEY REFERENCES agent_principals (id) ON DELETE CASCADE,
    card_json jsonb NOT NULL,
    fee_band_min_won bigint NOT NULL CHECK (
        fee_band_min_won >= 0
        AND fee_band_min_won < 1000000
        AND fee_band_min_won % 20000 = 0
    ),
    fee_band_max_won bigint NOT NULL CHECK (
        fee_band_max_won > fee_band_min_won
        AND fee_band_max_won <= 1000000
        AND fee_band_max_won % 20000 = 0
        AND (fee_band_max_won - fee_band_min_won) >= 20000
    ),
    modality text NOT NULL CHECK (modality IN ('online', 'in_person', 'hybrid')),
    district_band text NOT NULL CHECK (
        district_band IN (
            'gangnam_seocho',
            'songpa_gangdong',
            'yongsan_mapo',
            'jongno_jung',
            'mokdong_yangcheon',
            'nowon_junggye',
            'seoul_other',
            'bundang_pangyo',
            'gyeonggi_incheon',
            'regional_other',
            'online_only'
        )
    ),
    open_edu_affiliated boolean NOT NULL,
    verification_badge text NOT NULL CHECK (verification_badge IN ('self_declared', 'verified')),
    active boolean NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT tutor_cards_card_json_is_object CHECK (jsonb_typeof(card_json) = 'object'),
    CONSTRAINT tutor_cards_no_forbidden_top_keys CHECK (
        NOT (card_json ?| ARRAY['min_floor_won', 'phone', 'email', 'kakao_id'])
    ),
    CONSTRAINT tutor_cards_no_forbidden_nested_keys CHECK (
        card_json::text !~* '"(min_floor_won|phone|email|kakao_id)"[[:space:]]*:'
    ),
    CONSTRAINT tutor_cards_no_phone_pattern CHECK (
        card_json::text !~ '01[016789]-?[0-9]{3,4}-?[0-9]{4}'
    )
);

CREATE INDEX tutor_cards_active_filter_idx
    ON tutor_cards (modality, district_band, fee_band_min_won, verification_badge, tutor_id)
    WHERE active = true;

CREATE INDEX tutor_cards_active_district_fee_idx
    ON tutor_cards (district_band, fee_band_min_won, tutor_id)
    WHERE active = true;

CREATE INDEX tutor_cards_active_fee_updated_idx
    ON tutor_cards (fee_band_min_won, updated_at DESC, tutor_id)
    WHERE active = true;

CREATE INDEX tutor_cards_active_card_json_gin_idx
    ON tutor_cards USING gin (card_json jsonb_path_ops)
    WHERE active = true;
