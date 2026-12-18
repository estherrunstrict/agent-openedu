CREATE INDEX match_rooms_created_at_id
    ON match_rooms (created_at, id);

CREATE INDEX room_events_created_funnel
    ON room_events (created_at, room_id)
    WHERE event = 'ROOM_CREATED';

CREATE UNIQUE INDEX room_events_connected_once
    ON room_events (room_id)
    INCLUDE (created_at)
    WHERE event = 'HUMAN_CONSENTED' AND to_status = 'CONNECTED';

CREATE INDEX room_events_funnel
    ON room_events (event, room_id)
    INCLUDE (created_at)
    WHERE event IN (
        'PAYMENT_CONFIRMED',
        'PROPOSAL_ACCEPTED',
        'ROOM_DECLINED',
        'TTL_EXPIRED',
        'REFUNDED'
    );

CREATE INDEX payments_status_room
    ON payments (status, room_id)
    INCLUDE (updated_at);
