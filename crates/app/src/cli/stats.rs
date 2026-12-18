use std::fmt::Write;

use clap::Args;
use sqlx::postgres::PgPoolOptions;
use sqlx::{FromRow, PgPool};
use time::{Date, Duration, Month, OffsetDateTime, Time, UtcOffset};
use uuid::Uuid;

use crate::config::Config;
use crate::rooms::ROOM_TTL;

#[derive(Args)]
pub struct StatsArgs {
    /// Count rooms created on or after this day, YYYY-MM-DD in KST (+09:00).
    #[arg(long, value_parser = parse_day)]
    pub since: Option<Date>,
}

fn kst() -> UtcOffset {
    UtcOffset::from_whole_seconds(9 * 60 * 60).unwrap_or(UtcOffset::UTC)
}

pub fn parse_day(raw: &str) -> Result<Date, String> {
    let bad = || format!("{raw:?} is not a day in the form YYYY-MM-DD");
    let mut parts = raw.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let y: i32 = y.parse().map_err(|_| bad())?;
    let m: u8 = m.parse().map_err(|_| bad())?;
    let d: u8 = d.parse().map_err(|_| bad())?;
    Date::from_calendar_date(y, Month::try_from(m).map_err(|_| bad())?, d).map_err(|_| bad())
}

pub fn start_of(day: Date) -> OffsetDateTime {
    day.with_time(Time::MIDNIGHT).assume_offset(kst())
}

