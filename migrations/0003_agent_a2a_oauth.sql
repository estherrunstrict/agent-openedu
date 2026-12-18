CREATE TABLE oauth_clients (
    client_id text PRIMARY KEY CHECK (char_length(client_id) BETWEEN 8 AND 128),
    client_secret_hash bytea CHECK (
        client_secret_hash IS NULL OR octet_length(client_secret_hash) = 32
    ),
    redirect_uris text[] NOT NULL CHECK (cardinality(redirect_uris) >= 1),
    principal_id uuid NOT NULL REFERENCES agent_principals (id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('seeker', 'tutor')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX oauth_clients_principal_idx ON oauth_clients (principal_id);

CREATE TABLE oauth_auth_codes (
    code_hash bytea PRIMARY KEY CHECK (octet_length(code_hash) = 32),
    client_id text NOT NULL REFERENCES oauth_clients (client_id) ON DELETE CASCADE,
    principal_id uuid NOT NULL REFERENCES agent_principals (id) ON DELETE CASCADE,
    code_challenge text NOT NULL CHECK (char_length(code_challenge) BETWEEN 43 AND 128),
    code_challenge_method text NOT NULL CHECK (code_challenge_method = 'S256'),
    redirect_uri text NOT NULL,
    scope text NOT NULL DEFAULT 'a2a mcp',
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX oauth_auth_codes_expires_idx ON oauth_auth_codes (expires_at);

CREATE TABLE oauth_tokens (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    client_id text NOT NULL REFERENCES oauth_clients (client_id) ON DELETE CASCADE,
    principal_id uuid NOT NULL REFERENCES agent_principals (id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('seeker', 'tutor')),
    scope text NOT NULL DEFAULT 'a2a mcp',
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX oauth_tokens_principal_idx ON oauth_tokens (principal_id);
CREATE INDEX oauth_tokens_expires_idx ON oauth_tokens (expires_at);

CREATE TABLE a2a_tasks (
    id uuid PRIMARY KEY,
    room_id uuid REFERENCES match_rooms (id) ON DELETE CASCADE,
    principal_id uuid NOT NULL REFERENCES agent_principals (id) ON DELETE CASCADE,
    side text NOT NULL CHECK (side IN ('seeker', 'tutor')),
    state text NOT NULL CHECK (state IN (
        'SUBMITTED',
        'WORKING',
        'INPUT_REQUIRED',
        'AUTH_REQUIRED',
        'COMPLETED',
        'FAILED',
        'CANCELED',
        'REJECTED'
    )),
    context_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX a2a_tasks_room_side_uidx
    ON a2a_tasks (room_id, side)
    WHERE room_id IS NOT NULL;

CREATE INDEX a2a_tasks_principal_idx
    ON a2a_tasks (principal_id, updated_at DESC);

CREATE INDEX a2a_tasks_room_idx
    ON a2a_tasks (room_id)
    WHERE room_id IS NOT NULL;

CREATE TABLE a2a_push_configs (
    task_id uuid NOT NULL REFERENCES a2a_tasks (id) ON DELETE CASCADE,
    config_id uuid NOT NULL,
    url text NOT NULL CHECK (url ~ '^https?://'),
    token_hash bytea CHECK (token_hash IS NULL OR octet_length(token_hash) = 32),
    secret_hmac bytea NOT NULL CHECK (octet_length(secret_hmac) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (task_id, config_id)
);
