CREATE UNIQUE INDEX room_events_refunded_once
    ON room_events (room_id, event)
    WHERE event = 'REFUNDED';

CREATE TABLE payments (
    id uuid PRIMARY KEY,
    room_id uuid NOT NULL REFERENCES match_rooms (id) ON DELETE CASCADE,
    provider text NOT NULL CHECK (provider IN ('fake', 'toss')),
    payment_key text NOT NULL UNIQUE,
    amount_won bigint NOT NULL CHECK (amount_won > 0),
    status text NOT NULL
        CHECK (status IN ('CONFIRMED', 'REFUND_DUE', 'REFUNDED', 'REFUND_FAILED')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error_code text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    refunded_at timestamptz,
    CHECK ((status = 'REFUNDED') = (refunded_at IS NOT NULL))
);

CREATE UNIQUE INDEX payments_one_confirmed_per_room
    ON payments (room_id)
    WHERE status = 'CONFIRMED';

CREATE INDEX payments_room ON payments (room_id);

CREATE INDEX payments_refund_due
    ON payments (updated_at, id)
    WHERE status = 'REFUND_DUE';

CREATE INDEX payments_refund_failed
    ON payments (updated_at DESC, id DESC)
    WHERE status = 'REFUND_FAILED';

CREATE TABLE payment_webhooks (
    event_id text PRIMARY KEY,
    received_at timestamptz NOT NULL DEFAULT now(),
    processed_at timestamptz
);

CREATE TABLE fake_gateway_calls (
    id bigserial PRIMARY KEY,
    operation text NOT NULL CHECK (operation IN ('confirm', 'cancel')),
    room_id uuid NOT NULL,
    payment_key text NOT NULL,
    amount_won bigint NOT NULL,
    idempotency_key text,
    outcome text NOT NULL CHECK (outcome IN ('ok', 'failed')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX fake_gateway_calls_payment_key
    ON fake_gateway_calls (payment_key, id DESC);

CREATE UNIQUE INDEX fake_gateway_calls_cancel_idem
    ON fake_gateway_calls (idempotency_key)
    WHERE operation = 'cancel' AND outcome = 'ok' AND idempotency_key IS NOT NULL;

CREATE TABLE fake_gateway_faults (
    operation text PRIMARY KEY CHECK (operation IN ('confirm', 'cancel')),
    enabled boolean NOT NULL DEFAULT false,
    remaining integer CHECK (remaining IS NULL OR remaining >= 0),
    error_code text NOT NULL DEFAULT 'GATEWAY_UNAVAILABLE',
    updated_at timestamptz NOT NULL DEFAULT now()
);