fn ratio(numerator: u64, denominator: u64) -> f64 {
    match denominator {
        0 => 0.0,
        d => numerator as f64 / d as f64,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomTimeline {
    pub room_id: Uuid,
    pub created_at: OffsetDateTime,
    pub paid_at: Option<OffsetDateTime>,
    pub agent_agreed: bool,
    pub connected_at: Option<OffsetDateTime>,
    pub declined: bool,
    pub expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomOutcome {
    Connected(Duration),
    Late,
    Declined,
    Expired,
    Pending { left: Duration },
}

pub fn classify(room: &RoomTimeline, now: OffsetDateTime) -> RoomOutcome {
    let anchor = room.paid_at.unwrap_or(room.created_at);
    match room.connected_at {
        Some(at) if at - anchor < ROOM_TTL => RoomOutcome::Connected(at - room.created_at),
        Some(_) => RoomOutcome::Late,
        None if room.declined => RoomOutcome::Declined,
        None if room.expired || now - anchor >= ROOM_TTL => RoomOutcome::Expired,
        None => RoomOutcome::Pending {
            left: anchor + ROOM_TTL - now,
        },
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Funnel {
    pub rooms_created: u64,
    pub agent_agreed: u64,
    pub connected_within_7d: u64,
    pub late_connected: u64,
    pub declined: u64,
    pub expired: u64,
    pub pending_within_7d: u64,
    pub median_hours_to_connect: f64,
    pub refunded: u64,
    pub refund_eligible: u64,
}

impl Funnel {
    pub fn summarize(rooms: impl IntoIterator<Item = RoomTimeline>, now: OffsetDateTime) -> Self {
        let mut f = Funnel::default();
        let mut gaps = Vec::new();
        for room in rooms {
            f.rooms_created += 1;
            f.agent_agreed += u64::from(room.agent_agreed);
            match classify(&room, now) {
                RoomOutcome::Connected(gap) => {
                    f.connected_within_7d += 1;
                    gaps.push(gap);
                }
                RoomOutcome::Late => f.late_connected += 1,
                RoomOutcome::Declined => f.declined += 1,
                RoomOutcome::Expired => f.expired += 1,
                RoomOutcome::Pending { .. } => f.pending_within_7d += 1,
            }
        }
        gaps.sort_unstable();
        f.median_hours_to_connect = median_of(&gaps);
        f
    }

    pub fn settled(&self) -> u64 {
        self.rooms_created.saturating_sub(self.pending_within_7d)
    }

    pub fn agent_agreement_rate(&self) -> f64 {
        ratio(self.agent_agreed, self.rooms_created)
    }

    pub fn accept_rate(&self) -> f64 {
        ratio(self.connected_within_7d, self.settled())
    }

    pub fn refund_completion_rate(&self) -> f64 {
        ratio(self.refunded, self.refund_eligible)
    }

    pub fn render(&self, since: Option<Date>) -> String {
        let mut out = String::new();
        let line = |out: &mut String, key: &str, value: String, note: String| {
            let _ = writeln!(out, "{key} {value}  {note}");
        };
        line(
            &mut out,
            "since",
            since.map_or_else(|| "all".to_owned(), |d| format!("{d} 00:00 +09:00")),
            "rooms created from then".to_owned(),
        );
        line(
            &mut out,
            "rooms_created",
            self.rooms_created.to_string(),
            "rooms created".to_owned(),
        );
        line(
            &mut out,
            "agent_agreed",
            self.agent_agreed.to_string(),
            "rooms where both agents agreed on a trial slot".to_owned(),
        );
        line(
            &mut out,
            "agent_agreement_rate",
            format!("{:.2}", self.agent_agreement_rate()),
            format!(
                "{} of {} rooms created",
                self.agent_agreed, self.rooms_created
            ),
        );
        line(
            &mut out,
            "connected_within_7d",
            self.connected_within_7d.to_string(),
            "both humans consented within 7 days".to_owned(),
        );
        line(
            &mut out,
            "late_connected",
            self.late_connected.to_string(),
            "connected after 7 days, excluded from accept_rate numerator".to_owned(),
        );
        line(
            &mut out,
            "declined",
            self.declined.to_string(),
            "declined before connecting".to_owned(),
        );
        line(
            &mut out,
            "expired",
            self.expired.to_string(),
            "7 days passed without connecting".to_owned(),
        );
        line(
            &mut out,
            "pending_within_7d",
            self.pending_within_7d.to_string(),
            "still inside 7 days, excluded from accept_rate denominator".to_owned(),
        );
        line(
            &mut out,
            "accept_rate",
            format!("{:.2}", self.accept_rate()),
            format!(
                "{} of {} settled rooms",
                self.connected_within_7d,
                self.settled()
            ),
        );
        line(
            &mut out,
            "median_hours_to_connect",
            trim_hours(self.median_hours_to_connect),
            "from room creation to connection over connected rooms".to_owned(),
        );
        line(
            &mut out,
            "refund_completion_rate",
            format!("{:.2}", self.refund_completion_rate()),
            format!(
                "{} of {} refund-eligible payments refunded",
                self.refunded, self.refund_eligible
            ),
        );
        out
    }
}

fn median_of(gaps: &[Duration]) -> f64 {
    let hours = |d: Duration| d.as_seconds_f64() / 3600.0;
    let n = gaps.len();
    match n {
        0 => 0.0,
        _ if n % 2 == 1 => hours(gaps[n / 2]),
        _ => (hours(gaps[n / 2 - 1]) + hours(gaps[n / 2])) / 2.0,
    }
}

fn trim_hours(hours: f64) -> String {
    let s = format!("{hours:.1}");
    s.strip_suffix(".0")
        .map_or_else(|| s.clone(), str::to_owned)
}

#[derive(FromRow)]
struct FunnelCountsRow {
    rooms_created: i64,
    agent_agreed: i64,
    connected_within_7d: i64,
    late_connected: i64,
    declined: i64,
    expired: i64,
    pending_within_7d: i64,
    median_hours_to_connect: f64,
}

#[derive(FromRow)]
struct RefundCountsRow {
    refunded: i64,
    refund_eligible: i64,
}

/// Loads funnel counts for rooms created in [since, until) using only `room_events` and `payments`.
pub async fn load(
    pool: &PgPool,
    since: Option<OffsetDateTime>,
    until: Option<OffsetDateTime>,
    now: OffsetDateTime,
) -> Result<Funnel, sqlx::Error> {
    let funnel_fut = sqlx::query_as::<_, FunnelCountsRow>(
        "WITH cohort AS (
             SELECT room_id, created_at
             FROM room_events
             WHERE event = 'ROOM_CREATED'
               AND created_at >= coalesce($1, '-infinity'::timestamptz)
               AND created_at < coalesce($2, 'infinity'::timestamptz)
         ),
         classified AS (
             SELECT
                 (pa.room_id IS NOT NULL) AS is_agreed,
                 (conn.created_at IS NOT NULL
                     AND (conn.created_at - coalesce(pay.created_at, c.created_at)) < interval '7 days') AS is_connected,
                 (conn.created_at IS NOT NULL
                     AND (conn.created_at - coalesce(pay.created_at, c.created_at)) >= interval '7 days') AS is_late,
                 (conn.created_at IS NULL AND dec.room_id IS NOT NULL) AS is_declined,
                 (conn.created_at IS NULL
                     AND dec.room_id IS NULL
                     AND (exp.room_id IS NOT NULL
                          OR ($3 - coalesce(pay.created_at, c.created_at)) >= interval '7 days')) AS is_expired,
                 (conn.created_at IS NULL
                     AND dec.room_id IS NULL
                     AND exp.room_id IS NULL
                     AND ($3 - coalesce(pay.created_at, c.created_at)) < interval '7 days') AS is_pending,
                 CASE
                     WHEN conn.created_at IS NOT NULL
                          AND (conn.created_at - coalesce(pay.created_at, c.created_at)) < interval '7 days'
                     THEN extract(epoch FROM (conn.created_at - c.created_at)) / 3600.0
                 END AS connect_hours
             FROM cohort c
             LEFT JOIN room_events pay
                 ON pay.room_id = c.room_id AND pay.event = 'PAYMENT_CONFIRMED'
             LEFT JOIN room_events pa
                 ON pa.room_id = c.room_id AND pa.event = 'PROPOSAL_ACCEPTED'
             LEFT JOIN room_events conn
                 ON conn.room_id = c.room_id
                AND conn.event = 'HUMAN_CONSENTED'
                AND conn.to_status = 'CONNECTED'
             LEFT JOIN room_events dec
                 ON dec.room_id = c.room_id AND dec.event = 'ROOM_DECLINED'
             LEFT JOIN room_events exp
                 ON exp.room_id = c.room_id AND exp.event = 'TTL_EXPIRED'
         )
         SELECT
             count(*)::bigint AS rooms_created,
             count(*) FILTER (WHERE is_agreed)::bigint AS agent_agreed,
             count(*) FILTER (WHERE is_connected)::bigint AS connected_within_7d,
             count(*) FILTER (WHERE is_late)::bigint AS late_connected,
             count(*) FILTER (WHERE is_declined)::bigint AS declined,
             count(*) FILTER (WHERE is_expired)::bigint AS expired,
             count(*) FILTER (WHERE is_pending)::bigint AS pending_within_7d,
             coalesce(
                 percentile_cont(0.5) WITHIN GROUP (ORDER BY connect_hours)
                     FILTER (WHERE connect_hours IS NOT NULL),
                 0.0
             )::double precision AS median_hours_to_connect
         FROM classified",
    )
    .bind(since)
    .bind(until)
    .bind(now)
    .fetch_one(pool);

    let refund_fut = sqlx::query_as::<_, RefundCountsRow>(
        "SELECT
             count(*) FILTER (WHERE p.status = 'REFUNDED')::bigint AS refunded,
             count(*) FILTER (
                 WHERE p.status IN ('REFUND_DUE', 'REFUNDED', 'REFUND_FAILED')
             )::bigint AS refund_eligible
         FROM payments p
         JOIN room_events c
             ON c.room_id = p.room_id AND c.event = 'ROOM_CREATED'
         WHERE c.created_at >= coalesce($1, '-infinity'::timestamptz)
           AND c.created_at < coalesce($2, 'infinity'::timestamptz)",
    )
    .bind(since)
    .bind(until)
    .fetch_one(pool);

    let (counts, refunds) = tokio::try_join!(funnel_fut, refund_fut)?;

    Ok(Funnel {
        rooms_created: counts.rooms_created as u64,
        agent_agreed: counts.agent_agreed as u64,
        connected_within_7d: counts.connected_within_7d as u64,
        late_connected: counts.late_connected as u64,
        declined: counts.declined as u64,
        expired: counts.expired as u64,
        pending_within_7d: counts.pending_within_7d as u64,
        median_hours_to_connect: counts.median_hours_to_connect,
        refunded: refunds.refunded as u64,
        refund_eligible: refunds.refund_eligible as u64,
    })
}

pub async fn run(config: &Config, args: StatsArgs) -> Result<(), Box<dyn std::error::Error>> {
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&config.database_url)
        .await?;
    let funnel = load(
        &pool,
        args.since.map(start_of),
        None,
        OffsetDateTime::now_utc(),
    )
    .await?;
    print!("{}", funnel.render(args.since));
    pool.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hours(h: f64) -> Duration {
        Duration::seconds_f64(h * 3600.0)
    }

    fn base_now() -> OffsetDateTime {
        Date::from_calendar_date(2026, Month::December, 20)
            .unwrap()
            .with_time(Time::from_hms(12, 0, 0).unwrap())
            .assume_utc()
    }

    fn room(
        created_ago_h: i64,
        connected_after_h: Option<f64>,
        declined: bool,
        expired: bool,
    ) -> RoomTimeline {
        let now = base_now();
        let created_at = now - Duration::hours(created_ago_h);
        RoomTimeline {
            room_id: Uuid::new_v4(),
            created_at,
            paid_at: None,
            agent_agreed: connected_after_h.is_some(),
            connected_at: connected_after_h.map(|h| created_at + hours(h)),
            declined,
            expired,
        }
    }

    #[test]
    fn summarize_handles_empty_pending_late_and_median_hours() {
        let now = base_now();
        let empty = Funnel::summarize(std::iter::empty(), now);
        assert_eq!(empty.rooms_created, 0);
        assert_eq!(empty.accept_rate(), 0.0);
        assert_eq!(empty.median_hours_to_connect, 0.0);
        assert_eq!(empty.refund_completion_rate(), 0.0);

        let rooms = [
            room(200, Some(1.0), false, false),
            room(200, Some(5.0), false, false),
            room(200, Some(30.0), false, false),
            room(200, Some(180.0), false, false),
            room(200, None, false, true),
            room(12, None, false, false),
        ];
        let summary = Funnel::summarize(rooms, now);
        assert_eq!(summary.rooms_created, 6);
        assert_eq!(summary.connected_within_7d, 3);
        assert_eq!(summary.late_connected, 1);
        assert_eq!(summary.expired, 1);
        assert_eq!(summary.pending_within_7d, 1);
        assert_eq!(summary.settled(), 5);
        assert!((summary.accept_rate() - 0.6).abs() < 1e-9);
        assert!((summary.median_hours_to_connect - 5.0).abs() < 1e-9);
    }

    #[test]
    fn parse_day_accepts_iso_date_and_rejects_bad_input() {
        let day = parse_day("2026-12-18").unwrap();
        assert_eq!(day.year(), 2026);
        assert_eq!(day.month(), Month::December);
        assert_eq!(day.day(), 18);
        assert!(parse_day("2026-13-01").is_err());
        assert!(parse_day("not-a-date").is_err());
    }
}
