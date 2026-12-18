pub mod repo;

use std::fmt;

use engine::{
    AgeBand, AvailabilityDensity, CheckKind, DistrictBand, FeeBand, GoalTrack, MAX_HOURLY_WON,
    Modality, NARROWEST_FEE_BAND, PublicTutorCard, RankedCandidate, TutorArchetype,
    VerificationBadge, Won,
};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::OffsetDateTime;
use uuid::Uuid;

pub use repo::DirectoryStore;

pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;

pub const FORBIDDEN_PII_KEYS: [&str; 4] = ["min_floor_won", "phone", "email", "kakao_id"];

const ALLOWED_CARD_KEYS: [&str; 9] = [
    "tutor_archetype",
    "supported_tracks",
    "supported_age_bands",
    "modality",
    "district_band",
    "fee_band",
    "availability_density",
    "open_edu_affiliated",
    "verification_checked",
];

const ALLOWED_FEE_BAND_KEYS: [&str; 2] = ["min_won", "max_won"];

#[derive(Debug, Error)]
pub enum DirectoryError {
    #[error("forbidden PII or private rate key rejected: {key}")]
    ForbiddenPii { key: String },
    #[error("forbidden PII pattern in {field}: {reason}")]
    ForbiddenPattern { field: String, reason: &'static str },
    #[error("unknown tutor card field rejected: {field}")]
    UnknownCardField { field: String },
    #[error("invalid tutor card: {reason}")]
    InvalidCard { reason: String },
    #[error("invalid search cursor: {0}")]
    InvalidCursor(String),
    #[error("search limit {limit} must be in 1..={max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("tutor not found: {tutor_id}")]
    NotFound { tutor_id: Uuid },
    #[error("principal {principal_id} does not have tutor role")]
    PrincipalNotTutor { principal_id: Uuid },
    #[error("invalid agent_card_url: {0}")]
    InvalidAgentCardUrl(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalRole {
    Seeker,
    Tutor,
}

impl PrincipalRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seeker => "seeker",
            Self::Tutor => "tutor",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DirectoryError> {
        match raw {
            "seeker" => Ok(Self::Seeker),
            "tutor" => Ok(Self::Tutor),
            other => Err(DirectoryError::InvalidCard {
                reason: format!("unknown principal role: {other}"),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardMode {
    #[default]
    Hosted,
    FederatedA2a,
}

impl CardMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hosted => "hosted",
            Self::FederatedA2a => "federated_a2a",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DirectoryError> {
        match raw {
            "hosted" => Ok(Self::Hosted),
            "federated_a2a" => Ok(Self::FederatedA2a),
            other => Err(DirectoryError::InvalidCard {
                reason: format!("unknown card_mode: {other}"),
            }),
        }
    }
}

impl fmt::Display for CardMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalStatus {
    Active,
    Paused,
    Revoked,
}

impl PrincipalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DirectoryError> {
        match raw {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "revoked" => Ok(Self::Revoked),
            other => Err(DirectoryError::InvalidCard {
                reason: format!("unknown principal status: {other}"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredPrincipal {
    pub id: Uuid,
    pub role: PrincipalRole,
    pub card_mode: CardMode,
    pub agent_card_url: Option<String>,
    pub status: PrincipalStatus,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPage {
    pub candidates: Vec<RankedCandidate>,
    pub next_cursor: Option<String>,
    pub total_matched: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCursor {
    pub score: u16,
    pub tutor_id: Uuid,
}

impl SearchCursor {
    pub const fn new(score: u16, tutor_id: Uuid) -> Self {
        Self { score, tutor_id }
    }

    pub fn encode(&self) -> String {
        format!("{}:{}", self.score, self.tutor_id)
    }

    pub fn parse(raw: &str) -> Result<Self, DirectoryError> {
        let Some((score_str, id_str)) = raw.split_once(':') else {
            return Err(DirectoryError::InvalidCursor(
                "expected <score>:<uuid>".to_string(),
            ));
        };
        let score: u16 = score_str
            .parse()
            .map_err(|_| DirectoryError::InvalidCursor("invalid score component".to_string()))?;
        if score > 100 {
            return Err(DirectoryError::InvalidCursor(
                "score component out of range".to_string(),
            ));
        }
        let tutor_id = Uuid::parse_str(id_str)
            .map_err(|_| DirectoryError::InvalidCursor("invalid uuid component".to_string()))?;
        Ok(Self { score, tutor_id })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedTutorEntry {
    pub tutor_id: Uuid,
    #[serde(default)]
    pub card_mode: CardMode,
    #[serde(default)]
    pub agent_card_url: Option<String>,
    #[serde(default = "default_verification_badge")]
    pub verification_badge: VerificationBadge,
    pub card: PublicTutorCard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedSummary {
    pub processed: usize,
    pub total_active_cards: i64,
}

const fn default_verification_badge() -> VerificationBadge {
    VerificationBadge::SelfDeclared
}

pub fn hash_api_key(plaintext: &str) -> [u8; 32] {
    Sha256::digest(plaintext.as_bytes()).into()
}

pub fn generate_api_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn deterministic_seed_api_key_hash(tutor_id: Uuid) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"agent-openedu:seed-principal:v1:");
    hasher.update(tutor_id.as_bytes());
    hasher.finalize().into()
}

pub fn validate_agent_card_url(url: Option<&str>) -> Result<(), DirectoryError> {
    if let Some(u) = url {
        if !(u.starts_with("https://") || u.starts_with("http://")) {
            return Err(DirectoryError::InvalidAgentCardUrl(
                "must start with http:// or https://".to_string(),
            ));
        }
        if contains_pii_pattern(u).is_some() {
            return Err(DirectoryError::ForbiddenPattern {
                field: "agent_card_url".to_string(),
                reason: "contains phone or email pattern",
            });
        }
    }
    Ok(())
}

pub fn scan_value_for_forbidden_pii(value: &Value, path: &str) -> Result<(), DirectoryError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_PII_KEYS.contains(&lower.as_str()) {
                    return Err(DirectoryError::ForbiddenPii { key: k.clone() });
                }
                let child_path = format!("{path}.{k}");
                scan_value_for_forbidden_pii(v, &child_path)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                scan_value_for_forbidden_pii(item, &child_path)?;
            }
            Ok(())
        }
        Value::String(text) => {
            if let Some(reason) = contains_pii_pattern(text) {
                return Err(DirectoryError::ForbiddenPattern {
                    field: path.to_string(),
                    reason,
                });
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

pub fn validate_raw_card_json(raw: &Value) -> Result<PublicTutorCard, DirectoryError> {
    scan_value_for_forbidden_pii(raw, "$")?;

    let Some(obj) = raw.as_object() else {
        return Err(DirectoryError::InvalidCard {
            reason: "tutor card payload must be a JSON object".to_string(),
        });
    };

    for key in obj.keys() {
        if !ALLOWED_CARD_KEYS.contains(&key.as_str()) {
            return Err(DirectoryError::UnknownCardField { field: key.clone() });
        }
    }

    if let Some(fee_obj) = obj.get("fee_band").and_then(Value::as_object) {
        for key in fee_obj.keys() {
            if !ALLOWED_FEE_BAND_KEYS.contains(&key.as_str()) {
                return Err(DirectoryError::UnknownCardField {
                    field: format!("fee_band.{key}"),
                });
            }
        }
    }

    let card: PublicTutorCard =
        serde_json::from_value(raw.clone()).map_err(|err| DirectoryError::InvalidCard {
            reason: err.to_string(),
        })?;
    validate_public_card(&card)
}

pub fn validate_public_card(card: &PublicTutorCard) -> Result<PublicTutorCard, DirectoryError> {
    let min_won = card.fee_band.min_won.get();
    let max_won = card.fee_band.max_won.get();

    if !(0..MAX_HOURLY_WON).contains(&min_won) || min_won % NARROWEST_FEE_BAND != 0 {
        return Err(DirectoryError::InvalidCard {
            reason: format!(
                "fee_band.min_won ({min_won}) must be a multiple of {NARROWEST_FEE_BAND} in 0..{MAX_HOURLY_WON}"
            ),
        });
    }
    if max_won <= min_won
        || max_won > MAX_HOURLY_WON
        || max_won % NARROWEST_FEE_BAND != 0
        || (max_won - min_won) < NARROWEST_FEE_BAND
    {
        return Err(DirectoryError::InvalidCard {
            reason: format!(
                "fee_band.max_won ({max_won}) must be a multiple of {NARROWEST_FEE_BAND}, at least {NARROWEST_FEE_BAND} above min_won ({min_won}), and <= {MAX_HOURLY_WON}"
            ),
        });
    }
    if card.supported_tracks.is_empty() {
        return Err(DirectoryError::InvalidCard {
            reason: "supported_tracks must not be empty".to_string(),
        });
    }
    if card.supported_age_bands.is_empty() {
        return Err(DirectoryError::InvalidCard {
            reason: "supported_age_bands must not be empty".to_string(),
        });
    }

    let mut canonical = card.clone();
    canonical.supported_tracks.sort_unstable();
    canonical.supported_tracks.dedup();
    canonical.supported_age_bands.sort_unstable();
    canonical.supported_age_bands.dedup();
    canonical.verification_checked.sort_unstable();
    canonical.verification_checked.dedup();
    Ok(canonical)
}

pub fn parse_seed_entries(raw_json: &str) -> Result<Vec<SeedTutorEntry>, DirectoryError> {
    let value: Value =
        serde_json::from_str(raw_json).map_err(|err| DirectoryError::InvalidCard {
            reason: format!("invalid JSON: {err}"),
        })?;
    scan_value_for_forbidden_pii(&value, "$")?;

    let Some(items) = value.as_array() else {
        return Err(DirectoryError::InvalidCard {
            reason: "seed file must be a JSON array of tutor entries".to_string(),
        });
    };

    let mut entries = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(DirectoryError::InvalidCard {
                reason: format!("seed entry {idx} must be a JSON object"),
            });
        };
        let Some(card_val) = obj.get("card") else {
            return Err(DirectoryError::InvalidCard {
                reason: format!("seed entry {idx} is missing card object"),
            });
        };
        let card = validate_raw_card_json(card_val)?;
        let mut entry: SeedTutorEntry =
            serde_json::from_value(item.clone()).map_err(|err| DirectoryError::InvalidCard {
                reason: format!("seed entry {idx}: {err}"),
            })?;
        validate_agent_card_url(entry.agent_card_url.as_deref())?;
        entry.card = card;
        entries.push(entry);
    }
    Ok(entries)
}

pub fn generate_synthetic_tutors(count: usize, start_index: usize) -> Vec<SeedTutorEntry> {
    const DISTRICTS: [DistrictBand; 10] = [
        DistrictBand::GangnamSeocho,
        DistrictBand::SongpaGangdong,
        DistrictBand::YongsanMapo,
        DistrictBand::JongnoJung,
        DistrictBand::MokdongYangcheon,
        DistrictBand::NowonJunggye,
        DistrictBand::SeoulOther,
        DistrictBand::BundangPangyo,
        DistrictBand::GyeonggiIncheon,
        DistrictBand::OnlineOnly,
    ];
    const DENSITIES: [AvailabilityDensity; 4] = [
        AvailabilityDensity::Limited,
        AvailabilityDensity::Moderate,
        AvailabilityDensity::Open,
        AvailabilityDensity::Wide,
    ];

    let mut entries = Vec::with_capacity(count);
    for offset in 0..count {
        let idx = start_index + offset;
        let digest = deterministic_synthetic_digest(idx);
        let tutor_id = uuid_from_digest(&digest);
        let tutor_archetype =
            TutorArchetype::ALL[usize::from(digest[16]) % TutorArchetype::ALL.len()];
        let primary_track = GoalTrack::ALL[usize::from(digest[17]) % GoalTrack::ALL.len()];
        let secondary_track = GoalTrack::ALL
            [(usize::from(digest[17]) + 1 + usize::from(digest[18]) % 7) % GoalTrack::ALL.len()];
        let mut supported_tracks = vec![primary_track, secondary_track];
        supported_tracks.sort_unstable();
        supported_tracks.dedup();

        let primary_age = AgeBand::ALL[usize::from(digest[19]) % AgeBand::ALL.len()];
        let secondary_age = AgeBand::ALL
            [(usize::from(digest[19]) + 1 + usize::from(digest[20]) % 4) % AgeBand::ALL.len()];
        let mut supported_age_bands = vec![primary_age, secondary_age];
        supported_age_bands.sort_unstable();
        supported_age_bands.dedup();

        let district_band = DISTRICTS[usize::from(digest[21]) % DISTRICTS.len()];
        let modality = if district_band == DistrictBand::OnlineOnly {
            Modality::Online
        } else {
            Modality::ALL[usize::from(digest[22]) % Modality::ALL.len()]
        };

        let band_step = (2 + (usize::from(digest[23]) % 7)) as i64;
        let min_won = Won::new(band_step * NARROWEST_FEE_BAND).expect("synthetic min within range");
        let max_won =
            Won::new((band_step + 1) * NARROWEST_FEE_BAND).expect("synthetic max within range");
        let availability_density = DENSITIES[usize::from(digest[24]) % DENSITIES.len()];
        let open_edu_affiliated = digest[25].is_multiple_of(3);
        let verification_badge = if digest[26].is_multiple_of(2) {
            VerificationBadge::Verified
        } else {
            VerificationBadge::SelfDeclared
        };
        let verification_checked = match verification_badge {
            VerificationBadge::Verified => {
                vec![CheckKind::Identity, CheckKind::BusinessRegistration]
            }
            VerificationBadge::SelfDeclared => vec![],
        };
        let card_mode = if digest[27].is_multiple_of(5) {
            CardMode::FederatedA2a
        } else {
            CardMode::Hosted
        };
        let agent_card_url = match card_mode {
            CardMode::FederatedA2a => Some(format!(
                "https://synthetic-tutor-{idx}.example.invalid/.well-known/agent-card.json"
            )),
            CardMode::Hosted => None,
        };

        entries.push(SeedTutorEntry {
            tutor_id,
            card_mode,
            agent_card_url,
            verification_badge,
            card: PublicTutorCard {
                tutor_archetype,
                supported_tracks,
                supported_age_bands,
                modality,
                district_band,
                fee_band: FeeBand { min_won, max_won },
                availability_density,
                open_edu_affiliated,
                verification_checked,
            },
        });
    }
    entries
}

fn deterministic_synthetic_digest(index: usize) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"agent-openedu:synthetic-tutor:v1:");
    hasher.update((index as u64).to_be_bytes());
    hasher.finalize().into()
}

fn uuid_from_digest(digest: &[u8; 32]) -> Uuid {
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn contains_pii_pattern(text: &str) -> Option<&'static str> {
    if looks_like_email(text) {
        return Some("looks like an email address");
    }
    if looks_like_phone_number(text) {
        return Some("looks like a phone number");
    }
    None
}

fn looks_like_email(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !local.chars().any(char::is_whitespace)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.chars().any(char::is_whitespace)
}

fn looks_like_phone_number(text: &str) -> bool {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 10 {
        return false;
    }
    for prefix in ["010", "011", "016", "017", "018", "019", "8210"] {
        if let Some(pos) = digits.find(prefix)
            && digits.len() - pos >= 10
        {
            return true;
        }
    }
    false
}

pub fn district_band_as_str(band: DistrictBand) -> &'static str {
    match band {
        DistrictBand::GangnamSeocho => "gangnam_seocho",
        DistrictBand::SongpaGangdong => "songpa_gangdong",
        DistrictBand::YongsanMapo => "yongsan_mapo",
        DistrictBand::JongnoJung => "jongno_jung",
        DistrictBand::MokdongYangcheon => "mokdong_yangcheon",
        DistrictBand::NowonJunggye => "nowon_junggye",
        DistrictBand::SeoulOther => "seoul_other",
        DistrictBand::BundangPangyo => "bundang_pangyo",
        DistrictBand::GyeonggiIncheon => "gyeonggi_incheon",
        DistrictBand::RegionalOther => "regional_other",
        DistrictBand::OnlineOnly => "online_only",
    }
}

pub fn availability_density_as_str(density: AvailabilityDensity) -> &'static str {
    match density {
        AvailabilityDensity::None => "none",
        AvailabilityDensity::Limited => "limited",
        AvailabilityDensity::Moderate => "moderate",
        AvailabilityDensity::Open => "open",
        AvailabilityDensity::Wide => "wide",
    }
}
