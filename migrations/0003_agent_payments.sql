CREATE TABLE IF NOT EXISTS trial_payments (
    id uuid PRIMARY KEY,
    room_id uuid NOT NULL UNIQUE REFERENCES match_rooms (id) ON DELETE CASCADE,
    order_id text NOT NULL UNIQUE,
    amount_won bigint NOT NULL CHECK (amount_won >= 0),
    provider text NOT NULL CHECK (provider IN ('fake', 'toss')),
    status text NOT NULL CHECK (status IN ('pending', 'paid', 'refunded', 'failed')),
    provider_key text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS a2a_tasks (
    task_id uuid PRIMARY KEY,
    room_id uuid REFERENCES match_rooms (id) ON DELETE SET NULL,
    state text NOT NULL CHECK (state IN (
        'submitted',
        'working',
        'auth_required',
        'completed',
        'canceled',
        'failed'
    )),
    push_webhook_url text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS funnel_events (
    id bigserial PRIMARY KEY,
    event_name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_funnel_events_name_time ON funnel_events (event_name, created_at);
