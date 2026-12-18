use clap::Args;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::config::Config;
use crate::rooms::ROOM_TTL;

const SEED_BATCH: usize = 20_000;

#[derive(Args)]
pub struct SeedArgs {
    /// Number of synthetic rooms to seed.
    pub count: usize,
    /// Create rooms this many hours ago (requires an outcome flag).
    #[arg(long)]
    pub created_hours_ago: Option<f64>,
    /// Connect rooms this many hours after creation.
    #[arg(long, conflicts_with_all = ["pending", "expired", "declined"])]
    pub connected_after_hours: Option<f64>,
    /// Leave rooms open without connecting.
    #[arg(long, conflicts_with_all = ["expired", "declined"])]
    pub pending: bool,
    /// Mark rooms as TTL-expired after 7 days.
    #[arg(long, conflicts_with = "declined")]
    pub expired: bool,
    /// Mark rooms as declined before connecting.
    #[arg(long)]
    pub declined: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedOutcome {
    Connected(Duration),
    Declined,
    Expired,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeedRoom {
    pub created_at: OffsetDateTime,
    pub agreed: bool,
    pub outcome: SeedOutcome,
}

const MAX_SEED_HOURS: f64 = 100_000.0;

fn parse_hours(h: f64, flag: &str) -> Result<Duration, String> {
    if !h.is_finite() || h < 0.0 || h > MAX_SEED_HOURS {
        return Err(format!(
            "{flag} must be a finite number between 0 and {MAX_SEED_HOURS}"
        ));
    }
    Ok(Duration::seconds_f64(h * 3600.0))
}

impl SeedArgs {
    pub fn build_rooms(&self, now: OffsetDateTime) -> Result<Vec<SeedRoom>, String> {
        let outcome_given =
            self.connected_after_hours.is_some() || self.pending || self.expired || self.declined;
        if !outcome_given {
            if self.created_hours_ago.is_some() {
                return Err(
                    "--created-hours-ago requires --connected-after-hours, --pending, --expired, or --declined"
                        .into(),
                );
            }
            return Ok((0..self.count).map(|i| mixed(i, now)).collect());
        }
        let connected_gap = self
            .connected_after_hours
            .map(|h| parse_hours(h, "--connected-after-hours"))
            .transpose()?;
        let ago = match self.created_hours_ago {
            Some(h) => parse_hours(h, "--created-hours-ago")?,
            None => match connected_gap {
                Some(gap) => gap + Duration::hours(1),
                None if self.expired => ROOM_TTL + Duration::days(1),
                None => Duration::days(2),
            },
        };
        let outcome = if let Some(gap) = connected_gap {
            if gap > ago {
                return Err(
                    "--connected-after-hours must be between 0 and --created-hours-ago".into(),
                );
            }
            SeedOutcome::Connected(gap)
        } else if self.declined {
            SeedOutcome::Declined
        } else if self.expired {
            if ago < ROOM_TTL {
                return Err("--expired requires --created-hours-ago of at least 168".into());
            }
            SeedOutcome::Expired
        } else {
            SeedOutcome::Pending
        };
        let agreed = matches!(outcome, SeedOutcome::Connected(_));
        Ok(vec![
            SeedRoom {
                created_at: now - ago,
                agreed,
                outcome,
            };
            self.count
        ])
    }
}

fn mixed(i: usize, now: OffsetDateTime) -> SeedRoom {
    let i = i as i64;
    let ago = Duration::minutes(30 + (i * 7919) % (60 * 24 * 60));
    let created_at = now - ago;
    let clamp = |raw: Duration| {
        raw.min(ago - Duration::minutes(1))
            .max(Duration::minutes(1))
    };
    match i % 20 {
        0..=10 => SeedRoom {
            created_at,
            agreed: true,
            outcome: SeedOutcome::Connected(clamp(Duration::minutes(10 + (i * 131) % (150 * 60)))),
        },
        11 => SeedRoom {
            created_at,
            agreed: true,
            outcome: if ago > Duration::hours(180) {
                SeedOutcome::Connected(Duration::hours(180))
            } else {
                SeedOutcome::Connected(clamp(Duration::hours(12)))
            },
        },
        12..=13 => SeedRoom {
            created_at,
            agreed: true,
            outcome: SeedOutcome::Declined,
        },
        _ => SeedRoom {
            created_at,
            agreed: i % 2 == 0,
            outcome: if ago >= ROOM_TTL {
                SeedOutcome::Expired
            } else {
                SeedOutcome::Pending
            },
        },
    }
}

pub async fn insert_seed(pool: &PgPool, rooms: &[SeedRoom]) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut ids = Vec::with_capacity(rooms.len());
    for batch in rooms.chunks(SEED_BATCH) {
        let mut tx = pool.begin().await?;
        let n = batch.len();
        let mut room_ids = Vec::with_capacity(n);
        let mut statuses: Vec<&str> = Vec::with_capacity(n);
        let mut proposal_counts: Vec<i16> = Vec::with_capacity(n);
        let mut last_proposers: Vec<Option<&str>> = Vec::with_capacity(n);
        let mut accepted_rounds: Vec<Option<i16>> = Vec::with_capacity(n);
        let mut created_ats = Vec::with_capacity(n);
        let mut connected_ats: Vec<Option<OffsetDateTime>> = Vec::with_capacity(n);

        let mut ev_room = Vec::with_capacity(n * 3);
        let mut ev_kind: Vec<&str> = Vec::with_capacity(n * 3);
        let mut ev_from: Vec<Option<&str>> = Vec::with_capacity(n * 3);
        let mut ev_to: Vec<&str> = Vec::with_capacity(n * 3);
        let mut ev_at = Vec::with_capacity(n * 3);

        let mut push_ev = |room: Uuid,
                           kind: &'static str,
                           from: Option<&'static str>,
                           to: &'static str,
                           at: OffsetDateTime| {
            ev_room.push(room);
            ev_kind.push(kind);
            ev_from.push(from);
            ev_to.push(to);
            ev_at.push(at);
        };

        for room in batch {
            let id = Uuid::new_v4();
            push_ev(id, "ROOM_CREATED", None, "CREATED", room.created_at);

            let (status, proposals, proposer, accepted, connected_at) = match room.outcome {
                SeedOutcome::Connected(gap) => {
                    let agreed_at = room.created_at + (gap / 2_i32);
                    let conn_at = room.created_at + gap;
                    push_ev(
                        id,
                        "PROPOSAL_ACCEPTED",
                        Some("NEGOTIATING"),
                        "AWAITING_HUMAN_CONSENT",
                        agreed_at,
                    );
                    push_ev(
                        id,
                        "HUMAN_CONSENTED",
                        Some("AWAITING_HUMAN_CONSENT"),
                        "CONNECTED",
                        conn_at,
                    );
                    ("CONNECTED", 1i16, Some("seeker"), Some(1i16), Some(conn_at))
                }
                SeedOutcome::Declined => {
                    let at = room.created_at + Duration::minutes(30);
                    if room.agreed {
                        push_ev(
                            id,
                            "PROPOSAL_ACCEPTED",
                            Some("NEGOTIATING"),
                            "AWAITING_HUMAN_CONSENT",
                            room.created_at + Duration::minutes(15),
                        );
                        push_ev(
                            id,
                            "ROOM_DECLINED",
                            Some("AWAITING_HUMAN_CONSENT"),
                            "DECLINED",
                            at,
                        );
                        ("DECLINED", 1, Some("seeker"), Some(1), None)
                    } else {
                        push_ev(id, "ROOM_DECLINED", Some("CREATED"), "DECLINED", at);
                        ("DECLINED", 0, None, None, None)
                    }
                }
                SeedOutcome::Expired => {
                    let exp = room.created_at + ROOM_TTL;
                    if room.agreed {
                        push_ev(
                            id,
                            "PROPOSAL_ACCEPTED",
                            Some("NEGOTIATING"),
                            "AWAITING_HUMAN_CONSENT",
                            room.created_at + Duration::minutes(15),
                        );
                        push_ev(
                            id,
                            "TTL_EXPIRED",
                            Some("AWAITING_HUMAN_CONSENT"),
                            "EXPIRED",
                            exp,
                        );
                        ("EXPIRED", 1, Some("seeker"), Some(1), None)
                    } else {
                        push_ev(id, "TTL_EXPIRED", Some("CREATED"), "EXPIRED", exp);
                        ("EXPIRED", 0, None, None, None)
                    }
                }
                SeedOutcome::Pending => {
                    if room.agreed {
                        push_ev(
                            id,
                            "PROPOSAL_ACCEPTED",
                            Some("NEGOTIATING"),
                            "AWAITING_HUMAN_CONSENT",
                            room.created_at + Duration::minutes(15),
                        );
                        ("AWAITING_HUMAN_CONSENT", 1, Some("seeker"), Some(1), None)
                    } else {
                        ("CREATED", 0, None, None, None)
                    }
                }
            };

            room_ids.push(id);
            statuses.push(status);
            proposal_counts.push(proposals);
            last_proposers.push(proposer);
            accepted_rounds.push(accepted);
            created_ats.push(room.created_at);
            connected_ats.push(connected_at);
        }

        sqlx::query(
            "INSERT INTO match_rooms (
                 id, status, base_level, key_check, proposal_count, last_proposer,
                 accepted_round, created_at, connected_at, updated_at
             )
             SELECT
                 id, status, 'SELF_DECLARED', decode(repeat('00', 28), 'hex'),
                 proposal_count, last_proposer, accepted_round,
                 created_at, connected_at, coalesce(connected_at, created_at)
             FROM unnest(
                 $1::uuid[], $2::text[], $3::smallint[], $4::text[],
                 $5::smallint[], $6::timestamptz[], $7::timestamptz[]
             ) AS t(
                 id, status, proposal_count, last_proposer,
                 accepted_round, created_at, connected_at
             )",
        )
        .bind(&room_ids)
        .bind(&statuses)
        .bind(&proposal_counts)
        .bind(&last_proposers)
        .bind(&accepted_rounds)
        .bind(&created_ats)
        .bind(&connected_ats)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO room_events (room_id, event, from_status, to_status, created_at)
             SELECT * FROM unnest($1::uuid[], $2::text[], $3::text[], $4::text[], $5::timestamptz[])",
        )
        .bind(&ev_room)
        .bind(&ev_kind)
        .bind(&ev_from)
        .bind(&ev_to)
        .bind(&ev_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        ids.extend(room_ids);
    }
    Ok(ids)
}

pub async fn run(config: &Config, args: SeedArgs) -> Result<(), Box<dyn std::error::Error>> {
    let now = OffsetDateTime::now_utc();
    let rooms = args.build_rooms(now)?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&config.database_url)
        .await?;
    let ids = insert_seed(&pool, &rooms).await?;
    println!("seeded {} rooms", ids.len());
    pool.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_finite_and_out_of_range_hour_flags() {
        let now = OffsetDateTime::now_utc();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 1e12] {
            let args_created = SeedArgs {
                count: 1,
                created_hours_ago: Some(bad),
                connected_after_hours: None,
                pending: true,
                expired: false,
                declined: false,
            };
            assert!(
                args_created.build_rooms(now).is_err(),
                "expected error for created_hours_ago={bad}"
            );

            let args_connected = SeedArgs {
                count: 1,
                created_hours_ago: None,
                connected_after_hours: Some(bad),
                pending: false,
                expired: false,
                declined: false,
            };
            assert!(
                args_connected.build_rooms(now).is_err(),
                "expected error for connected_after_hours={bad}"
            );
        }
    }
}
